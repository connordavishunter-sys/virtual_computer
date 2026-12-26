//! Physical memory and the devices on it: RAM, CLINT, PLIC and the pebble devices.

use crate::audio::{Audio, Clock};
use crate::disk::Storage;
use crate::platform::*;
use crate::uart::Uart;
use crate::virtio::VirtioBlk;
use std::io::{Read, Write};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What drives `mtime`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Timebase {
    /// The host's clock, `TIMEBASE_HZ` ticks per real second.
    Wall,
    /// The machine's own clock: one tick for every `n` instructions. Deterministic, so a run is
    /// repeatable and independent of the host's speed. `wfi` jumps the clock to the next timer
    /// deadline instead of waiting for it.
    Steps(u64),
}

/// The framebuffer's device registers.
#[derive(Clone, Copy, Default)]
pub struct FbRegs {
    pub base: u64,
    pub width: u64,
    pub height: u64,
    pub ctrl: u64,
}

fn mask(len: u64) -> u64 {
    if len >= 8 {
        u64::MAX
    } else {
        (1u64 << (8 * len)) - 1
    }
}

/// Keyboard device. The input source is read on a background thread (started the first time
/// the guest touches the keyboard) so that polling the registers never blocks.
pub struct Keyboard {
    source: Option<Box<dyn Read + Send>>,
    rx: Option<Receiver<u8>>,
    next: Option<u8>,
    eof: bool,
}

impl Keyboard {
    fn new(source: Box<dyn Read + Send>) -> Keyboard {
        Keyboard { source: Some(source), rx: None, next: None, eof: false }
    }

    pub fn poll(&mut self) {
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

    /// Is a key waiting (as last polled)?
    pub fn has_byte(&self) -> bool {
        self.next.is_some()
    }

    /// Take the waiting key, if there is one.
    pub fn take_byte(&mut self) -> Option<u8> {
        self.poll();
        self.next.take()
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

    /// Block until a key arrives, the input closes, or `timeout` passes.
    pub fn wait(&mut self, timeout: Duration) {
        self.poll();
        if self.irq_line() {
            return;
        }
        let Some(rx) = &self.rx else { return };
        match rx.recv_timeout(timeout) {
            Ok(b) => self.next = Some(b),
            Err(RecvTimeoutError::Disconnected) => self.eof = true,
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

/// The platform-level interrupt controller: sources 1 to 31, two contexts (0 = hart 0 machine
/// mode, 1 = hart 0 supervisor mode). Sources are level-triggered: a source is pending while its
/// device's line is high and it has not been claimed; completing it lets it pend again.
#[derive(Clone, Copy, Default)]
pub struct Plic {
    pub priority: [u32; 32],
    pub enable: [u32; 2],
    pub threshold: [u32; 2],
    /// Sources claimed and not yet completed.
    pub claimed: u32,
}

impl Plic {
    /// The source `ctx` would claim now, given the devices' lines.
    fn best(&self, ctx: usize, lines: u32) -> Option<u32> {
        let ready = lines & !self.claimed & self.enable[ctx];
        let mut best: Option<(u32, u32)> = None;
        for src in 1..32u32 {
            if ready & (1 << src) != 0 {
                let p = self.priority[src as usize];
                if p > self.threshold[ctx] && best.is_none_or(|(bp, _)| p > bp) {
                    best = Some((p, src));
                }
            }
        }
        best.map(|(_, s)| s)
    }
}

pub struct Bus {
    pub ram: Vec<u8>,
    out: Box<dyn Write>,
    /// The first error the console reported, for the CPU to pass on.
    pub io_error: Option<String>,
    pub kbd: Keyboard,
    pub kbd_ctrl: u64,
    pub uart: Uart,
    pub fb: FbRegs,
    disk: Option<Box<dyn Storage>>,
    pub disk_status: u64,
    pub virtio: VirtioBlk,
    pub audio: Audio,
    pub audio_status: u64,
    pub pcm_status: u64,
    pub pcm_ctrl: u64,
    pub pcm_water: u64,
    pub pit_period_ms: u64,
    pub pit_next: Option<Instant>,
    pub pit_pending: bool,
    pub halted: Option<i32>,
    /// Instructions executed (the CPU keeps this up to date); drives `Timebase::Steps`.
    pub steps: u64,
    pub timebase: Timebase,
    start: Instant,
    /// `mtime` is this plus the time elapsed on the timebase.
    mtime_base: u64,
    pub mtimecmp: u64,
    pub msip: bool,
    pub plic: Plic,
    pub wake: Arc<AtomicBool>,
}

impl Bus {
    pub fn new(ram_size: usize, inp: Box<dyn Read + Send>, out: Box<dyn Write>) -> Bus {
        Bus {
            ram: vec![0; ram_size],
            out,
            io_error: None,
            kbd: Keyboard::new(inp),
            kbd_ctrl: 0,
            uart: Uart::default(),
            fb: FbRegs::default(),
            disk: None,
            disk_status: 0,
            virtio: VirtioBlk::new(),
            audio: Audio::new(),
            audio_status: 0,
            pcm_status: 0,
            pcm_ctrl: 0,
            pcm_water: 0,
            pit_period_ms: 0,
            pit_next: None,
            pit_pending: false,
            halted: None,
            steps: 0,
            timebase: Timebase::Wall,
            start: Instant::now(),
            mtime_base: 0,
            mtimecmp: u64::MAX,
            msip: false,
            plic: Plic::default(),
            wake: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn attach_disk(&mut self, disk: Box<dyn Storage>) {
        self.disk = Some(disk);
    }

    pub fn detach_disk(&mut self) -> Option<Box<dyn Storage>> {
        self.disk.take()
    }

    pub fn flush(&mut self) {
        let _ = self.out.flush();
    }

    pub fn set_audio_clock(&mut self, clock: Clock) {
        self.audio.set_clock(clock);
    }

    // ---- RAM ----

    /// The range of `ram` holding `len` bytes at physical address `addr`, if it is all RAM.
    pub fn ram_range(&self, addr: u64, len: u64) -> Option<std::ops::Range<usize>> {
        let off = addr.wrapping_sub(RAM_BASE);
        let end = off.checked_add(len)?;
        if off <= end && end <= self.ram.len() as u64 {
            Some(off as usize..end as usize)
        } else {
            None
        }
    }

    // ---- time ----

    pub fn mtime(&self) -> u64 {
        self.mtime_base.wrapping_add(match self.timebase {
            Timebase::Wall => (self.start.elapsed().as_nanos() / (1_000_000_000 / TIMEBASE_HZ as u128)) as u64,
            Timebase::Steps(n) => self.steps / n.max(1),
        })
    }

    fn elapsed_ticks(&self) -> u64 {
        self.mtime().wrapping_sub(self.mtime_base)
    }

    pub fn set_mtime(&mut self, v: u64) {
        self.mtime_base = v.wrapping_sub(self.elapsed_ticks());
    }

    /// Change what drives `mtime`. The clock restarts from zero, so that a run set up this way
    /// does not depend on how long the host took to get here.
    pub fn set_timebase(&mut self, tb: Timebase) {
        self.timebase = tb;
        self.set_mtime(0);
    }

    /// Time until `mtime` reaches `mtimecmp`, if it ever will.
    pub fn until_timer(&self) -> Option<Duration> {
        if self.mtimecmp == u64::MAX {
            return None;
        }
        let ticks = self.mtimecmp.saturating_sub(self.mtime());
        Some(Duration::from_nanos(ticks.saturating_mul(1_000_000_000 / TIMEBASE_HZ)))
    }

    // ---- PIT ----

    pub fn set_pit(&mut self, ms: u64) {
        self.pit_period_ms = ms;
        self.pit_pending = false;
        self.pit_next = if ms == 0 { None } else { Instant::now().checked_add(Duration::from_millis(ms)) };
    }

    /// Check the host clock; raise the PIT if its deadline passed. Missed ticks coalesce.
    pub fn poll_pit(&mut self) {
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

    // ---- interrupts ----

    /// The levels of the devices' interrupt lines, as PLIC source bits.
    pub fn irq_lines(&self) -> u32 {
        let mut l = 0;
        if self.pit_pending {
            l |= 1 << IRQ_PIT;
        }
        if self.kbd_ctrl & KBD_IRQ_EN != 0 && self.kbd.irq_line() {
            l |= 1 << IRQ_KBD;
        }
        if self.pcm_irq_line() {
            l |= 1 << IRQ_PCM;
        }
        if self.uart.irq_line(&self.kbd) {
            l |= 1 << IRQ_UART;
        }
        if self.virtio.irq_line() {
            l |= 1 << IRQ_VIRTIO;
        }
        l
    }

    /// The sound stream's interrupt: enabled, and the queue is at or below its low-water mark.
    fn pcm_irq_line(&self) -> bool {
        self.pcm_ctrl & PCM_IRQ_EN != 0 && self.audio.pcm_queued() as u64 <= self.pcm_water
    }

    /// Whether a guest sleeping in `wfi` may be waiting for the sound stream to run low (which
    /// takes the clock to run, so not with the instruction-counting one).
    pub fn pcm_wakes_wfi(&self) -> bool {
        self.pcm_ctrl & PCM_IRQ_EN != 0 && self.audio.is_wall_clock()
    }

    /// The interrupt-pending bits the hardware drives: MSIP, MTIP, SEIP (PLIC context 1) and MEIP
    /// (context 0), in `mip` positions.
    pub fn hw_mip(&mut self) -> u64 {
        self.poll_pit();
        if self.kbd_ctrl & KBD_IRQ_EN != 0 || self.uart.wants_input() {
            self.kbd.poll();
        }
        if self.pcm_ctrl & PCM_IRQ_EN != 0 {
            self.audio.sync(self.steps); // the queue only drains when the sound is played
        }
        let lines = self.irq_lines();
        let mut m = 0;
        if self.msip {
            m |= 1 << 3;
        }
        if self.mtime() >= self.mtimecmp {
            m |= 1 << 7;
        }
        if self.plic.best(1, lines).is_some() {
            m |= 1 << 9;
        }
        if self.plic.best(0, lines).is_some() {
            m |= 1 << 11;
        }
        m
    }

    // ---- loads and stores ----

    /// A load from physical memory. `Err` is an access fault.
    #[allow(clippy::result_unit_err)] // the only failure is "no such address": an access fault
    pub fn load(&mut self, addr: u64, len: u64) -> Result<u64, ()> {
        if let Some(r) = self.ram_range(addr, len) {
            let mut buf = [0u8; 8];
            buf[..len as usize].copy_from_slice(&self.ram[r]);
            return Ok(u64::from_le_bytes(buf));
        }
        self.load_io(addr, len)
    }

    /// A store to physical memory. `Err` is an access fault.
    #[allow(clippy::result_unit_err)]
    pub fn store(&mut self, addr: u64, len: u64, val: u64) -> Result<(), ()> {
        if let Some(r) = self.ram_range(addr, len) {
            self.ram[r].copy_from_slice(&val.to_le_bytes()[..len as usize]);
            return Ok(());
        }
        self.store_io(addr, len, val)
    }

    fn load_io(&mut self, addr: u64, len: u64) -> Result<u64, ()> {
        if !matches!(len, 1 | 2 | 4 | 8) {
            return Err(());
        }
        if (CLINT_BASE..CLINT_BASE + CLINT_SIZE).contains(&addr) {
            let off = addr - CLINT_BASE;
            let (reg, sub) = (off & !7, off & 7);
            let v = match reg {
                CLINT_MSIP => self.msip as u64,
                CLINT_MTIMECMP => self.mtimecmp,
                CLINT_MTIME => self.mtime(),
                _ => 0,
            };
            if sub + len > 8 {
                return Err(());
            }
            return Ok((v >> (8 * sub)) & mask(len));
        }
        if (PLIC_BASE..PLIC_BASE + PLIC_SIZE).contains(&addr) {
            if len != 4 {
                return Err(());
            }
            return Ok(self.plic_read(addr - PLIC_BASE) as u64);
        }
        if (UART_BASE..UART_BASE + UART_SIZE).contains(&addr) {
            if len != 1 {
                return Err(());
            }
            let off = addr - UART_BASE;
            if off >= 8 {
                return Ok(0);
            }
            return Ok(self.uart.read(off, &mut self.kbd, &mut self.out) as u64);
        }
        if (VIRTIO_BASE..VIRTIO_BASE + VIRTIO_SIZE).contains(&addr) {
            let sectors = self.disk.as_ref().map(|d| d.len() / DISK_SECTOR_SIZE);
            return self.virtio.read(addr - VIRTIO_BASE, len, sectors);
        }
        if (TEST_BASE..TEST_BASE + TEST_SIZE).contains(&addr) {
            return if len == 4 { Ok(0) } else { Err(()) };
        }
        if (DEV_BASE..DEV_BASE + DEV_SIZE).contains(&addr) {
            let slot = addr - DEV_BASE;
            if slot & 7 != 0 {
                return Err(());
            }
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
                PCM_CMD => self.pcm_status,
                PCM_CTRL => self.pcm_ctrl,
                PCM_WATER => self.pcm_water,
                FB_BASE => self.fb.base,
                FB_WIDTH => self.fb.width,
                FB_HEIGHT => self.fb.height,
                FB_CTRL => self.fb.ctrl,
                PIT_PERIOD => self.pit_period_ms,
                PIT_STATUS => {
                    self.poll_pit();
                    self.pit_pending as u64
                }
                TIME_MS => self.start.elapsed().as_millis() as u64,
                RAM_SIZE => self.ram.len() as u64,
                _ => 0,
            };
            return Ok(v & mask(len));
        }
        Err(())
    }

    fn store_io(&mut self, addr: u64, len: u64, val: u64) -> Result<(), ()> {
        if !matches!(len, 1 | 2 | 4 | 8) {
            return Err(());
        }
        if (CLINT_BASE..CLINT_BASE + CLINT_SIZE).contains(&addr) {
            let off = addr - CLINT_BASE;
            let (reg, sub) = (off & !7, off & 7);
            if sub + len > 8 {
                return Err(());
            }
            let merge = |old: u64| {
                let m = mask(len) << (8 * sub);
                (old & !m) | ((val << (8 * sub)) & m)
            };
            match reg {
                CLINT_MSIP => self.msip = merge(self.msip as u64) & 1 != 0,
                CLINT_MTIMECMP => self.mtimecmp = merge(self.mtimecmp),
                CLINT_MTIME => {
                    let v = merge(self.mtime());
                    self.set_mtime(v)
                }
                _ => {}
            }
            return Ok(());
        }
        if (PLIC_BASE..PLIC_BASE + PLIC_SIZE).contains(&addr) {
            if len != 4 {
                return Err(());
            }
            self.plic_write(addr - PLIC_BASE, val as u32);
            return Ok(());
        }
        if (UART_BASE..UART_BASE + UART_SIZE).contains(&addr) {
            if len != 1 {
                return Err(());
            }
            let off = addr - UART_BASE;
            if off < 8 {
                if let Err(e) = self.uart.write(off, val as u8, &mut self.kbd, &mut self.out) {
                    self.io_error.get_or_insert(e.to_string());
                }
            }
            return Ok(());
        }
        if (VIRTIO_BASE..VIRTIO_BASE + VIRTIO_SIZE).contains(&addr) {
            // a notified queue is served before the store finishes
            if self.virtio.write(addr - VIRTIO_BASE, len, val)? {
                self.virtio.process(&mut self.ram, &mut self.disk);
            }
            return Ok(());
        }
        if (TEST_BASE..TEST_BASE + TEST_SIZE).contains(&addr) {
            if len != 4 {
                return Err(());
            }
            if addr == TEST_BASE {
                // the power-off device: the code is in the top half
                match val & 0xFFFF {
                    TEST_PASS => self.halted = Some(0),
                    TEST_FAIL => self.halted = Some(((val >> 16) as i32).max(1)),
                    _ => {} // a reset request (TEST_RESET) is not supported: the machine does not reboot
                }
            }
            return Ok(());
        }
        if (DEV_BASE..DEV_BASE + DEV_SIZE).contains(&addr) {
            let slot = addr - DEV_BASE;
            if slot & 7 != 0 {
                return Err(());
            }
            let v = val & mask(len);
            match slot {
                SYS_EXIT => self.halted = Some(v as i32),
                FB_BASE => self.fb.base = v,
                FB_WIDTH => self.fb.width = v,
                FB_HEIGHT => self.fb.height = v,
                FB_CTRL => self.fb.ctrl = v & FB_ENABLE,
                DISK_CMD => self.disk_command(v)?,
                AUDIO_CMD => self.audio_command(v)?,
                PCM_CMD => self.pcm_command(v)?,
                PCM_CTRL => self.pcm_ctrl = v & PCM_IRQ_EN,
                PCM_WATER => self.pcm_water = v.min(PCM_CAPACITY),
                PIT_PERIOD => self.set_pit(v),
                PIT_STATUS => self.pit_pending = false,
                KBD_CTRL => {
                    self.kbd_ctrl = v & KBD_IRQ_EN;
                    if self.kbd_ctrl != 0 {
                        self.kbd.poll(); // start reading input
                    }
                }
                _ => {}
            }
            return Ok(());
        }
        Err(())
    }

    // ---- PLIC registers ----

    fn plic_read(&mut self, off: u64) -> u32 {
        match off {
            0..=0x7F => self.plic.priority[(off / 4) as usize],
            0x1000 => self.irq_lines() & !self.plic.claimed,
            0x2000..=0x2FFF if off & 0x7F == 0 && (off - 0x2000) / 0x80 < 2 => {
                self.plic.enable[((off - 0x2000) / 0x80) as usize]
            }
            0x20_0000..=0x20_1FFF => {
                let ctx = ((off - 0x20_0000) / 0x1000) as usize;
                match off & 0xFFF {
                    0 => self.plic.threshold[ctx],
                    4 => {
                        self.poll_pit();
                        if self.kbd_ctrl & KBD_IRQ_EN != 0 || self.uart.wants_input() {
                            self.kbd.poll();
                        }
                        let lines = self.irq_lines();
                        match self.plic.best(ctx, lines) {
                            Some(s) => {
                                self.plic.claimed |= 1 << s;
                                s
                            }
                            None => 0,
                        }
                    }
                    _ => 0,
                }
            }
            _ => 0,
        }
    }

    fn plic_write(&mut self, off: u64, v: u32) {
        match off {
            4..=0x7F => self.plic.priority[(off / 4) as usize] = v & 7,
            0x2000..=0x2FFF if off & 0x7F == 0 && (off - 0x2000) / 0x80 < 2 => {
                self.plic.enable[((off - 0x2000) / 0x80) as usize] = v & !1;
            }
            0x20_0000..=0x20_1FFF => {
                let ctx = ((off - 0x20_0000) / 0x1000) as usize;
                match off & 0xFFF {
                    0 => self.plic.threshold[ctx] = v & 7,
                    4 if (1..32).contains(&v) => self.plic.claimed &= !(1 << v),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    // ---- DMA devices ----

    /// Run the disk command whose block is at `block` (see `DISK_CMD`). A block that is not
    /// inside RAM faults; every other failure becomes the status.
    fn disk_command(&mut self, block: u64) -> Result<(), ()> {
        self.ram_range(block, DISK_BLOCK_SIZE).ok_or(())?;
        let field = |bus: &mut Bus, off: u64| bus.load(block + off, 8);
        let (op, sector) = (field(self, DISK_D_OP)?, field(self, DISK_D_SECTOR)?);
        let (addr, count) = (field(self, DISK_D_ADDR)?, field(self, DISK_D_COUNT)?);
        let capacity = self.disk.as_ref().map_or(0, |d| d.len() / DISK_SECTOR_SIZE);
        let status = self.disk_execute(op, sector, addr, count, capacity);
        self.store(block + DISK_D_STATUS, 8, status)?;
        self.store(block + DISK_D_CAPACITY, 8, capacity)?;
        self.disk_status = status;
        Ok(())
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
                let off = addr.wrapping_sub(RAM_BASE);
                let Some(end) = off.checked_add(bytes).filter(|e| *e <= self.ram.len() as u64 && off < *e) else {
                    return DISK_E_RAM;
                };
                let buf = off as usize..end as usize;
                let at = sector * DISK_SECTOR_SIZE;
                let done = if op == DISK_READ {
                    disk.read_at(at, &mut self.ram[buf])
                } else {
                    disk.write_at(at, &self.ram[buf])
                };
                if done.is_ok() { DISK_OK } else { DISK_E_IO }
            }
            _ => DISK_E_OP,
        }
    }

    /// Run the sound command whose block is at `block` (see `AUDIO_CMD`).
    fn audio_command(&mut self, block: u64) -> Result<(), ()> {
        self.ram_range(block, AUDIO_BLOCK_SIZE).ok_or(())?;
        self.audio.sync(self.steps);
        let field = |bus: &mut Bus, off: u64| bus.load(block + off, 8);
        let op = field(self, AUDIO_D_OP)?;
        let addr = field(self, AUDIO_D_ADDR)?;
        let mut counts = [0u64; AUDIO_CHANNELS as usize];
        for (c, n) in counts.iter_mut().enumerate() {
            *n = field(self, AUDIO_D_COUNT + 8 * c as u64)?;
        }
        let status = self.audio_execute(op, addr, counts);
        self.store(block + AUDIO_D_STATUS, 8, status)?;
        for c in 0..AUDIO_CHANNELS as usize {
            let free = self.audio.free(c) as u64;
            self.store(block + AUDIO_D_FREE + 8 * c as u64, 8, free)?;
        }
        let busy = self.audio.busy_mask();
        self.store(block + AUDIO_D_BUSY, 8, busy)?;
        self.audio_status = status;
        Ok(())
    }

    /// Run the sound stream command whose block is at `block` (see `PCM_CMD`).
    fn pcm_command(&mut self, block: u64) -> Result<(), ()> {
        self.ram_range(block, PCM_BLOCK_SIZE).ok_or(())?;
        self.audio.sync(self.steps);
        let op = self.load(block + PCM_D_OP, 8)?;
        let addr = self.load(block + PCM_D_ADDR, 8)?;
        let count = self.load(block + PCM_D_COUNT, 8)?;
        let mut written = 0;
        let status = match op {
            PCM_INFO => PCM_OK,
            PCM_STOP => {
                self.audio.pcm_flush();
                PCM_OK
            }
            PCM_WRITE if count > PCM_CAPACITY => PCM_E_COUNT,
            PCM_WRITE => match self.ram_range(addr, count * 2) {
                // only what fits is read, so the rest of the buffer need not be anywhere
                None => PCM_E_RAM,
                Some(r) => {
                    written = self.audio.pcm_push(&self.ram[r]) as u64;
                    PCM_OK
                }
            },
            _ => PCM_E_OP,
        };
        self.store(block + PCM_D_STATUS, 8, status)?;
        self.store(block + PCM_D_WRITTEN, 8, written)?;
        self.store(block + PCM_D_FREE, 8, self.audio.pcm_free() as u64)?;
        self.store(block + PCM_D_QUEUED, 8, self.audio.pcm_queued() as u64)?;
        self.store(block + PCM_D_UNDERRUNS, 8, self.audio.pcm_underruns())?;
        self.pcm_status = status;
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
                    match start.and_then(|s| self.ram_range(s, n * AUDIO_NOTE_SIZE)) {
                        Some(r) => spans[c] = r,
                        None => return AUDIO_E_RAM,
                    }
                }
                if counts.iter().enumerate().any(|(c, &n)| n > self.audio.free(c) as u64) {
                    return AUDIO_E_FULL;
                }
                for (c, span) in spans.iter().enumerate() {
                    let notes = self.ram[span.clone()].as_chunks::<4>().0.iter().map(|b| u32::from_le_bytes(*b));
                    self.audio.queue(c, notes);
                }
                AUDIO_OK
            }
            _ => AUDIO_E_OP,
        }
    }
}
