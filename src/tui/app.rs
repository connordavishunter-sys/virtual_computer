//! The interface's state and how keys, the mouse and menus change it. Drawing is in `ui`.

use super::console::Console;
use super::machine::{lock, Backend, Cmd, DiskSpec, MachineConfig, Program, RunState, Snapshot, Symbols, ViewReq};
use super::input;
use super::picker::{Outcome, Picker, Purpose};
use super::settings::{Field, Kind, Settings, SettingsDlg, FIELDS};
use super::theme::Theme;
use crate::audio::Volume;
use crate::disasm::reg_name;
use crate::platform::RAM_BASE;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::{Position, Rect};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

// ------------------------------------------------------------------ vocabulary

/// Which pane the keyboard belongs to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Focus {
    /// Keys go to the guest.
    Console,
    Disasm,
    Memory,
}

/// What the main area shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Layout {
    /// The console, registers, disassembly and a lower pane.
    Debugger,
    Console,
    Screen,
}

/// A border that is being dragged.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Drag {
    Rows,
    Column,
    Regs,
}

/// What the lower right pane of the debugger shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lower {
    Memory,
    Screen,
    Csrs,
    Breaks,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    OpenProgram,
    ReloadProgram,
    BootKernel,
    AttachDisk,
    DetachDisk,
    SaveSnapshot,
    LoadSnapshot,
    Settings,
    Quit,
    CopyConsole,
    CopySelection,
    ClearConsole,
    GotoAddress,
    ToggleBreakpoint,
    AddBreakpoint,
    ClearBreakpoints,
    Run,
    Pause,
    Step,
    Step10,
    Reset,
    VolumeUp,
    VolumeDown,
    Mute,
    LayoutDebugger,
    LayoutConsole,
    LayoutScreen,
    LowerMemory,
    LowerScreen,
    LowerCsrs,
    LowerBreaks,
    RunToCursor,
    FollowPc,
    ZoomPane,
    Palette,
    Keys,
    About,
}

pub struct Item {
    pub label: &'static str,
    pub key: &'static str,
    /// `None` is a separator.
    pub action: Option<Action>,
}

pub struct MenuDef {
    pub title: &'static str,
    /// The letter that opens it with Alt.
    pub hot: char,
    pub items: &'static [Item],
}

const fn item(label: &'static str, key: &'static str, action: Action) -> Item {
    Item { label, key, action: Some(action) }
}
const SEP: Item = Item { label: "", key: "", action: None };

pub const MENUS: [MenuDef; 5] = [
    MenuDef {
        title: "File",
        hot: 'f',
        items: &[
            item("Open program...", "F3", Action::OpenProgram),
            item("Reload program file", "", Action::ReloadProgram),
            item("Boot kernel (OpenSBI)", "", Action::BootKernel),
            SEP,
            item("Attach disk...", "F4", Action::AttachDisk),
            item("Detach disk", "", Action::DetachDisk),
            SEP,
            item("Save snapshot...", "", Action::SaveSnapshot),
            item("Load snapshot...", "", Action::LoadSnapshot),
            SEP,
            item("Settings...", "", Action::Settings),
            SEP,
            item("Quit", "Ctrl-Q", Action::Quit),
        ],
    },
    MenuDef {
        title: "Edit",
        hot: 'e',
        items: &[
            item("Copy selection", "Alt-C", Action::CopySelection),
            item("Copy console text", "", Action::CopyConsole),
            item("Clear console", "", Action::ClearConsole),
            SEP,
            item("Go to address...", "g", Action::GotoAddress),
            SEP,
            item("Toggle breakpoint at PC", "b", Action::ToggleBreakpoint),
            item("Add breakpoint...", "", Action::AddBreakpoint),
            item("Clear all breakpoints", "", Action::ClearBreakpoints),
        ],
    },
    MenuDef {
        title: "Machine",
        hot: 'm',
        items: &[
            item("Run / continue", "F5", Action::Run),
            item("Pause", "F6", Action::Pause),
            item("Step", "F7", Action::Step),
            item("Step 10", "F8", Action::Step10),
            item("Run to cursor", "u", Action::RunToCursor),
            SEP,
            item("Reset", "F9", Action::Reset),
            SEP,
            item("Volume up", "", Action::VolumeUp),
            item("Volume down", "", Action::VolumeDown),
            item("Mute", "", Action::Mute),
        ],
    },
    MenuDef {
        title: "View",
        hot: 'v',
        items: &[
            item("Debugger", "", Action::LayoutDebugger),
            item("Console only", "", Action::LayoutConsole),
            item("Display only", "", Action::LayoutScreen),
            SEP,
            item("Memory pane", "", Action::LowerMemory),
            item("Display pane", "", Action::LowerScreen),
            item("CSR pane", "", Action::LowerCsrs),
            item("Breakpoint list", "", Action::LowerBreaks),
            SEP,
            item("Follow PC", ".", Action::FollowPc),
            item("Zoom pane", "Alt-Z", Action::ZoomPane),
        ],
    },
    MenuDef {
        title: "Help",
        hot: 'h',
        items: &[item("Command palette...", "Alt-P", Action::Palette), item("Keys", "F1", Action::Keys), item("About Pebble", "", Action::About)],
    },
];

/// For each item of a menu, the place in its label (a character index) of the letter that picks it
/// with the keyboard: the first letter that no earlier item has taken. Separators have none.
pub fn mnemonics(def: &MenuDef) -> Vec<Option<usize>> {
    let mut taken: Vec<char> = Vec::new();
    def.items
        .iter()
        .map(|it| {
            it.action?;
            let (i, c) = it.label.chars().enumerate().find(|(_, c)| c.is_ascii_alphanumeric() && !taken.contains(&c.to_ascii_lowercase()))?;
            taken.push(c.to_ascii_lowercase());
            Some(i)
        })
        .collect()
}

/// An open menu: which one, and which item is lit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MenuState {
    pub menu: usize,
    pub item: usize,
}

/// Something that can be clicked, recorded while drawing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Hit {
    MenuTitle(usize),
    MenuItem(usize, usize),
    Pane(Focus),
    Regs,
    LowerPane,
    /// The address column of a disassembly row: click to toggle a breakpoint.
    DisGutter(u64),
    /// The text of a listing row: click to make it the cursor.
    DisRow(u64),
    /// The border between the console and the listing: drag to resize.
    Splitter,
    /// The border between the listing and the right-hand column.
    ColSplitter,
    /// The border between the registers and the pane below them.
    RegsSplitter,
    /// A row of the breakpoint list: click to see it in the listing.
    BreakRow(u64),
    /// The × of a row of the breakpoint list.
    BreakDel(u64),
    /// An item of the right-click menu.
    ContextItem(usize),
    OpenProgramButton,
    /// The welcome screen's button for the kernel in the settings.
    BootButton,
    /// One of the recent programs on the welcome screen.
    Recent(usize),
    PickRow(usize),
    PickUp,
    PickOk,
    PickCancel,
    PickHidden,
    SetField(usize),
    SetBrowse(usize),
    SetOk,
    SetCancel,
    PromptOk,
    PromptCancel,
    MsgOk,
    /// A row of the command palette.
    PaletteRow(usize),
    ConfirmYes,
    ConfirmNo,
    /// Inside a dialog, swallowing clicks that miss every control.
    Dialog,
    /// Outside a dialog.
    Backdrop,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PromptKind {
    Goto,
    AddBreakpoint,
}

pub struct Prompt {
    pub title: String,
    pub label: String,
    pub text: String,
    /// The text cursor (a character index).
    pub cursor: usize,
    pub kind: PromptKind,
    pub error: String,
}

pub struct Message {
    pub title: String,
    pub lines: Vec<String>,
    /// The first line shown, for a message longer than the screen.
    pub scroll: usize,
    /// How many lines the dialog shows (the drawing sets it, for paging).
    pub rows: usize,
}

impl Message {
    pub fn new(title: &str, lines: Vec<String>) -> Message {
        Message { title: title.to_string(), lines, scroll: 0, rows: 10 }
    }

    pub fn scroll_by(&mut self, delta: i64) {
        let max = self.lines.len().saturating_sub(self.rows.max(1));
        self.scroll = (self.scroll as i64 + delta).clamp(0, max as i64) as usize;
    }
}

/// The command palette: type a few letters of what to do, pick it from the list.
#[derive(Default)]
pub struct Palette {
    pub text: String,
    pub cursor: usize,
    pub sel: usize,
    pub scroll: usize,
    /// How many rows the list shows (the drawing sets it, for paging).
    pub rows: usize,
}

/// One thing the palette can do.
#[derive(Clone, Copy, Debug)]
pub struct PaletteItem {
    pub menu: &'static str,
    pub label: &'static str,
    pub key: &'static str,
    pub action: Action,
}

/// Do all of `needle`'s letters appear in `hay`, in order (ignoring case)?
fn subsequence(hay: &str, needle: &str) -> bool {
    let mut h = hay.chars().flat_map(char::to_lowercase);
    needle.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).all(|n| h.any(|c| c == n))
}

/// What a confirmation dialog does when it is agreed to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ConfirmKind {
    Quit,
}

/// A question with two answers.
pub struct Confirm {
    pub title: String,
    pub lines: Vec<String>,
    /// The label of the button that agrees.
    pub yes: &'static str,
    pub kind: ConfirmKind,
    /// The agreeing button has the keyboard (Enter), not Cancel.
    pub yes_focused: bool,
}

pub enum Modal {
    None,
    /// A file picker, and the settings dialog to go back to when it is done (if it came from one).
    Picker(Picker, Option<Box<SettingsDlg>>),
    Settings(SettingsDlg),
    Prompt(Prompt),
    Message(Message),
    Confirm(Confirm),
    Palette(Palette),
    Context(Context),
}

/// What a right-click can do to what is under the mouse.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ContextAction {
    ToggleBreak(u64),
    RunTo(u64),
    ShowInMemory(u64),
    ShowInListing(u64),
    CopyAddress(u64),
    CopySelection,
    CopyConsole,
    ClearConsole,
}

/// The little menu a right-click opens, with its top left corner where the mouse was.
pub struct Context {
    pub x: u16,
    pub y: u16,
    pub items: Vec<(String, ContextAction, bool)>,
    pub sel: usize,
}

/// How to start.
#[derive(Default)]
pub struct Launch {
    pub settings: Settings,
    /// A program to load at once.
    pub program: Option<String>,
    /// A snapshot file to start from (with `program`).
    pub restore: Option<String>,
    /// Where to keep the settings (`None`: the usual place, see `Settings::config_path`).
    pub config: Option<PathBuf>,
}

// ------------------------------------------------------------------ the app

pub struct App {
    /// What is configured (and saved).
    pub settings: Settings,
    /// What the machine is running with.
    pub active: Settings,
    pub program: Option<Program>,
    pub program_path: Option<PathBuf>,
    /// The machine boots the kernel in the settings under OpenSBI (rather than running `program`).
    pub booted: bool,
    pub backend: Option<Backend>,
    pub symbols: Arc<Symbols>,
    pub snap: Option<Snapshot>,
    pub prev_regs: [u64; 32],
    /// The memory pane's bytes before the last step, and where they were (changed ones are marked).
    pub prev_mem: (u64, Vec<u8>),
    pub console: Console,
    /// Rows scrolled back from the newest console output.
    pub console_scroll: usize,
    /// Where the console's text is on the screen (set when it is drawn; empty when it is not shown).
    pub console_inner: Rect,
    /// The text selected with the mouse: its two ends as (row, column), the row counted from the oldest row
    /// the console keeps, so a selection stays on its text while the view scrolls.
    pub selection: Option<((usize, usize), (usize, usize))>,
    sel_anchor: Option<(usize, usize)>,
    pub focus: Focus,
    pub layout: Layout,
    /// The debugger shows only the focused pane, as big as the screen.
    pub zoom: bool,
    pub theme: Theme,
    /// The setting `theme` was made from (empty: make it again at the next frame).
    theme_name: String,
    pub lower: Lower,
    pub mem_addr: u64,
    pub mem_rows: usize,
    pub mem_bpr: usize,
    /// The disassembly's first address when it is not following the program counter.
    pub dis_anchor: Option<u64>,
    /// The listing row last clicked: where "run to cursor" goes.
    pub dis_cursor: Option<u64>,
    /// The console's share of the debugger's left column, in percent, when the user has dragged it.
    pub split: Option<u16>,
    /// The left column of the debugger as last drawn, to turn a drag into a share.
    pub split_area: Rect,
    /// The border being dragged, while the button is down.
    drag: Option<Drag>,
    /// The width of the right-hand column (registers and the lower pane), once dragged.
    pub col_w: Option<u16>,
    /// The height of the register pane, once dragged.
    pub regs_h: Option<u16>,
    /// The debugger's whole area and its right-hand column as last drawn.
    pub debug_area: Rect,
    pub right_area: Rect,
    pub dis_shift: i32,
    pub dis_rows: usize,
    pub reg_scroll: usize,
    pub sent_view: Option<ViewReq>,
    pub menu: Option<MenuState>,
    pub modal: Modal,
    pub msg: String,
    /// `msg` is an error (drawn in red).
    pub msg_err: bool,
    /// What `msg` was when it was last looked at, and when it changed: it fades after a while.
    msg_seen: (String, Instant),
    /// How long a message stays.
    pub msg_ttl: Duration,
    /// The file the settings are kept in.
    pub config: Option<PathBuf>,
    /// The live sound's volume, shared with the sound output (0 to 100).
    pub volume: Volume,
    /// What the volume was before it was muted.
    pub premute: u8,
    pub quit: bool,
    pub exit_code: i32,
    pub hits: Vec<(Rect, Hit)>,
    pub last_click: Option<(Instant, u16, u16)>,
    click_count: u8,
    /// Text to put on the host's clipboard (the event loop writes it as an OSC 52 sequence).
    pub clipboard: Option<String>,
    pub mips: f64,
    ips_mark: (Instant, u64),
    fb_seen: bool,
}

/// The bytes a key press sends to the guest keyboard (arrow keys the way a terminal sends them by default).
pub fn key_bytes(k: &KeyEvent) -> Vec<u8> {
    key_bytes_for(k, false)
}

/// The bytes a key press sends, for a terminal whose application cursor mode is `app_cursor` (the guest
/// switches it with `ESC [ ? 1 h`: arrows and Home/End then send `ESC O x` instead of `ESC [ x`).
/// Shift, Alt and Ctrl on the cursor and editing keys are sent the xterm way, as `ESC [ 1 ; m x`.
pub fn key_bytes_for(k: &KeyEvent, app_cursor: bool) -> Vec<u8> {
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    let shift = k.modifiers.contains(KeyModifiers::SHIFT);
    let alt = k.modifiers.contains(KeyModifiers::ALT);
    // xterm's modifier number: 1 plus shift 1, alt 2, ctrl 4
    let m = 1 + shift as u8 + 2 * alt as u8 + 4 * ctrl as u8;
    // a cursor key: `ESC [ x`, or `ESC O x` in application mode, or `ESC [ 1 ; m x` with modifiers
    let cursor = |x: char| match m {
        1 if app_cursor => format!("\x1bO{x}").into_bytes(),
        1 => format!("\x1b[{x}").into_bytes(),
        _ => format!("\x1b[1;{m}{x}").into_bytes(),
    };
    // an editing or function key: `ESC [ n ~`, with the modifier after a semicolon
    let tilde = |n: u8| if m == 1 { format!("\x1b[{n}~").into_bytes() } else { format!("\x1b[{n};{m}~").into_bytes() };
    match k.code {
        KeyCode::Char(c) if ctrl => match c {
            'a'..='z' | 'A'..='Z' => vec![(c.to_ascii_uppercase() as u8) & 0x1f],
            '@' | ' ' | '2' => vec![0],
            '[' | '3' => vec![0x1b],
            '\\' | '4' => vec![0x1c],
            ']' | '5' => vec![0x1d],
            '^' | '6' => vec![0x1e],
            '_' | '7' | '/' => vec![0x1f],
            '?' | '8' => vec![0x7f],
            _ => c.to_string().into_bytes(),
        },
        KeyCode::Char(c) => c.to_string().into_bytes(),
        KeyCode::Enter => vec![b'\n'],
        KeyCode::Tab => vec![b'\t'],
        KeyCode::BackTab => b"\x1b[Z".to_vec(),
        KeyCode::Backspace => vec![0x7f],
        KeyCode::Esc => vec![0x1b],
        KeyCode::Up => cursor('A'),
        KeyCode::Down => cursor('B'),
        KeyCode::Right => cursor('C'),
        KeyCode::Left => cursor('D'),
        KeyCode::Home => cursor('H'),
        KeyCode::End => cursor('F'),
        KeyCode::Insert => tilde(2),
        KeyCode::Delete => tilde(3),
        KeyCode::PageUp => tilde(5),
        KeyCode::PageDown => tilde(6),
        // F1 to F10 belong to the interface
        KeyCode::F(11) => tilde(23),
        KeyCode::F(12) => tilde(24),
        _ => Vec::new(),
    }
}

/// Does the program fit in `ram` bytes of memory?
pub fn check_fits(p: &Program, ram: usize) -> Result<(), String> {
    let end = RAM_BASE + ram as u64;
    let bad = |what: String| Err(format!("{}: {what} do not fit in RAM ({RAM_BASE:#x}..{end:#x})", p.name));
    if crate::elf::is_elf(&p.bytes) {
        let elf = crate::elf::parse(&p.bytes).map_err(|e| format!("{}: {e}", p.name))?;
        for s in &elf.segments {
            if s.paddr < RAM_BASE || s.paddr.saturating_add(s.memsz as u64) > end {
                return bad(format!("{} bytes at {:#x}", s.memsz, s.paddr));
            }
        }
        Ok(())
    } else if p.bytes.len() > ram {
        bad(format!("{} bytes", p.bytes.len()))
    } else {
        Ok(())
    }
}

/// Standard base64 (for the clipboard escape sequence).
pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    s
}

const DOUBLE_CLICK: Duration = Duration::from_millis(500);

/// How long a message stays in the status line.
const MSG_TIME: Duration = Duration::from_secs(6);

impl App {
    pub fn new(launch: Launch) -> Result<App, String> {
        let volume = launch.settings.volume_percent().unwrap_or(100);
        let theme = Theme::named(&launch.settings.theme);
        let mut app = App {
            active: launch.settings.clone(),
            settings: launch.settings,
            program: None,
            program_path: None,
            booted: false,
            backend: None,
            symbols: Arc::new(Symbols::default()),
            snap: None,
            prev_regs: [0; 32],
            prev_mem: (0, Vec::new()),
            console: Console::new(),
            console_scroll: 0,
            console_inner: Rect::default(),
            selection: None,
            sel_anchor: None,
            focus: Focus::Console,
            layout: Layout::Debugger,
            zoom: false,
            theme,
            theme_name: String::new(),
            lower: Lower::Memory,
            mem_addr: RAM_BASE,
            mem_rows: 8,
            mem_bpr: 16,
            dis_anchor: None,
            dis_cursor: None,
            split: None,
            split_area: Rect::default(),
            drag: None,
            col_w: None,
            regs_h: None,
            debug_area: Rect::default(),
            right_area: Rect::default(),
            dis_shift: 0,
            dis_rows: 16,
            reg_scroll: 0,
            sent_view: None,
            menu: None,
            modal: Modal::None,
            msg: String::new(),
            msg_err: false,
            msg_seen: (String::new(), Instant::now()),
            msg_ttl: MSG_TIME,
            config: launch.config.clone().or_else(Settings::config_path),
            volume: Arc::new(AtomicU8::new(volume)),
            premute: 100,
            quit: false,
            exit_code: 0,
            hits: Vec::new(),
            last_click: None,
            click_count: 0,
            clipboard: None,
            mips: 0.0,
            ips_mark: (Instant::now(), 0),
            fb_seen: false,
        };
        if let Some(path) = &launch.program {
            let restore = match &launch.restore {
                Some(r) => Some(std::fs::read(r).map_err(|e| format!("{r}: {e}"))?),
                None => None,
            };
            app.load_program(Path::new(path), restore)?;
        } else if app.settings.boots() {
            // OpenSBI boot is on and a kernel is named: start it, as an open program would be
            if let Err(e) = app.boot_kernel() {
                app.fail(e);
            }
        }
        Ok(app)
    }

    // ---- the machine

    fn config(&self, restore: Option<Vec<u8>>) -> Result<MachineConfig, String> {
        let boot = self.booted && self.active.boots();
        let program = match (&self.program, boot) {
            (Some(p), false) => p.clone(),
            (_, true) => Program { name: self.active.kernel.clone(), bytes: Vec::new() },
            (None, false) => return Err("no program is loaded".into()),
        };
        let mut cfg = self.active.machine(program, boot, restore)?;
        cfg.audio.volume = self.volume.clone(); // the one the menu and the dialog change
        Ok(cfg)
    }

    /// Write the settings file.
    pub fn save_settings(&self) -> Result<(), String> {
        self.settings.save_to(self.config.as_deref())
    }

    pub fn volume_now(&self) -> u8 {
        self.volume.load(Ordering::Relaxed)
    }

    /// Change the volume at once, and keep it in the settings.
    pub fn set_volume(&mut self, percent: u8) {
        let percent = percent.min(100);
        self.volume.store(percent, Ordering::Relaxed);
        self.settings.volume = percent.to_string();
        self.active.volume = self.settings.volume.clone();
        match self.save_settings() {
            Ok(()) => self.say(format!("volume {percent}%")),
            Err(e) => self.fail(format!("volume {percent}% (not saved: {e})")),
        }
    }

    /// Show `text` in the status line for a while.
    pub fn say(&mut self, text: impl Into<String>) {
        self.msg = text.into();
        self.msg_err = false;
        self.msg_seen = (self.msg.clone(), Instant::now());
    }

    /// Show an error in the status line for a while.
    pub fn fail(&mut self, text: impl Into<String>) {
        self.say(text);
        self.msg_err = true;
    }

    fn clear_msg(&mut self) {
        self.msg.clear();
        self.msg_err = false;
    }

    /// Let a message go once it has been there long enough (a new one starts the clock).
    fn fade_message(&mut self) {
        if self.msg != self.msg_seen.0 {
            self.msg_seen = (self.msg.clone(), Instant::now());
        } else if !self.msg.is_empty() && self.msg_seen.1.elapsed() > self.msg_ttl {
            self.clear_msg();
        }
        if self.msg.is_empty() {
            self.msg_err = false;
        }
    }

    /// Build the machine again from the loaded program and the active settings.
    pub fn restart(&mut self, restore: Option<Vec<u8>>) -> Result<(), String> {
        let cfg = self.config(restore)?;
        // find out that it cannot work before the machine that does is taken apart
        match &cfg.boot {
            Some(b) => {
                let mut trial = crate::cpu::Cpu::new(cfg.ram, Box::new(std::io::empty()), Box::new(std::io::sink()));
                b.load(&mut trial)?;
            }
            None => check_fits(&cfg.program, cfg.ram)?,
        }
        // the old machine goes first: it may hold the disk image and the sound file
        self.backend = None;
        let b = Backend::spawn(cfg)?;
        self.symbols = b.symbols.clone();
        self.snap = Some(lock(&b.snap).clone());
        self.prev_regs = self.snap.as_ref().map_or([0; 32], |s| s.regs);
        self.backend = Some(b);
        self.console.clear();
        self.console_scroll = 0;
        self.sent_view = None;
        self.dis_anchor = None;
        self.dis_shift = 0;
        self.fb_seen = false;
        self.mem_addr = RAM_BASE;
        self.ips_mark = (Instant::now(), 0);
        Ok(())
    }

    /// Boot the kernel the settings name, under OpenSBI.
    pub fn boot_kernel(&mut self) -> Result<(), String> {
        if !self.settings.boots() {
            return Err("turn on Boot with OpenSBI and choose a kernel in File > Settings".into());
        }
        let before = (self.active.clone(), self.booted);
        // the machine is built from the settings in force: take the boot ones from the dialog's
        self.active.opensbi = self.settings.opensbi;
        self.active.kernel = self.settings.kernel.clone();
        self.active.initrd = self.settings.initrd.clone();
        self.active.boot_args = self.settings.boot_args.clone();
        self.active.firmware = self.settings.firmware.clone();
        self.booted = true;
        if let Err(e) = self.restart(None) {
            (self.active, self.booted) = before;
            return Err(e);
        }
        self.focus = Focus::Console;
        self.say(format!("booting {}", self.active.kernel));
        Ok(())
    }

    /// Read a program file and start it.
    pub fn load_program(&mut self, path: &Path, restore: Option<Vec<u8>>) -> Result<(), String> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let name = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        let previous = (self.program.take(), self.program_path.take(), self.booted);
        self.program = Some(Program { name: name.clone(), bytes });
        self.program_path = Some(path.to_path_buf());
        self.booted = false;
        if let Err(e) = self.restart(restore) {
            // keep what was running
            (self.program, self.program_path, self.booted) = previous;
            return Err(e);
        }
        self.focus = Focus::Console;
        self.say(format!("loaded {name}"));
        // the welcome screen offers it again next time
        self.settings.remember(&path.canonicalize().unwrap_or_else(|_| path.to_path_buf()).to_string_lossy());
        let _ = self.save_settings();
        Ok(())
    }

    fn send(&self, c: Cmd) {
        if let Some(b) = &self.backend {
            b.send(c);
        }
    }

    pub fn state(&self) -> Option<&RunState> {
        self.snap.as_ref().map(|s| &s.state)
    }

    /// Pull in console output and the latest machine state, and tell the machine what to show.
    pub fn refresh(&mut self) {
        self.fade_message();
        let Some(b) = &self.backend else { return };
        let bytes = std::mem::take(&mut *lock(&b.out));
        if !bytes.is_empty() {
            self.selection = None; // what it was on is not where it was
            self.console.feed(&bytes);
            // what the guest asked the terminal (where is the cursor, how big is the screen) is typed back
            let replies = self.console.take_replies();
            if !replies.is_empty() {
                b.key(&replies);
            }
        }
        let new = lock(&b.snap).clone();
        if let Some(old) = &self.snap {
            if new.epoch != old.epoch {
                self.console.clear(); // the machine was reset
                self.console_scroll = 0;
                let bytes = std::mem::take(&mut *lock(&b.out));
                self.console.feed(&bytes);
            }
            if new.state != old.state || (new.why != old.why && !new.why.is_empty()) {
                self.msg.clear(); // what the machine says now (why it stopped) replaces old news
                self.msg_err = false;
            }
            if new.note_seq != old.note_seq {
                self.msg = new.note.clone();
                self.msg_err = false;
            }
            if new.state == RunState::Running {
                self.prev_regs = new.regs;
                self.prev_mem = (new.mem_addr, new.mem.clone());
            } else if new.steps != old.steps {
                self.prev_regs = old.regs;
                self.prev_mem = (old.mem_addr, old.mem.clone());
            }
        }
        if new.fb.is_some() && !self.fb_seen {
            // the guest just turned its display on: show it
            self.fb_seen = true;
            if self.layout == Layout::Debugger && self.lower == Lower::Memory {
                self.lower = Lower::Screen;
            }
        }
        // a pending scroll of the listing has been answered
        if self.dis_shift != 0 && new.view.dis_addr == self.dis_anchor && new.view.dis_shift == self.dis_shift {
            self.dis_anchor = Some(new.dis_start);
            self.dis_shift = 0;
        }
        // speed
        let now = Instant::now();
        let dt = now.duration_since(self.ips_mark.0).as_secs_f64();
        if dt >= 0.5 {
            let ds = new.steps.saturating_sub(self.ips_mark.1) as f64;
            self.mips = if new.state == RunState::Running { ds / dt / 1e6 } else { 0.0 };
            self.ips_mark = (now, new.steps);
        }
        self.exit_code = if let RunState::Halted(c) = new.state { c } else { 0 };
        self.snap = Some(new);
        let want = ViewReq {
            mem_addr: self.mem_addr,
            mem_len: self.mem_rows.max(1) * self.mem_bpr,
            dis_addr: self.dis_anchor,
            dis_shift: self.dis_shift,
            dis_rows: self.dis_rows.max(1),
            dis_before: self.dis_rows / 4,
        };
        if self.sent_view != Some(want) {
            self.sent_view = Some(want);
            self.send(Cmd::View(want));
        }
    }

    // ---- actions

    /// Can `a` be done now?
    pub fn enabled(&self, a: Action) -> bool {
        let has = self.backend.is_some();
        let state = self.state();
        match a {
            Action::OpenProgram | Action::AttachDisk | Action::Settings | Action::Quit | Action::Keys | Action::About | Action::Palette => true,
            Action::LayoutDebugger | Action::LayoutConsole | Action::LayoutScreen => true,
            Action::LowerMemory | Action::LowerScreen | Action::LowerCsrs | Action::LowerBreaks => true,
            Action::RunToCursor => matches!(state, Some(RunState::Paused)),
            Action::ReloadProgram => self.program_path.is_some(),
            Action::BootKernel => self.settings.boots(),
            Action::DetachDisk => !self.active.disk.trim().is_empty(),
            Action::SaveSnapshot | Action::LoadSnapshot | Action::GotoAddress | Action::AddBreakpoint | Action::FollowPc => has,
            Action::ZoomPane => has && self.layout == Layout::Debugger,
            Action::ToggleBreakpoint | Action::ClearBreakpoints => has,
            Action::CopyConsole | Action::ClearConsole => true,
            Action::CopySelection => self.selection.is_some(),
            Action::Run => matches!(state, Some(RunState::Paused)),
            Action::Pause => matches!(state, Some(RunState::Running)),
            Action::Step | Action::Step10 => matches!(state, Some(RunState::Paused)),
            Action::Reset => has,
            Action::VolumeUp | Action::VolumeDown | Action::Mute => true,
        }
    }

    /// Is the menu item the current choice (a check mark in the menu)?
    pub fn checked(&self, a: Action) -> bool {
        match a {
            Action::LayoutDebugger => self.layout == Layout::Debugger,
            Action::LayoutConsole => self.layout == Layout::Console,
            Action::LayoutScreen => self.layout == Layout::Screen,
            Action::LowerMemory => self.lower == Lower::Memory,
            Action::LowerScreen => self.lower == Lower::Screen,
            Action::LowerCsrs => self.lower == Lower::Csrs,
            Action::LowerBreaks => self.lower == Lower::Breaks,
            Action::FollowPc => self.dis_anchor.is_none(),
            Action::ZoomPane => self.zoom,
            Action::Mute => self.volume_now() == 0,
            _ => false,
        }
    }

    /// What the palette offers for `query`: every menu command that can be done now whose menu and name hold
    /// the letters, those with the text itself in the name first.
    pub fn palette_items(&self, query: &str) -> Vec<PaletteItem> {
        let q = query.trim().to_lowercase();
        let mut all: Vec<(bool, PaletteItem)> = Vec::new();
        for m in &MENUS {
            for it in m.items {
                let Some(a) = it.action else { continue };
                if a == Action::Palette || !self.enabled(a) {
                    continue;
                }
                let full = format!("{} {}", m.title, it.label);
                if q.is_empty() || subsequence(&full, &q) {
                    all.push((!q.is_empty() && it.label.to_lowercase().contains(&q), PaletteItem { menu: m.title, label: it.label, key: it.key, action: a }));
                }
            }
        }
        // stable: a name with the text in it comes before one that only has its letters
        all.sort_by_key(|(contains, _)| !*contains);
        all.into_iter().map(|(_, i)| i).collect()
    }

    fn start_dir(&self) -> PathBuf {
        let d = self.settings.last_dir.trim();
        if !d.is_empty() && Path::new(d).is_dir() {
            PathBuf::from(d)
        } else {
            std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"))
        }
    }

    fn open_picker(&mut self, title: &str, purpose: Purpose, name: &str, ret: Option<Box<SettingsDlg>>) {
        let start = match (purpose, name) {
            // a path that exists says where to start
            (_, n) if !n.is_empty() && Path::new(n).parent().is_some_and(|p| p.is_dir()) && Path::new(n).is_absolute() => {
                Path::new(n).parent().unwrap().to_path_buf()
            }
            _ => self.start_dir(),
        };
        let shown = Path::new(name).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        self.modal = Modal::Picker(Picker::new(title, purpose, &start, if purpose == Purpose::Program { "" } else { &shown }), ret);
    }

    pub fn do_action(&mut self, a: Action) {
        self.menu = None;
        if !self.enabled(a) {
            return;
        }
        match a {
            Action::OpenProgram => self.open_picker("Open program (flat binary or ELF)", Purpose::Program, "", None),
            Action::ReloadProgram => {
                if let Some(p) = self.program_path.clone() {
                    match self.load_program(&p, None) {
                        Ok(()) => self.say("program reloaded"),
                        Err(e) => self.fail(e),
                    }
                }
            }
            Action::BootKernel => {
                if let Err(e) = self.boot_kernel() {
                    self.fail(e);
                }
            }
            Action::AttachDisk => {
                let cur = self.settings.disk.clone();
                self.open_picker("Attach disk image (a new name makes one)", Purpose::Disk, &cur, None)
            }
            Action::DetachDisk => {
                self.settings.disk.clear();
                self.active.disk.clear();
                self.send(Cmd::Disk(None));
                let _ = self.save_settings();
            }
            Action::SaveSnapshot => {
                let cur = self.settings.snapshot.clone();
                self.open_picker("Save snapshot", Purpose::SaveSnapshot, &cur, None)
            }
            Action::LoadSnapshot => {
                let cur = self.settings.snapshot.clone();
                self.open_picker("Load snapshot", Purpose::LoadSnapshot, &cur, None)
            }
            Action::Settings => self.modal = Modal::Settings(SettingsDlg::new(self.settings.clone())),
            Action::Quit => self.quit = true,
            Action::CopySelection => self.copy_selection(),
            Action::CopyConsole => {
                let t = self.console.text();
                self.say(if t.is_empty() { "the console is empty".to_string() } else { format!("copied {} characters (if your terminal allows it)", t.chars().count()) });
                if !t.is_empty() {
                    self.clipboard = Some(t);
                }
            }
            Action::ClearConsole => {
                self.console.clear();
                self.console_scroll = 0;
            }
            Action::GotoAddress => {
                let what = if self.focus == Focus::Disasm { "the disassembly" } else { "memory" };
                self.modal = Modal::Prompt(Prompt {
                    title: "Go to address".into(),
                    label: format!("Show {what} at (number, label, register or pc, e.g. 0x80001000, main+8, sp):"),
                    text: String::new(),
                    cursor: 0,
                    kind: PromptKind::Goto,
                    error: String::new(),
                });
            }
            Action::ToggleBreakpoint => {
                if let Some(s) = &self.snap {
                    let (pc, on) = (s.pc, !s.breakpoints.contains(&s.pc));
                    self.send(Cmd::Break(pc, on));
                }
            }
            Action::AddBreakpoint => {
                self.modal = Modal::Prompt(Prompt {
                    title: "Add breakpoint".into(),
                    label: "Stop when the program counter reaches (number or label):".into(),
                    text: String::new(),
                    cursor: 0,
                    kind: PromptKind::AddBreakpoint,
                    error: String::new(),
                });
            }
            Action::ClearBreakpoints => self.send(Cmd::ClearBreaks),
            Action::Run => self.send(Cmd::Run),
            Action::Pause => self.send(Cmd::Pause),
            Action::Step => self.send(Cmd::Step(1)),
            Action::Step10 => self.send(Cmd::Step(10)),
            Action::Reset => self.send(Cmd::Reset),
            Action::VolumeUp => self.set_volume(self.volume_now().saturating_add(10).min(100)),
            Action::VolumeDown => self.set_volume(self.volume_now().saturating_sub(10)),
            Action::Mute => {
                if self.volume_now() == 0 {
                    let back = self.premute.max(10);
                    self.set_volume(back);
                } else {
                    self.premute = self.volume_now();
                    self.set_volume(0);
                }
            }
            Action::LayoutDebugger => {
                self.layout = Layout::Debugger;
                self.zoom = false;
            }
            Action::ZoomPane => self.zoom = !self.zoom,
            Action::LayoutConsole => {
                self.layout = Layout::Console;
                self.focus = Focus::Console;
            }
            Action::LayoutScreen => self.layout = Layout::Screen,
            Action::LowerMemory => self.set_lower(Lower::Memory),
            Action::LowerScreen => self.set_lower(Lower::Screen),
            Action::LowerCsrs => self.set_lower(Lower::Csrs),
            Action::LowerBreaks => self.set_lower(Lower::Breaks),
            Action::RunToCursor => {
                // the row last clicked in the listing; failing that, the row at the top of it
                let at = self.dis_cursor.or_else(|| self.snap.as_ref().and_then(|s| s.dis.iter().find(|r| !r.label && r.addr != s.pc).map(|r| r.addr)));
                match at {
                    Some(a) => {
                        self.send(Cmd::RunTo(a));
                        self.say(format!("running to {}", self.symbols.describe(a)));
                    }
                    None => self.fail("click an instruction in the disassembly first"),
                }
            }
            Action::FollowPc => {
                self.dis_anchor = None;
                self.dis_shift = 0;
            }
            Action::Palette => self.modal = Modal::Palette(Palette::default()),
            Action::Keys => self.modal = Modal::Message(help_message()),
            Action::About => self.modal = Modal::Message(about_message()),
        }
    }

    fn set_lower(&mut self, l: Lower) {
        self.lower = l;
        self.layout = Layout::Debugger;
    }

    /// Evaluate `0x1000`, `main`, `sp`, `pc`, `main+8` or `a0-4`.
    pub fn eval_address(&self, text: &str) -> Result<u64, String> {
        let t = text.trim();
        if t.is_empty() {
            return Err("type an address".into());
        }
        let (base, off) = match t.char_indices().skip(1).find(|(_, c)| *c == '+' || *c == '-') {
            Some((i, c)) => (t[..i].trim(), Some((c, t[i + 1..].trim()))),
            None => (t, None),
        };
        let value = |s: &str| -> Result<u64, String> {
            if s == "pc" {
                return self.snap.as_ref().map(|x| x.pc).ok_or_else(|| "no machine".to_string());
            }
            if let Some(a) = self.symbols.lookup(s) {
                return Ok(a);
            }
            if let Some(snap) = &self.snap {
                if let Some(i) = (0..32).find(|&i| reg_name(i) == s || format!("x{i}") == s || (s == "fp" && i == 8)) {
                    return Ok(snap.regs[i]);
                }
            }
            crate::util::parse_int(s).map_err(|_| format!("'{s}' is not a number, label or register"))
        };
        let mut v = value(base)?;
        if let Some((op, rest)) = off {
            let n = crate::util::parse_int(rest)?;
            v = if op == '+' { v.wrapping_add(n) } else { v.wrapping_sub(n) };
        }
        Ok(v)
    }

    fn submit_prompt(&mut self, p: Prompt) {
        match self.eval_address(&p.text) {
            Err(e) => self.modal = Modal::Prompt(Prompt { error: e, ..p }),
            Ok(a) => {
                match p.kind {
                    PromptKind::Goto => {
                        if self.focus == Focus::Disasm {
                            self.dis_anchor = Some(a);
                            self.dis_shift = 0;
                        } else {
                            let ram = self.snap.as_ref().map_or(0, |s| s.ram);
                            if a < RAM_BASE || a >= RAM_BASE + ram {
                                self.modal = Modal::Prompt(Prompt { error: format!("{a:#x} is not in RAM ({RAM_BASE:#x}..{:#x})", RAM_BASE + ram), ..p });
                                return;
                            }
                            self.mem_addr = a & !(self.mem_bpr as u64 - 1);
                            self.focus = Focus::Memory;
                            if self.layout == Layout::Debugger && self.lower != Lower::Memory {
                                self.lower = Lower::Memory;
                            }
                        }
                    }
                    PromptKind::AddBreakpoint => {
                        self.send(Cmd::Break(a, true));
                        self.say(format!("breakpoint at {}", self.symbols.describe(a)));
                    }
                }
                self.modal = Modal::None;
            }
        }
    }

    // ---- files

    /// A file was chosen in the picker.
    fn picked(&mut self, purpose: Purpose, path: PathBuf, ret: Option<Box<SettingsDlg>>) {
        if let Some(dir) = path.parent().filter(|d| d.is_dir()) {
            self.settings.last_dir = dir.to_string_lossy().into_owned();
        }
        let text = path.to_string_lossy().into_owned();
        if let Some(mut dlg) = ret {
            match purpose {
                Purpose::SettingsDisk => dlg.s.disk = text,
                Purpose::SettingsWav => dlg.s.wav = text,
                Purpose::SettingsKernel => dlg.s.kernel = text,
                Purpose::SettingsInitrd => dlg.s.initrd = text,
                Purpose::SettingsFirmware => dlg.s.firmware = text,
                _ => dlg.s.snapshot = text,
            }
            dlg.cursor_to_end();
            self.modal = Modal::Settings(*dlg);
            return;
        }
        self.modal = Modal::None;
        match purpose {
            Purpose::Program => {
                if let Err(e) = self.load_program(&path, None) {
                    self.fail(e);
                }
            }
            Purpose::Disk | Purpose::SettingsDisk => {
                let mut s = self.settings.clone();
                s.disk = text;
                match s.disk_spec() {
                    Err(e) => self.fail(e),
                    Ok(spec) => {
                        self.settings = s;
                        self.active.disk = self.settings.disk.clone();
                        self.active.disk_size = self.settings.disk_size.clone();
                        self.send(Cmd::Disk(spec));
                        let _ = self.save_settings();
                    }
                }
            }
            Purpose::SaveSnapshot => {
                self.settings.snapshot = text.clone();
                self.send(Cmd::Save(text));
            }
            Purpose::LoadSnapshot => {
                self.settings.snapshot = text.clone();
                self.send(Cmd::Load(text));
            }
            Purpose::SettingsWav | Purpose::SettingsSnapshot | Purpose::SettingsKernel | Purpose::SettingsInitrd | Purpose::SettingsFirmware => {}
        }
    }

    /// The settings dialog's OK.
    /// Where a `custom` theme is read from: a file called `theme` next to the settings file.
    pub fn theme_path(&self) -> Option<PathBuf> {
        self.config.as_ref().and_then(|c| c.parent()).map(|d| d.join(super::theme::CUSTOM_FILE))
    }

    /// Make `self.theme` the colours that are chosen: those of the Settings dialog while it is open (so a
    /// choice shows at once, and Cancel puts it back), otherwise the saved setting. A custom theme that
    /// cannot be read is said so, and the dark theme is used.
    pub fn sync_theme(&mut self) {
        let want = match &self.modal {
            Modal::Settings(d) => d.s.theme.clone(),
            _ => self.settings.theme.clone(),
        };
        if want == self.theme_name {
            return;
        }
        self.theme = match Theme::resolve(&want, self.theme_path().as_deref()) {
            Ok(t) => t,
            Err(e) => {
                self.fail(e);
                Theme::dark()
            }
        };
        self.theme_name = want;
    }

    fn apply_settings(&mut self, dlg: SettingsDlg) {
        if let Err(e) = dlg.s.validate() {
            self.modal = Modal::Settings(SettingsDlg { error: e, ..dlg });
            return;
        }
        let new = dlg.s;
        if let Ok(v) = new.volume_percent() {
            self.volume.store(v, Ordering::Relaxed); // takes effect at once, no restart
        }
        let restart = new.needs_restart(&self.active);
        let disk_changed = new.disk != self.active.disk;
        let boot_changed = new.boot_changed(&self.active);
        self.settings = new.clone();
        let saved = self.save_settings();
        self.modal = Modal::None;
        if boot_changed && new.boots() {
            // OpenSBI boot was turned on or its kernel changed: start the kernel
            let previous = std::mem::replace(&mut self.active, new);
            match self.boot_kernel() {
                Ok(()) => self.say("settings applied; booting the kernel"),
                Err(e) => {
                    self.active = previous; // what is still running keeps its settings
                    self.fail(e);
                }
            }
        } else if boot_changed && self.booted {
            // OpenSBI boot was turned off (or its kernel cleared) while the kernel runs: stop it
            self.active = new;
            self.backend = None;
            self.booted = false;
            self.snap = None;
            self.say("OpenSBI boot is off: open a program to run");
        } else if self.backend.is_none() {
            self.active = new;
            self.say("settings saved");
        } else if restart {
            self.active = new;
            match self.restart(None) {
                Ok(()) => self.say("settings applied; the machine was restarted"),
                Err(e) => self.fail(e),
            }
        } else {
            self.active = new;
            self.clear_msg();
            if disk_changed {
                match self.settings.disk_spec() {
                    Ok(spec) => self.send(Cmd::Disk(spec)),
                    Err(e) => self.fail(e),
                }
            }
            if !self.msg_err {
                self.say("settings applied");
            }
        }
        if let Err(e) = saved {
            let said = format!("{}; could not save them: {e}", self.msg);
            self.fail(said);
        }
        // last, so that a theme file with a mistake in it is what the message says
        self.theme_name.clear(); // read a custom theme's file again
        self.sync_theme();
    }

    // ---- keys

    pub fn on_key(&mut self, k: KeyEvent) {
        if k.kind == KeyEventKind::Release {
            return;
        }
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        if ctrl && k.code == KeyCode::Char('q') {
            self.quit = true;
            return;
        }
        if !matches!(self.modal, Modal::None) {
            return self.modal_key(k);
        }
        if self.menu.is_some() {
            return self.menu_key(k);
        }
        // these work from every pane
        let global = match k.code {
            KeyCode::F(1) => Some(Action::Keys),
            KeyCode::F(3) => Some(Action::OpenProgram),
            KeyCode::F(4) => Some(Action::AttachDisk),
            KeyCode::F(5) => Some(Action::Run),
            KeyCode::F(6) => Some(Action::Pause),
            KeyCode::F(7) => Some(Action::Step),
            KeyCode::F(8) => Some(Action::Step10),
            KeyCode::F(9) => Some(Action::Reset),
            _ => None,
        };
        if let Some(a) = global {
            return self.do_action(a);
        }
        match k.code {
            KeyCode::F(10) => return self.open_menu(0),
            KeyCode::F(2) => return self.cycle_focus(),
            KeyCode::Char('z') if alt => return self.do_action(Action::ZoomPane),
            KeyCode::Char('p') if alt => return self.do_action(Action::Palette),
            KeyCode::Char('c') if alt => return self.copy_selection(),
            KeyCode::Char(c) if alt => {
                if let Some(i) = MENUS.iter().position(|m| m.hot == c.to_ascii_lowercase()) {
                    return self.open_menu(i);
                }
            }
            _ => {}
        }
        if self.backend.is_none() {
            match k.code {
                KeyCode::Enter => self.do_action(Action::OpenProgram),
                KeyCode::Char('b') if self.settings.boots() => self.do_action(Action::BootKernel),
                KeyCode::Char(c @ '1'..='9') if !ctrl && !alt => self.open_recent(c as usize - '1' as usize),
                _ => {}
            }
            return;
        }
        if self.layout == Layout::Console && self.focus != Focus::Console {
            self.focus = Focus::Console;
        }
        match self.focus {
            Focus::Console => {
                let bytes = key_bytes_for(&k, self.console.app_cursor());
                if !bytes.is_empty() {
                    self.console_scroll = 0;
                    self.selection = None;
                    if let Some(b) = &self.backend {
                        b.key(&bytes);
                    }
                }
            }
            Focus::Disasm | Focus::Memory => self.debug_key(k),
        }
    }

    pub fn on_paste(&mut self, text: String) {
        match &mut self.modal {
            Modal::Prompt(p) => {
                input::insert_str(&mut p.text, &mut p.cursor, &text);
                p.error.clear();
            }
            Modal::Picker(p, _) => {
                if p.fresh {
                    p.fresh = false;
                    p.set_name(String::new());
                }
                input::insert_str(&mut p.name, &mut p.cursor, &text);
            }
            Modal::Settings(d) => d.paste(&text),
            Modal::Palette(p) => {
                input::insert_str(&mut p.text, &mut p.cursor, &text);
                p.sel = 0;
            }
            Modal::Message(_) | Modal::Confirm(_) | Modal::Context(_) => {}
            Modal::None => {
                if self.focus == Focus::Console && self.menu.is_none() {
                    // a program that asked for it (bash, vim) is told where the paste starts and ends
                    let (open, close) = if self.console.bracketed_paste() { ("\x1b[200~", "\x1b[201~") } else { ("", "") };
                    if let Some(b) = &self.backend {
                        b.key(format!("{open}{}{close}", text.replace("\r\n", "\n").replace('\r', "\n")).as_bytes());
                    }
                }
            }
        }
    }

    /// Quit, but ask first when a machine that is running or paused would be thrown away. This is
    /// what the single `q` key does; Ctrl-Q and File > Quit are deliberate and quit at once.
    fn request_quit(&mut self) {
        if matches!(self.state(), Some(RunState::Running | RunState::Paused)) {
            self.modal = Modal::Confirm(Confirm {
                title: "Quit Pebble?".into(),
                lines: vec!["The machine is still going; its state is lost on quit.".into(), "Ctrl-Q quits without asking.".into()],
                yes: "Quit",
                kind: ConfirmKind::Quit,
                yes_focused: true,
            });
        } else {
            self.quit = true;
        }
    }

    fn cycle_focus(&mut self) {
        if self.backend.is_none() || self.layout != Layout::Debugger {
            return;
        }
        self.focus = match self.focus {
            Focus::Console => Focus::Disasm,
            Focus::Disasm => Focus::Memory,
            Focus::Memory => Focus::Console,
        };
    }

    fn debug_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        let page = (self.mem_rows.max(2) - 1) as i64;
        match k.code {
            KeyCode::Tab => self.cycle_focus(),
            KeyCode::Char('c') if ctrl => self.quit = true,
            KeyCode::Char('s') => self.do_action(Action::Step),
            KeyCode::Char('S') => self.do_action(Action::Step10),
            KeyCode::Char('c') => self.do_action(Action::Run),
            KeyCode::Char('p') => self.do_action(Action::Pause),
            KeyCode::Char('r') => self.do_action(Action::Reset),
            KeyCode::Char('b') => self.do_action(Action::ToggleBreakpoint),
            KeyCode::Char('g') => self.do_action(Action::GotoAddress),
            KeyCode::Char('u') => self.do_action(Action::RunToCursor),
            KeyCode::Char('f') => {
                self.lower = match self.lower {
                    Lower::Memory => Lower::Screen,
                    Lower::Screen => Lower::Csrs,
                    Lower::Csrs => Lower::Breaks,
                    Lower::Breaks => Lower::Memory,
                }
            }
            KeyCode::Char('.') => self.do_action(Action::FollowPc),
            KeyCode::Char('q') => self.request_quit(),
            KeyCode::Char('z') => self.do_action(Action::ZoomPane),
            KeyCode::Up => self.scroll_focused(-1),
            KeyCode::Down => self.scroll_focused(1),
            KeyCode::PageUp => self.scroll_focused(-page),
            KeyCode::PageDown => self.scroll_focused(page),
            KeyCode::Home if self.focus == Focus::Memory => self.mem_addr = RAM_BASE,
            _ => {}
        }
    }

    /// Scroll the focused pane by `n` rows.
    fn scroll_focused(&mut self, n: i64) {
        match self.focus {
            Focus::Memory => self.scroll_memory(n),
            Focus::Disasm => self.scroll_dis(n),
            Focus::Console => {}
        }
    }

    pub fn scroll_memory(&mut self, rows: i64) {
        let ram = self.snap.as_ref().map_or(0, |s| s.ram);
        let step = (self.mem_bpr as i64) * rows;
        let max = RAM_BASE as i64 + ram as i64 - 1;
        self.mem_addr = (self.mem_addr as i64 + step).clamp(RAM_BASE as i64, max.max(RAM_BASE as i64)) as u64;
    }

    pub fn scroll_dis(&mut self, n: i64) {
        if self.dis_anchor.is_none() {
            // leave following the program counter: stay where the listing is now
            let Some(s) = &self.snap else { return };
            self.dis_anchor = Some(s.dis_start);
        }
        self.dis_shift = (self.dis_shift as i64 + n).clamp(-10_000, 10_000) as i32;
    }

    // ---- menus

    pub fn open_menu(&mut self, i: usize) {
        let first = MENUS[i].items.iter().position(|it| it.action.is_some_and(|a| self.enabled(a))).unwrap_or(0);
        self.menu = Some(MenuState { menu: i, item: first });
    }

    /// Move the lit item by `dir` (1 or -1), skipping separators and disabled items.
    fn menu_step(&mut self, dir: i32) {
        let Some(m) = self.menu else { return };
        let items = MENUS[m.menu].items;
        let n = items.len() as i32;
        let mut i = m.item as i32;
        for _ in 0..n {
            i = (i + dir).rem_euclid(n);
            if items[i as usize].action.is_some_and(|a| self.enabled(a)) {
                self.menu = Some(MenuState { item: i as usize, ..m });
                return;
            }
        }
    }

    fn menu_key(&mut self, k: KeyEvent) {
        let Some(m) = self.menu else { return };
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let n = MENUS.len();
        match k.code {
            KeyCode::Esc | KeyCode::F(10) => self.menu = None,
            KeyCode::Left => self.open_menu((m.menu + n - 1) % n),
            KeyCode::Right => self.open_menu((m.menu + 1) % n),
            KeyCode::Up => self.menu_step(-1),
            KeyCode::Down => self.menu_step(1),
            KeyCode::Enter => {
                if let Some(a) = MENUS[m.menu].items.get(m.item).and_then(|it| it.action) {
                    self.do_action(a);
                }
            }
            KeyCode::Char(c) if alt => {
                if let Some(i) = MENUS.iter().position(|d| d.hot == c.to_ascii_lowercase()) {
                    self.open_menu(i);
                }
            }
            KeyCode::Char(c) => {
                // the underlined letter of an item picks it
                let c = c.to_ascii_lowercase();
                let def = &MENUS[m.menu];
                let pick = def.items.iter().zip(mnemonics(def)).find_map(|(it, mn)| {
                    let letter = it.label.chars().nth(mn?)?.to_ascii_lowercase();
                    (letter == c && it.action.is_some_and(|a| self.enabled(a))).then_some(it.action)
                });
                if let Some(Some(a)) = pick {
                    self.do_action(a);
                }
            }
            _ => {}
        }
    }

    // ---- dialogs

    fn modal_key(&mut self, k: KeyEvent) {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match std::mem::replace(&mut self.modal, Modal::None) {
            Modal::None => {}
            Modal::Message(mut m) => {
                let page = m.rows.max(2) as i64 - 1;
                match k.code {
                    KeyCode::Esc | KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Char('q') => return,
                    KeyCode::Up => m.scroll_by(-1),
                    KeyCode::Down => m.scroll_by(1),
                    KeyCode::PageUp => m.scroll_by(-page),
                    KeyCode::PageDown => m.scroll_by(page),
                    KeyCode::Home => m.scroll_by(i64::MIN / 2),
                    KeyCode::End => m.scroll_by(i64::MAX / 2),
                    _ => {}
                }
                self.modal = Modal::Message(m);
            }
            Modal::Context(mut c) => {
                let n = c.items.len();
                let usable = |c: &Context, i: usize| c.items[i].2;
                match k.code {
                    KeyCode::Esc => return,
                    KeyCode::Enter => {
                        if let Some((_, a, true)) = c.items.get(c.sel).cloned() {
                            self.run_context(a);
                            return;
                        }
                    }
                    KeyCode::Up | KeyCode::Down | KeyCode::Tab | KeyCode::BackTab => {
                        let step: isize = if matches!(k.code, KeyCode::Up | KeyCode::BackTab) { -1 } else { 1 };
                        let mut i = c.sel as isize;
                        for _ in 0..n {
                            i = (i + step).rem_euclid(n as isize);
                            if usable(&c, i as usize) {
                                c.sel = i as usize;
                                break;
                            }
                        }
                    }
                    _ => {}
                }
                self.modal = Modal::Context(c);
            }
            Modal::Palette(mut p) => {
                let n = self.palette_items(&p.text).len();
                let page = p.rows.max(2) - 1;
                match k.code {
                    KeyCode::Esc => return,
                    KeyCode::Enter => {
                        if let Some(it) = self.palette_items(&p.text).get(p.sel) {
                            self.do_action(it.action);
                        }
                        return;
                    }
                    KeyCode::Up => p.sel = p.sel.saturating_sub(1),
                    KeyCode::Down => p.sel = (p.sel + 1).min(n.saturating_sub(1)),
                    KeyCode::PageUp => p.sel = p.sel.saturating_sub(page),
                    KeyCode::PageDown => p.sel = (p.sel + page).min(n.saturating_sub(1)),
                    _ => {
                        if input::edit(&mut p.text, &mut p.cursor, &k) {
                            p.sel = 0;
                            p.scroll = 0;
                        }
                    }
                }
                self.modal = Modal::Palette(p);
            }
            Modal::Confirm(mut c) => match k.code {
                KeyCode::Enter if !c.yes_focused => {}
                KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                    c.yes_focused = !c.yes_focused;
                    self.modal = Modal::Confirm(c);
                }
                KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => self.confirmed(c.kind),
                // the key that asked is also a yes: `q` twice quits
                KeyCode::Char('q') if c.kind == ConfirmKind::Quit => self.confirmed(c.kind),
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {}
                _ => self.modal = Modal::Confirm(c),
            },
            Modal::Picker(mut p, ret) => match p.key(k) {
                Outcome::Open => self.modal = Modal::Picker(p, ret),
                Outcome::Cancel => self.modal = ret.map_or(Modal::None, |d| Modal::Settings(*d)),
                Outcome::Chosen(path) => self.picked(p.purpose, path, ret),
            },
            Modal::Prompt(mut p) => match k.code {
                KeyCode::Esc => {}
                KeyCode::Enter => self.submit_prompt(p),
                _ => {
                    if input::edit(&mut p.text, &mut p.cursor, &k) {
                        p.error.clear();
                    }
                    self.modal = Modal::Prompt(p);
                }
            },
            Modal::Settings(mut d) if d.button.is_some() => {
                // a button has the keyboard: Enter or Space presses it, Tab and the arrows go on
                match k.code {
                    KeyCode::Esc => return,
                    KeyCode::Enter | KeyCode::Char(' ') => {
                        if d.button == Some(0) {
                            return self.apply_settings(d);
                        }
                        return;
                    }
                    KeyCode::Tab | KeyCode::Down | KeyCode::Right => d.move_sel(1),
                    KeyCode::BackTab | KeyCode::Up | KeyCode::Left => d.move_sel(-1),
                    _ => {}
                }
                self.modal = Modal::Settings(d);
            }
            Modal::Settings(mut d) => {
                let f = d.field();
                match k.code {
                    KeyCode::Esc => return,
                    KeyCode::Enter => return self.apply_settings(d),
                    KeyCode::Tab | KeyCode::Down => d.move_sel(1),
                    KeyCode::BackTab | KeyCode::Up => d.move_sel(-1),
                    KeyCode::Left if f.kind() == Kind::Choice || f.kind() == Kind::Bool => d.toggle_dir(f, false),
                    KeyCode::Right if f.kind() == Kind::Choice || f.kind() == Kind::Bool => d.toggle_dir(f, true),
                    KeyCode::Char(' ') if f.kind() == Kind::Choice || f.kind() == Kind::Bool => d.toggle(f),
                    KeyCode::F(4) => return self.browse_setting(d),
                    KeyCode::Char('b') if ctrl => return self.browse_setting(d),
                    _ => {
                        d.edit(&k);
                    }
                }
                self.modal = Modal::Settings(d);
            }
        }
    }

    /// Open the `i`th recent program (a file that is gone is said so, and dropped from the list).
    fn open_recent(&mut self, i: usize) {
        let Some(path) = self.settings.recent.get(i).cloned() else { return };
        if !Path::new(&path).is_file() {
            self.settings.recent.remove(i);
            let _ = self.save_settings();
            self.fail(format!("{path}: no such file any more"));
            return;
        }
        if let Err(e) = self.load_program(Path::new(&path), None) {
            self.fail(e);
        }
    }

    // ---- selecting console text

    /// The selection's ends in reading order.
    pub fn selection_ends(&self) -> Option<((usize, usize), (usize, usize))> {
        let (a, b) = self.selection?;
        Some(if a <= b { (a, b) } else { (b, a) })
    }

    /// Is the console cell at (`row`, `col`) selected?
    pub fn is_selected(&self, row: usize, col: usize) -> bool {
        self.selection_ends().is_some_and(|(a, b)| (row, col) >= a && (row, col) <= b)
    }

    /// The selected text. Rows are joined with a newline, except where the console wrapped a long line (that
    /// is one line of text again); blanks at the end of a row are dropped.
    pub fn selection_text(&self) -> String {
        let Some((a, b)) = self.selection_ends() else { return String::new() };
        let cols = (self.console_inner.width as usize).max(1);
        let mut out = String::new();
        for r in a.0..=b.0 {
            let Some(line) = self.console.line_at(r) else { break };
            let from = if r == a.0 { a.1 } else { 0 };
            let to = if r == b.0 { b.1 } else { usize::MAX };
            // rows made when the pane was wider can be longer than it is now; the pane is what is shown
            let text: String = line.cells.iter().take(cols).enumerate().filter(|(x, _)| *x >= from && *x <= to).map(|(_, c)| c.ch).collect();
            if line.wrapped && r < b.0 {
                out.push_str(&text);
            } else {
                out.push_str(text.trim_end());
                if r < b.0 {
                    out.push('\n');
                }
            }
        }
        out
    }

    /// Where the console's view starts, counting rows as the selection does.
    pub fn console_view_start(&self) -> usize {
        self.console.view_start(self.console_inner.height as usize, self.console_scroll)
    }

    /// The console cell under a screen position, if it is over the console's text.
    fn console_cell(&self, col: u16, row: u16, clamp: bool) -> Option<(usize, usize)> {
        let r = self.console_inner;
        if r.width == 0 || r.height == 0 {
            return None;
        }
        let inside = r.contains(Position { x: col, y: row });
        if !inside && !clamp {
            return None;
        }
        let c = col.clamp(r.x, r.right() - 1) - r.x;
        let y = row.clamp(r.y, r.bottom() - 1) - r.y;
        Some((self.console_view_start() + y as usize, c as usize))
    }

    /// Put the selection on the host's clipboard.
    fn copy_selection(&mut self) {
        let text = self.selection_text();
        if text.is_empty() {
            self.say("nothing is selected: drag over the console text");
        } else {
            self.say(format!("copied {} characters (if your terminal allows it)", text.chars().count()));
            self.clipboard = Some(text);
        }
    }

    /// Select the word (or run of spaces) at a cell, and copy it.
    /// Select the whole row at a cell, and copy it.
    fn select_line(&mut self, (row, _): (usize, usize)) {
        let Some(line) = self.console.line_at(row) else { return };
        let last = line.cells.len().min((self.console_inner.width as usize).max(1)).saturating_sub(1);
        self.selection = Some(((row, 0), (row, last)));
        self.copy_selection();
    }

    fn select_word(&mut self, (row, col): (usize, usize)) {
        let Some(line) = self.console.line_at(row) else { return };
        let cells: Vec<char> = line.cells.iter().take((self.console_inner.width as usize).max(1)).map(|c| c.ch).collect();
        let Some(&at) = cells.get(col) else { return };
        let class = |c: char| c.is_whitespace();
        let mut a = col;
        while a > 0 && class(cells[a - 1]) == class(at) {
            a -= 1;
        }
        let mut b = col;
        while b + 1 < cells.len() && class(cells[b + 1]) == class(at) {
            b += 1;
        }
        self.selection = Some(((row, a), (row, b)));
        self.copy_selection();
    }

    fn confirmed(&mut self, kind: ConfirmKind) {
        match kind {
            ConfirmKind::Quit => self.quit = true,
        }
    }

    /// Open the file picker for the settings field that is selected.
    fn browse_setting(&mut self, d: SettingsDlg) {
        let (title, purpose, cur) = match d.field() {
            Field::Disk => ("Disk image (a new name makes one)", Purpose::SettingsDisk, d.s.disk.clone()),
            Field::Wav => ("WAV file for the sound", Purpose::SettingsWav, d.s.wav.clone()),
            Field::Snapshot => ("Snapshot file", Purpose::SettingsSnapshot, d.s.snapshot.clone()),
            Field::Kernel => ("Kernel (a Linux Image, ELF or flat binary)", Purpose::SettingsKernel, d.s.kernel.clone()),
            Field::Initrd => ("Initramfs (a cpio archive)", Purpose::SettingsInitrd, d.s.initrd.clone()),
            Field::Firmware => ("OpenSBI firmware (fw_dynamic.bin)", Purpose::SettingsFirmware, d.s.firmware.clone()),
            _ => {
                self.modal = Modal::Settings(d);
                return;
            }
        };
        self.open_picker(title, purpose, &cur, Some(Box::new(d)));
    }

    // ---- mouse

    fn hit_at(&self, col: u16, row: u16) -> Option<Hit> {
        let p = Position { x: col, y: row };
        self.hits.iter().rev().find(|(r, _)| r.contains(p)).map(|(_, h)| *h)
    }

    pub fn on_mouse(&mut self, m: MouseEvent) {
        let hit = self.hit_at(m.column, m.row);
        match m.kind {
            MouseEventKind::Moved => {
                if let (Modal::Context(c), Some(Hit::ContextItem(i))) = (&mut self.modal, hit) {
                    if c.items.get(i).is_some_and(|it| it.2) {
                        c.sel = i;
                    }
                }
                if let Some(ms) = self.menu {
                    match hit {
                        Some(Hit::MenuTitle(i)) if i != ms.menu => self.open_menu(i),
                        Some(Hit::MenuItem(mi, it)) if mi == ms.menu && MENUS[mi].items[it].action.is_some_and(|a| self.enabled(a)) => {
                            self.menu = Some(MenuState { menu: mi, item: it });
                        }
                        _ => {}
                    }
                }
            }
            MouseEventKind::Down(MouseButton::Right) => self.right_click(m, hit),
            MouseEventKind::Down(MouseButton::Left) => self.click(m, hit),
            MouseEventKind::Drag(MouseButton::Left) => {
                if let Some(d) = self.drag {
                    self.drag_to(d, m.column, m.row);
                    return;
                }
                if let Some(anchor) = self.sel_anchor {
                    // dragging past the top or bottom edge scrolls (further past, faster)
                    let r = self.console_inner;
                    if m.row < r.y {
                        self.console_scroll = (self.console_scroll + (r.y - m.row).min(5) as usize).min(self.console.max_scroll());
                    } else if m.row >= r.bottom() {
                        self.console_scroll = self.console_scroll.saturating_sub((m.row - r.bottom() + 1).min(5) as usize);
                    }
                    if let Some(at) = self.console_cell(m.column, m.row, true) {
                        self.selection = (at != anchor).then_some((anchor, at));
                    }
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.drag = None;
                if self.sel_anchor.take().is_some() && self.selection.is_some() {
                    self.copy_selection();
                }
            }
            MouseEventKind::ScrollUp => self.wheel(-1, hit),
            MouseEventKind::ScrollDown => self.wheel(1, hit),
            _ => {}
        }
    }

    fn wheel(&mut self, dir: i64, hit: Option<Hit>) {
        if let Modal::Picker(p, _) = &mut self.modal {
            p.scroll_by(3 * dir as i32);
            return;
        }
        if let Modal::Message(m) = &mut self.modal {
            m.scroll_by(3 * dir);
            return;
        }
        if let Modal::Palette(p) = &self.modal {
            let n = self.palette_items(&p.text).len();
            if let Modal::Palette(p) = &mut self.modal {
                p.sel = (p.sel as i64 + 3 * dir).clamp(0, n.saturating_sub(1) as i64) as usize;
            }
            return;
        }
        if !matches!(self.modal, Modal::None) || self.menu.is_some() {
            return;
        }
        match hit {
            Some(Hit::Pane(Focus::Console)) => {
                self.console_scroll = if dir < 0 { self.console_scroll + 3 } else { self.console_scroll.saturating_sub(3) };
            }
            Some(Hit::Pane(Focus::Memory)) | Some(Hit::LowerPane) if self.lower == Lower::Memory => self.scroll_memory(3 * dir),
            Some(Hit::Pane(Focus::Disasm)) | Some(Hit::DisGutter(_)) => self.scroll_dis(3 * dir),
            Some(Hit::Regs) => self.reg_scroll = (self.reg_scroll as i64 + 3 * dir).clamp(0, 32) as usize,
            _ => {}
        }
    }

    /// A right-click: a small menu of what can be done with what is under the mouse.
    fn right_click(&mut self, m: MouseEvent, hit: Option<Hit>) {
        if !matches!(self.modal, Modal::None | Modal::Context(_)) {
            return;
        }
        self.menu = None;
        let paused = matches!(self.state(), Some(RunState::Paused));
        let bp = |app: &App, a: u64| app.snap.as_ref().is_some_and(|s| s.breakpoints.contains(&a));
        let items: Vec<(String, ContextAction, bool)> = match hit {
            Some(Hit::DisRow(a) | Hit::DisGutter(a)) => {
                self.focus = Focus::Disasm;
                self.dis_cursor = Some(a);
                vec![
                    (if bp(self, a) { "Remove breakpoint" } else { "Set breakpoint" }.into(), ContextAction::ToggleBreak(a), true),
                    ("Run to here".into(), ContextAction::RunTo(a), paused),
                    ("Show in memory".into(), ContextAction::ShowInMemory(a), true),
                    ("Copy address".into(), ContextAction::CopyAddress(a), true),
                ]
            }
            Some(Hit::BreakRow(a) | Hit::BreakDel(a)) => vec![
                ("Show in listing".into(), ContextAction::ShowInListing(a), true),
                ("Remove breakpoint".into(), ContextAction::ToggleBreak(a), true),
                ("Copy address".into(), ContextAction::CopyAddress(a), true),
            ],
            Some(Hit::Pane(Focus::Console)) if self.layout != Layout::Screen => vec![
                ("Copy selection".into(), ContextAction::CopySelection, self.selection.is_some()),
                ("Copy console text".into(), ContextAction::CopyConsole, true),
                ("Clear console".into(), ContextAction::ClearConsole, true),
            ],
            _ => {
                self.modal = Modal::None;
                return;
            }
        };
        let sel = items.iter().position(|i| i.2).unwrap_or(0);
        self.modal = Modal::Context(Context { x: m.column, y: m.row, items, sel });
    }

    /// Do what a right-click menu item says.
    fn run_context(&mut self, a: ContextAction) {
        match a {
            ContextAction::ToggleBreak(addr) => {
                let on = self.snap.as_ref().is_some_and(|s| !s.breakpoints.contains(&addr));
                self.send(Cmd::Break(addr, on));
            }
            ContextAction::RunTo(addr) => {
                self.dis_cursor = Some(addr);
                self.do_action(Action::RunToCursor);
            }
            ContextAction::ShowInMemory(addr) => {
                let ram = self.snap.as_ref().map_or(0, |s| s.ram);
                if addr < RAM_BASE || addr >= RAM_BASE + ram {
                    self.fail(format!("{addr:#x} is not in RAM ({RAM_BASE:#x}..{:#x})", RAM_BASE + ram));
                } else {
                    self.mem_addr = addr & !(self.mem_bpr as u64 - 1);
                    self.focus = Focus::Memory;
                    self.lower = Lower::Memory;
                }
            }
            ContextAction::ShowInListing(addr) => {
                self.focus = Focus::Disasm;
                self.dis_anchor = Some(addr);
                self.dis_shift = 0;
                self.dis_cursor = Some(addr);
            }
            ContextAction::CopyAddress(addr) => {
                self.clipboard = Some(format!("{addr:#x}"));
                self.say(format!("copied {addr:#x} (if your terminal allows it)"));
            }
            ContextAction::CopySelection => self.copy_selection(),
            ContextAction::CopyConsole => self.do_action(Action::CopyConsole),
            ContextAction::ClearConsole => self.do_action(Action::ClearConsole),
        }
    }

    /// Move a dragged border to where the mouse is, keeping every pane big enough to use.
    fn drag_to(&mut self, d: Drag, col: u16, row: u16) {
        match d {
            Drag::Rows => {
                let a = self.split_area;
                if a.height > 4 {
                    let pct = (row.saturating_sub(a.y) as u32 + 1) * 100 / a.height as u32;
                    self.split = Some(pct.clamp(15, 85) as u16);
                }
            }
            Drag::Column => {
                let a = self.debug_area;
                if a.width >= 64 {
                    self.col_w = Some(a.right().saturating_sub(col).clamp(30, a.width - 30));
                }
            }
            Drag::Regs => {
                let a = self.right_area;
                if a.height >= 12 {
                    self.regs_h = Some((row.saturating_sub(a.y) + 1).clamp(6, a.height - 5));
                }
            }
        }
    }

    fn click(&mut self, m: MouseEvent, hit: Option<Hit>) {
        let now = Instant::now();
        let repeat = self.last_click.is_some_and(|(t, c, r)| now.duration_since(t) < DOUBLE_CLICK && c == m.column && r == m.row);
        // a third quick click is a triple click; a fourth starts again
        self.click_count = if repeat && self.click_count < 3 { self.click_count + 1 } else { 1 };
        let double = self.click_count == 2;
        self.last_click = Some((now, m.column, m.row));

        if !matches!(self.modal, Modal::None) {
            return self.modal_click(hit, double);
        }
        if let Some(ms) = self.menu {
            match hit {
                Some(Hit::MenuItem(mi, it)) => {
                    if let Some(a) = MENUS[mi].items[it].action {
                        self.do_action(a);
                    }
                }
                Some(Hit::MenuTitle(i)) if i == ms.menu => self.menu = None,
                Some(Hit::MenuTitle(i)) => self.open_menu(i),
                _ => self.menu = None,
            }
            return;
        }
        if !matches!(hit, Some(Hit::MenuTitle(_))) {
            self.selection = None; // a menu can still copy it
        }
        match hit {
            Some(Hit::MenuTitle(i)) => self.open_menu(i),
            Some(Hit::Pane(f)) => {
                if self.layout == Layout::Debugger {
                    self.focus = f;
                }
                // pressing in the console starts a selection; twice quickly takes a word, three times the row
                if f == Focus::Console && self.layout != Layout::Screen {
                    if let Some(at) = self.console_cell(m.column, m.row, false) {
                        match self.click_count {
                            2 => self.select_word(at),
                            3 => self.select_line(at),
                            _ => self.sel_anchor = Some(at),
                        }
                    }
                }
            }
            Some(Hit::DisGutter(addr)) => {
                self.focus = Focus::Disasm;
                let on = self.snap.as_ref().is_some_and(|s| !s.breakpoints.contains(&addr));
                self.send(Cmd::Break(addr, on));
            }
            Some(Hit::DisRow(addr)) => {
                self.focus = Focus::Disasm;
                self.dis_cursor = Some(addr);
            }
            Some(h @ (Hit::Splitter | Hit::ColSplitter | Hit::RegsSplitter)) => {
                let d = match h {
                    Hit::Splitter => Drag::Rows,
                    Hit::ColSplitter => Drag::Column,
                    _ => Drag::Regs,
                };
                if double {
                    // back to the automatic size
                    match d {
                        Drag::Rows => self.split = None,
                        Drag::Column => self.col_w = None,
                        Drag::Regs => self.regs_h = None,
                    }
                } else {
                    self.drag = Some(d);
                }
            }
            Some(Hit::BreakRow(addr)) => {
                self.focus = Focus::Disasm;
                self.dis_anchor = Some(addr);
                self.dis_shift = 0;
                self.dis_cursor = Some(addr);
            }
            Some(Hit::BreakDel(addr)) => self.send(Cmd::Break(addr, false)),
            Some(Hit::OpenProgramButton) => self.do_action(Action::OpenProgram),
            Some(Hit::BootButton) => self.do_action(Action::BootKernel),
            Some(Hit::Recent(i)) => self.open_recent(i),
            _ => {}
        }
    }

    fn modal_click(&mut self, hit: Option<Hit>, double: bool) {
        match std::mem::replace(&mut self.modal, Modal::None) {
            Modal::None => {}
            Modal::Message(m) => {
                if hit != Some(Hit::MsgOk) {
                    self.modal = Modal::Message(m);
                }
            }
            Modal::Context(c) => {
                // a click on an item that can be used runs it; anywhere else closes the menu
                if let Some(Hit::ContextItem(i)) = hit {
                    match c.items.get(i).cloned() {
                        Some((_, a, true)) => self.run_context(a),
                        _ => self.modal = Modal::Context(c),
                    }
                }
            }
            Modal::Palette(p) => match hit {
                Some(Hit::PaletteRow(i)) => {
                    if let Some(it) = self.palette_items(&p.text).get(i) {
                        self.do_action(it.action);
                    }
                }
                _ => self.modal = Modal::Palette(p),
            },
            Modal::Confirm(c) => match hit {
                Some(Hit::ConfirmYes) => self.confirmed(c.kind),
                Some(Hit::ConfirmNo) => {}
                _ => self.modal = Modal::Confirm(c),
            },
            Modal::Picker(mut p, ret) => {
                let outcome = match hit {
                    Some(Hit::PickRow(i)) if double => p.open_row(i),
                    Some(Hit::PickRow(i)) => {
                        p.select(i);
                        if let Some(e) = p.entries.get(i).filter(|e| !e.dir) {
                            p.set_name(e.name.clone());
                        }
                        Outcome::Open
                    }
                    Some(Hit::PickUp) => {
                        p.go_up();
                        Outcome::Open
                    }
                    Some(Hit::PickHidden) => {
                        p.toggle_hidden();
                        Outcome::Open
                    }
                    Some(Hit::PickOk) => p.accept(),
                    Some(Hit::PickCancel) => Outcome::Cancel,
                    _ => Outcome::Open,
                };
                match outcome {
                    Outcome::Open => self.modal = Modal::Picker(p, ret),
                    Outcome::Cancel => self.modal = ret.map_or(Modal::None, |d| Modal::Settings(*d)),
                    Outcome::Chosen(path) => self.picked(p.purpose, path, ret),
                }
            }
            Modal::Prompt(p) => match hit {
                Some(Hit::PromptOk) => self.submit_prompt(p),
                Some(Hit::PromptCancel) => {}
                _ => self.modal = Modal::Prompt(p),
            },
            Modal::Settings(mut d) => match hit {
                Some(Hit::SetField(i)) => {
                    d.select(i);
                    let f = FIELDS[i];
                    if matches!(f.kind(), Kind::Bool | Kind::Choice) {
                        d.toggle(f);
                    }
                    self.modal = Modal::Settings(d);
                }
                Some(Hit::SetBrowse(i)) => {
                    d.select(i);
                    self.browse_setting(d);
                }
                Some(Hit::SetOk) => self.apply_settings(d),
                Some(Hit::SetCancel) => {}
                _ => self.modal = Modal::Settings(d),
            },
        }
    }
}

pub fn help_message() -> Message {
    let l = |s: &str| s.to_string();
    Message::new(
        "Keys",
        vec![
            l("Anywhere"),
            l("  F10 or Alt-F/E/M/V/H   open a menu          Ctrl-Q   quit"),
            l("  F3 open program   F4 attach disk   F2 next pane   F1 this help"),
            l("  F5 run   F6 pause   F7 step   F8 step 10   F9 reset"),
            l("  Alt-Z zoom the focused pane to the whole screen (again to undo)"),
            l("  Alt-P command palette: type a few letters of any menu command"),
            l("  Drag the border under the console to resize it (double-click resets)"),
            l("  Drag over console text to select and copy it (it follows the text when you scroll;"),
            l("    drag past the edge to scroll); double-click a word, triple-click a row; Alt-C copies again"),
            l("  Right-click an instruction, a breakpoint or the console for a menu of what to do with it"),
            l("  Drag the borders of the registers and of the right-hand column to resize them"),
            l(""),
            l("Console pane (the guest's keyboard)"),
            l("  every key goes to the program, so Ctrl-C reaches it too."),
            l("  Mouse wheel scrolls back. Paste with your terminal's paste."),
            l(""),
            l("Disassembly and memory panes (click one, or F2)"),
            l("  s step   S step 10   c continue   p pause   r reset"),
            l("  b toggle breakpoint at pc   g go to address   . follow pc"),
            l("  f cycle the lower pane (memory, display, CSRs, breakpoints)   z zoom"),
            l("  u run to the instruction last clicked in the listing"),
            l("  arrows, PgUp, PgDn, mouse wheel scroll   Tab next pane"),
            l("  q quit (asks first while the machine is going)"),
            l("  click an address in the disassembly to set a breakpoint"),
            l(""),
            l("Menus and dialogs"),
            l("  Up/Down/Left/Right move, Enter picks, Esc closes; the mouse works"),
            l("  Text fields: Left/Right/Home/End move, Del and Backspace delete,"),
            l("    Ctrl-Left/Right or Alt-B/F by word, Ctrl-W word, Ctrl-U to start, Ctrl-K to end"),
            l("  File picker: type a name, Tab completes, Alt-Up parent, Alt-H hidden"),
            l("  Settings: Tab/Up/Down fields, Space toggles, F4 browse, Enter OK"),
            l("  Settings > Boot with OpenSBI: pick a kernel and initramfs to boot Linux"),
            l(""),
            l("This list scrolls: Up, Down, PgUp, PgDn, Home, End or the mouse wheel."),
        ],
    )
}

pub fn about_message() -> Message {
    Message::new(
        "About Pebble",
        vec![
            format!("Pebble {}", env!("CARGO_PKG_VERSION")),
            "A 64-bit RISC-V (RV64IMAC, Sv39) virtual computer with a".into(),
            "console, keyboard, timer, disk, sound and display.".into(),
            String::new(),
            "Run a program headless with `pebble run`; see `pebble help`.".into(),
        ],
    )
}

/// A short name for the machine mode.
pub fn prv_name(prv: u8) -> &'static str {
    match prv {
        0 => "U",
        1 => "S",
        3 => "M",
        _ => "?",
    }
}

/// `DiskSpec` for display.
pub fn disk_label(d: &Option<DiskSpec>) -> String {
    d.as_ref().map_or_else(|| "none".to_string(), |d| d.path.clone())
}
