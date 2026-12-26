//! The emulator's configuration, as the settings dialog edits it and as it is kept on disk.

use super::input;
use super::machine::{BootSpec, DiskSpec, MachineConfig, Program};
use crate::audio::AudioOpts;
use crate::util::{parse_bytes, parse_ram};
use ratatui::crossterm::event::KeyEvent;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU8;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Boot a kernel under OpenSBI (with `kernel`) instead of running a program directly.
    pub opensbi: bool,
    /// The kernel: a Linux `Image`, an ELF file or a flat binary.
    pub kernel: String,
    /// The initial RAM disk (empty: none).
    pub initrd: String,
    /// The kernel's command line.
    pub boot_args: String,
    /// The OpenSBI firmware file (empty: look in the usual places).
    pub firmware: String,
    /// RAM size as typed (`16M`).
    pub ram: String,
    /// The timer counts instructions instead of following the host clock.
    pub steps_timer: bool,
    /// With `steps_timer`: instructions per timer tick.
    pub steps_per_tick: String,
    /// The disk image to attach (empty: none).
    pub disk: String,
    /// The size to create the disk image with if it does not exist.
    pub disk_size: String,
    /// Play the sound device through the host's player.
    pub audio_play: bool,
    /// How loud the live sound is, in percent (0 to 100). It changes while the machine runs.
    pub volume: String,
    /// Also write the sound to this WAV file (empty: don't).
    pub wav: String,
    /// Run a program as soon as it is loaded.
    pub autorun: bool,
    /// The file `Save snapshot` and `Load snapshot` start from.
    pub snapshot: String,
    /// The folder the file picker opened last.
    pub last_dir: String,
    /// The colours: one of `theme::THEMES`.
    pub theme: String,
    /// The programs opened last, newest first (the welcome screen lists them).
    pub recent: Vec<String>,
}

/// How many recent programs are kept.
pub const RECENT_MAX: usize = 5;

impl Default for Settings {
    fn default() -> Self {
        Settings {
            opensbi: false,
            kernel: String::new(),
            initrd: String::new(),
            boot_args: DEFAULT_BOOT_ARGS.into(),
            firmware: String::new(),
            ram: "16M".into(),
            steps_timer: false,
            steps_per_tick: "1".into(),
            disk: String::new(),
            disk_size: "1M".into(),
            audio_play: false,
            volume: "100".into(),
            wav: String::new(),
            autorun: false,
            snapshot: "pebble.snap".into(),
            last_dir: String::new(),
            theme: "auto".into(),
            recent: Vec::new(),
        }
    }
}

/// What the kernel is told when nothing else is set.
pub const DEFAULT_BOOT_ARGS: &str = "console=ttyS0 earlycon";

/// The RAM a kernel is given when OpenSBI boot is switched on and the RAM setting is smaller.
pub const BOOT_RAM: &str = "128M";

/// `~` and `~/x` mean the home folder.
pub fn expand_tilde(p: &str) -> PathBuf {
    if p == "~" || p.starts_with("~/") {
        if let Some(home) = std::env::var_os("HOME") {
            return Path::new(&home).join(p.trim_start_matches('~').trim_start_matches('/'));
        }
    }
    PathBuf::from(p)
}

impl Settings {
    /// Is there a kernel to boot (OpenSBI is on and a kernel is named)?
    pub fn boots(&self) -> bool {
        self.opensbi && !self.kernel.trim().is_empty()
    }

    /// Read the firmware, kernel and initramfs the settings name. A missing file is an error that
    /// says which one.
    pub fn boot_spec(&self) -> Result<BootSpec, String> {
        let read = |what: &str, path: &Path| std::fs::read(path).map_err(|e| format!("{what}: {}: {e}", path.display()));
        let kernel_path = expand_tilde(self.kernel.trim());
        let firmware_path = match self.firmware.trim() {
            "" => crate::boot::find_firmware().ok_or(crate::boot::NO_FIRMWARE)?,
            f => expand_tilde(f),
        };
        let initrd = match self.initrd.trim() {
            "" => None,
            i => Some(read("Initramfs", &expand_tilde(i))?),
        };
        Ok(BootSpec {
            name: kernel_path.file_name().map_or_else(|| self.kernel.clone(), |n| n.to_string_lossy().into_owned()),
            firmware: read("OpenSBI firmware", &firmware_path)?,
            kernel: read("Kernel", &kernel_path)?,
            initrd,
            args: self.boot_args.clone(),
        })
    }

    /// Check the values and build the machine they describe. With `boot` the machine starts the
    /// kernel under OpenSBI; otherwise it runs `program`.
    pub fn machine(&self, program: Program, boot: bool, restore: Option<Vec<u8>>) -> Result<MachineConfig, String> {
        let ram = parse_ram(&self.ram).map_err(|e| format!("RAM: {e}"))?;
        let steps_timer = if self.steps_timer {
            match self.steps_per_tick.trim().parse::<u64>() {
                Ok(n) if n > 0 => Some(n),
                _ => return Err(format!("Instructions per tick: '{}' is not a positive number", self.steps_per_tick)),
            }
        } else {
            None
        };
        let volume = self.volume_percent()?;
        Ok(MachineConfig {
            program,
            boot: if boot { Some(self.boot_spec()?) } else { None },
            ram,
            steps_timer,
            disk: self.disk_spec()?,
            audio: AudioOpts {
                play: self.audio_play,
                volume: Arc::new(AtomicU8::new(volume)),
                wav: (!self.wav.trim().is_empty()).then(|| expand_tilde(self.wav.trim()).to_string_lossy().into_owned()),
            },
            restore,
            autorun: self.autorun,
        })
    }

    /// The volume as a number from 0 to 100.
    pub fn volume_percent(&self) -> Result<u8, String> {
        match self.volume.trim().trim_end_matches('%').trim().parse::<u8>() {
            Ok(n) if n <= 100 => Ok(n),
            _ => Err(format!("Volume: '{}' is not a number from 0 to 100", self.volume)),
        }
    }

    /// The disk to attach, if one is set; a missing file is created at `disk_size`.
    pub fn disk_spec(&self) -> Result<Option<DiskSpec>, String> {
        let d = self.disk.trim();
        if d.is_empty() {
            return Ok(None);
        }
        let path = expand_tilde(d);
        let create = if path.exists() {
            None
        } else {
            let n = parse_bytes(&self.disk_size).map_err(|e| format!("New disk size: {e}"))?;
            if n == 0 {
                return Err("New disk size: must be at least one byte".to_string());
            }
            Some(n)
        };
        Ok(Some(DiskSpec { path: path.to_string_lossy().into_owned(), create }))
    }

    /// Check everything the dialog edits (so a bad value is reported before it is kept).
    pub fn validate(&self) -> Result<(), String> {
        self.machine(Program { name: String::new(), bytes: Vec::new() }, self.boots(), None).map(|_| ())
    }

    /// Do the two differ in what is booted (so the machine must be started again from it)?
    pub fn boot_changed(&self, other: &Settings) -> bool {
        self.opensbi != other.opensbi
            || (self.opensbi
                && (self.kernel != other.kernel || self.initrd != other.initrd || self.boot_args != other.boot_args || self.firmware != other.firmware))
    }

    /// Do the two differ in anything that needs the machine rebuilt (rather than a disk swap)?
    pub fn needs_restart(&self, other: &Settings) -> bool {
        self.ram != other.ram
            || self.steps_timer != other.steps_timer
            || (self.steps_timer && self.steps_per_tick != other.steps_per_tick)
            || self.audio_play != other.audio_play
            || self.wav != other.wav
    }

    // ---- the file the settings live in

    /// `$PEBBLE_CONFIG`, else `$XDG_CONFIG_HOME/pebble/config`, else `~/.config/pebble/config`.
    pub fn config_path() -> Option<PathBuf> {
        if let Some(p) = std::env::var_os("PEBBLE_CONFIG") {
            return Some(PathBuf::from(p));
        }
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| Path::new(&h).join(".config")))?;
        Some(base.join("pebble").join("config"))
    }

    pub fn load() -> Settings {
        Settings::config_path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|t| Settings::parse(&t))
            .unwrap_or_default()
    }

    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim().to_string());
            let b = v == "true";
            match k {
                "opensbi" => s.opensbi = b,
                "kernel" => s.kernel = v,
                "initrd" => s.initrd = v,
                "boot_args" => s.boot_args = v,
                "firmware" => s.firmware = v,
                "ram" => s.ram = v,
                "steps_timer" => s.steps_timer = b,
                "steps_per_tick" => s.steps_per_tick = v,
                "disk" => s.disk = v,
                "disk_size" => s.disk_size = v,
                "audio_play" => s.audio_play = b,
                "volume" => s.volume = v,
                "wav" => s.wav = v,
                "autorun" => s.autorun = b,
                "snapshot" => s.snapshot = v,
                "last_dir" => s.last_dir = v,
                "theme" => s.theme = v,
                "recent" if !v.is_empty() && s.recent.len() < RECENT_MAX => s.recent.push(v),
                _ => {}
            }
        }
        s
    }

    pub fn to_text(&self) -> String {
        let mut t = format!(
            "# Pebble's settings (written by the terminal interface)\nopensbi={}\nkernel={}\ninitrd={}\nboot_args={}\nfirmware={}\nram={}\nsteps_timer={}\nsteps_per_tick={}\ndisk={}\ndisk_size={}\naudio_play={}\nvolume={}\nwav={}\nautorun={}\nsnapshot={}\nlast_dir={}\ntheme={}\n",
            self.opensbi, self.kernel, self.initrd, self.boot_args, self.firmware, self.ram, self.steps_timer, self.steps_per_tick, self.disk, self.disk_size, self.audio_play, self.volume, self.wav, self.autorun, self.snapshot, self.last_dir, self.theme
        );
        for r in &self.recent {
            t.push_str(&format!("recent={r}\n"));
        }
        t
    }

    /// Note that `path` was opened: it goes first in the recent list.
    pub fn remember(&mut self, path: &str) {
        self.recent.retain(|r| r != path);
        self.recent.insert(0, path.to_string());
        self.recent.truncate(RECENT_MAX);
    }

    /// Write the settings file; a failure is returned as text but is never fatal.
    pub fn save(&self) -> Result<(), String> {
        self.save_to(Settings::config_path().as_deref())
    }

    /// Write the settings to `path` (nowhere if there is none).
    pub fn save_to(&self, path: Option<&Path>) -> Result<(), String> {
        let Some(path) = path else { return Ok(()) };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        std::fs::write(path, self.to_text()).map_err(|e| format!("{}: {e}", path.display()))
    }
}

// ------------------------------------------------------------------ the dialog

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Field {
    OpenSbi,
    Kernel,
    Initrd,
    BootArgs,
    Firmware,
    Ram,
    Timer,
    Steps,
    Disk,
    DiskSize,
    Audio,
    Volume,
    Wav,
    Autorun,
    Snapshot,
    Theme,
}

pub const FIELDS: [Field; 16] = [
    Field::OpenSbi,
    Field::Kernel,
    Field::Initrd,
    Field::BootArgs,
    Field::Firmware,
    Field::Ram,
    Field::Timer,
    Field::Steps,
    Field::Autorun,
    Field::Disk,
    Field::DiskSize,
    Field::Snapshot,
    Field::Audio,
    Field::Volume,
    Field::Wav,
    Field::Theme,
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Text,
    /// Text with a Browse button.
    Path,
    Bool,
    /// Two choices, left and right.
    Choice,
}

impl Field {
    pub fn label(self) -> &'static str {
        match self {
            Field::OpenSbi => "Boot with OpenSBI",
            Field::Kernel => "  Kernel",
            Field::Initrd => "  Initramfs",
            Field::BootArgs => "  Kernel arguments",
            Field::Firmware => "  OpenSBI firmware",
            Field::Ram => "RAM size",
            Field::Timer => "Timer runs on",
            Field::Steps => "Instructions per tick",
            Field::Disk => "Disk image",
            Field::DiskSize => "New disk size",
            Field::Audio => "Play sound",
            Field::Volume => "Volume (%)",
            Field::Wav => "Also write sound to",
            Field::Autorun => "Run at once",
            Field::Snapshot => "Snapshot file",
            Field::Theme => "Colours",
        }
    }

    /// The heading the field is listed under.
    pub fn group(self) -> &'static str {
        match self {
            Field::OpenSbi | Field::Kernel | Field::Initrd | Field::BootArgs | Field::Firmware => "Boot a kernel",
            Field::Ram | Field::Timer | Field::Steps | Field::Autorun => "Machine",
            Field::Disk | Field::DiskSize | Field::Snapshot => "Storage",
            Field::Audio | Field::Volume | Field::Wav => "Sound",
            Field::Theme => "Interface",
        }
    }

    /// Does changing it restart the machine?
    pub fn restarts(self) -> bool {
        matches!(self, Field::Ram | Field::Timer | Field::Steps | Field::Audio | Field::Wav)
    }

    pub fn kind(self) -> Kind {
        match self {
            Field::Ram | Field::Steps | Field::DiskSize | Field::Volume | Field::BootArgs => Kind::Text,
            Field::Disk | Field::Wav | Field::Snapshot | Field::Kernel | Field::Initrd | Field::Firmware => Kind::Path,
            Field::Audio | Field::Autorun | Field::OpenSbi => Kind::Bool,
            Field::Timer | Field::Theme => Kind::Choice,
        }
    }

    pub fn help(self) -> &'static str {
        match self {
            Field::OpenSbi => "Boot a kernel under OpenSBI firmware instead of running one program. Choose it below. A small RAM size becomes 128M.",
            Field::Kernel => "The kernel to boot: a RISC-V Linux Image, an ELF file or a flat binary (loaded at 0x80200000). Browse with F4.",
            Field::Initrd => "An initial RAM disk (a cpio archive) for the kernel; empty for none.",
            Field::BootArgs => "The kernel's command line (console=ttyS0 sends its messages to the UART).",
            Field::Firmware => "The OpenSBI fw_dynamic binary. Empty finds it where QEMU or the distribution put it.",
            Field::Ram => "e.g. 16M, 64M, 1G. Changing it restarts the machine. A kernel needs 64M or more.",
            Field::Timer => "Host clock follows real time; instruction count is repeatable. Restarts the machine.",
            Field::Steps => "Only with the instruction count timer: how many instructions make one tick.",
            Field::Disk => "A disk image to attach (empty for none). Takes effect at once, without a restart.",
            Field::DiskSize => "The size of the image if the file above does not exist yet (e.g. 1M).",
            Field::Audio => "Play the sound live: straight to ALSA, else through paplay, pw-cat, aplay or ffplay. Restarts the machine.",
            Field::Volume => "0 to 100. Takes effect at once; it does not change what is written to a WAV file.",
            Field::Wav => "Write the sound device's output to a 16-bit mono WAV file. Restarts the machine.",
            Field::Autorun => "Start running as soon as a program is loaded, instead of paused at its first instruction.",
            Field::Snapshot => "The file the Save and Load snapshot commands offer first.",
            Field::Theme => "auto, dark, light, contrast (bold, for hard-to-read screens), mono (no colour), dusk (24-bit colour, for dark terminals) or custom (the file `theme` next to this settings file). Shown as you choose; auto is mono when NO_COLOR is set, dusk when the terminal does true colour, else dark.",
        }
    }

    /// Is the field in use with the other values as they are?
    pub fn enabled(self, s: &Settings) -> bool {
        match self {
            Field::Kernel | Field::Initrd | Field::BootArgs | Field::Firmware => s.opensbi,
            Field::Steps => s.steps_timer,
            Field::DiskSize => !s.disk.trim().is_empty(),
            _ => true,
        }
    }
}

pub struct SettingsDlg {
    pub s: Settings,
    pub sel: usize,
    /// The text cursor in the selected field (a character index; past the end means the end).
    pub cursor: usize,
    /// A button has the keyboard instead of a field: 0 is OK, 1 is Cancel.
    pub button: Option<u8>,
    pub error: String,
}

impl SettingsDlg {
    pub fn new(s: Settings) -> SettingsDlg {
        SettingsDlg { s, sel: 0, cursor: 0, button: None, error: String::new() }
    }

    pub fn field(&self) -> Field {
        FIELDS[self.sel]
    }

    pub fn text_mut(&mut self, f: Field) -> Option<&mut String> {
        Some(match f {
            Field::Kernel => &mut self.s.kernel,
            Field::Initrd => &mut self.s.initrd,
            Field::BootArgs => &mut self.s.boot_args,
            Field::Firmware => &mut self.s.firmware,
            Field::Ram => &mut self.s.ram,
            Field::Steps => &mut self.s.steps_per_tick,
            Field::Volume => &mut self.s.volume,
            Field::Disk => &mut self.s.disk,
            Field::DiskSize => &mut self.s.disk_size,
            Field::Wav => &mut self.s.wav,
            Field::Snapshot => &mut self.s.snapshot,
            _ => return None,
        })
    }

    pub fn value(&self, f: Field) -> String {
        match f {
            Field::Kernel => self.s.kernel.clone(),
            Field::Initrd => self.s.initrd.clone(),
            Field::BootArgs => self.s.boot_args.clone(),
            Field::Firmware => self.s.firmware.clone(),
            Field::OpenSbi => if self.s.opensbi { "yes" } else { "no" }.into(),
            Field::Ram => self.s.ram.clone(),
            Field::Steps => self.s.steps_per_tick.clone(),
            Field::Volume => self.s.volume.clone(),
            Field::Disk => self.s.disk.clone(),
            Field::DiskSize => self.s.disk_size.clone(),
            Field::Wav => self.s.wav.clone(),
            Field::Snapshot => self.s.snapshot.clone(),
            Field::Audio => if self.s.audio_play { "yes" } else { "no" }.into(),
            Field::Autorun => if self.s.autorun { "yes" } else { "no" }.into(),
            Field::Timer => if self.s.steps_timer { "instruction count" } else { "host clock" }.into(),
            Field::Theme => self.s.theme.clone(),
        }
    }

    /// Flip a yes/no field or switch a choice.
    pub fn toggle(&mut self, f: Field) {
        self.toggle_dir(f, true);
    }

    /// Like `toggle`; a choice of several (the colours) goes back with `forward` false.
    pub fn toggle_dir(&mut self, f: Field, forward: bool) {
        match f {
            Field::Theme => self.s.theme = super::theme::Theme::cycle(&self.s.theme, forward).to_string(),
            Field::OpenSbi => {
                self.s.opensbi = !self.s.opensbi;
                // a kernel does not fit in the default 16M: make room, where the user can see it
                if self.s.opensbi && parse_ram(&self.s.ram).is_ok_and(|r| r < 64 << 20) {
                    self.s.ram = BOOT_RAM.into();
                }
            }
            Field::Audio => self.s.audio_play = !self.s.audio_play,
            Field::Autorun => self.s.autorun = !self.s.autorun,
            Field::Timer => self.s.steps_timer = !self.s.steps_timer,
            _ => {}
        }
        self.error.clear();
    }

    /// Select field `i`, with the cursor at the end of its text.
    pub fn select(&mut self, i: usize) {
        self.button = None;
        self.sel = i.min(FIELDS.len() - 1);
        self.cursor_to_end();
    }

    pub fn cursor_to_end(&mut self) {
        self.cursor = self.value(self.field()).chars().count();
    }

    /// Move to the next (or previous) field in use; the ones that cannot be used now are passed over.
    /// Past the last field the keyboard goes to the OK and Cancel buttons, and from them round to the first.
    pub fn move_sel(&mut self, delta: i32) {
        let n = FIELDS.len() as i32;
        let step = if delta < 0 { -1 } else { 1 };
        let in_use = |i: i32| FIELDS[i as usize].enabled(&self.s);
        match (self.button, step) {
            (Some(0), 1) => self.button = Some(1),
            (Some(1), -1) => self.button = Some(0),
            (Some(_), 1) => {
                let first = (0..n).find(|&i| in_use(i)).unwrap_or(0);
                self.select(first as usize);
            }
            (Some(_), _) => {
                let last = (0..n).rev().find(|&i| in_use(i)).unwrap_or(0);
                self.select(last as usize);
            }
            (None, _) => {
                let mut i = self.sel as i32 + step;
                while (0..n).contains(&i) && !in_use(i) {
                    i += step;
                }
                if (0..n).contains(&i) {
                    self.select(i as usize);
                } else {
                    self.button = Some(if step > 0 { 0 } else { 1 });
                }
            }
        }
    }

    /// An editing key for the selected text field (false if it is not one, or the field is no text).
    pub fn edit(&mut self, k: &KeyEvent) -> bool {
        let f = self.field();
        let mut cursor = self.cursor;
        let done = match self.text_mut(f) {
            Some(t) => input::edit(t, &mut cursor, k),
            None => false,
        };
        self.cursor = cursor;
        if done {
            self.error.clear();
        }
        done
    }

    /// Pasted text goes into the selected text field at the cursor.
    pub fn paste(&mut self, text: &str) {
        let f = self.field();
        let mut cursor = self.cursor;
        if let Some(t) = self.text_mut(f) {
            input::insert_str(t, &mut cursor, text);
            self.error.clear();
        }
        self.cursor = cursor;
    }
}
