//! The machine on a worker thread.
//!
//! The CPU runs on its own thread so a program that sleeps in `wfi` (or spins forever) never
//! freezes the interface. The UI sends [`Cmd`]s and reads published [`Snapshot`]s; guest console
//! output arrives through a shared byte buffer and guest keystrokes go straight into the keyboard
//! channel (not through the worker, which may be blocked in `wfi`).

use crate::audio::AudioOpts;
use crate::bus::Timebase;
use crate::cpu::{cause_name, Cpu, Fault, Step, CAUSE_INTERRUPT};
use crate::disasm::{disassemble, inst_len};
use crate::disk::FileDisk;
use crate::platform::RAM_BASE;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// A program to run: a flat binary or an ELF executable.
#[derive(Clone)]
pub struct Program {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// A kernel to boot under OpenSBI instead of running a program directly (see [`crate::boot`]).
#[derive(Clone)]
pub struct BootSpec {
    /// The kernel's file name, for messages.
    pub name: String,
    pub firmware: Vec<u8>,
    pub kernel: Vec<u8>,
    pub initrd: Option<Vec<u8>>,
    /// The kernel command line.
    pub args: String,
}

impl BootSpec {
    /// Put the pieces in `cpu`'s RAM and set the registers (what `pebble boot` does).
    pub fn load(&self, cpu: &mut Cpu) -> Result<(), String> {
        let img = crate::boot::BootImage { firmware: &self.firmware, kernel: &self.kernel, initrd: self.initrd.as_deref(), bootargs: &self.args };
        crate::boot::load(cpu, &img).map(|_| ()).map_err(|e| format!("{}: {e}", self.name))
    }
}

/// A disk image to attach; `create` is the size to make it if the file does not exist.
#[derive(Clone, Debug, PartialEq)]
pub struct DiskSpec {
    pub path: String,
    pub create: Option<u64>,
}

/// Everything needed to build the machine.
#[derive(Clone)]
pub struct MachineConfig {
    pub program: Program,
    /// With this set, OpenSBI and a kernel are loaded instead of `program`.
    pub boot: Option<BootSpec>,
    pub ram: usize,
    /// `Some(n)`: the timer ticks once per `n` instructions instead of by the host clock.
    pub steps_timer: Option<u64>,
    pub disk: Option<DiskSpec>,
    pub audio: AudioOpts,
    /// A snapshot to start from instead of the fresh program (not used again on reset).
    pub restore: Option<Vec<u8>>,
    /// Start running at once instead of paused at the entry point.
    pub autorun: bool,
}

/// Labels from an ELF symbol table.
#[derive(Default)]
pub struct Symbols {
    by_addr: BTreeMap<u64, String>,
    by_name: HashMap<String, u64>,
}

impl Symbols {
    pub fn new(list: Vec<(String, u64)>) -> Symbols {
        let mut s = Symbols::default();
        for (name, addr) in list {
            if name.is_empty() || addr == 0 || name.starts_with('.') || name.starts_with('$') {
                continue;
            }
            s.by_addr.entry(addr).or_insert_with(|| name.clone());
            s.by_name.entry(name).or_insert(addr);
        }
        s
    }

    pub fn lookup(&self, name: &str) -> Option<u64> {
        self.by_name.get(name).copied()
    }

    pub fn at(&self, addr: u64) -> Option<&str> {
        self.by_addr.get(&addr).map(String::as_str)
    }

    /// `0x80000010 <main+0x10>` (or just the address if no symbol is that close behind it).
    pub fn describe(&self, addr: u64) -> String {
        match self.by_addr.range(..=addr).next_back() {
            Some((&a, n)) if addr - a < 0x10000 => {
                if a == addr {
                    format!("{addr:#x} <{n}>")
                } else {
                    format!("{addr:#x} <{n}+{:#x}>", addr - a)
                }
            }
            _ => format!("{addr:#x}"),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.by_addr.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum RunState {
    Paused,
    Running,
    Halted(i32),
    Faulted,
}

/// One row of the disassembly listing: an instruction or a label.
#[derive(Clone, Debug)]
pub struct Row {
    pub addr: u64,
    pub hex: String,
    pub text: String,
    pub label: bool,
}

/// A copy of the guest framebuffer: `width * height` pixels, 4 bytes each, little-endian
/// `0x00RRGGBB` (so the bytes are blue, green, red, unused).
#[derive(PartialEq)]
pub struct Fb {
    pub width: usize,
    pub height: usize,
    pub pixels: Vec<u8>,
}

impl Fb {
    /// The pixel at (x, y) as (r, g, b); black outside the frame.
    pub fn rgb(&self, x: usize, y: usize) -> (u8, u8, u8) {
        if x >= self.width || y >= self.height {
            return (0, 0, 0);
        }
        let i = (y * self.width + x) * 4;
        (self.pixels[i + 2], self.pixels[i + 1], self.pixels[i])
    }
}

/// What the UI wants to see of the machine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewReq {
    pub mem_addr: u64,
    pub mem_len: usize,
    /// First address of the disassembly, or `None` to follow the program counter.
    pub dis_addr: Option<u64>,
    /// Move the start of the listing this many instructions (negative: back) from `dis_addr`.
    pub dis_shift: i32,
    pub dis_rows: usize,
    /// When following, how many instructions to show before the current one.
    pub dis_before: usize,
}

impl Default for ViewReq {
    fn default() -> Self {
        ViewReq { mem_addr: RAM_BASE, mem_len: 256, dis_addr: None, dis_shift: 0, dis_rows: 24, dis_before: 6 }
    }
}

/// Everything the UI needs to draw a frame.
#[derive(Clone)]
pub struct Snapshot {
    pub regs: [u64; 32],
    pub pc: u64,
    pub prv: u8,
    pub steps: u64,
    pub state: RunState,
    /// Why the machine last stopped ("breakpoint at ...", "fault at ...").
    pub why: String,
    /// The last trap the program took, if any.
    pub trap: String,
    pub breakpoints: Vec<u64>,
    pub csrs: Vec<(&'static str, u64)>,
    pub dis: Arc<Vec<Row>>,
    /// Where the listing starts, and the request it answers.
    pub dis_start: u64,
    pub view: ViewReq,
    pub mem_addr: u64,
    pub mem: Vec<u8>,
    pub fb: Option<Arc<Fb>>,
    pub disk: Option<String>,
    pub ram: u64,
    /// Bumped on every reset, so the UI knows to clear the console.
    pub epoch: u64,
    /// The latest message from a save, load or disk change; `note_seq` changes when there is a new one.
    pub note: String,
    pub note_seq: u64,
    /// Where the sound goes ("ALSA default"; empty when it goes nowhere), and how often it has had a gap.
    pub sound: String,
    pub sound_glitches: u64,
}

pub enum Cmd {
    Save(String),
    Load(String),
    Step(u64),
    Run,
    Pause,
    Reset,
    Break(u64, bool),
    ClearBreaks,
    /// Run until the program counter reaches this address (one-off; also stops at any breakpoint).
    RunTo(u64),
    View(ViewReq),
    Disk(Option<DiskSpec>),
}

/// Guest keyboard: bytes fed by the UI thread through a channel.
struct ChannelKeyboard(Receiver<u8>);

impl Read for ChannelKeyboard {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.0.recv() {
            Ok(b) if !buf.is_empty() => {
                buf[0] = b;
                Ok(1)
            }
            _ => Ok(0),
        }
    }
}

/// Guest console: bytes are appended to a buffer the UI drains.
struct SharedOut(Arc<Mutex<Vec<u8>>>);

impl Write for SharedOut {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        lock(&self.0).extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Handle to the running machine, held by the UI. Dropping it stops the machine.
pub struct Backend {
    cmd: Option<Sender<Cmd>>,
    pub snap: Arc<Mutex<Snapshot>>,
    pub out: Arc<Mutex<Vec<u8>>>,
    kbd: Arc<Mutex<Sender<u8>>>,
    /// Set after every command: wakes a guest sleeping in `wfi` so the worker sees it.
    wake: Arc<AtomicBool>,
    pub symbols: Arc<Symbols>,
    thread: Option<JoinHandle<()>>,
}

impl Backend {
    pub fn send(&self, c: Cmd) {
        if let Some(tx) = &self.cmd {
            let _ = tx.send(c);
        }
        self.wake.store(true, Ordering::Relaxed);
    }

    /// Type bytes at the guest's keyboard.
    pub fn key(&self, bytes: &[u8]) {
        let tx = lock(&self.kbd);
        for &b in bytes {
            let _ = tx.send(b);
        }
    }

    pub fn spawn(cfg: MachineConfig) -> Result<Backend, String> {
        let out = Arc::new(Mutex::new(Vec::new()));
        let (ktx, krx) = channel();
        let kbd = Arc::new(Mutex::new(ktx));
        let (cmd, cmd_rx) = channel();
        let (ready_tx, ready_rx) = channel();
        let (kbd2, out2) = (kbd.clone(), out.clone());
        let wake = Arc::new(AtomicBool::new(false));
        let wake2 = wake.clone();
        // the CPU holds a non-Send writer, so it is built on the thread that runs it
        let thread = std::thread::spawn(move || match Machine::new(&cfg, krx, out2.clone(), wake2, true) {
            Ok(mut m) => {
                let snap = Arc::new(Mutex::new(m.snapshot()));
                let _ = ready_tx.send(Ok((snap.clone(), m.symbols.clone())));
                m.thread_main(cmd_rx, snap, kbd2, out2);
                m.cpu.flush();
                for problem in m.cpu.audio_finish() {
                    eprintln!("{problem}");
                }
            }
            Err(e) => {
                let _ = ready_tx.send(Err(e));
            }
        });
        let (snap, symbols) = ready_rx.recv().map_err(|e| e.to_string())??;
        Ok(Backend { cmd: Some(cmd), snap, out, kbd, wake, symbols, thread: Some(thread) })
    }
}

impl Drop for Backend {
    fn drop(&mut self) {
        self.cmd = None;
        self.wake.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Machine {
    cpu: Cpu,
    cfg: MachineConfig,
    symbols: Arc<Symbols>,
    breakpoints: BTreeSet<u64>,
    /// A one-off stop for "run to cursor".
    run_to: Option<u64>,
    state: RunState,
    why: String,
    trap: String,
    view: ViewReq,
    wake: Arc<AtomicBool>,
    fb_cache: Option<Arc<Fb>>,
    epoch: u64,
    note: String,
    note_seq: u64,
}

impl Machine {
    fn new(
        cfg: &MachineConfig,
        kbd: Receiver<u8>,
        out: Arc<Mutex<Vec<u8>>>,
        wake: Arc<AtomicBool>,
        restore: bool,
    ) -> Result<Machine, String> {
        let mut cpu = Cpu::new(cfg.ram, Box::new(ChannelKeyboard(kbd)), Box::new(SharedOut(out)));
        cpu.set_wake_handle(wake.clone());
        let name = &cfg.program.name;
        let symbols = if let Some(boot) = &cfg.boot {
            boot.load(&mut cpu)?;
            Vec::new()
        } else if crate::elf::is_elf(&cfg.program.bytes) {
            cpu.load_elf(&cfg.program.bytes).map_err(|e| format!("{name}: {e}"))?
        } else {
            cpu.load_image(&cfg.program.bytes).map_err(|e| format!("{name}: {e}"))?;
            Vec::new()
        };
        if let Some(n) = cfg.steps_timer {
            cpu.set_timebase(Timebase::Steps(n));
        }
        if let Some(d) = &cfg.disk {
            cpu.attach_disk(Box::new(FileDisk::open_or_create(&d.path, d.create)?));
        }
        for sink in cfg.audio.sinks()? {
            cpu.attach_audio(sink);
        }
        if let (true, Some(snap)) = (restore, &cfg.restore) {
            cpu.load_state(snap)?;
        }
        let state = match cpu.halted() {
            Some(c) => RunState::Halted(c),
            None => RunState::Paused,
        };
        Ok(Machine {
            cpu,
            cfg: cfg.clone(),
            symbols: Arc::new(Symbols::new(symbols)),
            breakpoints: BTreeSet::new(),
            run_to: None,
            state,
            why: String::new(),
            trap: String::new(),
            view: ViewReq::default(),
            wake,
            fb_cache: None,
            epoch: 0,
            note: String::new(),
            note_seq: 0,
        })
    }

    fn set_note(&mut self, s: String) {
        self.note = s;
        self.note_seq += 1;
    }

    fn save(&mut self, path: &str) {
        let msg = match std::fs::write(path, self.cpu.save_state()) {
            Ok(()) => format!("snapshot written to {path}"),
            Err(e) => format!("{path}: {e}"),
        };
        self.set_note(msg);
    }

    fn load(&mut self, path: &str) {
        let r = std::fs::read(path).map_err(|e| e.to_string()).and_then(|b| self.cpu.load_state(&b));
        match r {
            Ok(()) => {
                self.state = match self.cpu.halted() {
                    Some(c) => RunState::Halted(c),
                    None => RunState::Paused,
                };
                self.why = format!("restored from {path}");
                self.set_note(format!("snapshot restored from {path}"));
            }
            Err(e) => self.set_note(format!("{path}: {e}")),
        }
    }

    fn set_disk(&mut self, spec: Option<DiskSpec>) {
        let msg = match &spec {
            None => {
                self.cpu.detach_disk();
                "disk detached".to_string()
            }
            Some(d) => match FileDisk::open_or_create(&d.path, d.create) {
                Ok(disk) => {
                    self.cpu.attach_disk(Box::new(disk));
                    format!("disk {} attached", d.path)
                }
                Err(e) => {
                    self.set_note(e);
                    return;
                }
            },
        };
        self.cfg.disk = spec;
        self.set_note(msg);
    }

    fn describe(&self, a: u64) -> String {
        self.symbols.describe(a)
    }

    // ---- looking at memory as the program sees it

    fn read_half(&self, va: u64) -> Option<u16> {
        let pa = self.cpu.debug_translate(va)?;
        let off = pa.checked_sub(RAM_BASE)? as usize;
        let b = self.cpu.mem().get(off..off + 2)?;
        Some(u16::from_le_bytes([b[0], b[1]]))
    }

    /// The instruction at `va`: its encoding and length.
    fn read_inst(&self, va: u64) -> Option<(u32, u64)> {
        let lo = self.read_half(va)?;
        if lo & 3 != 3 {
            return Some((lo as u32, 2));
        }
        let hi = self.read_half(va.wrapping_add(2))?;
        Some((lo as u32 | (hi as u32) << 16, 4))
    }

    /// Where to start listing so that `pc` is `before` instructions down. Instructions can be
    /// 2 or 4 bytes long, so this needs an anchor: the nearest symbol if there is one close by,
    /// else the start that lands exactly on `pc` with the most instructions before it.
    fn follow_start(&self, pc: u64, before: usize) -> u64 {
        if before == 0 {
            return pc;
        }
        if let Some((&s, _)) = self.symbols.by_addr.range(..=pc).next_back() {
            if pc - s <= 512 {
                let mut addrs = Vec::new();
                let mut a = s;
                while a < pc {
                    addrs.push(a);
                    match self.read_inst(a) {
                        Some((_, n)) => a += n,
                        None => break,
                    }
                }
                if a == pc {
                    // (at the symbol itself there is nothing before it to show)
                    return addrs.get(addrs.len().saturating_sub(before)).copied().unwrap_or(pc);
                }
            }
        }
        let mut best = (0usize, pc);
        for n in 1..=before * 2 {
            let start = pc.wrapping_sub(2 * n as u64);
            let (mut a, mut c, mut ok) = (start, 0usize, true);
            while a < pc {
                match self.read_inst(a) {
                    Some((_, len)) => {
                        a += len;
                        c += 1;
                    }
                    None => {
                        ok = false;
                        break;
                    }
                }
                if c > before {
                    ok = false;
                    break;
                }
            }
            if ok && a == pc && c > best.0 {
                best = (c, start);
                if c == before {
                    break;
                }
            }
        }
        best.1
    }

    fn disassembly(&self) -> (Vec<Row>, u64) {
        let v = self.view;
        let pc = self.cpu.pc;
        let start = match v.dis_addr {
            None => self.follow_start(pc, v.dis_before),
            Some(a) if v.dis_shift < 0 => self.follow_start(a & !1, v.dis_shift.unsigned_abs() as usize),
            Some(a) => {
                let mut at = a & !1;
                for _ in 0..v.dis_shift {
                    match self.read_inst(at) {
                        Some((_, n)) => at += n,
                        None => break,
                    }
                }
                at
            }
        };
        let mut rows = Vec::new();
        let mut a = start;
        while rows.len() < v.dis_rows {
            if let Some(name) = self.symbols.at(a) {
                rows.push(Row { addr: a, hex: String::new(), text: format!("{name}:"), label: true });
                if rows.len() >= v.dis_rows {
                    break;
                }
            }
            match self.read_inst(a) {
                Some((raw, len)) => {
                    let hex = if len == 2 { format!("{raw:04x}    ") } else { format!("{raw:08x}") };
                    rows.push(Row { addr: a, hex, text: disassemble(raw, a), label: false });
                    a += len;
                }
                None => {
                    rows.push(Row { addr: a, hex: "        ".into(), text: "<not mapped>".into(), label: false });
                    break;
                }
            }
        }
        (rows, start)
    }

    fn snapshot(&mut self) -> Snapshot {
        let fb = self.cpu.framebuffer().map(|f| {
            // reuse the previous copy when nothing changed, so a paused machine costs nothing
            let same = matches!(&self.fb_cache, Some(c) if c.width == f.width && c.height == f.height && c.pixels == f.pixels);
            if !same {
                self.fb_cache = Some(Arc::new(Fb { width: f.width, height: f.height, pixels: f.pixels.to_vec() }));
            }
            self.fb_cache.clone().unwrap()
        });
        let ram = self.cpu.mem().len();
        let start = (self.view.mem_addr.saturating_sub(RAM_BASE) as usize).min(ram);
        let end = start.saturating_add(self.view.mem_len).min(ram);
        let mem = self.cpu.mem()[start..end].to_vec();
        let (rows, dis_start) = self.disassembly();
        let mut csrs = Vec::new();
        for (name, addr) in [
            ("mstatus", 0x300u16),
            ("mepc", 0x341),
            ("mcause", 0x342),
            ("mtval", 0x343),
            ("mtvec", 0x305),
            ("mie", 0x304),
            ("mip", 0x344),
            ("satp", 0x180),
            ("mscratch", 0x340),
            ("medeleg", 0x302),
            ("mideleg", 0x303),
            ("sepc", 0x141),
            ("scause", 0x142),
            ("stval", 0x143),
            ("stvec", 0x105),
            ("sscratch", 0x140),
            ("mtime", 0xC01),
        ] {
            csrs.push((name, self.cpu.csr_peek(addr).unwrap_or(0)));
        }
        csrs.push(("mtimecmp", self.cpu.bus.mtimecmp));
        Snapshot {
            regs: self.cpu.regs,
            pc: self.cpu.pc,
            prv: self.cpu.prv,
            steps: self.cpu.steps,
            state: self.state.clone(),
            why: self.why.clone(),
            trap: self.trap.clone(),
            breakpoints: self.breakpoints.iter().copied().collect(),
            csrs,
            dis: Arc::new(rows),
            dis_start,
            view: self.view,
            mem_addr: RAM_BASE + start as u64,
            mem,
            fb,
            disk: self.cfg.disk.as_ref().map(|d| d.path.clone()),
            ram: ram as u64,
            epoch: self.epoch,
            note: self.note.clone(),
            note_seq: self.note_seq,
            sound: self.cpu.audio().outputs().join(", "),
            sound_glitches: self.cpu.audio().glitches(),
        }
    }

    /// Execute one step. Returns true if the machine can no longer run.
    fn step_once(&mut self) -> bool {
        match self.cpu.step() {
            Ok(Step::Halted(c)) => {
                self.cpu.flush();
                self.state = RunState::Halted(c);
                self.why = format!("program exited with code {c} after {} steps", self.cpu.steps);
                true
            }
            Ok(Step::Trapped { pc, cause, tval }) => {
                let kind = if cause & CAUSE_INTERRUPT != 0 { "interrupt" } else { "exception" };
                self.trap = format!("{kind}: {} at {:#x} (tval {tval:#x})", cause_name(cause), pc);
                false
            }
            Ok(Step::Executed { .. }) => false,
            Err(f) => {
                self.cpu.flush();
                self.state = RunState::Faulted;
                self.why = fault_text(&f, &self.describe(self.cpu.pc));
                true
            }
        }
    }

    fn finished(&self) -> bool {
        matches!(self.state, RunState::Halted(_) | RunState::Faulted)
    }

    fn thread_main(
        &mut self,
        rx: Receiver<Cmd>,
        snap: Arc<Mutex<Snapshot>>,
        kbd: Arc<Mutex<Sender<u8>>>,
        out: Arc<Mutex<Vec<u8>>>,
    ) {
        if self.cfg.autorun {
            self.state = RunState::Running;
        }
        // the first instruction of a run ignores a breakpoint at pc, so you can continue from one
        let mut skip_break = true;
        loop {
            let mut cmds = Vec::new();
            if self.state != RunState::Running {
                // while stopped the machine's sound hardware still plays out what it was given
                match rx.recv_timeout(Duration::from_millis(20)) {
                    Ok(c) => cmds.push(c),
                    Err(RecvTimeoutError::Timeout) => {
                        if self.finished() {
                            self.cpu.audio_tick();
                        }
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
            // clear the wake flag *before* draining: the UI sends a command and then sets it, so
            // anything sent after this point leaves the flag set for the next step to notice
            self.wake.store(false, Ordering::Relaxed);
            loop {
                match rx.try_recv() {
                    Ok(c) => cmds.push(c),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                }
            }
            for c in cmds {
                match c {
                    Cmd::View(v) => self.view = v,
                    Cmd::Break(a, on) => {
                        if on {
                            self.breakpoints.insert(a);
                        } else {
                            self.breakpoints.remove(&a);
                        }
                    }
                    Cmd::ClearBreaks => self.breakpoints.clear(),
                    Cmd::RunTo(a) => {
                        if !self.finished() {
                            self.run_to = Some(a);
                            self.state = RunState::Running;
                            self.why.clear();
                            skip_break = true;
                        }
                    }
                    Cmd::Pause => {
                        self.run_to = None;
                        if self.state == RunState::Running {
                            self.state = RunState::Paused;
                            self.why = "paused".into();
                        }
                    }
                    Cmd::Run => {
                        self.run_to = None;
                        if !self.finished() {
                            self.state = RunState::Running;
                            self.why.clear();
                            skip_break = true;
                        }
                    }
                    Cmd::Step(n) => {
                        if !self.finished() {
                            self.state = RunState::Paused;
                            self.why.clear();
                            for _ in 0..n {
                                if self.step_once() {
                                    break;
                                }
                            }
                        }
                    }
                    Cmd::Save(path) => self.save(&path),
                    Cmd::Load(path) => {
                        self.load(&path);
                        skip_break = true;
                    }
                    Cmd::Disk(spec) => self.set_disk(spec),
                    Cmd::Reset => {
                        // a fresh keyboard channel; the old reader thread ends when its sender drops
                        let (tx, krx) = channel();
                        *lock(&kbd) = tx;
                        lock(&out).clear();
                        self.cpu.flush();
                        let _ = self.cpu.audio_finish();
                        let mut cfg = self.cfg.clone();
                        cfg.restore = None;
                        match Machine::new(&cfg, krx, out.clone(), self.wake.clone(), false) {
                            Ok(mut m) => {
                                m.view = self.view;
                                m.breakpoints = std::mem::take(&mut self.breakpoints);
                                m.epoch = self.epoch + 1;
                                m.note_seq = self.note_seq;
                                *self = m;
                                skip_break = true;
                            }
                            Err(e) => {
                                self.state = RunState::Faulted;
                                self.why = format!("reset failed: {e}");
                            }
                        }
                    }
                }
            }
            if self.state == RunState::Running {
                // publish first: a guest parked in `wfi` blocks inside its first step
                *lock(&snap) = self.snapshot();
                // run a slice of about 15 ms, then publish and look for commands again
                let deadline = Instant::now() + Duration::from_millis(15);
                'slice: loop {
                    for _ in 0..1024 {
                        if self.wake.load(Ordering::Relaxed) {
                            break 'slice;
                        }
                        if !skip_break && self.breakpoints.contains(&self.cpu.pc) {
                            self.state = RunState::Paused;
                            self.why = format!("breakpoint at {}", self.describe(self.cpu.pc));
                            break 'slice;
                        }
                        if !skip_break && self.run_to == Some(self.cpu.pc) {
                            self.run_to = None;
                            self.state = RunState::Paused;
                            self.why = format!("reached {}", self.describe(self.cpu.pc));
                            break 'slice;
                        }
                        skip_break = false;
                        if self.step_once() {
                            break 'slice;
                        }
                    }
                    if Instant::now() >= deadline {
                        break;
                    }
                }
            }
            self.cpu.flush();
            *lock(&snap) = self.snapshot();
        }
    }
}

fn fault_text(f: &Fault, at: &str) -> String {
    format!("fault at pc={at}: {f}")
}

/// The instruction length at a halfword, re-exported for the UI's scrolling.
pub fn len_of(half: u16) -> u64 {
    inst_len(half) as u64
}
