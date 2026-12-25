//! Full-screen terminal frontend: guest console, registers, disassembly and memory in one view.
//!
//! The CPU runs on a worker thread so a program that sleeps in `wfi` (or spins forever) never
//! freezes the interface. The UI thread sends [`Cmd`]s and reads published [`Snapshot`]s; guest
//! console output arrives through a shared byte buffer and guest keystrokes go straight into the
//! keyboard channel (not through the worker, which may be blocked in `wfi`).

use crate::cpu::{Cpu, Fault, Step, FLAG_C, FLAG_IE, FLAG_N, FLAG_V, FLAG_Z};
use crate::disasm::disassemble;
use crate::isa::{reg_name, LOAD_ADDR};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph};
use ratatui::Frame;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// What to run.
pub struct Config {
    pub image: Vec<u8>,
    pub symbols: BTreeMap<String, u64>,
    pub ram: usize,
    pub breakpoints: Vec<u64>,
    pub max_steps: Option<u64>,
    /// Start running immediately instead of paused at the entry point.
    pub autorun: bool,
    /// How many bytes of `image` are code (the rest is `.data` and is not disassembled).
    pub code_len: usize,
    /// A snapshot to start from instead of the fresh image.
    pub restore: Option<Vec<u8>>,
    /// Where `:save` and `:load` go when no file name is given.
    pub snapshot_path: String,
    /// A disk image to attach (it must already exist; `r` reset reattaches it with its contents).
    pub disk: Option<String>,
    /// Where the sound device's output goes (`--audio`, `--wav`).
    pub audio: crate::audio::AudioOpts,
}

/// Resolve a label or numeric address.
pub fn resolve_location(symbols: &BTreeMap<String, u64>, s: &str) -> Result<u64, String> {
    if let Some(a) = symbols.get(s.trim()) {
        return Ok(*a);
    }
    crate::asm::parse_int(s).map(|v| v as u64).map_err(|_| format!("unknown location '{s}'"))
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ------------------------------------------------------------------ worker side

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
    pub text: String,
    pub label: bool,
}

/// Everything the UI needs to draw a frame.
#[derive(Clone)]
pub struct Snapshot {
    pub regs: [u64; 16],
    pub pc: u64,
    pub flags: u64,
    pub steps: u64,
    pub state: RunState,
    /// Why the machine last stopped ("breakpoint at ...", "fault at ...").
    pub why: String,
    pub breakpoints: Vec<u64>,
    pub code: Arc<Vec<Row>>,
    pub mem_addr: u64,
    pub mem: Vec<u8>,
    pub fb: Option<Arc<Fb>>,
    /// Bumped on every reset, so the UI knows to clear the console.
    pub epoch: u64,
    /// The latest message from a save or load; `note_seq` changes when there is a new one.
    pub note: String,
    pub note_seq: u64,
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

pub enum Cmd {
    Save(String),
    Load(String),
    Step(u64),
    Run,
    Pause,
    Reset,
    Break(u64, bool),
    View { addr: u64, len: usize },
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

/// Handle to the running machine, held by the UI.
pub struct Backend {
    pub cmd: Sender<Cmd>,
    pub snap: Arc<Mutex<Snapshot>>,
    pub out: Arc<Mutex<Vec<u8>>>,
    pub kbd: Arc<Mutex<Sender<u8>>>,
    /// Set after every command: wakes a guest sleeping in `wfi` so the worker sees it.
    pub wake: Arc<AtomicBool>,
}

impl Backend {
    pub fn send(&self, c: Cmd) {
        let _ = self.cmd.send(c);
        self.wake.store(true, Ordering::Relaxed);
    }

    pub fn spawn(cfg: Config) -> Result<Backend, String> {
        let out = Arc::new(Mutex::new(Vec::new()));
        let (ktx, krx) = channel();
        let kbd = Arc::new(Mutex::new(ktx));
        let (cmd, cmd_rx) = channel();
        let (ready_tx, ready_rx) = channel();
        let (kbd2, out2) = (kbd.clone(), out.clone());
        let wake = Arc::new(AtomicBool::new(false));
        let wake2 = wake.clone();
        // the CPU holds a non-Send writer, so it is built on the thread that runs it
        std::thread::spawn(move || match Machine::new(&cfg, krx, out2.clone(), wake2, true) {
            Ok(mut m) => {
                let snap = Arc::new(Mutex::new(m.snapshot()));
                let _ = ready_tx.send(Ok(snap.clone()));
                m.thread_main(cfg, cmd_rx, snap, kbd2, out2);
            }
            Err(e) => {
                let _ = ready_tx.send(Err(e));
            }
        });
        let snap = ready_rx.recv().map_err(|e| e.to_string())??;
        Ok(Backend { cmd, snap, out, kbd, wake })
    }
}

struct Machine {
    cpu: Cpu,
    breakpoints: BTreeSet<u64>,
    rev: HashMap<u64, String>,
    state: RunState,
    why: String,
    code_bytes: Vec<u8>,
    code: Arc<Vec<Row>>,
    view: (u64, usize),
    max_steps: Option<u64>,
    wake: Arc<AtomicBool>,
    fb_cache: Option<Arc<Fb>>,
    epoch: u64,
    note: String,
    note_seq: u64,
}

impl Machine {
    fn new(
        cfg: &Config,
        kbd: Receiver<u8>,
        out: Arc<Mutex<Vec<u8>>>,
        wake: Arc<AtomicBool>,
        restore: bool,
    ) -> Result<Machine, String> {
        let mut cpu = Cpu::new(cfg.ram, Box::new(ChannelKeyboard(kbd)), Box::new(SharedOut(out)));
        cpu.set_wake_handle(wake.clone());
        cpu.load_image(&cfg.image)?;
        if let Some(path) = &cfg.disk {
            cpu.attach_disk(Box::new(crate::disk::FileDisk::open(path)?));
        }
        for sink in cfg.audio.sinks()? {
            cpu.attach_audio(sink);
        }
        if let (true, Some(snap)) = (restore, &cfg.restore) {
            cpu.load_state(snap)?;
        }
        let cpu_halted = cpu.halted;
        let rev = cfg.symbols.iter().map(|(k, v)| (*v, k.clone())).collect();
        let mut m = Machine {
            cpu,
            breakpoints: cfg.breakpoints.iter().copied().collect(),
            rev,
            state: match cpu_halted {
                Some(c) => RunState::Halted(c),
                None => RunState::Paused,
            },
            why: String::new(),
            code_bytes: Vec::new(),
            code: Arc::new(Vec::new()),
            view: (LOAD_ADDR, 256),
            max_steps: cfg.max_steps,
            wake,
            fb_cache: None,
            epoch: 0,
            note: String::new(),
            note_seq: 0,
        };
        m.refresh_code(cfg.code_len);
        Ok(m)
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

    fn load(&mut self, path: &str, code_len: usize) {
        let r = std::fs::read(path).map_err(|e| e.to_string()).and_then(|b| self.cpu.load_state(&b));
        match r {
            Ok(()) => {
                self.state = match self.cpu.halted {
                    Some(c) => RunState::Halted(c),
                    None => RunState::Paused,
                };
                self.why = format!("restored from {path}");
                self.refresh_code(code_len);
                self.set_note(format!("snapshot restored from {path}"));
            }
            Err(e) => self.set_note(format!("{path}: {e}")),
        }
    }

    fn describe(&self, a: u64) -> String {
        match self.rev.get(&a) {
            Some(n) => format!("{a:#x} <{n}>"),
            None => format!("{a:#x}"),
        }
    }

    /// Re-disassemble the program region if its bytes changed (self-modifying code).
    fn refresh_code(&mut self, code_len: usize) {
        let start = LOAD_ADDR as usize;
        let end = (start + code_len).min(self.cpu.mem().len());
        let bytes = &self.cpu.mem()[start.min(end)..end];
        if bytes == self.code_bytes.as_slice() && !self.code.is_empty() {
            return;
        }
        let mut rows = Vec::new();
        for l in disassemble(bytes, LOAD_ADDR, Some(&self.rev)) {
            if let Some(name) = self.rev.get(&l.addr) {
                rows.push(Row { addr: l.addr, text: format!("{name}:"), label: true });
            }
            rows.push(Row { addr: l.addr, text: l.text, label: false });
        }
        self.code_bytes = bytes.to_vec();
        self.code = Arc::new(rows);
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
        let mem = self.cpu.mem();
        let start = (self.view.0 as usize).min(mem.len());
        let end = start.saturating_add(self.view.1).min(mem.len());
        Snapshot {
            regs: self.cpu.regs,
            pc: self.cpu.pc,
            flags: self.cpu.flags,
            steps: self.cpu.steps,
            state: self.state.clone(),
            why: self.why.clone(),
            breakpoints: self.breakpoints.iter().copied().collect(),
            code: self.code.clone(),
            mem_addr: start as u64,
            mem: mem[start..end].to_vec(),
            fb,
            epoch: self.epoch,
            note: self.note.clone(),
            note_seq: self.note_seq,
        }
    }

    /// Execute one step. Returns true if the machine can no longer run.
    fn step_once(&mut self) -> bool {
        if let Some(m) = self.max_steps {
            if self.cpu.steps >= m {
                self.state = RunState::Paused;
                self.why = format!("step limit reached at {}", self.describe(self.cpu.pc));
                return true;
            }
        }
        match self.cpu.step() {
            Ok(Step::Halted(c)) => {
                self.state = RunState::Halted(c);
                self.why = format!("program halted (exit code {c}) after {} steps", self.cpu.steps);
                true
            }
            Ok(_) => false,
            Err(f) => {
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
        cfg: Config,
        rx: Receiver<Cmd>,
        snap: Arc<Mutex<Snapshot>>,
        kbd: Arc<Mutex<Sender<u8>>>,
        out: Arc<Mutex<Vec<u8>>>,
    ) {
        if cfg.autorun {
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
                    Cmd::View { addr, len } => self.view = (addr, len),
                    Cmd::Break(a, on) => {
                        if on {
                            self.breakpoints.insert(a);
                        } else {
                            self.breakpoints.remove(&a);
                        }
                    }
                    Cmd::Pause => {
                        if self.state == RunState::Running {
                            self.state = RunState::Paused;
                            self.why = "paused".into();
                        }
                    }
                    Cmd::Run => {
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
                        self.load(&path, cfg.code_len);
                        skip_break = true;
                    }
                    Cmd::Reset => {
                        // a fresh keyboard channel; the old reader thread ends when its sender drops
                        let (tx, krx) = channel();
                        *lock(&kbd) = tx;
                        lock(&out).clear();
                        match Machine::new(&cfg, krx, out.clone(), self.wake.clone(), false) {
                            Ok(mut m) => {
                                m.view = self.view;
                                m.breakpoints = std::mem::take(&mut self.breakpoints);
                                m.epoch = self.epoch + 1;
                                m.note_seq = self.note_seq;
                                *self = m;
                                skip_break = true;
                            }
                            Err(e) => self.why = e,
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
            self.refresh_code(cfg.code_len);
            *lock(&snap) = self.snapshot();
        }
    }
}

fn fault_text(f: &Fault, at: &str) -> String {
    format!("fault at pc={at}: {f}")
}

// ------------------------------------------------------------------ console emulation

/// A very small terminal: printable text, `\n`, `\r`, backspace and tab. No escape sequences.
pub struct Console {
    lines: Vec<Vec<char>>,
    col: usize,
    pending: Vec<u8>,
}

const SCROLLBACK: usize = 5000;

impl Console {
    pub fn new() -> Console {
        Console { lines: vec![Vec::new()], col: 0, pending: Vec::new() }
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        let data = std::mem::take(&mut self.pending);
        let mut rest = &data[..];
        while !rest.is_empty() {
            match std::str::from_utf8(rest) {
                Ok(s) => {
                    s.chars().for_each(|c| self.put(c));
                    break;
                }
                Err(e) => {
                    let (good, bad) = rest.split_at(e.valid_up_to());
                    std::str::from_utf8(good).unwrap_or("").chars().for_each(|c| self.put(c));
                    match e.error_len() {
                        Some(n) => {
                            self.put('\u{fffd}');
                            rest = &bad[n..];
                        }
                        None => {
                            // an incomplete sequence at the end: wait for the rest
                            self.pending = bad.to_vec();
                            break;
                        }
                    }
                }
            }
        }
    }

    fn put(&mut self, c: char) {
        match c {
            '\n' => {
                self.lines.push(Vec::new());
                self.col = 0;
                if self.lines.len() > SCROLLBACK {
                    self.lines.remove(0);
                }
            }
            '\r' => self.col = 0,
            '\u{8}' | '\u{7f}' => self.col = self.col.saturating_sub(1),
            '\t' => self.col = (self.col / 8 + 1) * 8,
            c if c.is_control() => {}
            c => {
                let line = self.lines.last_mut().unwrap();
                while line.len() < self.col {
                    line.push(' ');
                }
                if self.col < line.len() {
                    line[self.col] = c;
                } else {
                    line.push(c);
                }
                self.col += 1;
            }
        }
    }

    pub fn clear(&mut self) {
        *self = Console::new();
    }

    /// The last `height` visual rows at `width` columns, plus the cursor's (row, col).
    pub fn view(&self, width: usize, height: usize) -> (Vec<String>, (usize, usize)) {
        let width = width.max(1);
        let mut rows: Vec<String> = Vec::new();
        let mut cursor = (0, 0);
        // walk backwards until enough rows are collected
        let mut tail: Vec<Vec<String>> = Vec::new();
        let mut total = 0;
        for (i, line) in self.lines.iter().enumerate().rev() {
            let is_last = i + 1 == self.lines.len();
            let cells = if is_last { line.len().max(self.col + 1) } else { line.len().max(1) };
            let n = cells.div_ceil(width);
            let mut chunks = Vec::with_capacity(n);
            for r in 0..n {
                let s: String = line.iter().skip(r * width).take(width).collect();
                chunks.push(s);
            }
            total += n;
            tail.push(chunks);
            if total >= height {
                break;
            }
        }
        for chunks in tail.into_iter().rev() {
            rows.extend(chunks);
        }
        let skip = rows.len().saturating_sub(height);
        rows.drain(..skip);
        if !rows.is_empty() {
            // the cursor is on the last line, `col` cells in
            let last_rows = (self.col / width) + 1;
            let r = rows.len().saturating_sub(last_rows) + self.col / width;
            cursor = (r.min(rows.len() - 1), self.col % width);
        }
        (rows, cursor)
    }
}

impl Default for Console {
    fn default() -> Self {
        Console::new()
    }
}

// ------------------------------------------------------------------ keys

/// The bytes a key press sends to the guest keyboard.
pub fn key_bytes(k: &KeyEvent) -> Vec<u8> {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    match k.code {
        KeyCode::Char(c) if ctrl && c.is_ascii_alphabetic() => vec![(c.to_ascii_uppercase() as u8) & 0x1f],
        KeyCode::Char(c) => c.to_string().into_bytes(),
        KeyCode::Enter => vec![b'\n'],
        KeyCode::Backspace => vec![0x7f],
        KeyCode::Esc => vec![0x1b],
        _ => Vec::new(),
    }
}

// ------------------------------------------------------------------ app

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Focus {
    Console,
    Debug,
}

/// What the lower right (or the whole) display shows.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum View {
    Memory,
    Screen,
    /// The screen alone, using the whole window.
    Full,
}

pub struct App {
    pub view: View,
    fb_seen: bool,
    snapshot_path: String,
    pub backend: Backend,
    pub symbols: BTreeMap<String, u64>,
    pub ram: u64,
    pub console: Console,
    pub focus: Focus,
    pub snap: Snapshot,
    prev_regs: [u64; 16],
    pub mem_addr: u64,
    mem_rows: usize,
    mem_bpr: usize,
    sent_view: (u64, usize),
    pub input: Option<String>,
    pub msg: String,
    pub quit: bool,
}

impl App {
    pub fn new(cfg: Config) -> Result<App, String> {
        let symbols = cfg.symbols.clone();
        let ram = cfg.ram as u64;
        let snapshot_path = cfg.snapshot_path.clone();
        let backend = Backend::spawn(cfg)?;
        let snap = lock(&backend.snap).clone();
        Ok(App {
            view: View::Memory,
            fb_seen: false,
            snapshot_path,
            backend,
            symbols,
            ram,
            console: Console::new(),
            focus: Focus::Debug,
            prev_regs: snap.regs,
            snap,
            mem_addr: LOAD_ADDR,
            mem_rows: 8,
            mem_bpr: 16,
            sent_view: (u64::MAX, 0),
            input: None,
            msg: String::new(),
            quit: false,
        })
    }

    fn send(&self, c: Cmd) {
        self.backend.send(c);
    }

    fn cycle_view(&mut self) {
        self.view = match self.view {
            View::Memory => View::Screen,
            View::Screen => View::Full,
            View::Full => View::Memory,
        };
    }

    /// Pull in console output and the latest machine state.
    pub fn refresh(&mut self) {
        let bytes = std::mem::take(&mut *lock(&self.backend.out));
        if !bytes.is_empty() {
            self.console.feed(&bytes);
        }
        let new = lock(&self.backend.snap).clone();
        if new.epoch != self.snap.epoch {
            self.console.clear(); // the machine was reset
            let bytes = std::mem::take(&mut *lock(&self.backend.out));
            self.console.feed(&bytes);
        }
        if new.note_seq != self.snap.note_seq {
            self.msg = new.note.clone();
        }
        if new.fb.is_some() && !self.fb_seen {
            // the guest just turned its display on: show it
            self.fb_seen = true;
            if self.view == View::Memory {
                self.view = View::Screen;
            }
        }
        if new.state == RunState::Running {
            self.prev_regs = new.regs;
        } else if new.steps != self.snap.steps {
            self.prev_regs = self.snap.regs;
        }
        self.snap = new;
        let want = (self.mem_addr, self.mem_rows * self.mem_bpr);
        if want != self.sent_view {
            self.sent_view = want;
            self.send(Cmd::View { addr: want.0, len: want.1 });
        }
    }

    pub fn on_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if ctrl && matches!(k.code, KeyCode::Char('c') | KeyCode::Char('q')) {
            self.quit = true;
            return;
        }
        if let Some(buf) = self.input.as_mut() {
            match k.code {
                KeyCode::Esc => self.input = None,
                KeyCode::Enter => {
                    let line = std::mem::take(buf);
                    self.input = None;
                    self.command(&line);
                }
                KeyCode::Backspace => {
                    buf.pop();
                }
                KeyCode::Char(c) if !ctrl => buf.push(c),
                _ => {}
            }
            return;
        }
        self.msg.clear();
        // function keys work from either pane
        match k.code {
            KeyCode::F(5) => return self.send(Cmd::Run),
            KeyCode::F(6) => return self.send(Cmd::Pause),
            KeyCode::F(8) => return self.cycle_view(),
            KeyCode::F(9) => return self.send(Cmd::Reset),
            KeyCode::F(10) => return self.send(Cmd::Step(1)),
            KeyCode::Tab => {
                self.focus = if self.focus == Focus::Console { Focus::Debug } else { Focus::Console };
                return;
            }
            _ => {}
        }
        match self.focus {
            Focus::Console => {
                let bytes = key_bytes(&k);
                let tx = lock(&self.backend.kbd);
                for b in bytes {
                    let _ = tx.send(b);
                }
            }
            Focus::Debug => self.debug_key(k),
        }
    }

    fn debug_key(&mut self, k: KeyEvent) {
        let page = (self.mem_rows * self.mem_bpr) as u64;
        let row = self.mem_bpr as u64;
        let max = self.ram.saturating_sub(1);
        match k.code {
            KeyCode::Char('s') => self.send(Cmd::Step(1)),
            KeyCode::Char('S') => self.send(Cmd::Step(10)),
            KeyCode::Char('c') => self.send(Cmd::Run),
            KeyCode::Char('p') => self.send(Cmd::Pause),
            KeyCode::Char('r') => self.send(Cmd::Reset),
            KeyCode::Char('f') => self.cycle_view(),
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('b') => {
                let pc = self.snap.pc;
                let on = !self.snap.breakpoints.contains(&pc);
                self.send(Cmd::Break(pc, on));
            }
            KeyCode::Char(':') => self.input = Some(String::new()),
            KeyCode::Up => self.mem_addr = self.mem_addr.saturating_sub(row),
            KeyCode::Down => self.mem_addr = (self.mem_addr + row).min(max),
            KeyCode::PageUp => self.mem_addr = self.mem_addr.saturating_sub(page),
            KeyCode::PageDown => self.mem_addr = (self.mem_addr + page).min(max),
            KeyCode::Home => self.mem_addr = 0,
            _ => {}
        }
    }

    /// A `:` command line.
    pub fn command(&mut self, line: &str) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let Some(cmd) = parts.first() else { return };
        let arg = parts.get(1).copied();
        let loc = |a: Option<&str>| match a {
            Some(s) => resolve_location(&self.symbols, s),
            None => Err("needs a location".to_string()),
        };
        self.msg = match *cmd {
            "q" | "quit" => {
                self.quit = true;
                String::new()
            }
            "b" | "break" | "d" | "delete" => match loc(arg) {
                Ok(a) => {
                    let on = matches!(*cmd, "b" | "break");
                    self.send(Cmd::Break(a, on));
                    format!("breakpoint {} at {a:#x}", if on { "set" } else { "removed" })
                }
                Err(e) => e,
            },
            "x" | "mem" => match loc(arg) {
                Ok(a) => {
                    self.mem_addr = a.min(self.ram.saturating_sub(1));
                    String::new()
                }
                Err(e) => e,
            },
            "s" | "step" => {
                let n = arg.and_then(|v| v.parse().ok()).unwrap_or(1);
                self.send(Cmd::Step(n));
                String::new()
            }
            "c" | "continue" | "run" => {
                self.send(Cmd::Run);
                String::new()
            }
            "reset" => {
                self.send(Cmd::Reset);
                String::new()
            }
            "save" | "load" => {
                let path = arg.map_or_else(|| self.snapshot_path.clone(), String::from);
                self.send(if *cmd == "save" { Cmd::Save(path) } else { Cmd::Load(path) });
                String::new()
            }
            other => format!("unknown command '{other}' (break, delete, x, step, continue, reset, save, load, quit)"),
        };
    }

    fn describe(&self, a: u64) -> String {
        match self.symbols.iter().find(|(_, v)| **v == a) {
            Some((n, _)) => format!("{a:#010x} <{n}>"),
            None => format!("{a:#010x}"),
        }
    }
}

fn flags_str(f: u64) -> String {
    [(FLAG_Z, 'Z'), (FLAG_N, 'N'), (FLAG_C, 'C'), (FLAG_V, 'V'), (FLAG_IE, 'I')]
        .iter()
        .map(|&(bit, ch)| if f & bit != 0 { ch } else { '-' })
        .collect()
}

fn border(focused: bool) -> Style {
    Style::new().fg(if focused { Color::Cyan } else { Color::DarkGray })
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let [main, status, hint] =
        Layout::vertical([Constraint::Min(4), Constraint::Length(1), Constraint::Length(1)]).areas(f.area());
    let [top, bottom] = Layout::vertical([Constraint::Percentage(55), Constraint::Percentage(45)]).areas(main);
    let [console, regs] = Layout::horizontal([Constraint::Min(20), Constraint::Length(46)]).areas(top);
    let [dis, mem] = Layout::horizontal([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(bottom);

    if app.view == View::Full {
        draw_screen(f, app, main);
    } else {
        draw_console(f, app, console);
        draw_regs(f, app, regs);
        draw_disasm(f, app, dis);
        if app.view == View::Screen {
            draw_screen(f, app, mem);
        } else {
            draw_memory(f, app, mem);
        }
    }

    // status line
    let (label, color) = match &app.snap.state {
        RunState::Paused => ("PAUSED".to_string(), Color::Yellow),
        RunState::Running => ("RUNNING".to_string(), Color::Green),
        RunState::Halted(c) => (format!("HALTED({c})"), Color::Cyan),
        RunState::Faulted => ("FAULT".to_string(), Color::Red),
    };
    let detail = if !app.msg.is_empty() { app.msg.clone() } else { app.snap.why.clone() };
    let line = Line::from(vec![
        Span::styled(format!(" {label} "), Style::new().fg(Color::Black).bg(color)),
        Span::raw(format!(" {detail}")),
    ]);
    f.render_widget(Paragraph::new(line), status);

    // hint / command line
    let hint_line = if let Some(buf) = &app.input {
        Line::from(vec![Span::styled(":", Style::new().fg(Color::Cyan)), Span::raw(buf.clone()), Span::styled(" ", Style::new().add_modifier(Modifier::REVERSED))])
    } else if app.focus == Focus::Console {
        Line::styled(" CONSOLE: keys go to the guest  Tab debugger  F5 run  F6 pause  F8 screen  F9 reset  F10 step  Ctrl-C quit", Style::new().fg(Color::DarkGray))
    } else {
        Line::styled(" DEBUG: s step  S step 10  c run  p pause  b break  r reset  f screen  : cmd (save/load)  Tab console  q quit", Style::new().fg(Color::DarkGray))
    };
    f.render_widget(Paragraph::new(hint_line), hint);
}

fn draw_console(f: &mut Frame, app: &App, area: Rect) {
    let focused = app.focus == Focus::Console;
    let block = Block::bordered().title(" Console ").border_style(border(focused));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let (rows, (cr, cc)) = app.console.view(inner.width as usize, inner.height as usize);
    let lines: Vec<Line> = rows
        .iter()
        .enumerate()
        .map(|(i, s)| {
            if focused && i == cr {
                let chars: Vec<char> = s.chars().collect();
                let before: String = chars.iter().take(cc).collect();
                let at = chars.get(cc).copied().unwrap_or(' ');
                let after: String = chars.iter().skip(cc + 1).collect();
                Line::from(vec![Span::raw(before), Span::styled(at.to_string(), Style::new().add_modifier(Modifier::REVERSED)), Span::raw(after)])
            } else {
                Line::raw(s.clone())
            }
        })
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
}

fn draw_regs(f: &mut Frame, app: &App, area: Rect) {
    let s = &app.snap;
    let block = Block::bordered().title(" Registers ").border_style(border(app.focus == Focus::Debug));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let reg = |i: usize| {
        let changed = s.regs[i] != app.prev_regs[i];
        let style = if changed { Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD) } else { Style::new() };
        vec![Span::raw(format!("{:>3} ", reg_name(i as u8))), Span::styled(format!("{:016x}", s.regs[i]), style)]
    };
    let mut lines = Vec::new();
    for i in 0..8 {
        let mut l = reg(i);
        l.push(Span::raw("  "));
        l.extend(reg(i + 8));
        lines.push(Line::from(l));
    }
    lines.push(Line::raw(""));
    lines.push(Line::from(vec![Span::styled("pc ", Style::new().fg(Color::Cyan)), Span::raw(app.describe(s.pc))]));
    lines.push(Line::raw(format!("flags {}   steps {}", flags_str(s.flags), s.steps)));
    f.render_widget(Paragraph::new(lines), inner);
}

fn draw_disasm(f: &mut Frame, app: &App, area: Rect) {
    let s = &app.snap;
    let block = Block::bordered().title(" Disassembly ").border_style(border(app.focus == Focus::Debug));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let h = inner.height as usize;
    if h == 0 {
        return;
    }
    let cur = s.code.iter().position(|r| !r.label && r.addr == s.pc);
    let start = match cur {
        Some(i) => i.saturating_sub(h / 3).min(s.code.len().saturating_sub(h)),
        None => 0,
    };
    let pc_style = if s.state == RunState::Faulted { Color::Red } else { Color::Green };
    let lines: Vec<Line> = s
        .code
        .iter()
        .skip(start)
        .take(h)
        .map(|r| {
            if r.label {
                return Line::styled(format!("          {}", r.text), Style::new().fg(Color::Yellow));
            }
            let at_pc = r.addr == s.pc;
            let bp = s.breakpoints.contains(&r.addr);
            let gutter = format!("{}{}", if bp { '\u{25cf}' } else { ' ' }, if at_pc { '\u{25b6}' } else { ' ' });
            let style = if at_pc { Style::new().fg(pc_style).add_modifier(Modifier::BOLD) } else { Style::new() };
            Line::from(vec![
                Span::styled(gutter, Style::new().fg(Color::Red)),
                Span::styled(format!("{:08x}  {}", r.addr, r.text), style),
            ])
        })
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
}

/// Draw the framebuffer with half-block characters: each cell is two pixels, the upper one as
/// the foreground of a `\u{2580}` and the lower one as its background. A frame bigger than the
/// pane is shown at a whole-number reduction (nearest pixel), smaller ones at 1:1.
fn draw_screen(f: &mut Frame, app: &App, area: Rect) {
    let focused = app.focus == Focus::Debug;
    let title = match &app.snap.fb {
        Some(fb) => format!(" Screen {}x{} ", fb.width, fb.height),
        None => " Screen ".to_string(),
    };
    let block = Block::bordered().title(title).border_style(border(focused));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let Some(fb) = &app.snap.fb else {
        let msg = "the guest has not enabled the framebuffer (FB_BASE, FB_WIDTH, FB_HEIGHT, FB_CTRL)";
        f.render_widget(Paragraph::new(msg).style(Style::new().fg(Color::DarkGray)).wrap(ratatui::widgets::Wrap { trim: true }), inner);
        return;
    };
    let (cols, rows) = (inner.width as usize, inner.height as usize * 2);
    let scale = fb.width.div_ceil(cols).max(fb.height.div_ceil(rows)).max(1);
    let (w, h) = (fb.width.div_ceil(scale), fb.height.div_ceil(scale));
    let cells_h = h.div_ceil(2);
    let (x0, y0) = ((cols - w.min(cols)) / 2, (inner.height as usize - cells_h.min(inner.height as usize)) / 2);
    let lines: Vec<Line> = (0..cells_h)
        .map(|cy| {
            let spans: Vec<Span> = (0..w)
                .map(|cx| {
                    let (tr, tg, tb) = fb.rgb(cx * scale, 2 * cy * scale);
                    let (br, bg, bb) = if 2 * cy + 1 < h { fb.rgb(cx * scale, (2 * cy + 1) * scale) } else { (0, 0, 0) };
                    Span::styled("\u{2580}", Style::new().fg(Color::Rgb(tr, tg, tb)).bg(Color::Rgb(br, bg, bb)))
                })
                .collect();
            Line::from(spans)
        })
        .collect();
    let area = Rect::new(inner.x + x0 as u16, inner.y + y0 as u16, w.min(cols) as u16, cells_h.min(inner.height as usize) as u16);
    f.render_widget(Paragraph::new(lines), area);
}

fn draw_memory(f: &mut Frame, app: &mut App, area: Rect) {
    let title = format!(" Memory @ {:#x} ", app.mem_addr);
    let block = Block::bordered().title(title).border_style(border(app.focus == Focus::Debug));
    let inner = block.inner(area);
    f.render_widget(block, area);
    app.mem_bpr = if inner.width as usize >= 12 + 4 * 16 { 16 } else { 8 };
    app.mem_rows = (inner.height as usize).max(1);
    let s = &app.snap;
    // the snapshot may lag the requested address by a frame; draw what it actually holds
    let lines: Vec<Line> = s
        .mem
        .chunks(app.mem_bpr)
        .take(inner.height as usize)
        .enumerate()
        .map(|(i, chunk)| {
            let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02x}")).collect();
            let text: String = chunk.iter().map(|&b| if (0x20..0x7f).contains(&b) { b as char } else { '.' }).collect();
            let width = app.mem_bpr * 3 - 1;
            Line::raw(format!("{:08x}  {:<width$}  {}", s.mem_addr as usize + i * app.mem_bpr, hex.join(" "), text))
        })
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
}

/// Run the full-screen interface until the user quits. Returns the guest's exit code if it
/// halted, otherwise 0.
pub fn run(cfg: Config) -> Result<i32, String> {
    let mut app = App::new(cfg)?;
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app);
    ratatui::restore();
    result.map_err(|e| e.to_string())?;
    Ok(match app.snap.state {
        RunState::Halted(c) => c,
        _ => 0,
    })
}

fn event_loop(terminal: &mut ratatui::DefaultTerminal, app: &mut App) -> io::Result<()> {
    while !app.quit {
        app.refresh();
        terminal.draw(|f| draw(f, app))?;
        if event::poll(Duration::from_millis(30))? {
            // drain everything queued so held keys don't lag behind the screen
            loop {
                if let Event::Key(k) = event::read()? {
                    if k.kind != KeyEventKind::Release {
                        app.on_key(k);
                    }
                }
                if app.quit || !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::asm::assemble;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn cfg(src: &str) -> Config {
        let a = assemble(src).unwrap();
        Config {
            code_len: (a.text_end - LOAD_ADDR) as usize,
            image: a.image,
            symbols: a.symbols,
            ram: 1 << 16,
            breakpoints: vec![],
            max_steps: None,
            autorun: false,
            restore: None,
            snapshot_path: "unused.vcs".to_string(),
            disk: None,
            audio: Default::default(),
        }
    }

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }

    fn render(app: &mut App, w: u16, h: u16) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| draw(f, app)).unwrap();
        let buf = t.backend().buffer();
        (0..h).map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>()).collect()
    }

    fn wait_for(app: &mut App, what: &str, f: impl Fn(&App) -> bool) {
        let t = Instant::now();
        while !f(app) {
            assert!(t.elapsed() < Duration::from_secs(5), "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
            app.refresh();
        }
    }

    fn rows(app: &App) -> Vec<String> {
        app.console.view(80, 24).0
    }

    #[test]
    fn console_handles_control_characters() {
        let mut c = Console::new();
        c.feed(b"abc\rX\n12\x083\n");
        let (rows, _) = c.view(10, 10);
        assert_eq!(rows[0], "Xbc");
        assert_eq!(rows[1], "13");
        // utf-8 split across two writes
        let mut c = Console::new();
        let bytes = "é".as_bytes();
        c.feed(&bytes[..1]);
        c.feed(&bytes[1..]);
        assert_eq!(c.view(10, 2).0[0], "é");
    }

    #[test]
    fn console_wraps_and_scrolls_to_the_end() {
        let mut c = Console::new();
        c.feed(b"0123456789ABCDEF\nlast");
        let (rows, cur) = c.view(10, 3);
        assert_eq!(rows, vec!["0123456789", "ABCDEF", "last"]);
        assert_eq!(cur, (2, 4));
        let (rows, _) = c.view(10, 2);
        assert_eq!(rows, vec!["ABCDEF", "last"]);
    }

    #[test]
    fn keys_map_to_guest_bytes() {
        let k = |code, m| KeyEvent::new(code, m);
        assert_eq!(key_bytes(&k(KeyCode::Char('a'), KeyModifiers::NONE)), b"a");
        assert_eq!(key_bytes(&k(KeyCode::Char('d'), KeyModifiers::CONTROL)), vec![4]);
        assert_eq!(key_bytes(&k(KeyCode::Enter, KeyModifiers::NONE)), b"\n");
        assert_eq!(key_bytes(&k(KeyCode::Backspace, KeyModifiers::NONE)), vec![0x7f]);
        assert!(key_bytes(&k(KeyCode::Up, KeyModifiers::NONE)).is_empty());
    }

    #[test]
    fn runs_a_program_to_completion_and_resets() {
        let src = "li r1, 'h'\n st8 [r0 + CON_OUT], r1\n li r1, 'i'\n st8 [r0 + CON_OUT], r1\n li r1, 7\n st8 [r0 + SYS_EXIT], r1\n";
        let mut app = App::new(cfg(src)).unwrap();
        assert_eq!(app.snap.state, RunState::Paused);
        assert_eq!(app.snap.steps, 0);
        app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        wait_for(&mut app, "halt", |a| matches!(a.snap.state, RunState::Halted(7)));
        assert_eq!(rows(&app)[0], "hi");
        app.on_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        wait_for(&mut app, "reset", |a| a.snap.state == RunState::Paused && a.snap.steps == 0);
        assert_eq!(rows(&app)[0], "");
    }

    #[test]
    fn single_step_and_breakpoints() {
        let src = "start: li r1, 1\n li r2, 2\n here: li r3, 3\n halt\n";
        let mut app = App::new(cfg(src)).unwrap();
        app.on_key(KeyEvent::new(KeyCode::Char('s'), KeyModifiers::NONE));
        wait_for(&mut app, "step", |a| a.snap.steps == 1);
        assert_eq!(app.snap.regs[1], 1);
        app.command("break here");
        app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        wait_for(&mut app, "breakpoint", |a| a.snap.why.starts_with("breakpoint"));
        assert_eq!(app.snap.state, RunState::Paused);
        assert_eq!(app.snap.regs[2], 2);
        assert_eq!(app.snap.regs[3], 0);
        // continuing from a breakpoint moves past it
        app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        wait_for(&mut app, "halt", |a| matches!(a.snap.state, RunState::Halted(_)));
        assert_eq!(app.snap.regs[3], 3);
    }

    #[test]
    fn faults_are_reported() {
        let mut app = App::new(cfg("li r1, 1\n li r2, 0\n divu r1, r2\n halt\n")).unwrap();
        app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        wait_for(&mut app, "fault", |a| a.snap.state == RunState::Faulted);
        assert!(app.snap.why.contains("fault"), "{}", app.snap.why);
    }

    #[test]
    fn typed_keys_reach_the_guest() {
        // echo a key back, then exit
        let src = "wait: ld8 r1, [r0 + KBD_STATUS]\n andi r1, KBD_READY\n beq wait\n ld8 r2, [r0 + KBD_DATA]\n st8 [r0 + CON_OUT], r2\n halt\n";
        let mut app = App::new(cfg(src)).unwrap();
        app.on_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        assert_eq!(app.focus, Focus::Console);
        app.on_key(KeyEvent::new(KeyCode::F(5), KeyModifiers::NONE));
        app.on_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::NONE));
        wait_for(&mut app, "echo", |a| matches!(a.snap.state, RunState::Halted(_)));
        assert_eq!(rows(&app)[0], "z");
    }

    #[test]
    fn commands_validate_input() {
        let mut app = App::new(cfg("halt\n")).unwrap();
        app.command("break nowhere");
        assert!(app.msg.contains("unknown location"), "{}", app.msg);
        app.command("x 0x200");
        assert_eq!(app.mem_addr, 0x200);
        app.command("frobnicate");
        assert!(app.msg.contains("unknown command"));
        app.command("quit");
        assert!(app.quit);
    }

    #[test]
    fn draws_at_any_size_without_panicking() {
        let mut app = App::new(cfg("start: li r1, 1\n loop: addi r1, 1\n jmp loop\n")).unwrap();
        for (w, h) in [(120, 40), (80, 24), (40, 12), (20, 6), (10, 3), (1, 1), (200, 5)] {
            let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
            for focus in [Focus::Debug, Focus::Console] {
                app.focus = focus;
                app.refresh();
                t.draw(|f| draw(f, &mut app)).unwrap();
            }
        }
        let mut t = Terminal::new(TestBackend::new(100, 30)).unwrap();
        t.draw(|f| draw(f, &mut app)).unwrap();
        let text: String = t.backend().buffer().content().iter().map(|c| c.symbol()).collect();
        for want in ["Console", "Registers", "Disassembly", "Memory", "PAUSED", "addi r1"] {
            assert!(text.contains(want), "missing {want:?}");
        }
    }

    #[test]
    fn oversized_programs_are_rejected() {
        let mut c = cfg("halt\n");
        c.ram = 512;
        c.image = vec![0; 1000];
        assert!(App::new(c).is_err());
    }

    #[test]
    fn running_is_visible_while_the_guest_sleeps_in_wfi() {
        let src = "li r1, h\n st64 [r0 + VEC_KBD], r1\n li r1, KBD_IRQ_EN\n st64 [r0 + KBD_CTRL], r1\n ei\n idle: wfi\n jmp idle\n h: ld8 r2, [r0 + KBD_DATA]\n st8 [r0 + SYS_EXIT], r2\n";
        let mut app = App::new(cfg(src)).unwrap();
        app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE));
        wait_for(&mut app, "running", |a| a.snap.state == RunState::Running);
        std::thread::sleep(Duration::from_millis(100));
        app.refresh();
        assert_eq!(app.snap.state, RunState::Running);
        // a key wakes it: the handler exits with that key as the code
        app.on_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
        app.on_key(KeyEvent::new(KeyCode::Char('A'), KeyModifiers::NONE));
        wait_for(&mut app, "exit", |a| a.snap.state == RunState::Halted(65));
    }

    #[test]
    fn a_sleeping_guest_can_still_be_paused_stepped_and_reset() {
        // wakes only on a key: before the wake flag, none of these commands got through
        let src = "li r1, h\n st64 [r0 + VEC_KBD], r1\n li r1, KBD_IRQ_EN\n st64 [r0 + KBD_CTRL], r1\n ei\n idle: wfi\n jmp idle\n h: ld8 r2, [r0 + KBD_DATA]\n iret\n";
        let mut app = App::new(cfg(src)).unwrap();
        app.on_key(key('c'));
        wait_for(&mut app, "running", |a| a.snap.state == RunState::Running);
        std::thread::sleep(Duration::from_millis(100)); // now parked in wfi
        app.on_key(key('p'));
        wait_for(&mut app, "pause", |a| a.snap.state == RunState::Paused);
        app.on_key(key('r'));
        wait_for(&mut app, "reset", |a| a.snap.steps == 0);
        app.on_key(key('c'));
        wait_for(&mut app, "running again", |a| a.snap.state == RunState::Running);
        std::thread::sleep(Duration::from_millis(100));
        app.on_key(key('p'));
        wait_for(&mut app, "pause again", |a| a.snap.state == RunState::Paused);
    }

    #[test]
    fn the_disk_is_attached_and_survives_a_reset() {
        // each run bumps the first byte of sector 0 and exits with the new value
        let src = "li r1, 0x3000\n li r2, DISK_READ\n st64 [r1 + DISK_D_OP], r2\n st64 [r1 + DISK_D_SECTOR], r0\n li r2, 0x4000\n st64 [r1 + DISK_D_ADDR], r2\n li r3, 1\n st64 [r1 + DISK_D_COUNT], r3\n st64 [r0 + DISK_CMD], r1\n ld8 r4, [r2]\n addi r4, 1\n st8 [r2], r4\n li r5, DISK_WRITE\n st64 [r1 + DISK_D_OP], r5\n st64 [r0 + DISK_CMD], r1\n st8 [r0 + SYS_EXIT], r4\n";
        let path = std::env::temp_dir().join(format!("vcomp-tui-disk-{}.img", std::process::id()));
        std::fs::write(&path, [0u8; 1024]).unwrap();
        let mut c = cfg(src);
        c.disk = Some(path.to_str().unwrap().to_string());
        let mut app = App::new(c).unwrap();
        app.on_key(key('c'));
        wait_for(&mut app, "first run", |a| a.snap.state == RunState::Halted(1));
        app.on_key(key('r')); // reset builds a new machine; the disk keeps what was written
        wait_for(&mut app, "reset", |a| a.snap.steps == 0);
        app.on_key(key('c'));
        wait_for(&mut app, "second run", |a| a.snap.state == RunState::Halted(2));
        let on_disk = std::fs::read(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!((on_disk[0], on_disk.len()), (2, 1024));
    }

    #[test]
    fn the_monitor_takes_typed_commands_in_the_tui() {
        let a = crate::asm::assemble_file(concat!(env!("CARGO_MANIFEST_DIR"), "/examples/monitor.asm")).unwrap();
        let mut c = cfg("halt\n");
        c.code_len = (a.text_end - LOAD_ADDR) as usize;
        c.image = a.image;
        c.symbols = a.symbols;
        let mut app = App::new(c).unwrap();
        app.on_key(key('c'));
        wait_for(&mut app, "the prompt", |a| rows(a).join("\n").trim_end().ends_with('>'));
        app.on_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE)); // keys now go to the guest
        for ch in "info".chars() {
            app.on_key(key(ch));
        }
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        wait_for(&mut app, "info output", |a| rows(a).join("\n").matches("ram:").count() == 2);
        assert_eq!(app.snap.state, RunState::Running, "it is waiting at the prompt, not halted");
    }

    const FB_APP: &str = "li r1, 0x2000\n st64 [r0 + FB_BASE], r1\n li r1, 4\n st64 [r0 + FB_WIDTH], r1\n li r1, 2\n st64 [r0 + FB_HEIGHT], r1\n li r2, 0xff0000\n st32 [r0 + 0x2000], r2\n li r2, 0x0000ff\n st32 [r0 + 0x2004], r2\n li r2, 0x00ff00\n st32 [r0 + 0x2010], r2\n li r1, FB_ENABLE\n st64 [r0 + FB_CTRL], r1\n halt\n";

    #[test]
    fn framebuffer_shows_as_half_blocks_and_switches_in_automatically() {
        let mut app = App::new(cfg(FB_APP)).unwrap();
        assert_eq!(app.view, View::Memory);
        app.on_key(key('c'));
        wait_for(&mut app, "halt", |a| matches!(a.snap.state, RunState::Halted(_)));
        assert_eq!(app.view, View::Screen, "turning the display on reveals it");
        let mut t = Terminal::new(TestBackend::new(110, 30)).unwrap();
        t.draw(|f| draw(f, &mut app)).unwrap();
        let text: String = t.backend().buffer().content().iter().map(|c| c.symbol()).collect();
        assert!(text.contains("Screen 4x2"), "{text}");
        // find the screen's cells: (red over green) at the left, blue next to it
        let cells: Vec<_> = t.backend().buffer().content().iter().filter(|c| c.symbol() == "\u{2580}").collect();
        assert_eq!(cells.len(), 4, "4 columns x 1 cell row for 2 pixel rows");
        assert_eq!((cells[0].fg, cells[0].bg), (Color::Rgb(255, 0, 0), Color::Rgb(0, 255, 0)));
        assert_eq!((cells[1].fg, cells[1].bg), (Color::Rgb(0, 0, 255), Color::Rgb(0, 0, 0)));
        // F8 cycles Screen -> Full -> Memory
        app.on_key(KeyEvent::new(KeyCode::F(8), KeyModifiers::NONE));
        assert_eq!(app.view, View::Full);
        let rows = render(&mut app, 60, 20);
        assert!(!rows.iter().any(|r| r.contains("Registers")), "full screen hides the debugger panes");
        app.on_key(KeyEvent::new(KeyCode::F(8), KeyModifiers::NONE));
        assert_eq!(app.view, View::Memory);
    }

    #[test]
    fn big_frames_are_scaled_down_to_fit() {
        let src = "li r1, 0x4000\n st64 [r0 + FB_BASE], r1\n li r1, 200\n st64 [r0 + FB_WIDTH], r1\n li r1, 100\n st64 [r0 + FB_HEIGHT], r1\n li r1, FB_ENABLE\n st64 [r0 + FB_CTRL], r1\n halt\n";
        let mut c = cfg(src);
        c.ram = 1 << 17;
        let mut app = App::new(c).unwrap();
        app.on_key(key('c'));
        wait_for(&mut app, "halt", |a| matches!(a.snap.state, RunState::Halted(_)));
        for (w, h) in [(80, 24), (30, 8), (5, 3), (1, 1), (300, 100)] {
            let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
            app.view = View::Full;
            t.draw(|f| draw(f, &mut app)).unwrap(); // must not panic or overflow the pane
            let blocks = t.backend().buffer().content().iter().filter(|c| c.symbol() == "\u{2580}").count();
            assert!(blocks <= (w as usize) * (h as usize), "{w}x{h}");
        }
    }

    #[test]
    fn save_and_load_snapshots_from_the_ui() {
        let path = std::env::temp_dir().join(format!("vcomp-tui-{}.vcs", std::process::id()));
        let path = path.to_str().unwrap().to_string();
        let src = "li r1, 0\nloop: addi r1, 1\n cmpi r1, 100\n bne loop\n halt\n";
        let mut app = App::new(cfg(src)).unwrap();
        app.command("step 20");
        wait_for(&mut app, "20 steps", |a| a.snap.steps == 20);
        let (regs, pc) = (app.snap.regs, app.snap.pc);
        app.command(&format!("save {path}"));
        wait_for(&mut app, "save note", |a| a.msg.contains("written"));
        app.command("c");
        wait_for(&mut app, "halt", |a| matches!(a.snap.state, RunState::Halted(_)));
        assert_eq!(app.snap.regs[1], 100);
        app.command(&format!("load {path}"));
        wait_for(&mut app, "restored", |a| a.snap.steps == 20);
        assert_eq!((app.snap.regs, app.snap.pc, &app.snap.state), (regs, pc, &RunState::Paused));
        assert!(app.snap.why.contains("restored"));
        // the restored machine runs on to the same end
        app.command("c");
        wait_for(&mut app, "halt again", |a| matches!(a.snap.state, RunState::Halted(_)));
        assert_eq!(app.snap.regs[1], 100);
        // errors surface as messages instead of killing the worker
        app.command("load /definitely/not/here.vcs");
        wait_for(&mut app, "error note", |a| a.msg.contains("not/here.vcs"));
        std::fs::write(&path, b"junk").unwrap();
        app.command(&format!("load {path}"));
        wait_for(&mut app, "bad file note", |a| a.msg.contains("not a vcomp snapshot"));
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn starting_from_a_snapshot_and_reset_returns_to_the_program() {
        let src = "li r1, 0\nloop: addi r1, 1\n cmpi r1, 50\n bne loop\n halt\n";
        let mut first = App::new(cfg(src)).unwrap();
        first.command("step 30");
        wait_for(&mut first, "30 steps", |a| a.snap.steps == 30);
        let path = std::env::temp_dir().join(format!("vcomp-tui2-{}.vcs", std::process::id()));
        first.command(&format!("save {}", path.display()));
        wait_for(&mut first, "saved", |a| a.msg.contains("written"));
        let mut c = cfg(src);
        c.restore = Some(std::fs::read(&path).unwrap());
        let _ = std::fs::remove_file(&path);
        let mut app = App::new(c).unwrap();
        assert_eq!(app.snap.steps, 30, "starts where the snapshot left off");
        app.on_key(key('r'));
        wait_for(&mut app, "reset", |a| a.snap.steps == 0 && a.snap.pc == LOAD_ADDR);
    }

    #[test]
    fn disassembly_stops_where_data_begins() {
        let mut app = App::new(cfg(".data\nmsg: .string \"zzzz\"\n.text\n li r1, msg\n halt\n")).unwrap();
        app.refresh();
        let rows: Vec<_> = app.snap.code.iter().filter(|r| !r.label).collect();
        assert_eq!(rows.len(), 2, "just the two instructions, no junk from the string: {rows:?}");
        assert!(app.snap.code.iter().all(|r| r.text != "msg:"), "data labels are not listed");
    }
}

