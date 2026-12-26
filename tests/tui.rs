//! The terminal interface: menus, mouse, dialogs, the file picker, settings and the debugger,
//! driven through the same key and mouse handlers the real terminal uses and drawn into a
//! test buffer.

mod common;

use common::*;
use pebble::platform::{DEV_BASE, KBD_DATA, KBD_STATUS, RAM_BASE, UART_BASE};
use pebble::tui::app::{base64, key_bytes, Action, Focus, Hit, Modal, MENUS};
use pebble::tui::console::Console;
use pebble::tui::machine::RunState;
use pebble::tui::picker::{Outcome, Picker, Purpose};
use pebble::tui::settings::Settings;
use pebble::tui::{ui, App, Launch};
use ratatui::backend::TestBackend;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::Terminal;
use std::path::{Path, PathBuf};
use std::sync::Once;
use std::time::{Duration, Instant};

// ------------------------------------------------------------------ helpers

static CONFIG: Once = Once::new();

/// A fresh scratch folder. The settings file is pointed at one of them, once, so no test
/// touches the real one.
fn tmp(name: &str) -> PathBuf {
    CONFIG.call_once(|| {
        let d = std::env::temp_dir().join(format!("pebble-tui-config-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::env::set_var("PEBBLE_CONFIG", d.join("config"));
        // `auto` colours depend on the terminal; the tests expect the 16-colour theme
        std::env::remove_var("COLORTERM");
        std::env::remove_var("NO_COLOR");
    });
    let d = std::env::temp_dir().join(format!("pebble-tui-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// Print "hi", then echo every key that is typed.
fn echo_program() -> Vec<u8> {
    bytes(&[
        lui(T0, (DEV_BASE >> 12) as u32),
        lui(T2, (UART_BASE >> 12) as u32),
        addi(A0, ZERO, 'h' as i32),
        sb(T2, A0, 0),
        addi(A0, ZERO, 'i' as i32),
        sb(T2, A0, 0),
        addi(A0, ZERO, '\n' as i32),
        sb(T2, A0, 0),
        // loop:
        lw(T1, T0, KBD_STATUS as i32),
        i_type(0x13, T1, 7, T1, 1), // andi t1, t1, 1
        beq(T1, ZERO, -8),
        ld(A0, T0, KBD_DATA as i32),
        sb(T2, A0, 0),
        jal(ZERO, -20),
    ])
}

fn settings_for(dir: &Path, autorun: bool) -> Settings {
    Settings { autorun, last_dir: dir.to_string_lossy().into_owned(), ..Settings::default() }
}

fn app_with(dir: &Path, autorun: bool) -> App {
    let prog = dir.join("echo.bin");
    std::fs::write(&prog, echo_program()).unwrap();
    App::new(Launch { settings: settings_for(dir, autorun), program: Some(prog.to_string_lossy().into_owned()), restore: None, config: Some(dir.join("config")) }).unwrap()
}

fn empty_app(dir: &Path) -> App {
    App::new(Launch { settings: settings_for(dir, false), ..Launch::default() }).unwrap()
}

fn render(app: &mut App, w: u16, h: u16) -> Vec<String> {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| ui::draw(f, app)).unwrap();
    let buf = t.backend().buffer().clone();
    (0..h).map(|y| (0..w).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>()).collect()
}

fn screen(app: &mut App) -> String {
    render(app, 120, 40).join("\n")
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

fn press(app: &mut App, code: KeyCode) {
    app.on_key(key(code));
}

fn typed(app: &mut App, s: &str) {
    for c in s.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn mouse(app: &mut App, kind: MouseEventKind, col: u16, row: u16) {
    app.on_mouse(MouseEvent { kind, column: col, row, modifiers: KeyModifiers::NONE });
}

fn click_at(app: &mut App, col: u16, row: u16) {
    mouse(app, MouseEventKind::Down(MouseButton::Left), col, row);
}

/// Click the first thing drawn that is `hit` (the screen must have been drawn since it appeared).
fn click_hit(app: &mut App, hit: Hit) {
    let (r, _) = *app.hits.iter().rev().find(|(_, h)| *h == hit).unwrap_or_else(|| panic!("nothing on screen for {hit:?}"));
    click_at(app, r.x, r.y);
}

fn wait(app: &mut App, what: &str, mut ok: impl FnMut(&App) -> bool) {
    let start = Instant::now();
    loop {
        app.refresh();
        if ok(app) {
            return;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn has(s: &str, text: &str) -> bool {
    s.contains(text)
}

// ------------------------------------------------------------------ the first screen and the menus

#[test]
fn it_starts_on_a_welcome_screen_with_a_menu_bar() {
    let dir = tmp("welcome");
    let mut app = empty_app(&dir);
    let lines = render(&mut app, 100, 30);
    let bar = &lines[0];
    for title in ["File", "Edit", "Machine", "View", "Help"] {
        assert!(has(bar, title), "menu bar: {bar:?}");
    }
    let s = lines.join("\n");
    assert!(has(&s, "No program is loaded."), "{s}");
    assert!(has(&s, "Open a program..."), "{s}");
    assert!(has(&s, "█▀█ █▀▀ █▄▄ █▄▄ █   █▀▀"), "the name, when there is room: {s}");
    // a short window drops the name, not the button or the hints
    let short = render(&mut app, 100, 14).join("\n");
    assert!(!has(&short, "█▀█") && has(&short, "Open a program...") && has(&short, "F10 menus"), "{short}");
    assert!(app.backend.is_none());
}

#[test]
fn clicking_a_menu_title_opens_it_and_clicking_an_item_runs_it() {
    let dir = tmp("menus");
    let mut app = empty_app(&dir);
    render(&mut app, 100, 30);
    click_hit(&mut app, Hit::MenuTitle(0));
    let s = render(&mut app, 100, 30).join("\n");
    for item in ["Open program...", "Attach disk...", "Save snapshot...", "Settings...", "Quit"] {
        assert!(has(&s, item), "File menu: {s}");
    }
    // a disabled item is drawn but cannot be clicked
    assert!(!app.hits.iter().any(|(_, h)| *h == Hit::MenuItem(0, 6)), "Save snapshot needs a machine");
    click_hit(&mut app, Hit::MenuItem(0, 0));
    assert!(app.menu.is_none());
    let s = render(&mut app, 100, 30).join("\n");
    assert!(has(&s, "Open program (flat binary or ELF)") && has(&s, "Folder"), "{s}");
}

#[test]
fn moving_over_another_title_switches_menus_and_a_click_elsewhere_closes_them() {
    let dir = tmp("hover");
    let mut app = empty_app(&dir);
    render(&mut app, 100, 30);
    click_hit(&mut app, Hit::MenuTitle(0));
    render(&mut app, 100, 30);
    let (r, _) = *app.hits.iter().find(|(_, h)| *h == Hit::MenuTitle(3)).unwrap();
    mouse(&mut app, MouseEventKind::Moved, r.x, r.y);
    let s = render(&mut app, 100, 30).join("\n");
    assert!(has(&s, "Console only") && !has(&s, "Attach disk"), "{s}");
    click_at(&mut app, 50, 15);
    assert!(app.menu.is_none());
}

#[test]
fn the_keyboard_reaches_every_menu() {
    let dir = tmp("keys");
    let mut app = empty_app(&dir);
    press(&mut app, KeyCode::F(10));
    assert_eq!(app.menu.map(|m| m.menu), Some(0));
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    let s = render(&mut app, 100, 30).join("\n");
    assert!(has(&s, "Run / continue") && has(&s, "Step 10"), "{s}");
    // the machine menu has nothing to do without a machine: no item can be lit
    press(&mut app, KeyCode::Esc);
    assert!(app.menu.is_none());
    app.on_key(KeyEvent::new(KeyCode::Char('v'), KeyModifiers::ALT));
    assert_eq!(app.menu.map(|m| m.menu), Some(3));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::F(10));
    press(&mut app, KeyCode::Enter); // Open program...
    assert!(matches!(app.modal, Modal::Picker(..)));
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.modal, Modal::None));
    app.on_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL));
    assert!(app.quit);
}

#[test]
fn the_menu_definitions_have_unique_hot_keys_and_no_dead_items() {
    let hot: Vec<char> = MENUS.iter().map(|m| m.hot).collect();
    for (i, c) in hot.iter().enumerate() {
        assert!(!hot[..i].contains(c), "two menus use Alt-{c}");
    }
    for m in &MENUS {
        assert!(m.title.to_lowercase().starts_with(m.hot));
        assert!(m.items.iter().any(|i| i.action.is_some()));
    }
    // every action is in some menu
    let all = [Action::OpenProgram, Action::Quit, Action::Run, Action::Reset, Action::GotoAddress, Action::FollowPc, Action::About];
    for a in all {
        assert!(MENUS.iter().any(|m| m.items.iter().any(|i| i.action == Some(a))), "{a:?}");
    }
}

// ------------------------------------------------------------------ the file picker

#[test]
fn the_file_picker_browses_and_a_double_click_loads_the_program() {
    let dir = tmp("picker");
    std::fs::create_dir(dir.join("sub")).unwrap();
    std::fs::write(dir.join("echo.bin"), echo_program()).unwrap();
    std::fs::write(dir.join(".secret"), b"x").unwrap();
    let mut app = App::new(Launch { settings: Settings { autorun: true, last_dir: dir.to_string_lossy().into_owned(), ..Settings::default() }, ..Launch::default() }).unwrap();
    press(&mut app, KeyCode::F(3));
    let s = screen(&mut app);
    assert!(has(&s, "sub/") && has(&s, "echo.bin") && has(&s, ".."), "{s}");
    assert!(!has(&s, ".secret"), "hidden files start hidden");
    click_hit(&mut app, Hit::PickHidden);
    let s = screen(&mut app);
    assert!(has(&s, ".secret"), "{s}");
    // enter the folder and come back with the mouse
    let sub = app.hits.iter().find_map(|(_, h)| matches!(h, Hit::PickRow(_)).then_some(*h)).unwrap();
    let row = app.hits.iter().filter_map(|(_, h)| if let Hit::PickRow(i) = h { Some(*i) } else { None }).collect::<Vec<_>>();
    assert!(row.len() >= 4, "{row:?} {sub:?}");
    let sub_idx = match &app.modal {
        Modal::Picker(p, _) => p.entries.iter().position(|e| e.name == "sub").unwrap(),
        _ => panic!("no picker"),
    };
    click_hit(&mut app, Hit::PickRow(sub_idx));
    click_hit(&mut app, Hit::PickRow(sub_idx));
    let s = screen(&mut app);
    assert!(has(&s, "pebble-tui-") && has(&s, "picker/sub"), "now inside sub: {s}");
    click_hit(&mut app, Hit::PickUp);
    // pick the program with a double click
    screen(&mut app);
    let idx = match &app.modal {
        Modal::Picker(p, _) => p.entries.iter().position(|e| e.name == "echo.bin").unwrap(),
        _ => panic!("no picker"),
    };
    click_hit(&mut app, Hit::PickRow(idx));
    click_hit(&mut app, Hit::PickRow(idx));
    assert!(matches!(app.modal, Modal::None), "double click opens the file");
    assert!(app.backend.is_some());
    wait(&mut app, "the program's output", |a| a.console.text().contains("hi"));
    let s = screen(&mut app);
    assert!(has(&s, "Registers") && has(&s, "Disassembly") && has(&s, "Console"), "{s}");
    assert!(has(&s, "RUNNING"), "{s}");
    assert_eq!(app.settings.last_dir, dir.to_string_lossy());
}

#[test]
fn the_picker_lists_folders_first_completes_names_and_checks_what_you_type() {
    let dir = tmp("picker2");
    std::fs::create_dir(dir.join("zdir")).unwrap();
    std::fs::write(dir.join("alpha.bin"), b"a").unwrap();
    std::fs::write(dir.join("beta.bin"), vec![0; 2048]).unwrap();
    let mut p = Picker::new("t", Purpose::Program, &dir, "");
    let names: Vec<&str> = p.entries.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["..", "zdir", "alpha.bin", "beta.bin"]);
    // typing selects the first match, Tab completes, Enter chooses
    p.key(key(KeyCode::Char('b')));
    assert_eq!(p.sel, 3);
    p.key(key(KeyCode::Tab));
    assert_eq!(p.name, "beta.bin");
    match p.key(key(KeyCode::Enter)) {
        Outcome::Chosen(path) => assert!(path.ends_with("beta.bin")),
        _ => panic!("should have chosen"),
    }
    // a file that is not there cannot be opened but can be saved
    let mut p = Picker::new("t", Purpose::Program, &dir, "nope.bin");
    assert!(matches!(p.accept(), Outcome::Open));
    assert!(p.error.contains("no such file"), "{}", p.error);
    let mut p = Picker::new("t", Purpose::SaveSnapshot, &dir, "new.snap");
    assert!(matches!(p.accept(), Outcome::Chosen(c) if c.ends_with("new.snap")));
    // a suggested name is replaced by the first thing typed
    let mut p = Picker::new("t", Purpose::SaveSnapshot, &dir, "suggested.snap");
    p.key(key(KeyCode::Char('x')));
    assert_eq!(p.name, "x");
    p.key(key(KeyCode::Char('y')));
    assert_eq!(p.name, "xy");
    let mut p = Picker::new("t", Purpose::SaveSnapshot, &dir, "suggested.snap");
    p.key(key(KeyCode::Backspace));
    assert_eq!(p.name, "", "Backspace clears a suggestion at once");
    assert!(p.dir.to_string_lossy().ends_with("picker2"), "and does not leave the folder");
    let mut p = Picker::new("t", Purpose::SaveSnapshot, &dir, "missing/new.snap");
    assert!(matches!(p.accept(), Outcome::Open));
    assert!(p.error.contains("does not exist"), "{}", p.error);
    // a folder name enters it; Backspace on an empty name goes up
    let mut p = Picker::new("t", Purpose::Program, &dir, "zdir");
    assert!(matches!(p.accept(), Outcome::Open));
    assert!(p.dir.ends_with("zdir"));
    p.key(key(KeyCode::Backspace));
    assert!(p.dir.to_string_lossy().ends_with("picker2"), "{:?}", p.dir);
    assert_eq!(p.entries[p.sel].name, "zdir", "the folder we left is selected");
    assert!(matches!(p.key(key(KeyCode::Esc)), Outcome::Cancel));
}

// ------------------------------------------------------------------ running a program

#[test]
fn a_program_runs_prints_and_hears_the_keyboard() {
    let dir = tmp("run");
    let mut app = app_with(&dir, true);
    wait(&mut app, "hi", |a| a.console.text() == "hi");
    // keys go to the program when the console has the focus
    assert_eq!(app.focus, Focus::Console);
    typed(&mut app, "ok");
    press(&mut app, KeyCode::Enter);
    wait(&mut app, "the echo", |a| a.console.text() == "hi\nok");
    let s = screen(&mut app);
    assert!(has(&s, "hi") && has(&s, "ok"), "{s}");
    // pasting types too
    app.on_paste("a\r\nb".into());
    wait(&mut app, "the pasted text", |a| a.console.text().ends_with("\na\nb"));
    // copy puts the text in the clipboard
    app.do_action(Action::CopyConsole);
    assert!(app.clipboard.as_deref().is_some_and(|t| t.starts_with("hi\nok")));
    app.do_action(Action::ClearConsole);
    assert_eq!(app.console.text(), "");
}

#[test]
fn stepping_breakpoints_and_the_register_view() {
    let dir = tmp("step");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    let s = screen(&mut app);
    assert!(has(&s, "PAUSED"), "{s}");
    assert!(has(&s, "lui t0, 0x11000") || has(&s, "lui t0"), "disassembly of the first instruction: {s}");
    let pc0 = app.snap.as_ref().unwrap().pc;
    assert_eq!(pc0, RAM_BASE);
    press(&mut app, KeyCode::F(7)); // step
    wait(&mut app, "one step", |a| a.snap.as_ref().unwrap().pc == RAM_BASE + 4);
    let s = screen(&mut app);
    assert!(has(&s, "t0   0000000011000000"), "the register changed: {s}");
    // click the address of the 4th instruction to put a breakpoint there
    let target = RAM_BASE + 12;
    click_hit(&mut app, Hit::DisGutter(target));
    wait(&mut app, "the breakpoint", |a| a.snap.as_ref().unwrap().breakpoints == vec![target]);
    assert!(has(&screen(&mut app), "●"));
    assert!(app.msg.is_empty() || app.msg == "loaded echo.bin" || app.msg.is_empty());
    press(&mut app, KeyCode::F(5)); // run
    wait(&mut app, "the breakpoint to hit", |a| a.snap.as_ref().unwrap().pc == target && a.snap.as_ref().unwrap().why.starts_with("breakpoint"));
    let s = screen(&mut app);
    assert!(has(&s, "PAUSED  breakpoint at"), "the status says why it stopped, not what was loaded: {s}");
    // clicking it again takes it away
    click_hit(&mut app, Hit::DisGutter(target));
    wait(&mut app, "the breakpoint to go", |a| a.snap.as_ref().unwrap().breakpoints.is_empty());
    // reset starts over
    press(&mut app, KeyCode::F(9));
    wait(&mut app, "the reset", |a| a.snap.as_ref().unwrap().pc == RAM_BASE && a.snap.as_ref().unwrap().steps == 0);
    // the console is cleared by a reset, the program prints again when run
    press(&mut app, KeyCode::F(5));
    wait(&mut app, "hi again", |a| a.console.text() == "hi");
    press(&mut app, KeyCode::F(6)); // pause
    wait(&mut app, "pause", |a| a.snap.as_ref().unwrap().state == pebble::tui::machine::RunState::Paused);
}

#[test]
fn the_debugger_panes_take_keys_and_the_wheel() {
    let dir = tmp("panes");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    screen(&mut app);
    // F2 moves the focus from the console to the disassembly, then memory
    press(&mut app, KeyCode::F(2));
    assert_eq!(app.focus, Focus::Disasm);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.focus, Focus::Memory);
    let before = app.mem_addr;
    press(&mut app, KeyCode::Down);
    assert_eq!(app.mem_addr, before + app.mem_bpr as u64);
    press(&mut app, KeyCode::PageDown);
    assert!(app.mem_addr > before + 2 * app.mem_bpr as u64);
    press(&mut app, KeyCode::Home);
    assert_eq!(app.mem_addr, RAM_BASE);
    // the wheel over the memory pane
    let (r, _) = *app.hits.iter().find(|(_, h)| *h == Hit::Pane(Focus::Memory)).unwrap();
    mouse(&mut app, MouseEventKind::ScrollDown, r.x + 2, r.y + 2);
    assert_eq!(app.mem_addr, RAM_BASE + 3 * app.mem_bpr as u64);
    // the disassembly scrolls by instructions and '.' follows the pc again
    let (r, _) = *app.hits.iter().find(|(_, h)| *h == Hit::Pane(Focus::Disasm)).unwrap();
    mouse(&mut app, MouseEventKind::ScrollDown, r.x + 2, r.y + 2);
    wait(&mut app, "the listing to move", |a| a.dis_anchor == Some(RAM_BASE + 12));
    press(&mut app, KeyCode::F(2)); // memory -> console
    assert_eq!(app.focus, Focus::Console);
    app.do_action(Action::FollowPc);
    assert_eq!(app.dis_anchor, None);
    // click focuses a pane
    let (r, _) = *app.hits.iter().find(|(_, h)| *h == Hit::Pane(Focus::Memory)).unwrap();
    click_at(&mut app, r.x + 3, r.y + 3);
    assert_eq!(app.focus, Focus::Memory);
}

#[test]
fn go_to_address_takes_numbers_labels_and_registers() {
    let dir = tmp("goto");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    screen(&mut app);
    assert_eq!(app.eval_address("0x80000010"), Ok(0x8000_0010));
    assert_eq!(app.eval_address("pc"), Ok(RAM_BASE));
    assert_eq!(app.eval_address("pc+8"), Ok(RAM_BASE + 8));
    assert_eq!(app.eval_address("sp"), Ok(RAM_BASE + (16 << 20)));
    assert_eq!(app.eval_address("sp-16"), Ok(RAM_BASE + (16 << 20) - 16));
    assert!(app.eval_address("nonsense").is_err());
    assert!(app.eval_address("").is_err());
    press(&mut app, KeyCode::F(2));
    press(&mut app, KeyCode::Tab); // memory
    typed(&mut app, "g");
    assert!(matches!(app.modal, Modal::Prompt(_)));
    typed(&mut app, "0x80000123");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.modal, Modal::None));
    assert_eq!(app.mem_addr, 0x8000_0120, "rounded down to a row");
    wait(&mut app, "the memory view", |a| a.snap.as_ref().unwrap().mem_addr == 0x8000_0120);
    assert!(has(&screen(&mut app), "Memory @ 0x80000120"));
    // outside RAM is refused, and the dialog stays to say so
    typed(&mut app, "g");
    typed(&mut app, "0x1000");
    press(&mut app, KeyCode::Enter);
    let s = screen(&mut app);
    assert!(has(&s, "is not in RAM"), "{s}");
    press(&mut app, KeyCode::Esc);
    // a breakpoint from the prompt
    app.do_action(Action::AddBreakpoint);
    typed(&mut app, "0x80000008");
    press(&mut app, KeyCode::Enter);
    wait(&mut app, "the breakpoint", |a| a.snap.as_ref().unwrap().breakpoints == vec![0x8000_0008]);
    app.do_action(Action::ClearBreakpoints);
    wait(&mut app, "no breakpoints", |a| a.snap.as_ref().unwrap().breakpoints.is_empty());
}

#[test]
fn the_view_menu_changes_what_is_shown() {
    let dir = tmp("view");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    app.do_action(Action::LowerCsrs);
    let s = screen(&mut app);
    assert!(has(&s, "CSRs") && has(&s, "mstatus") && has(&s, "satp"), "{s}");
    app.do_action(Action::LowerScreen);
    let s = screen(&mut app);
    assert!(has(&s, "has not turned the display on"), "{s}");
    app.do_action(Action::LayoutConsole);
    let s = screen(&mut app);
    assert!(!has(&s, "Registers") && !has(&s, "Disassembly") && has(&s, "Console"), "{s}");
    app.do_action(Action::LayoutScreen);
    assert!(has(&screen(&mut app), "Display"));
    app.do_action(Action::LayoutDebugger);
    assert!(has(&screen(&mut app), "Registers"));
    // a narrow terminal drops the right column instead of breaking
    let s = render(&mut app, 60, 20).join("\n");
    assert!(has(&s, "Console") && has(&s, "Disassembly") && !has(&s, "Registers"), "{s}");
}

// ------------------------------------------------------------------ settings and disks

#[test]
fn the_settings_dialog_checks_values_applies_them_and_remembers_them() {
    let dir = tmp("settings");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.as_ref().is_some_and(|s| s.ram == 16 << 20));
    app.do_action(Action::Settings);
    let s = screen(&mut app);
    for label in ["RAM size", "Timer runs on", "Disk image", "Play sound", "Snapshot file", "[Browse]"] {
        assert!(has(&s, label), "{label}: {s}");
    }
    // a bad value is reported and the dialog stays open (the dialog opens on its first field, which
    // is the OpenSBI switch: move down to the RAM size)
    // (Tab goes past the kernel fields, which are not in use while OpenSBI is off)
    press(&mut app, KeyCode::Tab);
    assert!(matches!(&app.modal, Modal::Settings(d) if d.field() == pebble::tui::settings::Field::Ram));
    for _ in 0..3 {
        press(&mut app, KeyCode::Backspace);
    }
    typed(&mut app, "xyz");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.modal, Modal::Settings(_)));
    assert!(has(&screen(&mut app), "invalid size"), "{}", screen(&mut app));
    app.on_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    typed(&mut app, "32M");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.modal, Modal::None));
    wait(&mut app, "the bigger machine", |a| a.snap.as_ref().is_some_and(|s| s.ram == 32 << 20));
    assert_eq!(app.settings.ram, "32M");
    assert!(app.msg.contains("restarted"), "{}", app.msg);
    let saved = std::fs::read_to_string(dir.join("config")).unwrap();
    assert!(saved.contains("ram=32M"), "{saved}");
    // clicking toggles a yes/no field and the timer choice; Cancel throws the changes away
    app.do_action(Action::Settings);
    screen(&mut app);
    let timer = pebble::tui::settings::FIELDS.iter().position(|f| *f == pebble::tui::settings::Field::Timer).unwrap();
    click_hit(&mut app, Hit::SetField(timer));
    assert!(has(&screen(&mut app), "instruction count"));
    click_hit(&mut app, Hit::SetCancel);
    assert!(matches!(app.modal, Modal::None));
    assert!(!app.settings.steps_timer);
    // a timer in instructions needs a positive count
    app.do_action(Action::Settings);
    screen(&mut app);
    click_hit(&mut app, Hit::SetField(timer));
    press(&mut app, KeyCode::Tab);
    for _ in 0..3 {
        press(&mut app, KeyCode::Backspace);
    }
    typed(&mut app, "0");
    press(&mut app, KeyCode::Enter);
    assert!(has(&screen(&mut app), "not a positive number"));
    click_hit(&mut app, Hit::SetCancel);
}

#[test]
fn a_disk_is_attached_with_the_picker_without_restarting_and_detached_again() {
    let dir = tmp("disk");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    press(&mut app, KeyCode::F(5));
    wait(&mut app, "running", |a| a.snap.as_ref().unwrap().state == pebble::tui::machine::RunState::Running);
    press(&mut app, KeyCode::F(4));
    assert!(matches!(&app.modal, Modal::Picker(p, None) if p.purpose == Purpose::Disk));
    typed(&mut app, "new.img");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.modal, Modal::None));
    let path = dir.join("new.img");
    wait(&mut app, "the disk", |a| a.snap.as_ref().unwrap().disk.as_deref() == Some(path.to_str().unwrap()));
    assert_eq!(std::fs::metadata(&path).unwrap().len(), 1 << 20, "a new disk is made at the configured size");
    assert_eq!(app.snap.as_ref().unwrap().state, pebble::tui::machine::RunState::Running, "no restart");
    assert!(app.enabled(Action::DetachDisk));
    app.do_action(Action::DetachDisk);
    wait(&mut app, "the disk to go", |a| a.snap.as_ref().unwrap().disk.is_none());
    assert!(!app.enabled(Action::DetachDisk));
}

#[test]
fn settings_can_browse_for_a_file_and_come_back() {
    let dir = tmp("browse");
    std::fs::write(dir.join("my.img"), vec![0u8; 4096]).unwrap();
    let mut app = empty_app(&dir);
    app.do_action(Action::Settings);
    screen(&mut app);
    let disk = pebble::tui::settings::FIELDS.iter().position(|f| *f == pebble::tui::settings::Field::Disk).unwrap();
    click_hit(&mut app, Hit::SetBrowse(disk));
    assert!(matches!(&app.modal, Modal::Picker(_, Some(_))));
    typed(&mut app, "my.img");
    press(&mut app, KeyCode::Enter);
    match &app.modal {
        Modal::Settings(d) => assert!(d.s.disk.ends_with("my.img"), "{}", d.s.disk),
        _ => panic!("back in the settings"),
    }
    // Escape in the picker also returns to the dialog
    click_hit_after_draw(&mut app, Hit::SetBrowse(disk));
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.modal, Modal::Settings(_)));
}

fn click_hit_after_draw(app: &mut App, hit: Hit) {
    screen(app);
    click_hit(app, hit);
}

// ------------------------------------------------------------------ snapshots

#[test]
fn snapshots_are_saved_and_loaded_from_the_file_menu() {
    let dir = tmp("snap");
    let mut app = app_with(&dir, true);
    wait(&mut app, "hi", |a| a.console.text() == "hi");
    typed(&mut app, "q");
    wait(&mut app, "the echo", |a| a.console.text() == "hi\nq");
    app.do_action(Action::SaveSnapshot);
    typed(&mut app, "state.snap");
    press(&mut app, KeyCode::Enter);
    wait(&mut app, "the file", |a| a.msg.contains("snapshot written"));
    assert!(dir.join("state.snap").exists());
    // reset, then load it back: the machine is where it was
    press(&mut app, KeyCode::F(9));
    wait(&mut app, "the reset", |a| a.snap.as_ref().unwrap().steps < 100);
    app.do_action(Action::LoadSnapshot);
    typed(&mut app, "state.snap");
    press(&mut app, KeyCode::Enter);
    wait(&mut app, "the restore", |a| a.msg.contains("restored"));
    // opening a program with a snapshot from the command line also works
    let prog = dir.join("echo.bin");
    let mut again = App::new(Launch {
        settings: settings_for(&dir, false),
        program: Some(prog.to_string_lossy().into_owned()),
        restore: Some(dir.join("state.snap").to_string_lossy().into_owned()),
        config: Some(dir.join("config")),
    })
    .unwrap();
    wait(&mut again, "the first frame", |a| a.snap.as_ref().is_some_and(|s| s.steps > 100));
    // and a missing file is an error, not a crash
    assert!(App::new(Launch { restore: Some("/no/such.snap".into()), program: Some(prog.to_string_lossy().into_owned()), ..Launch::default() }).is_err());
}

// ------------------------------------------------------------------ pieces

#[test]
fn keys_become_the_bytes_a_terminal_would_send() {
    let k = |c, m| key_bytes(&KeyEvent::new(c, m));
    assert_eq!(k(KeyCode::Char('a'), KeyModifiers::NONE), b"a");
    assert_eq!(k(KeyCode::Char('c'), KeyModifiers::CONTROL), vec![3]);
    assert_eq!(k(KeyCode::Char('é'), KeyModifiers::NONE), "é".as_bytes());
    assert_eq!(k(KeyCode::Enter, KeyModifiers::NONE), b"\n");
    assert_eq!(k(KeyCode::Backspace, KeyModifiers::NONE), vec![0x7f]);
    assert_eq!(k(KeyCode::Up, KeyModifiers::NONE), b"\x1b[A");
    assert_eq!(k(KeyCode::F(1), KeyModifiers::NONE), Vec::<u8>::new());
}

#[test]
fn base64_matches_the_standard_vectors() {
    for (a, b) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")] {
        assert_eq!(base64(a.as_bytes()), b);
    }
}

#[test]
fn the_console_wraps_scrolls_and_handles_carriage_control() {
    let mut c = Console::with_size(5, 3);
    c.feed(b"hello\r\nwor");
    c.feed(b"ld\n\xc3"); // a UTF-8 sequence split in two
    c.feed(b"\xa9!");
    // "world" fills the 5 columns exactly and the line feed after it moves on; the copy has the text whole
    assert_eq!(c.text(), "hello\nworld\n\u{e9}!");
    c.feed(b"\rX\x08Y\ttab");
    assert_eq!(c.text().lines().last().unwrap(), "Y!  tab"); // the tab stops at the edge, "tab" wraps
    let (rows, cursor) = c.view(3, 0);
    let live: Vec<String> = rows.iter().map(|l| l.text()).collect();
    assert_eq!(live.len(), 3);
    assert!(cursor.is_some());
    // text that is wider than the screen wraps, and the copy of it is one line again
    c.feed(b"\n0123456789");
    assert_eq!(c.text().lines().last().unwrap(), "0123456789");
    assert!(c.max_scroll() > 0, "rows that scrolled off the top are kept");
    // scrolled back, the cursor is out of view and older rows show
    let (back, cursor) = c.view(3, 2);
    let back: Vec<String> = back.iter().map(|l| l.text()).collect();
    assert_eq!(back, live, "two rows back is where the screen was before the last line");
    assert!(cursor.is_none());
    c.clear();
    assert_eq!(c.text(), "");
    assert_eq!(c.size(), (5, 3), "clearing keeps the size");
}

#[test]
fn settings_round_trip_through_their_file_and_say_what_needs_a_restart() {
    let s = Settings { ram: "64M".into(), steps_timer: true, steps_per_tick: "10".into(), disk: "/x/d.img".into(), audio_play: true, volume: "35".into(), wav: "/x/o.wav".into(), autorun: true, snapshot: "s.snap".into(), last_dir: "/x".into(), disk_size: "2M".into(), opensbi: true, kernel: "/k/Image".into(), initrd: "/k/rootfs.cpio".into(), boot_args: "console=ttyS0 quiet".into(), firmware: "/k/fw.bin".into(), theme: "contrast".into(), recent: vec!["/a/x.bin".into(), "/b/y.elf".into()] };
    assert_eq!(Settings::parse(&s.to_text()), s);
    assert_eq!(Settings::parse("garbage\nram = 8M\nunknown=1"), Settings { ram: "8M".into(), ..Settings::default() });
    let base = Settings::default();
    assert!(!base.needs_restart(&Settings { disk: "x".into(), autorun: true, snapshot: "y".into(), ..base.clone() }));
    assert!(base.needs_restart(&Settings { ram: "32M".into(), ..base.clone() }));
    assert!(base.needs_restart(&Settings { steps_timer: true, ..base.clone() }));
    assert!(base.needs_restart(&Settings { audio_play: true, ..base.clone() }));
    assert!(!base.needs_restart(&Settings { volume: "20".into(), ..base.clone() }), "the volume changes while it runs");
    assert_eq!(Settings { volume: " 20% ".into(), ..base.clone() }.volume_percent(), Ok(20));
    for bad in ["101", "-1", "loud", ""] {
        assert!(Settings { volume: bad.into(), ..base.clone() }.validate().unwrap_err().contains("Volume"), "{bad}");
    }
    // what is not valid is said so
    assert!(Settings { ram: "1K".into(), ..base.clone() }.validate().unwrap_err().contains("4096"));
    assert!(Settings { steps_timer: true, steps_per_tick: "0".into(), ..base.clone() }.validate().is_err());
    assert!(Settings { disk: "/no/such/dir/x.img".into(), disk_size: "wat".into(), ..base.clone() }.validate().is_err());
    assert!(base.validate().is_ok());
}

#[test]
fn symbols_name_addresses() {
    use pebble::tui::machine::Symbols;
    let s = Symbols::new(vec![("main".into(), 0x8000_0000), ("loop".into(), 0x8000_0010), (".L1".into(), 0x8000_0004), ("".into(), 5), ("zero".into(), 0)]);
    assert_eq!(s.lookup("main"), Some(0x8000_0000));
    assert_eq!(s.lookup(".L1"), None, "local labels are not shown");
    assert_eq!(s.at(0x8000_0010), Some("loop"));
    assert_eq!(s.describe(0x8000_0010), "0x80000010 <loop>");
    assert_eq!(s.describe(0x8000_0014), "0x80000014 <loop+0x4>");
    assert_eq!(s.describe(0x10), "0x10");
}

#[test]
fn an_elf_program_shows_its_labels_in_the_disassembly() {
    // an ELF without a symbol table loads and runs, and the listing still works
    let dir = tmp("elf");
    let prog = dir.join("p.elf");
    std::fs::write(&prog, elf(RAM_BASE, &echo_program())).unwrap();
    let mut app = App::new(Launch { settings: settings_for(&dir, true), program: Some(prog.to_string_lossy().into_owned()), restore: None, config: Some(dir.join("config")) }).unwrap();
    wait(&mut app, "hi", |a| a.console.text() == "hi");
    assert!(has(&screen(&mut app), "beq"), "the loop the program is in");
}

#[test]
fn a_program_that_cannot_load_leaves_the_interface_usable() {
    let dir = tmp("badload");
    let mut app = empty_app(&dir);
    let r = app.load_program(&dir.join("missing.bin"), None);
    assert!(r.is_err());
    assert!(app.backend.is_none());
    // too big for the RAM
    let big = dir.join("big.bin");
    std::fs::write(&big, vec![0u8; 20 << 20]).unwrap();
    assert!(app.load_program(&big, None).unwrap_err().contains("do not fit"));
    assert!(app.backend.is_none());
    assert!(app.program.is_none(), "a program that failed to load is not remembered");
    // a good program after a bad one
    let good = dir.join("echo.bin");
    std::fs::write(&good, echo_program()).unwrap();
    app.load_program(&good, None).unwrap();
    // then a bad one while one is running keeps the running one, still running
    press(&mut app, KeyCode::F(7));
    wait(&mut app, "a step", |a| a.snap.as_ref().unwrap().steps == 1);
    assert!(app.load_program(&big, None).is_err());
    assert!(app.backend.is_some());
    assert_eq!(app.snap.as_ref().unwrap().steps, 1, "untouched");
    assert_eq!(app.program.as_ref().unwrap().name, "echo.bin");
    assert!(has(&screen(&mut app), "echo.bin"));
}

#[test]
fn help_and_about_open_and_close() {
    let dir = tmp("help");
    let mut app = empty_app(&dir);
    press(&mut app, KeyCode::F(1));
    let s = screen(&mut app);
    assert!(has(&s, "Keys") && has(&s, "F5 run") && has(&s, "Console pane"), "{s}");
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.modal, Modal::None));
    app.do_action(Action::About);
    assert!(has(&screen(&mut app), "About Pebble"));
    click_hit(&mut app, Hit::MsgOk);
    assert!(matches!(app.modal, Modal::None));
}

#[test]
fn quit_from_the_menu_with_the_mouse() {
    let dir = tmp("quit");
    let mut app = empty_app(&dir);
    render(&mut app, 100, 30);
    click_hit(&mut app, Hit::MenuTitle(0));
    render(&mut app, 100, 30);
    let quit = MENUS[0].items.iter().position(|i| i.action == Some(Action::Quit)).unwrap();
    click_hit(&mut app, Hit::MenuItem(0, quit));
    assert!(app.quit);
}

// ------------------------------------------------------------------ robustness

/// A small deterministic random number generator.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[test]
fn drawing_never_panics_at_any_size_in_any_state() {
    let dir = tmp("sizes");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    let sizes = [(0, 0), (0, 5), (5, 0), (1, 1), (2, 2), (10, 3), (20, 5), (40, 8), (60, 12), (84, 24), (100, 30), (120, 40), (250, 70)];
    type Setup = Box<dyn Fn(&mut App)>;
    let mut states: Vec<Setup> = vec![
        Box::new(|_| {}),
        Box::new(|a| a.open_menu(0)),
        Box::new(|a| a.open_menu(4)),
        Box::new(|a| a.do_action(Action::OpenProgram)),
        Box::new(|a| a.do_action(Action::Settings)),
        Box::new(|a| a.do_action(Action::GotoAddress)),
        Box::new(|a| a.do_action(Action::Keys)),
        Box::new(|a| a.do_action(Action::LowerCsrs)),
        Box::new(|a| a.do_action(Action::LowerScreen)),
        Box::new(|a| a.do_action(Action::LayoutConsole)),
        Box::new(|a| a.do_action(Action::LayoutScreen)),
    ];
    for (i, set) in states.drain(..).enumerate() {
        // each state starts from a clean slate
        app.modal = Modal::None;
        app.menu = None;
        app.do_action(Action::LayoutDebugger);
        app.do_action(Action::LowerMemory);
        set(&mut app);
        for (w, h) in sizes {
            let lines = render(&mut app, w, h);
            assert_eq!(lines.len(), h as usize, "state {i} at {w}x{h}");
        }
    }
    // the welcome screen too
    let mut empty = empty_app(&dir);
    for (w, h) in sizes {
        render(&mut empty, w, h);
        empty.open_menu(2);
        render(&mut empty, w, h);
        empty.menu = None;
    }
}

#[test]
fn random_keys_and_clicks_never_break_the_interface() {
    let dir = tmp("fuzz");
    let mut app = app_with(&dir, true);
    wait(&mut app, "hi", |a| a.console.text().starts_with("hi"));
    let mut rng = Rng(12345);
    let codes = [
        KeyCode::Up, KeyCode::Down, KeyCode::Left, KeyCode::Right, KeyCode::PageUp, KeyCode::PageDown, KeyCode::Home, KeyCode::End,
        KeyCode::Tab, KeyCode::BackTab, KeyCode::Esc, KeyCode::Backspace, KeyCode::Delete, KeyCode::Enter,
        KeyCode::F(1), KeyCode::F(2), KeyCode::F(5), KeyCode::F(6), KeyCode::F(7), KeyCode::F(8), KeyCode::F(9), KeyCode::F(10),
    ];
    let (w, h) = (110u16, 36u16);
    for step in 0..4000 {
        match rng.below(10) {
            0..=2 => {
                let k = if rng.below(3) == 0 {
                    KeyCode::Char((b'a' + rng.below(26) as u8) as char)
                } else {
                    codes[rng.below(codes.len() as u64) as usize]
                };
                let mods = [KeyModifiers::NONE, KeyModifiers::NONE, KeyModifiers::ALT, KeyModifiers::SHIFT][rng.below(4) as usize];
                // Ctrl-Q would end the run, and Enter in a dialog could act on the real file system
                if !matches!(app.modal, Modal::Picker(..)) || k != KeyCode::Enter {
                    app.on_key(KeyEvent::new(k, mods));
                }
            }
            3..=7 => {
                let (c, r) = (rng.below(w as u64) as u16, rng.below(h as u64) as u16);
                let kind = match rng.below(4) {
                    0 => MouseEventKind::Down(MouseButton::Left),
                    1 => MouseEventKind::Moved,
                    2 => MouseEventKind::ScrollUp,
                    _ => MouseEventKind::ScrollDown,
                };
                if kind == MouseEventKind::Down(MouseButton::Left) && matches!(app.modal, Modal::Picker(..)) {
                    // a double click in a file picker could pick a real file: single clicks only
                    app.last_click = None;
                }
                mouse(&mut app, kind, c, r);
            }
            _ => {
                render(&mut app, w, h);
            }
        }
        // never leave the scratch folder or write files by accident
        if let Modal::Picker(..) = app.modal {
            press(&mut app, KeyCode::Esc);
        }
        if app.quit {
            app.quit = false;
        }
        if step % 500 == 0 {
            app.refresh();
        }
    }
    render(&mut app, w, h);
    // the machine behind it is still alive and answers
    app.modal = Modal::None;
    app.menu = None;
    wait(&mut app, "a snapshot", |a| a.snap.is_some());
}

// ------------------------------------------------------------------ the real program in a terminal

/// Run `pebble tui` for real, on a pseudo-terminal made by util-linux's `script`: it must take
/// the terminal over (alternate screen, mouse), show the interface, take a click, and give the
/// terminal back when it is told to quit. Skipped where `script` is not the util-linux one.
#[test]
fn the_real_program_takes_and_gives_back_the_terminal() {
    use std::io::{Read, Write};
    use std::process::{Command, Stdio};
    let ok = Command::new("script").arg("--version").output().map(|o| String::from_utf8_lossy(&o.stdout).contains("util-linux")).unwrap_or(false);
    if !ok {
        eprintln!("skipped: no util-linux script");
        return;
    }
    let dir = tmp("pty");
    let prog = dir.join("echo.bin");
    std::fs::write(&prog, echo_program()).unwrap();
    let exe = env!("CARGO_BIN_EXE_pebble");
    let cmd = format!("stty rows 40 cols 120; exec '{exe}' tui '{}' --run", prog.display());
    let mut child = Command::new("script")
        .args(["-qefc", &cmd, "/dev/null"])
        .env("PEBBLE_CONFIG", dir.join("config"))
        .env("TERM", "xterm-256color")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = stdout.read_to_end(&mut out);
        out
    });
    std::thread::sleep(Duration::from_millis(1500));
    // a left click on "File", then Escape, then a key for the program, then Ctrl-Q
    stdin.write_all(b"\x1b[<0;3;1M\x1b[<0;3;1m").unwrap();
    std::thread::sleep(Duration::from_millis(500));
    stdin.write_all(b"\x1b").unwrap();
    std::thread::sleep(Duration::from_millis(300));
    stdin.write_all(b"z").unwrap();
    std::thread::sleep(Duration::from_millis(500));
    stdin.write_all(b"\x11").unwrap();
    stdin.flush().unwrap();
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        if start.elapsed() > Duration::from_secs(10) {
            let _ = child.kill();
            panic!("pebble did not quit on Ctrl-Q");
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    drop(stdin);
    let out = String::from_utf8_lossy(&reader.join().unwrap()).into_owned();
    assert!(status.success(), "exit status {status:?}");
    for (what, seq) in [("alternate screen", "\x1b[?1049h"), ("mouse capture", "\x1b[?1000h"), ("mouse released", "\x1b[?1000l"), ("screen given back", "\x1b[?1049l")] {
        assert!(out.contains(seq), "{what}: {out:?}");
    }
    // (the letter that picks an item is underlined, so a style change comes after the first letter)
    assert!(out.contains("pen program..."), "the click opened the File menu");
    assert!(out.contains('z'), "the key reached the program and was echoed");
}

#[test]
fn an_elf_with_symbols_shows_labels_and_names_the_program_counter() {
    let dir = tmp("symbols");
    let elf_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/riscv/bin/traps.elf");
    let mut app = App::new(Launch { settings: settings_for(&dir, false), program: Some(elf_path.to_string_lossy().into_owned()), restore: None, config: Some(dir.join("config")) }).unwrap();
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    assert!(!app.symbols.is_empty(), "the ELF's symbol table was read");
    // the entry point is a symbol, so the program counter is exactly on one: this used to crash
    let s = screen(&mut app);
    let pc = app.snap.as_ref().unwrap().pc;
    let name = app.symbols.at(pc).expect("a label at the entry point").to_string();
    assert!(has(&s, &format!("<{name}>")), "pc is named: {s}");
    assert!(has(&s, &format!("{name}:")), "and the listing has its label: {s}");
    // step through a few instructions: the listing keeps up, with labels where the code has them
    for n in 1..=20 {
        press(&mut app, KeyCode::F(7));
        wait(&mut app, "a step", |a| a.snap.as_ref().unwrap().steps == n);
        screen(&mut app);
    }
    // goto takes a label
    let target = app.symbols.lookup(&name).unwrap();
    assert_eq!(app.eval_address(&name), Ok(target));
    assert_eq!(app.eval_address(&format!("{name}+4")), Ok(target + 4));
}

// ------------------------------------------------------------------ sound

/// An interface whose sound goes to a WAV file (so nothing is played), already running.
fn app_with_sound(dir: &Path) -> App {
    let prog = dir.join("echo.bin");
    std::fs::write(&prog, echo_program()).unwrap();
    let settings = Settings { wav: dir.join("out.wav").to_string_lossy().into_owned(), ..settings_for(dir, false) };
    App::new(Launch { settings, program: Some(prog.to_string_lossy().into_owned()), restore: None, config: Some(dir.join("config")) }).unwrap()
}

#[test]
fn the_status_line_says_where_the_sound_goes_and_how_loud() {
    let dir = tmp("sound-status");
    let mut quiet = app_with(&dir, false);
    wait(&mut quiet, "the first frame", |a| a.snap.is_some());
    assert!(!has(&screen(&mut quiet), "♪"), "no sound output, no marker");
    let mut app = app_with_sound(&dir);
    wait(&mut app, "the first frame", |a| a.snap.as_ref().is_some_and(|s| !s.sound.is_empty()));
    let s = screen(&mut app);
    assert!(has(&s, "♪ WAV file 100%"), "{s}");
    app.do_action(Action::Mute);
    assert!(has(&screen(&mut app), "♪ WAV file muted"));
}

#[test]
fn the_volume_changes_from_the_menu_and_is_kept() {
    let dir = tmp("volume");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    assert_eq!(app.volume_now(), 100);
    // the Machine menu offers it, by mouse like everything else
    click_menu_item(&mut app, "Machine", "Volume down");
    assert_eq!(app.volume_now(), 90);
    assert_eq!(app.msg, "volume 90%");
    click_menu_item(&mut app, "Machine", "Volume down");
    click_menu_item(&mut app, "Machine", "Volume down");
    assert_eq!(app.volume_now(), 70);
    assert!(std::fs::read_to_string(dir.join("config")).unwrap().contains("volume=70"), "kept for next time");
    app.do_action(Action::VolumeUp);
    assert_eq!(app.volume_now(), 80);
    // at the ends it stops
    for _ in 0..5 {
        app.do_action(Action::VolumeUp);
    }
    assert_eq!(app.volume_now(), 100);
    for _ in 0..12 {
        app.do_action(Action::VolumeDown);
    }
    assert_eq!(app.volume_now(), 0);
    // mute and unmute go back to where it was
    app.do_action(Action::VolumeUp);
    app.do_action(Action::VolumeUp);
    app.do_action(Action::VolumeUp);
    assert_eq!(app.volume_now(), 30);
    assert!(!app.checked(Action::Mute));
    app.do_action(Action::Mute);
    assert_eq!(app.volume_now(), 0);
    assert!(app.checked(Action::Mute));
    app.do_action(Action::Mute);
    assert_eq!(app.volume_now(), 30);
}

/// Open `menu` by clicking its title and click `item` in it.
fn click_menu_item(app: &mut App, menu: &str, item: &str) {
    let mi = MENUS.iter().position(|m| m.title == menu).unwrap();
    let ii = MENUS[mi].items.iter().position(|i| i.label == item).unwrap();
    screen(app);
    click_hit(app, Hit::MenuTitle(mi));
    screen(app);
    click_hit(app, Hit::MenuItem(mi, ii));
}

#[test]
fn the_volume_in_the_settings_dialog_applies_at_once_without_restarting() {
    let dir = tmp("volume-dialog");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    press(&mut app, KeyCode::F(5));
    wait(&mut app, "running", |a| a.snap.as_ref().unwrap().state == pebble::tui::machine::RunState::Running);
    let epoch = app.snap.as_ref().unwrap().epoch;
    app.do_action(Action::Settings);
    let vol = pebble::tui::settings::FIELDS.iter().position(|f| *f == pebble::tui::settings::Field::Volume).unwrap();
    assert!(has(&screen(&mut app), "Volume (%)"));
    click_hit(&mut app, Hit::SetField(vol));
    for _ in 0..3 {
        press(&mut app, KeyCode::Backspace);
    }
    typed(&mut app, "loud");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.modal, Modal::Settings(_)), "a bad volume keeps the dialog open");
    assert!(has(&screen(&mut app), "not a number from 0 to 100"));
    app.on_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    typed(&mut app, "25");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.modal, Modal::None));
    assert_eq!(app.volume_now(), 25);
    app.refresh();
    let snap = app.snap.as_ref().unwrap();
    assert_eq!((snap.state.clone(), snap.epoch), (pebble::tui::machine::RunState::Running, epoch), "no restart: still running the same machine");
    assert!(std::fs::read_to_string(dir.join("config")).unwrap().contains("volume=25"));
}

#[test]
fn a_restarted_machine_keeps_the_volume() {
    let dir = tmp("volume-restart");
    let mut app = app_with_sound(&dir);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    app.do_action(Action::VolumeDown);
    app.do_action(Action::VolumeDown);
    app.restart(None).unwrap();
    wait(&mut app, "the new machine", |a| a.snap.as_ref().is_some_and(|s| !s.sound.is_empty()));
    assert_eq!(app.volume_now(), 80);
    assert!(has(&screen(&mut app), "♪ WAV file 80%"));
}

// ------------------------------------------------------------------ booting a kernel under OpenSBI

fn payload_path() -> String {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/sbi/bin/payload.elf").to_string_lossy().into_owned()
}

/// Select the settings field `f` in the open dialog (from wherever the selection is).
fn goto_field(app: &mut App, f: pebble::tui::settings::Field) {
    let want = pebble::tui::settings::FIELDS.iter().position(|x| *x == f).unwrap();
    for _ in 0..pebble::tui::settings::FIELDS.len() {
        match &app.modal {
            Modal::Settings(d) if d.sel == want => return,
            Modal::Settings(_) => press(app, KeyCode::Tab),
            _ => panic!("the settings dialog is not open"),
        }
    }
    panic!("never reached {f:?}");
}

#[test]
fn the_settings_dialog_has_an_opensbi_switch_that_unlocks_the_kernel_and_initramfs() {
    use pebble::tui::settings::Field;
    let dir = tmp("sbi-dialog");
    let mut app = empty_app(&dir);
    app.do_action(Action::Settings);
    let s = screen(&mut app);
    for label in ["Boot with OpenSBI", "Kernel", "Initramfs", "Kernel arguments", "OpenSBI firmware"] {
        assert!(has(&s, label), "{label}: {s}");
    }
    // it opens on the switch, which is off; the kernel fields are not in use until it is on
    let Modal::Settings(d) = &app.modal else { panic!() };
    assert_eq!(d.field(), Field::OpenSbi);
    assert!(!d.s.opensbi && !Field::Kernel.enabled(&d.s) && !Field::Initrd.enabled(&d.s));
    // Space turns it on; the default 16M is too small for a kernel, so the RAM goes up where it can be seen
    press(&mut app, KeyCode::Char(' '));
    let Modal::Settings(d) = &app.modal else { panic!() };
    assert!(d.s.opensbi && Field::Kernel.enabled(&d.s) && Field::Initrd.enabled(&d.s));
    assert_eq!(d.s.ram, "128M");
    assert!(has(&screen(&mut app), "128M"));
    // a click on the field toggles it too
    let i = pebble::tui::settings::FIELDS.iter().position(|f| *f == Field::OpenSbi).unwrap();
    click_hit(&mut app, Hit::SetField(i));
    let Modal::Settings(d) = &app.modal else { panic!() };
    assert!(!d.s.opensbi);
    click_hit(&mut app, Hit::SetField(i));
    // Browse finds the kernel and the initramfs, and comes back to the dialog with the names filled in
    std::fs::write(dir.join("Image"), b"not a real kernel").unwrap();
    std::fs::write(dir.join("rootfs.cpio"), b"not a real archive").unwrap();
    goto_field(&mut app, Field::Kernel);
    press(&mut app, KeyCode::F(4));
    assert!(matches!(&app.modal, Modal::Picker(p, Some(_)) if p.purpose == Purpose::SettingsKernel));
    typed(&mut app, "Image");
    press(&mut app, KeyCode::Enter);
    goto_field(&mut app, Field::Initrd);
    press(&mut app, KeyCode::F(4));
    assert!(matches!(&app.modal, Modal::Picker(p, Some(_)) if p.purpose == Purpose::SettingsInitrd));
    typed(&mut app, "rootfs.cpio");
    press(&mut app, KeyCode::Enter);
    let Modal::Settings(d) = &app.modal else { panic!("back in the dialog") };
    assert!(d.s.kernel.ends_with("Image") && d.s.initrd.ends_with("rootfs.cpio"), "{:?} {:?}", d.s.kernel, d.s.initrd);
    // the picker only takes files that exist for these
    goto_field(&mut app, Field::Kernel);
    press(&mut app, KeyCode::F(4));
    typed(&mut app, "missing");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(&app.modal, Modal::Picker(..)), "a file that does not exist is refused");
    press(&mut app, KeyCode::Esc);
    assert!(matches!(&app.modal, Modal::Settings(_)));
}

#[test]
fn opensbi_settings_are_kept_validated_and_say_what_needs_a_boot() {
    let base = Settings::default();
    assert!(!base.boots() && !base.opensbi);
    assert_eq!(base.boot_args, "console=ttyS0 earlycon");
    let on = Settings { opensbi: true, kernel: "k".into(), ..base.clone() };
    assert!(on.boots());
    assert!(!Settings { opensbi: true, ..base.clone() }.boots(), "no kernel named");
    assert!(!Settings { kernel: "k".into(), ..base.clone() }.boots(), "switched off");
    assert!(on.boot_changed(&base));
    assert!(Settings { kernel: "other".into(), ..on.clone() }.boot_changed(&on));
    assert!(Settings { initrd: "i".into(), ..on.clone() }.boot_changed(&on));
    assert!(Settings { boot_args: "quiet".into(), ..on.clone() }.boot_changed(&on));
    assert!(!Settings { ram: "64M".into(), ..on.clone() }.boot_changed(&on), "the RAM size restarts, it does not choose a boot");
    assert!(!Settings { kernel: "other".into(), ..base.clone() }.boot_changed(&base), "the kernel is ignored while it is off");
    // a kernel that is not there is reported by name, before anything is started
    let missing = Settings { opensbi: true, kernel: "/nonexistent/Image".into(), ..base.clone() };
    let e = missing.validate().unwrap_err();
    assert!(e.contains("Kernel") && e.contains("/nonexistent/Image"), "{e}");
}

#[test]
fn a_kernel_chosen_in_the_settings_boots_under_opensbi_and_a_reset_boots_it_again() {
    let Some(_) = pebble::boot::find_firmware() else {
        eprintln!("OpenSBI is not installed: skipping");
        return;
    };
    use pebble::tui::settings::Field;
    let dir = tmp("sbi-boot");
    let mut app = App::new(Launch { settings: Settings { autorun: true, last_dir: dir.to_string_lossy().into_owned(), ..Settings::default() }, config: Some(dir.join("config")), ..Launch::default() }).unwrap();
    assert!(app.backend.is_none(), "nothing is running yet");
    app.do_action(Action::Settings);
    press(&mut app, KeyCode::Char(' ')); // Boot with OpenSBI
    goto_field(&mut app, Field::Kernel);
    typed(&mut app, &payload_path());
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.modal, Modal::None), "{}", app.msg);
    assert!(app.booted && app.backend.is_some(), "{}", app.msg);
    let saved = std::fs::read_to_string(dir.join("config")).unwrap();
    assert!(saved.contains("opensbi=true") && saved.contains("payload.elf"), "{saved}");
    wait(&mut app, "the payload to finish", |a| a.console.text().contains("payload: shutting down"));
    let text = app.console.text();
    for want in ["OpenSBI v", "Platform Console Device     : uart8250", "payload: hello from supervisor mode", "payload: sbi spec major: 3"] {
        assert!(text.contains(want), "missing {want:?} in\n{text}");
    }
    wait(&mut app, "the machine to power off", |a| matches!(a.snap.as_ref().map(|s| &s.state), Some(pebble::tui::machine::RunState::Halted(0))));
    // Machine > Reset starts the boot over: the console is cleared and the banner comes again
    press(&mut app, KeyCode::F(9));
    wait(&mut app, "the console to be cleared", |a| !a.console.text().contains("payload: shutting down"));
    wait(&mut app, "the reset machine", |a| a.snap.as_ref().is_some_and(|s| s.state == pebble::tui::machine::RunState::Paused && s.steps == 0));
    press(&mut app, KeyCode::F(5)); // like any program, a reset machine waits at its first instruction
    wait(&mut app, "the second boot", |a| a.console.text().contains("payload: shutting down"));
    assert_eq!(app.console.text().matches("OpenSBI v").count(), 1, "one banner after the reset");
}

#[test]
fn a_kernel_that_cannot_be_booted_is_reported_and_the_running_program_is_kept() {
    let dir = tmp("sbi-bad");
    let mut app = app_with(&dir, true);
    wait(&mut app, "the program", |a| a.snap.as_ref().is_some());
    // the dialog refuses a kernel file that is not there
    app.do_action(Action::Settings);
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Tab);
    typed(&mut app, "/nonexistent/Image");
    press(&mut app, KeyCode::Enter);
    let Modal::Settings(d) = &app.modal else { panic!("the dialog stays open") };
    assert!(d.error.contains("Kernel") && d.error.contains("/nonexistent/Image"), "{}", d.error);
    // a file that is there but is no use as a kernel (too big for the RAM) is reported on boot, and the program is still the machine
    press(&mut app, KeyCode::Esc);
    let big = dir.join("big");
    std::fs::write(&big, vec![1u8; 20 << 20]).unwrap();
    app.do_action(Action::Settings);
    press(&mut app, KeyCode::Char(' '));
    press(&mut app, KeyCode::Tab);
    typed(&mut app, big.to_str().unwrap());
    if pebble::boot::find_firmware().is_some() {
        // ... with 128M of RAM it fits, so make it not
        goto_field_ram(&mut app, "8M");
        press(&mut app, KeyCode::Enter);
        assert!(!app.msg.is_empty());
        assert!(!app.booted, "{}", app.msg);
        assert!(app.backend.is_some(), "the program was not taken down");
    }
}

fn goto_field_ram(app: &mut App, value: &str) {
    goto_field(app, pebble::tui::settings::Field::Ram);
    app.on_key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL));
    typed(app, value);
}

#[test]
fn opening_a_program_leaves_kernel_boot_and_the_menu_boots_the_kernel_again() {
    let Some(_) = pebble::boot::find_firmware() else {
        eprintln!("OpenSBI is not installed: skipping");
        return;
    };
    let dir = tmp("sbi-menu");
    let prog = dir.join("echo.bin");
    std::fs::write(&prog, echo_program()).unwrap();
    let s = Settings { opensbi: true, kernel: payload_path(), ram: "64M".into(), autorun: true, last_dir: dir.to_string_lossy().into_owned(), ..Settings::default() };
    // with OpenSBI on and a kernel named, the interface starts by booting it
    let mut app = App::new(Launch { settings: s, config: Some(dir.join("config")), ..Launch::default() }).unwrap();
    assert!(app.booted && app.backend.is_some(), "{}", app.msg);
    wait(&mut app, "the payload", |a| a.console.text().contains("payload: shutting down"));
    // Open program runs that program instead
    app.load_program(&prog, None).unwrap();
    assert!(!app.booted);
    wait(&mut app, "the echo program", |a| a.console.text().contains("hi"));
    assert!(!app.console.text().contains("OpenSBI"));
    // File > Boot kernel goes back to the kernel
    assert!(app.enabled(Action::BootKernel));
    app.do_action(Action::BootKernel);
    assert!(app.booted, "{}", app.msg);
    wait(&mut app, "the kernel again", |a| a.console.text().contains("payload: shutting down"));
}

#[test]
fn linux_boots_from_the_settings_dialog_and_takes_typing() {
    // needs the kernel and initramfs that linux/build.sh makes (PEBBLE_LINUX is their folder)
    let (Some(dir), Some(_)) = (std::env::var_os("PEBBLE_LINUX"), pebble::boot::find_firmware()) else {
        eprintln!("PEBBLE_LINUX is not set or OpenSBI is not installed: skipping");
        return;
    };
    use pebble::tui::settings::Field;
    let tmpdir = tmp("sbi-linux");
    let mut app = App::new(Launch { settings: Settings { autorun: true, last_dir: tmpdir.to_string_lossy().into_owned(), ..Settings::default() }, config: Some(tmpdir.join("config")), ..Launch::default() }).unwrap();
    app.do_action(Action::Settings);
    press(&mut app, KeyCode::Char(' '));
    goto_field(&mut app, Field::Kernel);
    typed(&mut app, Path::new(&dir).join("Image").to_str().unwrap());
    goto_field(&mut app, Field::Initrd);
    typed(&mut app, Path::new(&dir).join("initramfs.cpio").to_str().unwrap());
    press(&mut app, KeyCode::Enter);
    assert!(app.booted, "{}", app.msg);
    wait(&mut app, "the prompt", |a| a.console.text().contains("type something"));
    for c in "hello linux".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    wait(&mut app, "the echo", |a| a.console.text().contains("you said: hello linux"));
    let s = screen(&mut app);
    assert!(has(&s, "you said: hello linux"), "{s}");
    for c in "exit".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    wait(&mut app, "the power-off", |a| matches!(a.snap.as_ref().map(|s| &s.state), Some(pebble::tui::machine::RunState::Halted(0))));
    assert!(app.console.text().contains("reboot: Power down"));
}

#[test]
fn keys_use_the_terminals_modes_and_modifiers() {
    use pebble::tui::app::key_bytes_for;
    let k = |c, m, app| key_bytes_for(&KeyEvent::new(c, m), app);
    let (none, ctrl, shift, alt) = (KeyModifiers::NONE, KeyModifiers::CONTROL, KeyModifiers::SHIFT, KeyModifiers::ALT);
    // application cursor mode (a program sent ESC [ ? 1 h) changes the arrows and Home and End, not the rest
    assert_eq!(k(KeyCode::Up, none, true), b"\x1bOA");
    assert_eq!(k(KeyCode::Home, none, true), b"\x1bOH");
    assert_eq!(k(KeyCode::Delete, none, true), b"\x1b[3~");
    assert_eq!(k(KeyCode::Left, none, false), b"\x1b[D");
    // modifiers are numbered the xterm way, in either mode
    assert_eq!(k(KeyCode::Right, ctrl, false), b"\x1b[1;5C");
    assert_eq!(k(KeyCode::Left, ctrl, true), b"\x1b[1;5D");
    assert_eq!(k(KeyCode::Up, shift, false), b"\x1b[1;2A");
    assert_eq!(k(KeyCode::Down, alt | ctrl, false), b"\x1b[1;7B");
    assert_eq!(k(KeyCode::Delete, ctrl, false), b"\x1b[3;5~");
    assert_eq!(k(KeyCode::PageUp, none, false), b"\x1b[5~");
    assert_eq!(k(KeyCode::PageDown, none, false), b"\x1b[6~");
    assert_eq!(k(KeyCode::Insert, none, false), b"\x1b[2~");
    assert_eq!(k(KeyCode::BackTab, shift, false), b"\x1b[Z");
    assert_eq!(k(KeyCode::F(12), none, false), b"\x1b[24~");
    // control characters
    assert_eq!(k(KeyCode::Char('['), ctrl, false), vec![0x1b]);
    assert_eq!(k(KeyCode::Char('\\'), ctrl, false), vec![0x1c]);
    assert_eq!(k(KeyCode::Char(' '), ctrl, false), vec![0]);
    assert_eq!(k(KeyCode::Char('d'), ctrl, false), vec![4]);
    assert_eq!(k(KeyCode::Char('_'), ctrl, false), vec![0x1f]);
}

/// Boots the BusyBox root file system (linux/build.sh) in the interface and uses it as a terminal:
/// colours, the size of the screen reaching the guest, and a full-screen program.
#[test]
fn busybox_in_the_interface_shows_colours_knows_the_screen_size_and_runs_vi() {
    let Some(dir) = std::env::var_os("PEBBLE_LINUX") else {
        eprintln!("PEBBLE_LINUX is not set: skipping");
        return;
    };
    let dir = Path::new(&dir);
    if !dir.join("rootfs.cpio").exists() || pebble::boot::find_firmware().is_none() {
        eprintln!("no rootfs.cpio or no OpenSBI: skipping");
        return;
    }
    let work = tmp("busybox-tui");
    let settings = Settings {
        opensbi: true,
        kernel: dir.join("Image").to_string_lossy().into_owned(),
        initrd: dir.join("rootfs.cpio").to_string_lossy().into_owned(),
        boot_args: "console=ttyS0".into(),
        ram: "128M".into(),
        autorun: true,
        last_dir: work.to_string_lossy().into_owned(),
        ..Settings::default()
    };
    let mut app = App::new(Launch { settings, config: Some(work.join("config")), ..Launch::default() }).unwrap();
    app.do_action(Action::LayoutConsole);
    let (w, h) = (100u16, 30u16);
    let wait_for = |app: &mut App, what: &str, ok: &dyn Fn(&App) -> bool| {
        let start = Instant::now();
        loop {
            app.refresh();
            render(app, w, h); // the console takes the size of its pane
            if ok(app) {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(120), "timed out waiting for {what}:\n{}", app.console.text());
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    let run = |app: &mut App, cmd: &str| {
        typed(app, cmd);
        press(app, KeyCode::Enter);
    };
    wait_for(&mut app, "the prompt", &|a| a.console.text().contains("\npebble:~ #")); // (the console's text ends without the blank after the #)
    // the pane is as big as the console gets; the guest learns that from the terminal
    let (cols, crows) = app.console.size();
    assert!(cols >= 90 && crows >= 20, "{cols}x{crows}");
    run(&mut app, "resize > /dev/null; stty size");
    wait_for(&mut app, "stty", &|a| a.console.text().contains(&format!("\n{crows} {cols}")));

    // colours arrive as colours, not as characters
    run(&mut app, "echo -e '\\033[1;31mred\\033[0m plain'");
    wait_for(&mut app, "the colours", &|a| a.console.text().ends_with("red plain\npebble:~ #"));
    let text = app.console.text();
    assert!(!text.contains('\u{1b}'), "an escape character reached the screen:\n{text}");
    assert!(!text.contains("\n[1;31mred"), "the sequence was printed instead of obeyed:\n{text}");
    let rows = render(&mut app, w, h);
    assert!(rows.iter().any(|r| r.contains("red plain")), "{rows:#?}");
    let (lines, _) = app.console.view(crows, 0);
    let red = lines.iter().flat_map(|l| l.cells.iter()).find(|c| c.ch == 'r' && c.attr.fg == pebble::tui::console::Colour::Indexed(1));
    assert!(red.is_some_and(|c| c.attr.flags & pebble::tui::console::BOLD != 0), "no bold red r on the screen");

    // vi uses the alternate screen, draws with cursor addressing, and leaves the screen as it was
    run(&mut app, "vi /tmp/note");
    wait_for(&mut app, "vi", &|a| a.console.on_alternate_screen());
    typed(&mut app, "ihello from vi");
    press(&mut app, KeyCode::Esc);
    wait_for(&mut app, "vi's screen", &|a| {
        let t = a.console.text();
        t.contains("hello from vi") && t.contains("\n~")
    });
    assert!(render(&mut app, w, h).iter().any(|r| r.contains("hello from vi")));
    typed(&mut app, ":wq");
    press(&mut app, KeyCode::Enter);
    wait_for(&mut app, "vi to exit", &|a| !a.console.on_alternate_screen());
    run(&mut app, "cat /tmp/note");
    wait_for(&mut app, "the file", &|a| a.console.text().ends_with("hello from vi\npebble:~ #"));
    let text = app.console.text();
    assert!(text.contains("red plain"), "the screen from before vi is back:\n{text}");
}

// ------------------------------------------------------------------ editing, quitting, zoom, messages

fn lines_at(app: &mut App, w: u16, h: u16) -> String {
    render(app, w, h).join("\n")
}

#[test]
fn text_fields_edit_at_the_cursor() {
    let dir = tmp("cursor");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    screen(&mut app);
    // the address prompt
    press(&mut app, KeyCode::F(2)); // disassembly
    typed(&mut app, "g");
    typed(&mut app, "0x1234");
    press(&mut app, KeyCode::Home);
    typed(&mut app, "X");
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Backspace);
    press(&mut app, KeyCode::Delete);
    let Modal::Prompt(p) = &app.modal else { panic!("no prompt") };
    assert_eq!((p.text.as_str(), p.cursor), ("X0x12", 5));
    let s = screen(&mut app);
    assert!(has(&s, "> X0x12"), "{s}");
    press(&mut app, KeyCode::Esc);
    // the file picker's name
    press(&mut app, KeyCode::F(3));
    typed(&mut app, "abc");
    press(&mut app, KeyCode::Left);
    typed(&mut app, "X");
    let Modal::Picker(p, _) = &app.modal else { panic!("no picker") };
    assert_eq!(p.name, "abXc");
    press(&mut app, KeyCode::Esc);
    // the settings dialog: RAM size is the sixth field
    app.do_action(Action::Settings);
    press(&mut app, KeyCode::Down); // past the kernel fields, which are not in use
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Backspace);
    let Modal::Settings(d) = &app.modal else { panic!("no settings") };
    assert_eq!(d.s.ram, "1M", "the 6 before the cursor went, not the M at the end");
    // a paste goes in at the cursor
    app.on_paste("2\nignored".into());
    let Modal::Settings(d) = &app.modal else { panic!("no settings") };
    assert_eq!(d.s.ram, "12M");
    press(&mut app, KeyCode::Esc);
}

#[test]
fn q_asks_before_throwing_a_running_machine_away_but_ctrl_q_does_not() {
    let dir = tmp("qask");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    screen(&mut app);
    press(&mut app, KeyCode::F(2)); // disassembly: `q` is a command there
    typed(&mut app, "q");
    assert!(!app.quit);
    assert!(matches!(app.modal, Modal::Confirm(_)));
    let s = screen(&mut app);
    assert!(has(&s, "Quit Pebble?") && has(&s, "Cancel"), "{s}");
    // saying no keeps everything
    press(&mut app, KeyCode::Esc);
    assert!(!app.quit && matches!(app.modal, Modal::None));
    // so does the mouse
    typed(&mut app, "q");
    screen(&mut app);
    click_hit(&mut app, Hit::ConfirmNo);
    assert!(!app.quit && matches!(app.modal, Modal::None));
    screen(&mut app);
    typed(&mut app, "q");
    screen(&mut app);
    click_hit(&mut app, Hit::ConfirmYes);
    assert!(app.quit);
    // `q` twice quits
    app.quit = false;
    typed(&mut app, "qq");
    assert!(app.quit);
    // Ctrl-Q never asks
    app.quit = false;
    app.modal = Modal::None;
    app.on_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::CONTROL));
    assert!(app.quit);
}

#[test]
fn zoom_shows_the_focused_pane_alone_and_narrow_windows_can_still_reach_memory() {
    let dir = tmp("zoom");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    let s = lines_at(&mut app, 120, 40);
    assert!(has(&s, "Registers") && has(&s, "Disassembly") && has(&s, "Console"), "{s}");
    app.on_key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::ALT));
    assert!(app.zoom);
    let s = lines_at(&mut app, 120, 40);
    assert!(has(&s, "Console") && !has(&s, "Registers") && !has(&s, "Disassembly"), "{s}");
    assert!(has(&s, "Unzoom"), "the hint says how to undo it: {s}");
    // F2 moves the zoom on to the next pane
    press(&mut app, KeyCode::F(2));
    let s = lines_at(&mut app, 120, 40);
    assert!(has(&s, "Disassembly") && !has(&s, "Console"), "{s}");
    typed(&mut app, "z"); // the debugger key, too
    assert!(!app.zoom);
    assert!(has(&lines_at(&mut app, 120, 40), "Registers"));
    // the menu item does the same, and the layouts leave it
    app.do_action(Action::ZoomPane);
    assert!(app.zoom);
    app.do_action(Action::LayoutDebugger);
    assert!(!app.zoom);
    // a narrow window has no room for the right column: the memory pane takes the whole screen
    let s = lines_at(&mut app, 70, 20);
    assert!(!has(&s, "Registers") && !has(&s, "Memory @") && has(&s, "registers and memory"), "{s}");
    assert_eq!(app.focus, Focus::Disasm);
    press(&mut app, KeyCode::F(2));
    assert_eq!(app.focus, Focus::Memory);
    let s = lines_at(&mut app, 70, 20);
    assert!(has(&s, "Memory @"), "{s}");
}

#[test]
fn a_long_help_scrolls_on_a_short_screen() {
    let dir = tmp("helpscroll");
    let mut app = empty_app(&dir);
    press(&mut app, KeyCode::F(1));
    let s = lines_at(&mut app, 100, 14);
    assert!(has(&s, "Anywhere") && !has(&s, "This list scrolls"), "{s}");
    assert!(has(&s, "lines 1-"), "it says where in the list it is: {s}");
    press(&mut app, KeyCode::End);
    let s = lines_at(&mut app, 100, 14);
    assert!(has(&s, "This list scrolls") && !has(&s, "Anywhere"), "{s}");
    press(&mut app, KeyCode::PageUp);
    let s = lines_at(&mut app, 100, 14);
    assert!(!has(&s, "This list scrolls"), "{s}");
    mouse(&mut app, MouseEventKind::ScrollUp, 50, 7);
    press(&mut app, KeyCode::Home);
    assert!(has(&lines_at(&mut app, 100, 14), "Anywhere"));
    // a tall screen shows all of it and does not offer to scroll
    let s = lines_at(&mut app, 100, 50);
    assert!(has(&s, "This list scrolls") && !has(&s, "lines 1-"), "{s}");
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.modal, Modal::None));
}

#[test]
fn messages_stay_through_keys_fade_on_their_own_and_errors_are_red() {
    let dir = tmp("msg");
    let mut app = empty_app(&dir);
    app.say("something happened");
    press(&mut app, KeyCode::Down);
    assert_eq!(app.msg, "something happened", "a key does not take the message away");
    app.msg_ttl = Duration::from_millis(30);
    app.refresh();
    assert!(!app.msg.is_empty());
    std::thread::sleep(Duration::from_millis(60));
    app.refresh();
    assert!(app.msg.is_empty(), "it faded");
    // an error is drawn in red, a note is not
    for (err, red) in [(true, true), (false, false)] {
        if err {
            app.fail("boom");
        } else {
            app.say("boom");
        }
        let mut t = Terminal::new(TestBackend::new(60, 10)).unwrap();
        t.draw(|f| ui::draw(f, &mut app)).unwrap();
        let buf = t.backend().buffer().clone();
        let row = (0..10u16).find(|&y| (0..60u16).map(|x| buf[(x, y)].symbol().to_string()).collect::<String>().contains("boom")).expect("the message is on screen");
        let x = (0..60u16).find(|&x| buf[(x, row)].symbol() == "b").unwrap();
        let error_colour = pebble::tui::theme::Theme::named("dark").err.fg.unwrap();
        assert_eq!(buf[(x, row)].fg == error_colour, red, "error={err}");
    }
    app.say("fine");
    assert!(!app.msg_err);
}

#[test]
fn the_hint_line_shows_keys_and_keeps_the_important_ones_on_a_narrow_screen() {
    let dir = tmp("hint");
    let mut app = empty_app(&dir);
    let s = lines_at(&mut app, 100, 24);
    assert!(has(&s, " F3  Open a program") && has(&s, " F10  Menu") && has(&s, " Ctrl-Q  Quit"), "{s}");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    let wide = lines_at(&mut app, 140, 30);
    assert!(has(&wide, " F7  Step") && has(&wide, " F10  Menu"), "{wide}");
    for w in [30u16, 40, 50, 70] {
        let s = lines_at(&mut app, w, 20);
        let last = s.lines().last().unwrap();
        assert!(has(last, "F10"), "Menu stays at {w} columns: {last:?}");
        assert!(last.chars().count() <= w as usize);
    }
}

// ------------------------------------------------------------------ looks: themes, focus, colour, welcome

fn buffer(app: &mut App, w: u16, h: u16) -> ratatui::buffer::Buffer {
    let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
    t.draw(|f| ui::draw(f, app)).unwrap();
    t.backend().buffer().clone()
}

/// Where `text` first appears on the screen: the column and row of its first character.
fn find(buf: &ratatui::buffer::Buffer, text: &str) -> Option<(u16, u16)> {
    let area = buf.area;
    for y in 0..area.height {
        let row: Vec<String> = (0..area.width).map(|x| buf[(x, y)].symbol().to_string()).collect();
        let line = row.concat();
        if let Some(byte) = line.find(text) {
            return Some((line[..byte].chars().count() as u16, y));
        }
    }
    None
}

#[test]
fn the_pane_with_the_keyboard_has_a_heavy_border() {
    let dir = tmp("focusborder");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    let s = lines_at(&mut app, 120, 40);
    assert!(has(&s, "┏") && has(&s, "━"), "the console has the keyboard: {s}");
    let line_of = |s: &str, title: &str| s.lines().find(|l| l.contains(title)).unwrap().to_string();
    assert!(line_of(&s, "Console").contains('┏'));
    assert!(!line_of(&s, "Disassembly").contains('┏'));
    press(&mut app, KeyCode::F(2));
    let s = lines_at(&mut app, 120, 40);
    assert!(line_of(&s, "Disassembly").contains('┏'), "{s}");
    assert!(!line_of(&s, "Console").contains('┏'), "{s}");
    // the lower pane shows the focus whatever it is showing
    press(&mut app, KeyCode::Tab);
    app.do_action(Action::LowerCsrs);
    let s = lines_at(&mut app, 120, 40);
    assert!(line_of(&s, "CSRs").contains('┏'), "{s}");
}

#[test]
fn instructions_and_memory_are_drawn_in_colours() {
    use pebble::tui::theme::Theme;
    let dir = tmp("colours");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    let th = Theme::named("dark");
    let buf = buffer(&mut app, 120, 40);
    // the second instruction, `lui t2, 0x10000`: not at the pc, so coloured by what its parts are
    let (x, y) = find(&buf, "lui t2, 0x10000").expect("the listing");
    assert_eq!(buf[(x, y)].fg, th.mnemonic.fg.unwrap(), "mnemonic");
    assert_eq!(buf[(x + 4, y)].fg, th.reg.fg.unwrap(), "register");
    assert_eq!(buf[(x + 8, y)].fg, th.imm.fg.unwrap(), "number");
    // the instruction at the pc is one bold colour
    let (x, y) = find(&buf, "lui t0, 0x11000").unwrap();
    assert_eq!(buf[(x, y)].fg, th.pc.fg.unwrap());
    assert_eq!(buf[(x + 5, y)].fg, th.pc.fg.unwrap());
    // a zero register is faint, a register with something in it is not
    let (x, y) = find(&buf, "zero ").unwrap();
    assert_eq!(buf[(x + 5, y)].fg, th.zero.fg.unwrap());
    let (x, y) = find(&buf, "sp   ").unwrap();
    assert_eq!(buf[(x + 5, y)].fg, th.zero.fg.unwrap(), "the padding in front of a number is faint too");
    assert_ne!(buf[(x + 5 + 15, y)].fg, th.zero.fg.unwrap(), "but its last digit is not");
    // zero bytes in memory are faint, other bytes are not
    let (x, y) = find(&buf, "80000038  00").unwrap();
    assert_eq!(buf[(x + 10, y)].fg, th.zero.fg.unwrap());
    let (x, y) = find(&buf, "80000000  b7").unwrap();
    assert_ne!(buf[(x + 10, y)].fg, th.zero.fg.unwrap());
}

#[test]
fn a_branch_target_is_told_from_an_offset() {
    // `beq t1, zero, 0x80000010` in the echo program: the address is a target, the register zero a register
    use pebble::tui::theme::Theme;
    let dir = tmp("target");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    let th = Theme::named("dark");
    let buf = buffer(&mut app, 120, 40);
    let (x, y) = find(&buf, "beq t1, zero, 0x80000020").unwrap();
    assert_eq!(buf[(x, y)].fg, th.mnemonic.fg.unwrap());
    assert_eq!(buf[(x + 8, y)].fg, th.reg.fg.unwrap(), "zero is a register");
    assert_eq!(buf[(x + 14, y)].fg, th.target.fg.unwrap(), "the address");
    let (x, y) = find(&buf, "lw t1, 176(t0)").unwrap();
    assert_eq!(buf[(x + 7, y)].fg, th.imm.fg.unwrap(), "176 is an offset, not a target");
    assert_eq!(buf[(x + 11, y)].fg, th.reg.fg.unwrap(), "the base register inside the brackets");
}

#[test]
fn the_colours_are_a_setting_and_mono_has_none() {
    use ratatui::style::Color;
    let dir = tmp("themes");
    let settings = Settings { theme: "mono".into(), ..settings_for(&dir, false) };
    let mut app = App::new(Launch { settings, program: None, restore: None, config: Some(dir.join("config")) }).unwrap();
    let buf = buffer(&mut app, 100, 24);
    for y in 0..24 {
        for x in 0..100 {
            let c = &buf[(x, y)];
            assert!(c.fg == Color::Reset && c.bg == Color::Reset, "colour at {x},{y}: {c:?}");
        }
    }
    // the dialog lists them, Left and Right go through them, and OK keeps the choice
    app.do_action(Action::Settings);
    for _ in 0..pebble::tui::settings::FIELDS.len() {
        if matches!(&app.modal, Modal::Settings(d) if d.field() == pebble::tui::settings::Field::Theme) {
            break;
        }
        press(&mut app, KeyCode::Tab);
    }
    assert!(matches!(&app.modal, Modal::Settings(d) if d.field() == pebble::tui::settings::Field::Theme));
    let s = screen(&mut app);
    assert!(has(&s, "Colours") && has(&s, "< mono >"), "{s}");
    press(&mut app, KeyCode::Right); // mono -> dusk
    press(&mut app, KeyCode::Right); // -> custom (no file: said so, and dark is used)
    press(&mut app, KeyCode::Right); // -> auto
    press(&mut app, KeyCode::Right); // -> dark
    press(&mut app, KeyCode::Right); // -> light
    // the choice shows at once, behind the dialog
    screen(&mut app);
    assert_eq!(app.theme, pebble::tui::theme::Theme::light());
    press(&mut app, KeyCode::Left); // -> dark
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.modal, Modal::None));
    assert_eq!(app.settings.theme, "dark");
    assert_eq!(app.theme, pebble::tui::theme::Theme::dark());
    assert!(std::fs::read_to_string(dir.join("config")).unwrap().contains("theme=dark"));
    let buf = buffer(&mut app, 100, 24);
    assert!((0..100).any(|x| buf[(x, 0)].bg != Color::Reset), "the menu bar has its colour back");
}

#[test]
fn the_settings_are_grouped_and_mark_what_restarts_the_machine() {
    let dir = tmp("groups");
    let mut app = empty_app(&dir);
    app.do_action(Action::Settings);
    let s = lines_at(&mut app, 100, 40);
    for head in ["Boot a kernel", "Machine", "Storage", "Sound", "Interface"] {
        assert!(has(&s, &format!("── {head} ")), "{head}: {s}");
    }
    let line = |t: &str| s.lines().find(|l| l.contains(t)).unwrap().to_string();
    assert!(line("RAM size").contains('↻') && line("Play sound").contains('↻'));
    assert!(!line("Volume").contains('↻') && !line("Disk image").contains('↻'), "a disk and the volume change while it runs");
    assert!(has(&s, "↻ restarts the machine"), "{s}");
    assert!(has(&s, "[ ]") && !has(&s, "[ ] no"), "a switch is a box, not a box and a word: {s}");
    // a short screen scrolls and keeps the selected field in view, with the heading above the first of a group
    for _ in 0..40 {
        press(&mut app, KeyCode::Tab);
    }
    let s = lines_at(&mut app, 100, 16);
    assert!(has(&s, "Settings"), "{s}");
}

#[test]
fn the_welcome_screen_lists_recent_programs_and_offers_the_kernel() {
    let dir = tmp("welcome2");
    let a = dir.join("a.bin");
    let b = dir.join("b.bin");
    std::fs::write(&a, echo_program()).unwrap();
    std::fs::write(&b, echo_program()).unwrap();
    let gone = dir.join("gone.bin");
    let settings = Settings {
        recent: vec![a.to_string_lossy().into_owned(), gone.to_string_lossy().into_owned(), b.to_string_lossy().into_owned()],
        opensbi: true,
        kernel: "/nowhere/Image".into(),
        ..settings_for(&dir, false)
    };
    let mut app = App::new(Launch { settings, program: None, restore: None, config: Some(dir.join("config")) }).unwrap();
    let s = lines_at(&mut app, 100, 30);
    assert!(has(&s, "Open a program...") && has(&s, "Recent"), "{s}");
    assert!(has(&s, " 1  a.bin") && has(&s, " 2  gone.bin") && has(&s, " 3  b.bin"), "{s}");
    assert!(has(&s, "Boot Image (b)"), "the kernel from the settings: {s}");
    let hint = s.lines().last().unwrap();
    assert!(has(hint, "Open recent") && has(hint, "Boot kernel"), "{hint:?}");
    // a recent program that is not there any more is said so and dropped
    press(&mut app, KeyCode::Char('2'));
    assert!(app.msg_err && app.msg.contains("gone.bin"), "{}", app.msg);
    assert_eq!(app.settings.recent.len(), 2);
    assert!(!has(&lines_at(&mut app, 100, 30), " 2  gone.bin"));
    // a click, or the digit, opens one; it goes to the front of the list
    lines_at(&mut app, 100, 30);
    click_hit(&mut app, Hit::Recent(1));
    wait(&mut app, "the program", |a| a.snap.is_some());
    assert_eq!(app.program.as_ref().unwrap().name, "b.bin");
    assert_eq!(std::path::Path::new(&app.settings.recent[0]).file_name().unwrap(), "b.bin");
    let saved = std::fs::read_to_string(dir.join("config")).unwrap();
    assert!(saved.contains("recent=") && saved.contains("b.bin"), "{saved}");
    // a bad kernel is reported, not fatal
    let mut app2 = App::new(Launch { settings: Settings { opensbi: true, kernel: "/nowhere/Image".into(), ..settings_for(&dir, false) }, ..Launch::default() }).unwrap();
    assert!(app2.snap.is_none());
    press(&mut app2, KeyCode::Char('b'));
    assert!(app2.msg_err, "{}", app2.msg);
}

#[test]
fn the_display_is_shown_smaller_or_larger_to_fit_and_says_by_how_much() {
    use pebble::tui::machine::Fb;
    let dir = tmp("display");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    app.do_action(Action::LayoutScreen);
    let frame = |w: usize, h: usize| {
        let mut pixels = Vec::new();
        for y in 0..h {
            for x in 0..w {
                pixels.extend_from_slice(&[(y * 255 / h) as u8, (x * 255 / w) as u8, 128, 255]);
            }
        }
        std::sync::Arc::new(Fb { width: w, height: h, pixels })
    };
    // a big frame is reduced (the title says so), and fills the pane's width or height
    app.snap.as_mut().unwrap().fb = Some(frame(640, 480));
    let s = lines_at(&mut app, 100, 30);
    assert!(has(&s, "Display 640x480 (1/") , "{s}");
    let buf = buffer(&mut app, 100, 30);
    assert!(find(&buf, "▀").is_some());
    // a small one is enlarged by whole times
    app.snap.as_mut().unwrap().fb = Some(frame(20, 10));
    let s = lines_at(&mut app, 100, 30);
    assert!(has(&s, "Display 20x10 (x"), "{s}");
    // one that just fits is shown as it is, with no note
    app.snap.as_mut().unwrap().fb = Some(frame(60, 40));
    let s = lines_at(&mut app, 100, 30);
    assert!(has(&s, "Display 60x40 ") && !has(&s, "Display 60x40 ("), "{s}");
    // and none of it breaks on tiny panes
    for (w, h) in [(3, 3), (10, 4), (1, 1)] {
        app.snap.as_mut().unwrap().fb = Some(frame(640, 480));
        lines_at(&mut app, w, h);
    }
}

// ------------------------------------------------------------------ power: palette, buttons, selection, splitter, breakpoints

#[test]
fn each_menu_item_has_its_own_letter_and_that_letter_picks_it() {
    use pebble::tui::app::mnemonics;
    for m in &MENUS {
        let marks = mnemonics(m);
        let letters: Vec<char> = m.items.iter().zip(&marks).filter_map(|(it, mn)| Some(it.label.chars().nth((*mn)?)?.to_ascii_lowercase())).collect();
        for (i, c) in letters.iter().enumerate() {
            assert!(!letters[..i].contains(c), "{}: two items use '{c}'", m.title);
        }
        let with_action = m.items.iter().filter(|i| i.action.is_some()).count();
        assert_eq!(letters.len(), with_action, "{}: every item can be picked", m.title);
    }
    let dir = tmp("mnemonics");
    let mut app = empty_app(&dir);
    // Edit > Clear console: 'c' is Copy's, so Clear is picked with 'l', and it is the 'l' that is underlined
    let edit = MENUS.iter().position(|m| m.title == "Edit").unwrap();
    app.console.feed(b"abc");
    app.on_key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::ALT));
    assert_eq!(app.menu.map(|m| m.menu), Some(edit));
    let buf = buffer(&mut app, 100, 30);
    let (x, y) = find(&buf, "Clear console").unwrap();
    assert!(buf[(x + 1, y)].modifier.contains(ratatui::style::Modifier::UNDERLINED), "the letter l is underlined");
    assert!(!buf[(x, y)].modifier.contains(ratatui::style::Modifier::UNDERLINED));
    press(&mut app, KeyCode::Char('l'));
    assert!(app.menu.is_none());
    assert_eq!(app.console.text(), "");
}

#[test]
fn the_command_palette_finds_commands_by_a_few_letters() {
    let dir = tmp("palette");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    app.on_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::ALT));
    assert!(matches!(app.modal, Modal::Palette(_)));
    let s = lines_at(&mut app, 100, 30);
    assert!(has(&s, "Command palette") && has(&s, "File: Open program"), "{s}");
    // letters in order, in the menu name or the item
    typed(&mut app, "mstp");
    let s = lines_at(&mut app, 100, 30);
    assert!(has(&s, "Machine: Step") && !has(&s, "File: Open"), "{s}");
    for c in "mstp".chars() {
        let _ = c;
        press(&mut app, KeyCode::Backspace);
    }
    typed(&mut app, "zzzz");
    assert!(has(&lines_at(&mut app, 100, 30), "nothing matches"));
    for _ in 0..4 {
        press(&mut app, KeyCode::Backspace);
    }
    // Enter runs the chosen command and closes the palette; "step 10" is the second step item
    typed(&mut app, "step");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.modal, Modal::None));
    wait(&mut app, "ten steps", |a| a.snap.as_ref().is_some_and(|s| s.steps == 10));
    // a command that cannot be done now is not offered
    app.do_action(Action::Palette);
    typed(&mut app, "pause");
    assert!(!has(&lines_at(&mut app, 100, 30), "Machine: Pause"));
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.modal, Modal::None));
    // a click on a row runs it
    app.do_action(Action::Palette);
    typed(&mut app, "reset");
    lines_at(&mut app, 100, 30);
    click_hit(&mut app, Hit::PaletteRow(0));
    assert!(matches!(app.modal, Modal::None));
    wait(&mut app, "the reset", |a| a.snap.as_ref().is_some_and(|s| s.steps == 0));
}

#[test]
fn the_buttons_of_a_dialog_can_be_reached_and_pressed_from_the_keyboard() {
    let dir = tmp("buttons");
    let mut app = empty_app(&dir);
    app.do_action(Action::Settings);
    let n = pebble::tui::settings::FIELDS.len();
    // Tab through every field in use, then OK, then Cancel, then round to the first field
    for _ in 0..n {
        if matches!(&app.modal, Modal::Settings(d) if d.button.is_some()) {
            break;
        }
        press(&mut app, KeyCode::Tab);
    }
    assert!(matches!(&app.modal, Modal::Settings(d) if d.button == Some(0)), "OK has the keyboard");
    let hint = lines_at(&mut app, 100, 40).lines().last().unwrap().to_string();
    assert!(has(&hint, "Press"), "{hint:?}");
    press(&mut app, KeyCode::Tab);
    assert!(matches!(&app.modal, Modal::Settings(d) if d.button == Some(1)), "Cancel");
    // typing in a field changes it; Enter on Cancel throws that away
    press(&mut app, KeyCode::Tab);
    assert!(matches!(&app.modal, Modal::Settings(d) if d.button.is_none() && d.sel == 0), "round to the first field");
    press(&mut app, KeyCode::BackTab);
    assert!(matches!(&app.modal, Modal::Settings(d) if d.button == Some(1)), "back from the first field is Cancel");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.modal, Modal::None) && app.settings.theme == "auto");
    // Enter on OK applies
    app.do_action(Action::Settings);
    press(&mut app, KeyCode::BackTab);
    press(&mut app, KeyCode::BackTab);
    assert!(matches!(&app.modal, Modal::Settings(d) if d.button == Some(0)));
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.modal, Modal::None));
    // the quit question: Enter keeps agreeing, but Tab moves it to Cancel
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    press(&mut app, KeyCode::F(2)); // q goes to the program while the console has the keyboard
    typed(&mut app, "q");
    assert!(matches!(app.modal, Modal::Confirm(_)));
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    assert!(!app.quit && matches!(app.modal, Modal::None), "Enter on Cancel cancels, it does not quit");
    typed(&mut app, "q");
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Enter);
    assert!(app.quit, "Tab twice is back on the button that agrees");
}

#[test]
fn text_dragged_over_in_the_console_is_selected_and_copied() {
    let dir = tmp("select");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    app.console.feed(b"hello world\r\nsecond line\r\n");
    lines_at(&mut app, 120, 40);
    let r = app.console_inner;
    assert!(r.width > 20, "{r:?}");
    let rows = app.console.view(r.height as usize, 0).0.len();
    let _ = rows;
    // find the row holding "hello world" in the view
    let (view, _) = app.console.view(r.height as usize, 0);
    let at = view.iter().position(|l| l.cells.iter().map(|c| c.ch).collect::<String>().starts_with("hello world")).expect("hello in the view");
    let (y0, x0) = (r.y + at as u16, r.x);
    // selections count rows from the oldest one the console keeps
    let first = app.console_view_start() + at;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x0 + 6, y0);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x0 + 3, y0 + 1);
    // ends are put in reading order whichever way the drag went
    assert_eq!(app.selection_ends(), Some(((first, 6), (first + 1, 3))));
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x0 + 3, y0 + 1);
    assert_eq!(app.selection_text(), "world\nseco");
    assert_eq!(app.clipboard.as_deref(), Some("world\nseco"));
    // dragged the other way it is the same
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x0 + 3, y0 + 1);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x0 + 6, y0);
    assert_eq!(app.selection_text(), "world\nseco");
    // it is drawn, and a click or a key clears it
    let buf = buffer(&mut app, 120, 40);
    assert!(buf[(x0 + 7, y0)].modifier.contains(ratatui::style::Modifier::REVERSED));
    assert!(!buf[(x0, y0)].modifier.contains(ratatui::style::Modifier::REVERSED));
    click_at(&mut app, x0 + 1, y0);
    assert!(app.selection.is_none());
    // a double click takes a word
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x0 + 7, y0);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), x0 + 7, y0);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), x0 + 7, y0);
    assert_eq!(app.selection_text(), "world");
    // a drag that starts outside the console selects nothing
    app.clipboard = None;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 1, 39);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), x0 + 5, y0 + 1);
    assert!(app.selection.is_none());
}

#[test]
fn the_border_between_console_and_listing_can_be_dragged() {
    let dir = tmp("splitter");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    lines_at(&mut app, 120, 40);
    let console_h = |app: &App| app.console_inner.height;
    let before = console_h(&app);
    let (bar, _) = *app.hits.iter().rev().find(|(_, h)| *h == Hit::Splitter).expect("a handle");
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), bar.x + 5, bar.y);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), bar.x + 5, bar.y + 8);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), bar.x + 5, bar.y + 8);
    lines_at(&mut app, 120, 40);
    assert!(console_h(&app) > before + 4, "{} -> {}", before, console_h(&app));
    assert!(app.split.is_some());
    // a drag can't squeeze a pane away
    let (bar, _) = *app.hits.iter().rev().find(|(_, h)| *h == Hit::Splitter).unwrap();
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), bar.x, bar.y);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), bar.x, 0);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), bar.x, 0);
    lines_at(&mut app, 120, 40);
    assert!(console_h(&app) >= 4 && app.split.unwrap() >= 15);
    // a drag in the rest of the window does not move it
    let keep = app.split;
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 5, 20);
    assert_eq!(app.split, keep);
    // a double click puts it back
    lines_at(&mut app, 120, 40);
    let (bar, _) = *app.hits.iter().rev().find(|(_, h)| *h == Hit::Splitter).unwrap();
    click_at(&mut app, bar.x, bar.y);
    click_at(&mut app, bar.x, bar.y);
    assert!(app.split.is_none());
}

#[test]
fn breakpoints_are_listed_and_run_to_cursor_stops_where_asked() {
    let dir = tmp("breaks");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    // two breakpoints from the gutter, shown in the list pane
    let s = lines_at(&mut app, 120, 40);
    assert!(has(&s, "Memory @"), "{s}");
    let rows: Vec<u64> = app.snap.as_ref().unwrap().dis.iter().filter(|r| !r.label).map(|r| r.addr).collect();
    click_hit(&mut app, Hit::DisGutter(rows[3]));
    wait(&mut app, "a breakpoint", |a| a.snap.as_ref().is_some_and(|s| s.breakpoints.len() == 1));
    lines_at(&mut app, 120, 40);
    click_hit(&mut app, Hit::DisGutter(rows[5]));
    wait(&mut app, "two breakpoints", |a| a.snap.as_ref().is_some_and(|s| s.breakpoints.len() == 2));
    app.do_action(Action::LowerBreaks);
    let s = lines_at(&mut app, 120, 40);
    assert!(has(&s, "Breakpoints (2)") && has(&s, &format!("× {:08x}", rows[3])) && has(&s, &format!("× {:08x}", rows[5])), "{s}");
    // a click on one shows it in the listing; its × removes it
    click_hit(&mut app, Hit::BreakRow(rows[5]));
    assert_eq!(app.dis_anchor, Some(rows[5]));
    click_hit(&mut app, Hit::BreakDel(rows[3]));
    wait(&mut app, "one breakpoint", |a| a.snap.as_ref().is_some_and(|s| s.breakpoints == vec![rows[5]]));
    // run to cursor: click an instruction, press u, and the machine stops there (before the breakpoint further on)
    app.do_action(Action::FollowPc);
    wait(&mut app, "the listing back at the pc", |a| a.snap.as_ref().is_some_and(|s| s.dis.iter().any(|r| r.addr == rows[2])));
    lines_at(&mut app, 120, 40);
    click_hit(&mut app, Hit::DisRow(rows[2]));
    assert_eq!(app.dis_cursor, Some(rows[2]));
    assert!(has(&lines_at(&mut app, 120, 40), "Breakpoints (1)"));
    press(&mut app, KeyCode::Char('u'));
    wait(&mut app, "the stop", |a| a.snap.as_ref().is_some_and(|s| s.state == RunState::Paused && s.pc == rows[2]));
    assert!(app.snap.as_ref().unwrap().why.starts_with("reached"), "{}", app.snap.as_ref().unwrap().why);
    // it was a one-off: continuing runs to the breakpoint, not back to the same place
    press(&mut app, KeyCode::Char('c'));
    wait(&mut app, "the breakpoint", |a| a.snap.as_ref().is_some_and(|s| s.state == RunState::Paused && s.pc == rows[5]));
    assert!(app.snap.as_ref().unwrap().why.starts_with("breakpoint"));
}

#[test]
fn a_theme_shows_while_choosing_and_cancel_puts_the_old_one_back() {
    use pebble::tui::theme::Theme;
    let dir = tmp("preview");
    let mut app = empty_app(&dir);
    screen(&mut app);
    let before = app.theme;
    app.do_action(Action::Settings);
    for _ in 0..pebble::tui::settings::FIELDS.len() {
        if matches!(&app.modal, Modal::Settings(d) if d.field() == pebble::tui::settings::Field::Theme) {
            break;
        }
        press(&mut app, KeyCode::Tab);
    }
    for (name, want) in [("light", Theme::light()), ("contrast", Theme::contrast()), ("mono", Theme::mono())] {
        while !matches!(&app.modal, Modal::Settings(d) if d.s.theme == name) {
            press(&mut app, KeyCode::Right);
        }
        screen(&mut app);
        assert_eq!(app.theme, want, "{name} is shown while choosing");
    }
    assert_eq!(app.settings.theme, "auto", "nothing is kept yet");
    press(&mut app, KeyCode::Esc);
    screen(&mut app);
    assert_eq!(app.theme, before, "cancel puts the old colours back");
    assert_eq!(app.settings.theme, "auto");
}

#[test]
fn a_custom_theme_is_read_from_a_file_and_a_bad_one_is_reported() {
    use pebble::tui::theme::Theme;
    use ratatui::style::Color;
    let dir = tmp("custom");
    let file = dir.join("theme");
    std::fs::write(&file, "base = light\nbar_lit = white on #aa2200 bold\n").unwrap();
    let settings = Settings { theme: "custom".into(), ..settings_for(&dir, false) };
    let mut app = App::new(Launch { settings, program: None, restore: None, config: Some(dir.join("config")) }).unwrap();
    screen(&mut app);
    assert_eq!(app.theme.reg, Theme::light().reg);
    assert_eq!(app.theme.bar_lit.bg, Some(Color::Rgb(0xaa, 0x22, 0)));
    assert!(!app.msg_err, "{}", app.msg);
    // the menu is lit in the new colour
    press(&mut app, KeyCode::F(10));
    let buf = buffer(&mut app, 100, 30);
    let (x, y) = find(&buf, "File").unwrap();
    assert_eq!(buf[(x, y)].bg, Color::Rgb(0xaa, 0x22, 0));
    // a file with a mistake: said once, with its line, and the dark colours are used
    std::fs::write(&file, "dim = cyan\nbar = loud\n").unwrap();
    app.do_action(Action::Settings);
    press(&mut app, KeyCode::Enter); // OK: applies, which reads the file again
    screen(&mut app);
    assert!(app.msg_err && app.msg.contains("line 2") && app.msg.contains("loud"), "{}", app.msg);
    assert_eq!(app.theme, Theme::dark());
}

/// An app whose console holds `n` numbered lines and has been drawn, so there is scrollback to select in.
fn app_with_scrollback(name: &str, n: usize) -> App {
    let dir = tmp(name);
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    lines_at(&mut app, 120, 40);
    for i in 0..n {
        app.console.feed(format!("line {i:03}\r\n").as_bytes());
    }
    lines_at(&mut app, 120, 40);
    app
}

#[test]
fn a_selection_stays_on_its_text_when_the_view_scrolls_and_dragging_past_the_edge_scrolls() {
    let mut app = app_with_scrollback("selscroll", 100);
    let r = app.console_inner;
    // select the bottom rows, then scroll back with the wheel: the selection is still on the same lines
    let bottom = r.bottom() - 1;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), r.x, bottom - 2);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), r.x + 7, bottom - 1);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), r.x + 7, bottom - 1);
    let text = app.selection_text();
    assert!(text.starts_with("line ") && text.lines().count() == 2, "{text:?}");
    mouse(&mut app, MouseEventKind::ScrollUp, r.x + 3, r.y + 3);
    assert!(app.console_scroll > 0);
    assert_eq!(app.selection_text(), text, "the wheel does not lose it");
    let buf = buffer(&mut app, 120, 40);
    let _ = buf;
    // drag from the top row up past the edge: it scrolls back and the selection grows to cover what went by
    app.console_scroll = 0;
    lines_at(&mut app, 120, 40);
    let r = app.console_inner;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), r.x, r.y + 1);
    for _ in 0..6 {
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), r.x + 2, r.y.saturating_sub(1).max(1) - 1);
    }
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), r.x + 2, 0);
    assert!(app.console_scroll >= 6, "scrolled: {}", app.console_scroll);
    let rows = app.selection_text().lines().count();
    assert!(rows > 6, "the selection covers rows that scrolled out of the pane: {rows}");
    // a drag past the bottom scrolls forward again
    let was = app.console_scroll;
    lines_at(&mut app, 120, 40);
    let r = app.console_inner;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), r.x, r.y + 2);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), r.x + 2, r.bottom() + 2);
    assert!(app.console_scroll < was);
}

#[test]
fn three_clicks_take_a_row_and_a_wrapped_line_copies_as_one() {
    let mut app = app_with_scrollback("triple", 3);
    app.console.feed(b"alpha beta gamma\r\n");
    lines_at(&mut app, 120, 40);
    let r = app.console_inner;
    let (view, _) = app.console.view(r.height as usize, 0);
    let at = view.iter().position(|l| l.text().starts_with("alpha beta")).unwrap();
    let y = r.y + at as u16;
    for _ in 0..3 {
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), r.x + 8, y);
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), r.x + 8, y);
    }
    assert_eq!(app.selection_text(), "alpha beta gamma");
    assert_eq!(app.clipboard.as_deref(), Some("alpha beta gamma"));
    // a fourth click starts over with a single click: nothing is selected
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), r.x + 8, y);
    assert!(app.selection.is_none());
    // a line the console wrapped at the pane's edge is one line of text again
    let w = r.width as usize;
    let long = "x".repeat(w) + "tail";
    app.console.feed(long.as_bytes());
    app.console.feed(b"\r\n");
    lines_at(&mut app, 120, 40);
    let r = app.console_inner;
    let (view, _) = app.console.view(r.height as usize, 0);
    let at = view.iter().position(|l| l.text().starts_with("xxxx")).unwrap();
    let start = app.console_view_start() + at;
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), r.x, r.y + at as u16);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), r.x + 3, r.y + at as u16 + 1);
    assert_eq!(app.selection_ends(), Some(((start, 0), (start + 1, 3))));
    assert_eq!(app.selection_text(), "x".repeat(w) + "tail");
}

#[test]
fn the_selection_is_copied_from_the_keyboard_or_the_edit_menu() {
    let mut app = app_with_scrollback("copysel", 5);
    let r = app.console_inner;
    app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT));
    assert!(app.msg.contains("nothing is selected"), "{}", app.msg);
    assert!(app.clipboard.is_none());
    // not offered in the menu until there is something to copy
    let edit = MENUS.iter().position(|m| m.title == "Edit").unwrap();
    assert!(!app.enabled(Action::CopySelection));
    let (view, _) = app.console.view(r.height as usize, 0);
    let at = view.iter().rposition(|l| l.text().starts_with("line 004")).unwrap();
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), r.x, r.y + at as u16);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), r.x + 7, r.y + at as u16);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), r.x + 7, r.y + at as u16);
    app.clipboard = None;
    assert!(app.enabled(Action::CopySelection) && app.palette_items("copy sel").iter().any(|i| i.label == "Copy selection"));
    app.on_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::ALT));
    assert_eq!(app.clipboard.as_deref(), Some("line 004"));
    // opening Edit with the mouse keeps the selection, and its item copies it
    app.clipboard = None;
    lines_at(&mut app, 120, 40);
    click_hit(&mut app, Hit::MenuTitle(edit));
    assert!(app.selection.is_some());
    let item = MENUS[edit].items.iter().position(|i| i.action == Some(Action::CopySelection)).unwrap();
    lines_at(&mut app, 120, 40);
    click_hit(&mut app, Hit::MenuItem(edit, item));
    assert_eq!(app.clipboard.as_deref(), Some("line 004"));
}

#[test]
fn the_right_hand_column_and_the_registers_can_be_resized_by_dragging_their_borders() {
    let dir = tmp("columns");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    lines_at(&mut app, 140, 40);
    let handle = |app: &App, h: Hit| app.hits.iter().rev().find(|(_, x)| *x == h).map(|(r, _)| *r).unwrap_or_else(|| panic!("no {h:?}"));
    let (w0, h0) = (app.right_area.width, app.right_area.height);
    let regs0 = {
        let bar = handle(&app, Hit::RegsSplitter);
        bar.y - app.right_area.y + 1
    };
    // wider: drag the left border of the column to the left
    let bar = handle(&app, Hit::ColSplitter);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), bar.x, bar.y + 3);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), bar.x - 12, bar.y + 3);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), bar.x - 12, bar.y + 3);
    lines_at(&mut app, 140, 40);
    assert!(app.right_area.width >= w0 + 11, "{} -> {}", w0, app.right_area.width);
    assert_eq!(app.right_area.height, h0);
    // never so far that a pane is lost
    let bar = handle(&app, Hit::ColSplitter);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), bar.x, bar.y + 3);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 0, bar.y + 3);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 0, bar.y + 3);
    lines_at(&mut app, 140, 40);
    assert!(app.right_area.width <= 140 - 30 && app.right_area.width >= 30);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 139, 20);
    let bar = handle(&app, Hit::ColSplitter);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), bar.x, bar.y + 3);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 139, bar.y + 3);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 139, bar.y + 3);
    lines_at(&mut app, 140, 40);
    assert_eq!(app.right_area.width, 30, "narrowest");
    // taller registers
    let bar = handle(&app, Hit::RegsSplitter);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), bar.x + 2, bar.y);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), bar.x + 2, bar.y + 6);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), bar.x + 2, bar.y + 6);
    lines_at(&mut app, 140, 40);
    let bar2 = handle(&app, Hit::RegsSplitter);
    assert!(bar2.y - app.right_area.y + 1 >= regs0 + 5, "{regs0} -> {}", bar2.y - app.right_area.y + 1);
    // a double click on either puts it back
    for h in [Hit::ColSplitter, Hit::RegsSplitter] {
        let bar = handle(&app, h);
        click_at(&mut app, bar.x + 1, bar.y + 1.min(bar.height - 1));
        click_at(&mut app, bar.x + 1, bar.y + 1.min(bar.height - 1));
    }
    assert!(app.col_w.is_none() && app.regs_h.is_none());
    lines_at(&mut app, 140, 40);
    assert_eq!((app.right_area.width, app.right_area.height), (w0, h0));
    // and the drawing copes with any size once they are set
    app.col_w = Some(70);
    app.regs_h = Some(25);
    for (w, h) in [(84, 20), (90, 12), (200, 60), (60, 10), (30, 5)] {
        lines_at(&mut app, w, h);
    }
}

fn right_click(app: &mut App, col: u16, row: u16) {
    mouse(app, MouseEventKind::Down(MouseButton::Right), col, row);
}

fn context_labels(app: &App) -> Vec<(String, bool)> {
    match &app.modal {
        Modal::Context(c) => c.items.iter().map(|(l, _, u)| (l.clone(), *u)).collect(),
        _ => panic!("no right-click menu"),
    }
}

#[test]
fn right_clicking_an_instruction_offers_what_can_be_done_with_its_address() {
    let dir = tmp("context");
    let mut app = app_with(&dir, false);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    lines_at(&mut app, 120, 40);
    let rows: Vec<u64> = app.snap.as_ref().unwrap().dis.iter().filter(|r| !r.label).map(|r| r.addr).collect();
    let spot = |app: &App, h: Hit| app.hits.iter().rev().find(|(_, x)| *x == h).map(|(r, _)| (r.x + 2, r.y)).unwrap();
    let (x, y) = spot(&app, Hit::DisRow(rows[4]));
    right_click(&mut app, x, y);
    assert_eq!(context_labels(&app), vec![("Set breakpoint".into(), true), ("Run to here".into(), true), ("Show in memory".into(), true), ("Copy address".into(), true)]);
    assert_eq!(app.dis_cursor, Some(rows[4]), "the row under the mouse is the cursor");
    // it is drawn next to the mouse, and the row is lit
    let s = lines_at(&mut app, 120, 40);
    assert!(has(&s, "Set breakpoint") && has(&s, "Copy address"), "{s}");
    // keys: Down, Down, Enter is "Show in memory"
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.modal, Modal::None));
    assert_eq!((app.mem_addr, app.focus), (rows[4] & !(app.mem_bpr as u64 - 1), Focus::Memory));
    // a click on "Set breakpoint" sets one; the next right-click offers to remove it
    lines_at(&mut app, 120, 40);
    let (x, y) = spot(&app, Hit::DisRow(rows[4]));
    right_click(&mut app, x, y);
    lines_at(&mut app, 120, 40);
    click_hit(&mut app, Hit::ContextItem(0));
    assert!(matches!(app.modal, Modal::None));
    wait(&mut app, "the breakpoint", |a| a.snap.as_ref().is_some_and(|s| s.breakpoints == vec![rows[4]]));
    lines_at(&mut app, 120, 40);
    right_click(&mut app, x, y);
    assert_eq!(context_labels(&app)[0].0, "Remove breakpoint");
    // Run to here runs there
    press(&mut app, KeyCode::Esc);
    let (x, y) = spot(&app, Hit::DisRow(rows[2]));
    right_click(&mut app, x, y);
    lines_at(&mut app, 120, 40);
    click_hit(&mut app, Hit::ContextItem(1));
    wait(&mut app, "the stop", |a| a.snap.as_ref().is_some_and(|s| s.state == RunState::Paused && s.pc == rows[2]));
    // Copy address
    lines_at(&mut app, 120, 40);
    right_click(&mut app, x, y);
    lines_at(&mut app, 120, 40);
    click_hit(&mut app, Hit::ContextItem(3));
    assert_eq!(app.clipboard.as_deref(), Some(format!("{:#x}", rows[2]).as_str()));
    // a click anywhere else only closes the menu
    right_click(&mut app, x, y);
    lines_at(&mut app, 120, 40);
    click_at(&mut app, 2, 20);
    assert!(matches!(app.modal, Modal::None));
    assert!(app.snap.as_ref().unwrap().breakpoints == vec![rows[4]], "it did not also click through");
    // a right-click on nothing opens nothing
    right_click(&mut app, 0, 0);
    assert!(matches!(app.modal, Modal::None));
}

#[test]
fn right_clicking_the_console_copies_clears_and_the_menu_stays_on_screen_and_skips_what_is_off() {
    let mut app = app_with_scrollback("context-console", 30);
    let r = app.console_inner;
    right_click(&mut app, r.x + 3, r.y + 3);
    assert_eq!(context_labels(&app), vec![("Copy selection".into(), false), ("Copy console text".into(), true), ("Clear console".into(), true)]);
    assert!(matches!(&app.modal, Modal::Context(c) if c.sel == 1), "the first thing that can be done is lit");
    // Up skips the item that cannot be used
    press(&mut app, KeyCode::Up);
    assert!(matches!(&app.modal, Modal::Context(c) if c.sel == 2));
    // clicking an item that cannot be used does nothing and keeps the menu
    lines_at(&mut app, 120, 40);
    click_hit(&mut app, Hit::ContextItem(0));
    assert!(matches!(app.modal, Modal::Context(_)));
    // with a selection it is on
    press(&mut app, KeyCode::Esc);
    mouse(&mut app, MouseEventKind::Down(MouseButton::Left), r.x, r.y);
    mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), r.x + 6, r.y);
    mouse(&mut app, MouseEventKind::Up(MouseButton::Left), r.x + 6, r.y);
    app.clipboard = None;
    right_click(&mut app, r.x + 3, r.y + 3);
    assert_eq!(context_labels(&app)[0], ("Copy selection".to_string(), true));
    press(&mut app, KeyCode::Enter);
    assert!(app.clipboard.is_some());
    // Clear console
    right_click(&mut app, r.x + 3, r.y + 3);
    lines_at(&mut app, 120, 40);
    click_hit(&mut app, Hit::ContextItem(2));
    assert_eq!(app.console.text(), "");
    // at the very corner of the screen it is drawn whole
    for (w, h) in [(120, 40), (60, 12), (30, 6)] {
        lines_at(&mut app, w, h);
        right_click(&mut app, w - 1, h - 1);
        if matches!(app.modal, Modal::Context(_)) {
            lines_at(&mut app, w, h);
            press(&mut app, KeyCode::Esc);
        }
    }
    // while the machine runs, "Run to here" is greyed
    let dir = tmp("context-running");
    let mut app = app_with(&dir, true);
    wait(&mut app, "the first frame", |a| a.snap.is_some());
    lines_at(&mut app, 120, 40);
    let (x, y) = app.hits.iter().rev().find_map(|(r, h)| matches!(h, Hit::DisRow(_)).then_some((r.x + 2, r.y))).unwrap();
    right_click(&mut app, x, y);
    assert!(!context_labels(&app)[1].1, "{:?}", context_labels(&app));
}
