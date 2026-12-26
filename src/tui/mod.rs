//! The full-screen terminal interface: menus, panes, dialogs, mouse.
//!
//! `app` holds the state and handles keys and the mouse, `ui` draws it, `machine` runs the
//! computer on its own thread, `settings` and `picker` back the dialogs.

pub mod app;
pub mod console;
pub mod input;
pub mod machine;
pub mod picker;
pub mod settings;
pub mod theme;
pub mod ui;

pub use app::{App, Launch};

use ratatui::crossterm::event::{self, DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, Event};
use std::io::Write;
use std::time::Duration;

/// Run the interface until the user quits. Returns the program's exit code if it exited,
/// otherwise 0.
pub fn run(launch: Launch) -> Result<i32, String> {
    let mut app = App::new(launch)?;
    let mut terminal = ratatui::init();
    let _ = ratatui::crossterm::execute!(std::io::stdout(), EnableMouseCapture, EnableBracketedPaste);
    // a panic must still give the terminal back
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = ratatui::crossterm::execute!(std::io::stdout(), DisableMouseCapture, DisableBracketedPaste);
        ratatui::restore();
        previous(info);
    }));
    let result = event_loop(&mut terminal, &mut app);
    let _ = ratatui::crossterm::execute!(std::io::stdout(), DisableMouseCapture, DisableBracketedPaste);
    ratatui::restore();
    result.map_err(|e| e.to_string())?;
    Ok(app.exit_code)
}

fn event_loop(terminal: &mut ratatui::DefaultTerminal, app: &mut App) -> std::io::Result<()> {
    while !app.quit {
        app.refresh();
        terminal.draw(|f| ui::draw(f, app))?;
        if let Some(text) = app.clipboard.take() {
            // OSC 52: ask the terminal to put this on the clipboard
            let mut out = std::io::stdout();
            write!(out, "\x1b]52;c;{}\x07", app::base64(text.as_bytes()))?;
            out.flush()?;
        }
        // wait for input, but wake often enough to show what the machine is doing
        if event::poll(Duration::from_millis(25))? {
            loop {
                match event::read()? {
                    Event::Key(k) => app.on_key(k),
                    Event::Mouse(m) => app.on_mouse(m),
                    Event::Paste(s) => app.on_paste(s),
                    _ => {}
                }
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
    }
    Ok(())
}
