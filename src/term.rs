//! Terminal handling for interactive keyboard input.
//!
//! When stdin is a terminal the guest keyboard switches it to "cbreak" mode the first time
//! the program touches a keyboard register: keys arrive as they are pressed (no Enter, no
//! echo; the guest echoes if it wants to). This uses the `stty` command, so it needs no
//! extra dependencies and silently does nothing where `stty` is unavailable.
//!
//! Signal generation is switched off so the terminal stays in a state we control, which means
//! Ctrl-C arrives as the byte 0x03. The keyboard reader thread watches for it, restores the
//! terminal and exits with status 130, so a runaway guest can still be interrupted.

use std::io::{self, IsTerminal, Read, Write};
use std::process::{Command, Stdio};
use std::sync::Mutex;

/// The terminal settings to put back, as printed by `stty -g`.
static SAVED: Mutex<Option<String>> = Mutex::new(None);

fn stty(args: &[&str]) -> Option<String> {
    let out = Command::new("stty")
        .args(args)
        .stdin(Stdio::inherit())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Is stdin an interactive terminal?
pub fn stdin_is_tty() -> bool {
    io::stdin().is_terminal()
}

/// Switch the terminal to cbreak mode (idempotent).
pub fn enter_cbreak() {
    let mut saved = SAVED.lock().unwrap_or_else(|e| e.into_inner());
    if saved.is_some() {
        return;
    }
    if let Some(old) = stty(&["-g"]).filter(|s| !s.is_empty()) {
        if stty(&["-icanon", "-echo", "-isig", "min", "1", "time", "0"]).is_some() {
            *saved = Some(old);
        }
    }
}

/// Put the terminal back the way it was (idempotent; a no-op if it was never changed).
pub fn restore() {
    let old = SAVED.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(old) = old {
        let _ = stty(&[&old]);
    }
}

/// Keyboard input from an interactive terminal. Enters cbreak mode on the first read.
pub struct TtyKeyboard {
    started: bool,
}

impl TtyKeyboard {
    pub fn new() -> TtyKeyboard {
        TtyKeyboard { started: false }
    }
}

impl Default for TtyKeyboard {
    fn default() -> Self {
        Self::new()
    }
}

impl Read for TtyKeyboard {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.started {
            self.started = true;
            enter_cbreak();
        }
        let n = io::stdin().read(buf)?;
        if buf[..n].contains(&3) {
            // Ctrl-C: signals are off, so handle it here
            let _ = io::stdout().flush();
            restore();
            std::process::exit(130);
        }
        Ok(n)
    }
}
