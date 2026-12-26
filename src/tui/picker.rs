//! A file picker: browse folders, pick a file or type a name.

use super::input;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::{Path, PathBuf};

/// What the picked file is for (so the app knows what to do with it).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Purpose {
    Program,
    Disk,
    SaveSnapshot,
    LoadSnapshot,
    SettingsDisk,
    SettingsWav,
    SettingsSnapshot,
    SettingsKernel,
    SettingsInitrd,
    SettingsFirmware,
}

impl Purpose {
    /// May the name be a file that does not exist yet?
    pub fn allows_new(self) -> bool {
        !matches!(self, Purpose::Program | Purpose::LoadSnapshot | Purpose::SettingsKernel | Purpose::SettingsInitrd | Purpose::SettingsFirmware)
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
    pub size: u64,
}

pub enum Outcome {
    /// Still open.
    Open,
    Cancel,
    Chosen(PathBuf),
}

pub struct Picker {
    pub title: String,
    pub purpose: Purpose,
    pub dir: PathBuf,
    pub entries: Vec<Entry>,
    pub sel: usize,
    pub scroll: usize,
    /// The name or path being typed.
    pub name: String,
    /// The text cursor in `name` (a character index).
    pub cursor: usize,
    pub hidden: bool,
    pub error: String,
    /// How many rows the list shows (the drawing sets it, for paging).
    pub rows: usize,
    /// `name` was filled in for the user: the first edit replaces it instead of adding to it.
    pub fresh: bool,
}

impl Picker {
    pub fn new(title: &str, purpose: Purpose, start: &Path, name: &str) -> Picker {
        let mut dir = if start.is_dir() { start.to_path_buf() } else { std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")) };
        if let Ok(c) = dir.canonicalize() {
            dir = c;
        }
        let mut p = Picker {
            title: title.to_string(),
            purpose,
            dir,
            entries: Vec::new(),
            sel: 0,
            scroll: 0,
            name: name.to_string(),
            cursor: name.chars().count(),
            hidden: false,
            error: String::new(),
            rows: 10,
            fresh: !name.is_empty(),
        };
        p.reload();
        p
    }

    /// Read the folder again.
    pub fn reload(&mut self) {
        self.error.clear();
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        match std::fs::read_dir(&self.dir) {
            Ok(rd) => {
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().into_owned();
                    if !self.hidden && name.starts_with('.') {
                        continue;
                    }
                    // follow links, so a link to a folder is a folder
                    let md = std::fs::metadata(e.path()).or_else(|_| e.metadata());
                    let (dir, size) = md.map(|m| (m.is_dir(), m.len())).unwrap_or((false, 0));
                    let entry = Entry { name, dir, size };
                    if dir { dirs.push(entry) } else { files.push(entry) }
                }
            }
            Err(e) => self.error = format!("{}: {e}", self.dir.display()),
        }
        let key = |e: &Entry| e.name.to_lowercase();
        dirs.sort_by_key(key);
        files.sort_by_key(key);
        self.entries.clear();
        if self.dir.parent().is_some() {
            self.entries.push(Entry { name: "..".into(), dir: true, size: 0 });
        }
        self.entries.extend(dirs);
        self.entries.extend(files);
        self.sel = 0;
        self.scroll = 0;
    }

    /// Replace the typed name, with the cursor after it.
    pub fn set_name(&mut self, name: String) {
        self.cursor = name.chars().count();
        self.name = name;
    }

    pub fn enter_dir(&mut self, dir: PathBuf) {
        self.dir = dir.canonicalize().unwrap_or(dir);
        self.set_name(String::new());
        self.fresh = false;
        self.reload();
    }

    pub fn go_up(&mut self) {
        if let Some(p) = self.dir.parent() {
            let from = self.dir.file_name().map(|n| n.to_string_lossy().into_owned());
            self.enter_dir(p.to_path_buf());
            // leave the folder we came from selected
            if let Some(f) = from {
                if let Some(i) = self.entries.iter().position(|e| e.name == f) {
                    self.select(i);
                }
            }
        }
    }

    pub fn toggle_hidden(&mut self) {
        self.hidden = !self.hidden;
        self.reload();
    }

    pub fn select(&mut self, i: usize) {
        self.sel = i.min(self.entries.len().saturating_sub(1));
        let rows = self.rows.max(1);
        if self.sel < self.scroll {
            self.scroll = self.sel;
        } else if self.sel >= self.scroll + rows {
            self.scroll = self.sel + 1 - rows;
        }
    }

    pub fn scroll_by(&mut self, delta: i32) {
        let max = self.entries.len().saturating_sub(self.rows.max(1));
        self.scroll = (self.scroll as i32 + delta).clamp(0, max as i32) as usize;
    }

    /// Resolve what was typed against the current folder.
    fn resolve(&self, text: &str) -> PathBuf {
        let p = super::settings::expand_tilde(text);
        if p.is_absolute() { p } else { self.dir.join(p) }
    }

    /// Choose the typed name, or the selected entry if nothing is typed.
    pub fn accept(&mut self) -> Outcome {
        self.error.clear();
        let path = if self.name.trim().is_empty() {
            let Some(e) = self.entries.get(self.sel) else { return Outcome::Open };
            if e.name == ".." {
                self.go_up();
                return Outcome::Open;
            }
            self.dir.join(&e.name)
        } else {
            self.resolve(self.name.trim())
        };
        if path.is_dir() {
            self.enter_dir(path);
            return Outcome::Open;
        }
        if path.exists() || self.purpose.allows_new() {
            let parent_ok = path.parent().is_none_or(|p| p.as_os_str().is_empty() || p.is_dir());
            if !parent_ok {
                self.error = format!("{}: the folder does not exist", path.parent().map(|p| p.display().to_string()).unwrap_or_default());
                return Outcome::Open;
            }
            return Outcome::Chosen(path);
        }
        self.error = format!("{}: no such file", path.display());
        Outcome::Open
    }

    /// Open the entry at `i` (folders are entered, files chosen).
    pub fn open_row(&mut self, i: usize) -> Outcome {
        self.select(i);
        self.set_name(String::new());
        self.accept()
    }

    /// Select the first entry that starts with what is typed.
    fn follow_typing(&mut self) {
        let t = self.name.to_lowercase();
        if t.is_empty() || t.contains('/') {
            return;
        }
        if let Some(i) = self.entries.iter().position(|e| e.name != ".." && e.name.to_lowercase().starts_with(&t)) {
            self.select(i);
        }
    }

    pub fn key(&mut self, k: KeyEvent) -> Outcome {
        let page = self.rows.max(2) - 1;
        let alt = k.modifiers.contains(KeyModifiers::ALT);
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        if self.fresh && matches!(k.code, KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Tab) && !alt && !(ctrl && k.code != KeyCode::Char('u')) {
            self.fresh = false;
            if k.code != KeyCode::Tab {
                self.set_name(String::new());
                if k.code == KeyCode::Backspace {
                    return Outcome::Open;
                }
            }
        }
        // Home and End walk the list until a name is being typed, then they move in the name
        let typing = !self.name.is_empty();
        match k.code {
            KeyCode::Esc => return Outcome::Cancel,
            KeyCode::Enter => return self.accept(),
            KeyCode::Up if alt => self.go_up(),
            KeyCode::Up => self.select(self.sel.saturating_sub(1)),
            KeyCode::Down => self.select(self.sel + 1),
            KeyCode::PageUp => self.select(self.sel.saturating_sub(page)),
            KeyCode::PageDown => self.select(self.sel + page),
            KeyCode::Home if !typing => self.select(0),
            KeyCode::End if !typing => self.select(usize::MAX),
            KeyCode::Char('h') if alt => self.toggle_hidden(),
            KeyCode::Tab => {
                // complete the name from the selected entry
                if let Some(e) = self.entries.get(self.sel).filter(|e| e.name != "..") {
                    self.set_name(if e.dir { format!("{}/", e.name) } else { e.name.clone() });
                }
            }
            // nothing left to delete: Backspace goes up a folder
            KeyCode::Backspace if self.name.is_empty() => self.go_up(),
            _ => {
                if input::edit(&mut self.name, &mut self.cursor, &k) {
                    self.error.clear();
                    // the list follows what is typed at the end of the name
                    if matches!(k.code, KeyCode::Char(_) | KeyCode::Backspace) && self.cursor == self.name.chars().count() {
                        self.follow_typing();
                    }
                }
            }
        }
        Outcome::Open
    }
}
