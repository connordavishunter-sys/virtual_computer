//! The CPU: registers, memory, PIT, interrupts and the execute loop.

use crate::isa::{
    decode, vector_name, DecodeError, Instr, Op, FAULT_ARG_ADDR, FAULT_VEC_ADDR, LOAD_ADDR, MAX_LEN,
    NUM_TRAPS, VEC_DIVIDE, VEC_ILLEGAL, VEC_MEMORY, VEC_PIT, VEC_TRAP0,
    CON_DEC, CON_HEX, CON_OUT, CON_UDEC, KBD_CTRL, KBD_DATA, KBD_EOF, KBD_IRQ_EN, KBD_READY,
    KBD_STATUS, MMIO_BASE, MMIO_END, SYS_EXIT, VEC_KBD, FB_BASE, FB_CTRL, FB_ENABLE, FB_HEIGHT,
    FB_MAX_DIM, FB_WIDTH, DISK_BLOCK_SIZE, DISK_CMD, DISK_D_ADDR, DISK_D_CAPACITY, DISK_D_COUNT,
    DISK_D_OP, DISK_D_SECTOR, DISK_D_STATUS, DISK_E_IO, DISK_E_NODISK, DISK_E_OP, DISK_E_RAM,
    DISK_E_RANGE, DISK_INFO, DISK_OK, DISK_READ, DISK_SECTOR_SIZE, DISK_WRITE, AUDIO_BLOCK_SIZE,
    AUDIO_CHANNELS, AUDIO_CMD, AUDIO_D_ADDR, AUDIO_D_BUSY, AUDIO_D_COUNT, AUDIO_D_FREE, AUDIO_D_OP,
    AUDIO_D_STATUS, AUDIO_E_COUNT, AUDIO_E_FULL, AUDIO_E_OP, AUDIO_E_RAM, AUDIO_INFO, AUDIO_NOTE_SIZE,
    AUDIO_OK, AUDIO_PLAY, AUDIO_RING_NOTES, AUDIO_SECTION_SIZE, AUDIO_STOP,
};
use crate::audio::{Audio, AudioSink, Clock};
use crate::disk::Storage;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, TryRecvError};
use std::fmt;
use std::io::{Read, Write};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const FLAG_Z: u64 = 1;
pub const FLAG_N: u64 = 2;
pub const FLAG_C: u64 = 4;
pub const FLAG_V: u64 = 8;
/// Interrupt-enable flag (lives in `flags` so it is saved/restored by interrupts).
pub const FLAG_IE: u64 = 16;

/// The PIT deadline is checked against the host clock once per this many steps.
/// Must be a power of two.
const POLL_INTERVAL: u64 = 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fault {
    IllegalInstruction { byte: u8 },
    TruncatedInstruction,
    MemoryAccess { addr: u64, len: u64 },
    DivideByZero,
    /// An interrupt or trap was raised but its vector table entry is zero.
    NoHandler { vector: usize },
    /// The CPU could not enter a handler (e.g. the stack is out of range).
    DoubleFault,
    WfiDeadlock,
    StepLimit,
    Io(String),
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fault::IllegalInstruction { byte } => write!(f, "illegal instruction (byte {byte:#04x})"),
            Fault::TruncatedInstruction => write!(f, "instruction runs past the end of RAM"),
            Fault::MemoryAccess { addr, len } => {
                write!(f, "memory access out of bounds ({len} byte(s) at {addr:#x})")
            }
            Fault::DivideByZero => write!(f, "division by zero"),
            Fault::NoHandler { vector } => write!(
                f,
                "{} raised but no handler is installed (vector table entry at {:#x} is zero)",
                vector_name(*vector),
                8 * vector
            ),
            Fault::DoubleFault => write!(f, "could not enter a handler (stack out of range?)"),
            Fault::WfiDeadlock => write!(f, "wfi would sleep forever (PIT off or interrupts disabled)"),
            Fault::StepLimit => write!(f, "step limit reached"),
            Fault::Io(e) => write!(f, "i/o error: {e}"),
        }
    }
}

impl std::error::Error for Fault {}

/// What one call to [`Cpu::step`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Executed one instruction located at `pc`.
    Executed { pc: u64, instr: Instr },
    /// Entered an interrupt handler instead of executing an instruction.
    Interrupt(usize),
    /// The program halted (halt instruction or a write to SYS_EXIT) with this exit code.
    Halted(i32),
}

pub struct Cpu {
    pub regs: [u64; 16],
    pub pc: u64,
    pub flags: u64,
    mem: Vec<u8>,
    pit_period_ms: u64,
    pit_next: Option<Instant>,
    pit_pending: bool,
    /// Number of `step` calls made so far (instructions plus interrupt entries).
    pub steps: u64,
    pub halted: Option<i32>,
    kbd: Keyboard,
    kbd_ctrl: u64,
    fb: FbRegs,
    disk: Option<Box<dyn Storage>>,
    /// Status of the last disk command (what `DISK_CMD` reads as).
    disk_status: u64,
    audio: Audio,
    /// Status of the last sound command (what `AUDIO_CMD` reads as).
    audio_status: u64,
    wake: Arc<AtomicBool>,
    out: Box<dyn Write>,
}

/// The framebuffer's device registers.
#[derive(Clone, Copy, Default)]
struct FbRegs {
    base: u64,
    width: u64,
    height: u64,
    ctrl: u64,
}

/// A view of the guest's framebuffer: `width * height` pixels of `0x00RRGGBB`, little-endian.
pub struct Framebuffer<'a> {
    pub width: usize,
    pub height: usize,
    pub pixels: &'a [u8],
}

fn io_err(e: std::io::Error) -> Fault {
    Fault::Io(e.to_string())
}

fn mask(len: u64) -> u64 {
    if len >= 8 {
        u64::MAX
    } else {
        (1u64 << (8 * len)) - 1
    }
}

fn sign_extend(v: u64, len: u64) -> i64 {
    let shift = 64 - 8 * (len.min(8) as u32);
    ((v << shift) as i64) >> shift
}

/// Keyboard device. The input source is read on a background thread (started the first time
/// the guest touches the keyboard) so that polling the registers never blocks.
struct Keyboard {
    source: Option<Box<dyn Read + Send>>,
    rx: Option<Receiver<u8>>,
    next: Option<u8>,
    eof: bool,
}

impl Keyboard {
    fn new(source: Box<dyn Read + Send>) -> Keyboard {
        Keyboard { source: Some(source), rx: None, next: None, eof: false }
    }

    fn poll(&mut self) {
        if let Some(mut src) = self.source.take() {
            let (tx, rx) = channel();
            std::thread::spawn(move || {
                let mut b = [0u8; 1];
                loop {
                    match src.read(&mut b) {
                        Ok(1) => {
                            if tx.send(b[0]).is_err() {
                                break;
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        _ => break,
                    }
                }
            });
            self.rx = Some(rx);
        }
        if self.next.is_none() && !self.eof {
            if let Some(rx) = &self.rx {
                match rx.try_recv() {
                    Ok(b) => self.next = Some(b),
                    Err(TryRecvError::Empty) => {}
                    Err(TryRecvError::Disconnected) => self.eof = true,
                }
            }
        }
    }

    fn status(&mut self) -> u64 {
        self.poll();
        let mut s = 0;
        if self.next.is_some() {
            s |= KBD_READY;
        }
        if self.eof && self.next.is_none() {
            s |= KBD_EOF;
        }
        s
    }

    fn take(&mut self) -> u64 {
        self.poll();
        self.next.take().map_or(0, |b| b as u64)
    }

    /// The interrupt line: a key is waiting, or the input has closed (as last polled).
    fn irq_line(&self) -> bool {
        self.next.is_some() || self.eof
    }

    /// Block until a key arrives, the input closes, or `timeout` passes (None = no limit).
    fn wait(&mut self, timeout: Option<Duration>) {
        self.poll();
        if self.irq_line() {
            return;
        }
        let Some(rx) = &self.rx else { return };
        let got = match timeout {
            Some(t) => rx.recv_timeout(t),
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match got {
            Ok(b) => self.next = Some(b),
            Err(RecvTimeoutError::Disconnected) => self.eof = true,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

impl Cpu {
    /// A CPU with `ram_size` bytes of RAM. `sp` starts at the top of RAM.
    pub fn new(ram_size: usize, inp: Box<dyn Read + Send>, out: Box<dyn Write>) -> Cpu {
        let mut regs = [0u64; 16];
        regs[14] = ram_size as u64;
        Cpu {
            regs,
            pc: LOAD_ADDR,
            flags: 0,
            mem: vec![0; ram_size],
            pit_period_ms: 0,
            pit_next: None,
            pit_pending: false,
            steps: 0,
            halted: None,
            kbd: Keyboard::new(inp),
            kbd_ctrl: 0,
            fb: FbRegs::default(),
            disk: None,
            disk_status: 0,
            audio: Audio::new(),
            audio_status: 0,
            wake: Arc::new(AtomicBool::new(false)),
            out,
        }
    }

    /// Attach a disk. Without one, disk commands report `DISK_E_NODISK`. The disk is outside the
    /// machine: it is not part of a snapshot, and it survives `load_state`.
    pub fn attach_disk(&mut self, disk: Box<dyn Storage>) {
        self.disk = Some(disk);
    }

    /// Send the sound device's output to `sink` (a WAV file, a player, a buffer). Without a sink the
    /// device still keeps time and accepts notes; they just go nowhere. The sinks are outside the
    /// machine: they are not part of a snapshot.
    pub fn attach_audio(&mut self, sink: Box<dyn AudioSink>) {
        self.audio.add_sink(sink);
    }

    /// Choose what times the sound device (default: [`Clock::Wall`], the host's clock).
    pub fn set_audio_clock(&mut self, clock: Clock) {
        self.audio.set_clock(clock);
    }

    /// Let the sound device catch up with its clock. The CPU does this by itself while it runs; a
    /// host whose CPU has stopped (halted, or paused) calls it to let queued notes play out.
    pub fn audio_tick(&mut self) {
        self.audio.sync(self.steps);
    }

    /// Play out everything queued, close the sinks, and return any problems they reported.
    pub fn audio_finish(&mut self) -> Vec<String> {
        self.audio.finish()
    }

    /// The sound device, for a host that wants to look at it.
    pub fn audio(&self) -> &Audio {
        &self.audio
    }

    /// Detach and return the disk, if there is one.
    pub fn detach_disk(&mut self) -> Option<Box<dyn Storage>> {
        self.disk.take()
    }

    /// A flag another thread can set to make a sleeping `wfi` return (spuriously, as far as the
    /// guest can tell). The CPU never clears it; whoever sets it clears it. `wfi` keeps returning
    /// at once while it is set, so a host that wants control back should also stop stepping.
    pub fn wake_handle(&self) -> Arc<AtomicBool> {
        self.wake.clone()
    }

    /// Use `flag` as the wake flag (see [`Cpu::wake_handle`]), so one flag can outlive a CPU.
    pub fn set_wake_handle(&mut self, flag: Arc<AtomicBool>) {
        self.wake = flag;
    }

    /// The framebuffer, if the guest has enabled it with a valid size and address.
    pub fn framebuffer(&self) -> Option<Framebuffer<'_>> {
        let f = self.fb;
        if f.ctrl & FB_ENABLE == 0 || !(1..=FB_MAX_DIM).contains(&f.width) || !(1..=FB_MAX_DIM).contains(&f.height) {
            return None;
        }
        let len = f.width * f.height * 4;
        let r = self.range(f.base, len).ok()?;
        Some(Framebuffer { width: f.width as usize, height: f.height as usize, pixels: &self.mem[r] })
    }

    /// A CPU wired to the process's stdin/stdout.
    pub fn with_stdio(ram_size: usize) -> Cpu {
        Cpu::new(ram_size, Box::new(std::io::stdin()), Box::new(std::io::stdout()))
    }

    pub fn mem(&self) -> &[u8] {
        &self.mem
    }

    pub fn ram_size(&self) -> u64 {
        self.mem.len() as u64
    }

    /// Copy a program image to `LOAD_ADDR` and point `pc` at it.
    pub fn load_image(&mut self, image: &[u8]) -> Result<(), String> {
        let start = LOAD_ADDR as usize;
        if start + image.len() > self.mem.len() {
            return Err(format!(
                "program is {} bytes and loads at {LOAD_ADDR:#x}, but RAM is only {} bytes",
                image.len(),
                self.mem.len()
            ));
        }
        self.mem[start..start + image.len()].copy_from_slice(image);
        self.pc = LOAD_ADDR;
        Ok(())
    }

    pub fn flush(&mut self) {
        let _ = self.out.flush();
    }

    // ---- memory ----

    fn range(&self, addr: u64, len: u64) -> Result<std::ops::Range<usize>, Fault> {
        let end = addr.checked_add(len).ok_or(Fault::MemoryAccess { addr, len })?;
        if end > self.mem.len() as u64 {
            return Err(Fault::MemoryAccess { addr, len });
        }
        Ok(addr as usize..end as usize)
    }

    /// Little-endian read of 1, 2, 4 or 8 bytes (unaligned access is allowed).
    pub fn read(&self, addr: u64, len: u64) -> Result<u64, Fault> {
        let r = self.range(addr, len)?;
        let mut buf = [0u8; 8];
        buf[..len as usize].copy_from_slice(&self.mem[r]);
        Ok(u64::from_le_bytes(buf))
    }

    pub fn write(&mut self, addr: u64, len: u64, val: u64) -> Result<(), Fault> {
        let r = self.range(addr, len)?;
        self.mem[r].copy_from_slice(&val.to_le_bytes()[..len as usize]);
        Ok(())
    }

    /// A load as the running program sees it: device registers inside the MMIO window,
    /// plain RAM elsewhere.
    fn load(&mut self, addr: u64, len: u64) -> Result<u64, Fault> {
        if !(addr < MMIO_END && addr.saturating_add(len) > MMIO_BASE) {
            return self.read(addr, len);
        }
        let slot = Self::mmio_slot(addr, len)?;
        let v = match slot {
            KBD_STATUS => {
                let s = self.kbd.status();
                if s == 0 {
                    // nothing yet: show any pending prompt and let the input thread run
                    self.flush();
                    std::thread::yield_now();
                }
                s
            }
            KBD_DATA => self.kbd.take(),
            KBD_CTRL => self.kbd_ctrl,
            DISK_CMD => self.disk_status,
            AUDIO_CMD => self.audio_status,
            FB_BASE => self.fb.base,
            FB_WIDTH => self.fb.width,
            FB_HEIGHT => self.fb.height,
            FB_CTRL => self.fb.ctrl,
            _ => 0,
        };
        Ok(v & mask(len))
    }

    /// A store as the running program sees it. See `load`.
    fn store(&mut self, addr: u64, len: u64, val: u64) -> Result<(), Fault> {
        if !(addr < MMIO_END && addr.saturating_add(len) > MMIO_BASE) {
            return self.write(addr, len, val);
        }
        let slot = Self::mmio_slot(addr, len)?;
        let v = val & mask(len);
        match slot {
            CON_OUT => self.out.write_all(&[v as u8]).map_err(io_err)?,
            CON_DEC => write!(self.out, "{}", sign_extend(v, len)).map_err(io_err)?,
            CON_UDEC => write!(self.out, "{v}").map_err(io_err)?,
            CON_HEX => write!(self.out, "{v:#x}").map_err(io_err)?,
            SYS_EXIT => self.halted = Some(v as i32),
            FB_BASE => self.fb.base = v,
            FB_WIDTH => self.fb.width = v,
            FB_HEIGHT => self.fb.height = v,
            FB_CTRL => self.fb.ctrl = v & FB_ENABLE,
            DISK_CMD => self.disk_command(v)?,
            AUDIO_CMD => self.audio_command(v)?,
            KBD_CTRL => {
                self.kbd_ctrl = v & KBD_IRQ_EN;
                if self.kbd_ctrl != 0 {
                    self.kbd.poll(); // start reading input
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Run the disk command whose block is at `block` (see `DISK_CMD`). A block that is not
    /// inside RAM faults; every other failure becomes the status.
    fn disk_command(&mut self, block: u64) -> Result<(), Fault> {
        self.range(block, DISK_BLOCK_SIZE)?;
        let field = |cpu: &Cpu, off: u64| cpu.read(block + off, 8);
        let (op, sector) = (field(self, DISK_D_OP)?, field(self, DISK_D_SECTOR)?);
        let (addr, count) = (field(self, DISK_D_ADDR)?, field(self, DISK_D_COUNT)?);
        let capacity = self.disk.as_ref().map_or(0, |d| d.len() / DISK_SECTOR_SIZE);
        let status = self.disk_execute(op, sector, addr, count, capacity);
        self.write(block + DISK_D_STATUS, 8, status)?;
        self.write(block + DISK_D_CAPACITY, 8, capacity)?;
        self.disk_status = status;
        Ok(())
    }

    /// Run the sound command whose block is at `block` (see `AUDIO_CMD`). A block that is not
    /// inside RAM faults; every other failure becomes the status.
    fn audio_command(&mut self, block: u64) -> Result<(), Fault> {
        self.range(block, AUDIO_BLOCK_SIZE)?;
        self.audio.sync(self.steps);
        let field = |s: &Cpu, off: u64| s.read(block + off, 8);
        let op = field(self, AUDIO_D_OP)?;
        let addr = field(self, AUDIO_D_ADDR)?;
        let mut counts = [0u64; AUDIO_CHANNELS as usize];
        for (c, n) in counts.iter_mut().enumerate() {
            *n = field(self, AUDIO_D_COUNT + 8 * c as u64)?;
        }
        let status = self.audio_execute(op, addr, counts);
        self.write(block + AUDIO_D_STATUS, 8, status)?;
        for c in 0..AUDIO_CHANNELS as usize {
            self.write(block + AUDIO_D_FREE + 8 * c as u64, 8, self.audio.free(c) as u64)?;
        }
        self.write(block + AUDIO_D_BUSY, 8, self.audio.busy_mask())?;
        self.audio_status = status;
        Ok(())
    }

    /// Do one sound command and return its status. Checks everything before queuing anything.
    fn audio_execute(&mut self, op: u64, addr: u64, counts: [u64; AUDIO_CHANNELS as usize]) -> u64 {
        match op {
            AUDIO_INFO => AUDIO_OK,
            AUDIO_STOP => {
                self.audio.stop();
                AUDIO_OK
            }
            AUDIO_PLAY => {
                if counts.iter().any(|&n| n > AUDIO_RING_NOTES) {
                    return AUDIO_E_COUNT;
                }
                let mut spans: [std::ops::Range<usize>; AUDIO_CHANNELS as usize] = std::array::from_fn(|_| 0..0);
                for (c, &n) in counts.iter().enumerate() {
                    if n == 0 {
                        continue; // nothing to read: its section need not be in RAM
                    }
                    let start = addr.checked_add(c as u64 * AUDIO_SECTION_SIZE);
                    match start.and_then(|s| self.range(s, n * AUDIO_NOTE_SIZE).ok()) {
                        Some(r) => spans[c] = r,
                        None => return AUDIO_E_RAM,
                    }
                }
                if counts.iter().enumerate().any(|(c, &n)| n > self.audio.free(c) as u64) {
                    return AUDIO_E_FULL;
                }
                for (c, span) in spans.iter().enumerate() {
                    let notes = self.mem[span.clone()].as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b));
                    self.audio.queue(c, notes);
                }
                AUDIO_OK
            }
            _ => AUDIO_E_OP,
        }
    }

    /// Do one disk command and return its status. Checks everything before touching anything.
    fn disk_execute(&mut self, op: u64, sector: u64, addr: u64, count: u64, capacity: u64) -> u64 {
        let Some(disk) = self.disk.as_mut() else { return DISK_E_NODISK };
        match op {
            DISK_INFO => DISK_OK,
            // nothing to transfer: sector and address are not looked at
            DISK_READ | DISK_WRITE if count == 0 => DISK_OK,
            DISK_READ | DISK_WRITE => {
                if !sector.checked_add(count).is_some_and(|end| end <= capacity) {
                    return DISK_E_RANGE;
                }
                // count <= capacity, which came from a length, so this cannot overflow
                let bytes = count * DISK_SECTOR_SIZE;
                let Some(end) = addr.checked_add(bytes).filter(|e| *e <= self.mem.len() as u64) else {
                    return DISK_E_RAM;
                };
                let buf = addr as usize..end as usize;
                let off = sector * DISK_SECTOR_SIZE;
                let done = if op == DISK_READ {
                    disk.read_at(off, &mut self.mem[buf])
                } else {
                    disk.write_at(off, &self.mem[buf])
                };
                if done.is_ok() { DISK_OK } else { DISK_E_IO }
            }
            _ => DISK_E_OP,
        }
    }

    /// Validate an access inside the MMIO window: it must start at an 8-byte slot.
    fn mmio_slot(addr: u64, len: u64) -> Result<u64, Fault> {
        if !(MMIO_BASE..MMIO_END).contains(&addr) || addr & 7 != 0 || len > 8 {
            return Err(Fault::MemoryAccess { addr, len });
        }
        Ok(addr)
    }

    /// Decode the instruction at `pc` without executing it.
    pub fn fetch(&self, pc: u64) -> Result<Instr, Fault> {
        let ram = self.mem.len() as u64;
        if pc >= ram {
            return Err(Fault::MemoryAccess { addr: pc, len: 1 });
        }
        let end = (pc + MAX_LEN as u64).min(ram);
        decode(&self.mem[pc as usize..end as usize]).map_err(|e| match e {
            DecodeError::Illegal(byte) => Fault::IllegalInstruction { byte },
            DecodeError::Truncated => Fault::TruncatedInstruction,
        })
    }

    // ---- registers and flags ----

    fn set_reg(&mut self, r: usize, v: u64) {
        if r != 0 {
            self.regs[r] = v;
        }
    }

    // ---- PIT ----

    fn set_pit(&mut self, ms: u64) {
        self.pit_period_ms = ms;
        self.pit_pending = false;
        self.pit_next = if ms == 0 {
            None
        } else {
            Instant::now().checked_add(Duration::from_millis(ms))
        };
    }

    /// Check the host clock; raise the PIT interrupt if its deadline passed.
    /// Missed ticks coalesce into a single pending interrupt.
    fn poll_pit(&mut self) {
        if let Some(next) = self.pit_next {
            let now = Instant::now();
            if now >= next {
                self.pit_pending = true;
                let period = Duration::from_millis(self.pit_period_ms);
                self.pit_next = match next.checked_add(period) {
                    Some(n) if n > now => Some(n),
                    _ => now.checked_add(period),
                };
            }
        }
    }

    fn kbd_irq_pending(&self) -> bool {
        self.kbd_ctrl & KBD_IRQ_EN != 0 && self.kbd.irq_line()
    }

    /// Sleep until an interrupt source (PIT tick or keyboard) is pending, or the host sets the
    /// wake flag. Returns at once if one already is. It is a fault if nothing could ever wake the CPU.
    fn wfi(&mut self) -> Result<(), Fault> {
        loop {
            self.poll_pit();
            self.audio.sync(self.steps);
            let kbd_enabled = self.kbd_ctrl & KBD_IRQ_EN != 0;
            if kbd_enabled {
                self.kbd.poll();
            }
            if self.pit_pending || self.kbd_irq_pending() {
                return Ok(());
            }
            if self.flags & FLAG_IE == 0 || (self.pit_next.is_none() && !kbd_enabled) {
                return Err(Fault::WfiDeadlock);
            }
            if self.wake.load(Ordering::Relaxed) {
                return Ok(());
            }
            self.flush();
            // sleep in short slices so a wake request is noticed promptly
            let slice = Duration::from_millis(20);
            let timeout = self.pit_next.map_or(slice, |n| n.saturating_duration_since(Instant::now()).min(slice));
            if kbd_enabled {
                self.kbd.wait(Some(timeout));
            } else {
                std::thread::sleep(timeout);
            }
        }
    }

    /// Enter the handler for `vec`, saving `pc` and `flags` on the stack. Returns Ok(false),
    /// changing nothing, if no handler is installed.
    fn dispatch(&mut self, vec: usize, arg: u64) -> Result<bool, Fault> {
        let handler = self.read(8 * vec as u64, 8)?;
        if handler == 0 {
            return Ok(false);
        }
        let sp = self.regs[14];
        let (pc, flags) = (self.pc, self.flags);
        if self.write(sp.wrapping_sub(8), 8, pc).is_err() || self.write(sp.wrapping_sub(16), 8, flags).is_err() {
            return Err(Fault::DoubleFault);
        }
        self.write(FAULT_ARG_ADDR, 8, arg)?;
        self.write(FAULT_VEC_ADDR, 8, vec as u64)?;
        self.regs[14] = sp.wrapping_sub(16);
        self.flags &= !FLAG_IE;
        self.pc = handler;
        Ok(true)
    }

    /// The vector (and argument) a fault is delivered to, if it can be handled.
    fn fault_vector(&self, f: &Fault) -> Option<(usize, u64)> {
        match f {
            Fault::IllegalInstruction { byte } => Some((VEC_ILLEGAL, *byte as u64)),
            Fault::TruncatedInstruction => Some((VEC_MEMORY, self.pc)),
            Fault::MemoryAccess { addr, .. } => Some((VEC_MEMORY, *addr)),
            Fault::DivideByZero => Some((VEC_DIVIDE, 0)),
            _ => None,
        }
    }

    // ---- ALU ----

    /// Computes `a op b`, sets flags, and returns the result (None for compares).
    fn alu(&mut self, op: Op, a: u64, b: u64) -> Result<Option<u64>, Fault> {
        use Op::*;
        let (mut c, mut v) = (false, false);
        let res = match op {
            Add | Addi => {
                let (r, carry) = a.overflowing_add(b);
                c = carry;
                v = ((!(a ^ b) & (a ^ r)) >> 63) != 0;
                r
            }
            Sub | Cmp | Cmpi => {
                let r = a.wrapping_sub(b);
                c = a < b; // borrow
                v = (((a ^ b) & (a ^ r)) >> 63) != 0;
                r
            }
            Mul => a.wrapping_mul(b),
            Divu => a.checked_div(b).ok_or(Fault::DivideByZero)?,
            Remu => a.checked_rem(b).ok_or(Fault::DivideByZero)?,
            Divs => {
                if b == 0 {
                    return Err(Fault::DivideByZero);
                }
                (a as i64).wrapping_div(b as i64) as u64
            }
            Rems => {
                if b == 0 {
                    return Err(Fault::DivideByZero);
                }
                (a as i64).wrapping_rem(b as i64) as u64
            }
            And | Andi => a & b,
            Or | Ori => a | b,
            Xor | Xori => a ^ b,
            Shl | Shli => a << (b & 63),
            Shr | Shri => a >> (b & 63),
            Sar | Sari => ((a as i64) >> (b & 63)) as u64,
            _ => unreachable!("not an ALU op"),
        };
        self.set_flags(res, c, v);
        Ok(if matches!(op, Cmp | Cmpi) { None } else { Some(res) })
    }

    fn set_flags(&mut self, res: u64, c: bool, v: bool) {
        let mut f = self.flags & FLAG_IE;
        if res == 0 {
            f |= FLAG_Z;
        }
        if (res as i64) < 0 {
            f |= FLAG_N;
        }
        if c {
            f |= FLAG_C;
        }
        if v {
            f |= FLAG_V;
        }
        self.flags = f;
    }

    fn cond(&self, op: Op) -> bool {
        let z = self.flags & FLAG_Z != 0;
        let n = self.flags & FLAG_N != 0;
        let c = self.flags & FLAG_C != 0;
        let v = self.flags & FLAG_V != 0;
        match op {
            Op::Jmp | Op::Call => true,
            Op::Beq => z,
            Op::Bne => !z,
            Op::Blt => n != v,
            Op::Bge => n == v,
            Op::Bltu => c,
            Op::Bgeu => !c,
            _ => false,
        }
    }

    // ---- execution ----

    /// Run one step: deliver a pending interrupt, or execute one instruction.
    ///
    /// A fault with a handler installed is delivered to it and reported as
    /// `Step::Interrupt`. Without a handler it is returned as `Err`, and `pc` still
    /// points at the faulting instruction.
    pub fn step(&mut self) -> Result<Step, Fault> {
        match self.step_inner() {
            Err(fault) => {
                if let Some((vec, arg)) = self.fault_vector(&fault) {
                    if self.dispatch(vec, arg)? {
                        return Ok(Step::Interrupt(vec));
                    }
                }
                Err(fault)
            }
            ok => ok,
        }
    }

    fn step_inner(&mut self) -> Result<Step, Fault> {
        if let Some(code) = self.halted {
            return Ok(Step::Halted(code));
        }
        self.steps += 1;
        if self.steps & (POLL_INTERVAL - 1) == 0 {
            self.poll_pit();
            self.audio.sync(self.steps);
            if self.kbd_ctrl & KBD_IRQ_EN != 0 {
                self.kbd.poll();
            }
        }
        if self.pit_pending && self.flags & FLAG_IE != 0 {
            self.pit_pending = false;
            if self.dispatch(VEC_PIT, 0)? {
                return Ok(Step::Interrupt(VEC_PIT));
            }
            return Err(Fault::NoHandler { vector: VEC_PIT });
        }
        if self.flags & FLAG_IE != 0 && self.kbd_irq_pending() {
            // level-triggered: it stays asserted until the handler takes the key
            if self.dispatch(VEC_KBD, 0)? {
                return Ok(Step::Interrupt(VEC_KBD));
            }
            return Err(Fault::NoHandler { vector: VEC_KBD });
        }

        let pc = self.pc;
        let instr = self.fetch(pc)?;
        let Instr { op, rd, rs, imm, len } = instr;
        let (rd, rs) = (rd as usize, rs as usize);
        let mut next = pc.wrapping_add(len as u64);

        match op {
            Op::Nop => {}
            Op::Halt => {
                self.halted = Some(0);
                self.pc = next;
                self.flush();
                return Ok(Step::Halted(0));
            }
            Op::Ret => next = self.regs[15],
            Op::Iret => {
                let sp = self.regs[14];
                let flags = self.read(sp, 8)?;
                let ret = self.read(sp.wrapping_add(8), 8)?;
                self.regs[14] = sp.wrapping_add(16);
                self.flags = flags;
                next = ret;
            }
            Op::Trap => {
                if imm < 0 || imm as u64 >= NUM_TRAPS as u64 {
                    return Err(Fault::IllegalInstruction { byte: (Op::Trap as u8) << 2 });
                }
                let vec = VEC_TRAP0 + imm as usize;
                self.pc = next; // a trap returns to the instruction after it
                let entered = self.dispatch(vec, imm as u64);
                return match entered {
                    Ok(true) => Ok(Step::Executed { pc, instr }),
                    Ok(false) => {
                        self.pc = pc;
                        Err(Fault::NoHandler { vector: vec })
                    }
                    Err(e) => {
                        self.pc = pc;
                        Err(e)
                    }
                };
            }
            Op::Ei => self.flags |= FLAG_IE,
            Op::Di => self.flags &= !FLAG_IE,
            Op::Wfi => self.wfi()?,

            Op::Push => {
                let sp = self.regs[14].wrapping_sub(8);
                self.write(sp, 8, self.regs[rd])?;
                self.regs[14] = sp;
            }
            Op::Pop => {
                let sp = self.regs[14];
                let v = self.read(sp, 8)?;
                self.regs[14] = sp.wrapping_add(8);
                self.set_reg(rd, v);
            }
            Op::Not => {
                let v = !self.regs[rd];
                self.set_reg(rd, v);
                self.set_flags(v, false, false);
            }
            Op::Ramsize => self.set_reg(rd, self.mem.len() as u64),
            Op::Time => {
                let t = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
                self.set_reg(rd, t);
            }
            Op::Timems => {
                let t = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0);
                self.set_reg(rd, t);
            }
            Op::Pit => self.set_pit(self.regs[rd]),
            Op::Jr => next = self.regs[rd],
            Op::Callr => {
                let t = self.regs[rd];
                self.regs[15] = next;
                next = t;
            }

            Op::Mov => self.set_reg(rd, self.regs[rs]),
            Op::Add | Op::Sub | Op::Mul | Op::Divu | Op::Divs | Op::Remu | Op::Rems | Op::And
            | Op::Or | Op::Xor | Op::Shl | Op::Shr | Op::Sar | Op::Cmp => {
                let (a, b) = (self.regs[rd], self.regs[rs]);
                if let Some(r) = self.alu(op, a, b)? {
                    self.set_reg(rd, r);
                }
            }

            Op::Li => self.set_reg(rd, imm as u64),
            Op::Addi | Op::Andi | Op::Ori | Op::Xori | Op::Shli | Op::Shri | Op::Sari | Op::Cmpi => {
                let a = self.regs[rd];
                if let Some(r) = self.alu(op, a, imm as u64)? {
                    self.set_reg(rd, r);
                }
            }

            Op::Ld8 | Op::Ld16 | Op::Ld32 | Op::Ld64 => {
                let n = match op {
                    Op::Ld8 => 1,
                    Op::Ld16 => 2,
                    Op::Ld32 => 4,
                    _ => 8,
                };
                let v = self.load(self.regs[rs].wrapping_add(imm as u64), n)?;
                self.set_reg(rd, v);
            }
            Op::St8 | Op::St16 | Op::St32 | Op::St64 => {
                let n = match op {
                    Op::St8 => 1,
                    Op::St16 => 2,
                    Op::St32 => 4,
                    _ => 8,
                };
                self.store(self.regs[rs].wrapping_add(imm as u64), n, self.regs[rd])?;
                if let Some(code) = self.halted {
                    // the program wrote SYS_EXIT
                    self.pc = next;
                    self.flush();
                    return Ok(Step::Halted(code));
                }
            }

            Op::Jmp | Op::Beq | Op::Bne | Op::Blt | Op::Bge | Op::Bltu | Op::Bgeu | Op::Call => {
                let target = next.wrapping_add(imm as u64);
                if self.cond(op) {
                    if op == Op::Call {
                        self.regs[15] = next;
                    }
                    next = target;
                }
            }
        }
        self.pc = next;
        Ok(Step::Executed { pc, instr })
    }

    /// Run until the program halts or `max_steps` steps have been taken in total.
    pub fn run(&mut self, max_steps: u64) -> Result<i32, Fault> {
        loop {
            if self.steps >= max_steps {
                return Err(Fault::StepLimit);
            }
            if let Step::Halted(code) = self.step()? {
                return Ok(code);
            }
        }
    }
}

// ---------------------------------------------------------------- snapshots

/// The first seven bytes of a snapshot; the eighth is the format version.
/// Version 2 added the disk status at the very end. Version 1 files are still read.
const SNAP_MAGIC: &[u8; 7] = b"VCSNAP\0";
const SNAP_VERSION: u8 = 2;

/// Everything in a snapshot except RAM, validated and ready to apply.
struct Parsed<'a> {
    regs: [u64; 16],
    pc: u64,
    flags: u64,
    steps: u64,
    halted: Option<i32>,
    pit_period_ms: u64,
    pit_pending: bool,
    pit_remaining: Option<u64>,
    kbd_ctrl: u64,
    fb: FbRegs,
    disk_status: u64,
    /// (zero-run length, literal bytes) pairs that make up RAM.
    chunks: Vec<(usize, &'a [u8])>,
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, n: usize) -> Result<&'a [u8], String> {
        if self.0.len() < n {
            return Err("snapshot is truncated".to_string());
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.bytes(8)?.try_into().unwrap()))
    }
}

fn parse_snapshot(data: &[u8]) -> Result<(usize, Parsed<'_>), String> {
    let mut r = Reader(data);
    let head = r.bytes(8).map_err(|_| "not a vcomp snapshot".to_string())?;
    let version = head[7];
    if &head[..7] != SNAP_MAGIC || !(1..=SNAP_VERSION).contains(&version) {
        return Err("not a vcomp snapshot (or a newer version)".to_string());
    }
    let ram = usize::try_from(r.u64()?).map_err(|_| "snapshot RAM size is too large".to_string())?;
    let pc = r.u64()?;
    let flags = r.u64()?;
    let steps = r.u64()?;
    let (has_halt, halt) = (r.u64()?, r.u64()?);
    let mut regs = [0u64; 16];
    for v in regs.iter_mut() {
        *v = r.u64()?;
    }
    let pit_period_ms = r.u64()?;
    let pit_pending = r.u64()? != 0;
    let (has_next, next) = (r.u64()?, r.u64()?);
    let kbd_ctrl = r.u64()?;
    let fb = FbRegs { base: r.u64()?, width: r.u64()?, height: r.u64()?, ctrl: r.u64()? };
    let mut chunks = Vec::new();
    let mut covered = 0usize;
    while covered < ram {
        let zeros = usize::try_from(r.u64()?).map_err(|_| "bad RAM chunk".to_string())?;
        let lits = usize::try_from(r.u64()?).map_err(|_| "bad RAM chunk".to_string())?;
        let total = zeros.checked_add(lits).filter(|t| *t <= ram - covered).ok_or("RAM chunk overruns RAM")?;
        chunks.push((zeros, r.bytes(lits)?));
        covered += total;
    }
    let disk_status = if version >= 2 { r.u64()? } else { 0 };
    if regs[0] != 0 || ram < 512 {
        return Err("snapshot is corrupt".to_string());
    }
    let p = Parsed {
        regs,
        pc,
        flags,
        steps,
        halted: (has_halt != 0).then_some(halt as i64 as i32),
        pit_period_ms,
        pit_pending,
        pit_remaining: (has_next != 0).then_some(next),
        kbd_ctrl,
        fb,
        disk_status,
        chunks,
    };
    Ok((ram, p))
}

/// The RAM size recorded in a snapshot, so a machine of the right size can be built for it.
pub fn snapshot_ram_size(data: &[u8]) -> Result<usize, String> {
    parse_snapshot(data).map(|(ram, _)| ram)
}

impl Cpu {
    /// Serialize the machine: registers, PIT, device registers and all of RAM (runs of zeros are
    /// stored compactly). Pending keyboard input, console output and the contents of the disk
    /// are not part of it: the disk is outside the machine and keeps whatever it holds.
    pub fn save_state(&self) -> Vec<u8> {
        let mut o = Vec::with_capacity(1024);
        let mut put = |v: u64| o.extend_from_slice(&v.to_le_bytes());
        let remaining = self.pit_next.map(|n| n.saturating_duration_since(Instant::now()).as_millis() as u64);
        put(self.mem.len() as u64);
        put(self.pc);
        put(self.flags);
        put(self.steps);
        put(self.halted.is_some() as u64);
        put(self.halted.unwrap_or(0) as i64 as u64);
        self.regs.iter().for_each(|r| put(*r));
        put(self.pit_period_ms);
        put(self.pit_pending as u64);
        put(remaining.is_some() as u64);
        put(remaining.unwrap_or(0));
        put(self.kbd_ctrl);
        put(self.fb.base);
        put(self.fb.width);
        put(self.fb.height);
        put(self.fb.ctrl);
        let mut out = SNAP_MAGIC.to_vec();
        out.push(SNAP_VERSION);
        out.append(&mut o);
        let mem = &self.mem;
        let mut i = 0;
        while i < mem.len() {
            let z = mem[i..].iter().take_while(|b| **b == 0).count();
            let start = i + z;
            // a literal run ends at the next stretch of 16+ zeros (shorter gaps aren't worth a chunk)
            let mut end = start;
            while end < mem.len() {
                if mem[end] == 0 && mem[end..].iter().take(16).all(|b| *b == 0) && end + 16 <= mem.len() {
                    break;
                }
                end += 1;
            }
            out.extend_from_slice(&(z as u64).to_le_bytes());
            out.extend_from_slice(&((end - start) as u64).to_le_bytes());
            out.extend_from_slice(&mem[start..end]);
            i = end;
        }
        out.extend_from_slice(&self.disk_status.to_le_bytes());
        out
    }

    /// Replace the machine's state with a snapshot. The RAM size must match. The keyboard and
    /// console connections are kept; on error nothing changes.
    pub fn load_state(&mut self, data: &[u8]) -> Result<(), String> {
        let (ram, p) = parse_snapshot(data)?;
        if ram != self.mem.len() {
            return Err(format!("snapshot has {ram} bytes of RAM but this machine has {}", self.mem.len()));
        }
        let mut at = 0usize;
        for (zeros, lits) in &p.chunks {
            self.mem[at..at + zeros].fill(0);
            at += zeros;
            self.mem[at..at + lits.len()].copy_from_slice(lits);
            at += lits.len();
        }
        self.regs = p.regs;
        self.pc = p.pc;
        self.flags = p.flags;
        self.steps = p.steps;
        self.halted = p.halted;
        self.pit_period_ms = p.pit_period_ms;
        self.pit_pending = p.pit_pending;
        self.pit_next = p.pit_remaining.and_then(|ms| Instant::now().checked_add(Duration::from_millis(ms)));
        self.kbd_ctrl = p.kbd_ctrl;
        self.fb = p.fb;
        self.disk_status = p.disk_status;
        // sound is not part of a snapshot: whatever was playing stops
        self.audio.stop();
        self.audio_status = 0;
        if self.kbd_ctrl & KBD_IRQ_EN != 0 {
            self.kbd.poll();
        }
        Ok(())
    }
}
