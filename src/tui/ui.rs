//! Drawing. Every clickable thing is recorded in `App::hits` as it is drawn, so what the mouse
//! hits is always what is on the screen.

use super::console;
use super::app::{mnemonics, prv_name, App, Confirm, Context, Palette, PaletteItem, Focus, Hit, Layout as Lay, Lower, Message, Modal, Prompt, MENUS};
use super::input;
use super::machine::{Fb, RunState};
use super::picker::Picker;
use super::settings::{Kind, SettingsDlg, FIELDS};
use super::theme::Theme;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Wrap};
use ratatui::Frame;

type Hits = Vec<(Rect, Hit)>;

const REV: Style = Style::new().add_modifier(Modifier::REVERSED);

/// `s` cut to `w` characters, with `…` where it was cut.
/// A count for a narrow place: `1234` stays, `1234567` is `1.2M`.
pub fn human(n: u64) -> String {
    match n {
        0..=9_999 => n.to_string(),
        10_000..=999_999 => format!("{:.1}k", n as f64 / 1e3),
        1_000_000..=999_999_999 => format!("{:.1}M", n as f64 / 1e6),
        _ => format!("{:.1}G", n as f64 / 1e9),
    }
}

fn fit(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n <= w {
        s.to_string()
    } else if w == 0 {
        String::new()
    } else {
        s.chars().take(w - 1).chain(std::iter::once('…')).collect()
    }
}

/// The end of `s`, `w` characters, with `…` at the start where it was cut.
fn fit_end(s: &str, w: usize) -> String {
    let n = s.chars().count();
    if n <= w {
        s.to_string()
    } else if w == 0 {
        String::new()
    } else {
        std::iter::once('…').chain(s.chars().skip(n - (w - 1))).collect()
    }
}

/// A pane's frame. The one that has the keyboard has a heavy border and a bold title as well as a
/// colour, so it can be told from the others on a screen with no colours. The others are rounded,
/// with a quiet title, so the focused pane is the one thing on the screen that is not.
fn pane<'a>(th: &Theme, title: impl Into<String>, focused: bool) -> Block<'a> {
    let title = title.into();
    if focused {
        Block::bordered().border_type(BorderType::Thick).border_style(th.border_focus).title(Span::styled(title, th.title_focus))
    } else {
        Block::bordered().border_type(BorderType::Rounded).border_style(th.border).title(Span::styled(title, th.dim))
    }
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let (w, h) = (w.min(area.width), h.min(area.height));
    Rect::new(area.x + (area.width - w) / 2, area.y + (area.height - h) / 2, w, h)
}

fn rect_in(r: Rect, x: u16, y: u16, w: u16) -> Rect {
    Rect::new((r.x + x).min(r.right()), r.y + y, w.min(r.width.saturating_sub(x)), 1)
}

pub fn draw(f: &mut Frame, app: &mut App) {
    let mut hits: Hits = Vec::new();
    let area = f.area();
    app.sync_theme();
    let th = app.theme;
    let [bar, main, status, hint] = Layout::vertical([Constraint::Length(1), Constraint::Min(1), Constraint::Length(1), Constraint::Length(1)]).areas(area);
    app.console_inner = Rect::default();
    let mut title_x = Vec::new();
    draw_menubar(f, app, bar, &mut hits, &mut title_x);
    if app.snap.is_none() {
        draw_welcome(f, app, main, &mut hits);
    } else {
        match app.layout {
            Lay::Debugger => draw_debugger(f, app, main, &mut hits),
            Lay::Console => draw_console(f, app, main, &mut hits),
            Lay::Screen => draw_screen(f, app, main, &mut hits, Hit::Pane(Focus::Console)),
        }
    }
    draw_status(f, app, status);
    draw_hint(f, app, hint);
    if app.menu.is_some() {
        draw_dropdown(f, app, area, &title_x, &mut hits);
    }
    let modal = std::mem::replace(&mut app.modal, Modal::None);
    app.modal = match modal {
        Modal::None => Modal::None,
        Modal::Picker(mut p, ret) => {
            draw_picker(f, &th, area, &mut p, &mut hits);
            Modal::Picker(p, ret)
        }
        Modal::Settings(d) => {
            draw_settings(f, &th, area, &d, &mut hits);
            Modal::Settings(d)
        }
        Modal::Prompt(p) => {
            draw_prompt(f, &th, area, &p, &mut hits);
            Modal::Prompt(p)
        }
        Modal::Message(mut m) => {
            draw_message(f, &th, area, &mut m, &mut hits);
            Modal::Message(m)
        }
        Modal::Confirm(c) => {
            draw_confirm(f, &th, area, &c, &mut hits);
            Modal::Confirm(c)
        }
        Modal::Context(c) => {
            draw_context(f, &th, area, &c, &mut hits);
            Modal::Context(c)
        }
        Modal::Palette(mut p) => {
            let items = app.palette_items(&p.text);
            draw_palette(f, &th, area, &mut p, &items, &mut hits);
            Modal::Palette(p)
        }
    };
    app.hits = hits;
}

// ------------------------------------------------------------------ chrome

fn draw_menubar(f: &mut Frame, app: &App, area: Rect, hits: &mut Hits, title_x: &mut Vec<u16>) {
    let th = app.theme;
    f.render_widget(Paragraph::new("").style(th.bar), area);
    let mut x = area.x;
    for (i, m) in MENUS.iter().enumerate() {
        let w = m.title.chars().count() as u16 + 2;
        let r = Rect::new(x, area.y, w, 1);
        let lit = app.menu.is_some_and(|s| s.menu == i);
        let base = if lit { th.bar_lit } else { th.bar };
        let mut chars = m.title.chars();
        let first = chars.next().map(String::from).unwrap_or_default();
        let line = Line::from(vec![
            Span::styled(" ", base),
            Span::styled(first, base.add_modifier(Modifier::UNDERLINED)),
            Span::styled(format!("{} ", chars.as_str()), base),
        ]);
        f.render_widget(Paragraph::new(line), r);
        hits.push((r, Hit::MenuTitle(i)));
        title_x.push(x);
        x += w;
    }
    // the name and version at the right: the name plain, the version quiet
    let (name, version) = ("Pebble ", format!("{} ", env!("CARGO_PKG_VERSION")));
    let rw = (name.len() + version.chars().count()) as u16;
    if area.width > x - area.x + rw + 1 {
        let line = Line::from(vec![Span::styled(name, th.bar), Span::styled(version, th.bar_off)]);
        f.render_widget(Paragraph::new(line), Rect::new(area.right() - rw, area.y, rw, 1));
    }
}

fn draw_dropdown(f: &mut Frame, app: &App, area: Rect, title_x: &[u16], hits: &mut Hits) {
    let th = app.theme;
    let Some(ms) = app.menu else { return };
    let def = &MENUS[ms.menu];
    let label_w = def.items.iter().map(|i| i.label.chars().count()).max().unwrap_or(0);
    let key_w = def.items.iter().map(|i| i.key.chars().count()).max().unwrap_or(0);
    let inner_w = (2 + label_w + 2 + key_w + 1) as u16;
    let marks = mnemonics(def);
    let w = (inner_w + 2).min(area.width);
    let h = (def.items.len() as u16 + 2).min(area.height.saturating_sub(1));
    let x = title_x[ms.menu].min(area.right().saturating_sub(w));
    let r = Rect::new(x, area.y + 1, w, h);
    f.render_widget(Clear, r);
    let block = Block::bordered().border_type(BorderType::Rounded).style(th.bar).border_style(th.bar);
    let inner = block.inner(r);
    f.render_widget(block, r);
    for (i, item) in def.items.iter().enumerate() {
        let row = Rect::new(inner.x, inner.y + i as u16, inner.width, 1);
        if row.bottom() > inner.bottom() {
            break;
        }
        let Some(a) = item.action else {
            f.render_widget(Paragraph::new("─".repeat(inner.width as usize)).style(th.bar_off), row);
            continue;
        };
        let on = app.enabled(a);
        let style = if !on {
            th.bar_off
        } else if ms.item == i {
            th.bar_lit
        } else {
            th.bar
        };
        let mark = if app.checked(a) { '•' } else { ' ' };
        // the letter that picks the item is underlined
        let cs: Vec<char> = item.label.chars().collect();
        let at = marks[i].unwrap_or(usize::MAX);
        let part = |r: std::ops::Range<usize>| cs[r.start.min(cs.len())..r.end.min(cs.len())].iter().collect::<String>();
        let mut spans = vec![Span::raw(format!("{mark} "))];
        if at < cs.len() {
            spans.push(Span::raw(part(0..at)));
            spans.push(Span::styled(part(at..at + 1), Modifier::UNDERLINED));
            spans.push(Span::raw(part(at + 1..cs.len())));
        } else {
            spans.push(Span::raw(item.label));
        }
        // the key is quieter than the name, unless the row is the lit one
        let key_style = if on && ms.item != i { Style::new().add_modifier(Modifier::DIM) } else { Style::new() };
        spans.push(Span::raw(" ".repeat(label_w - cs.len() + 2)));
        spans.push(Span::styled(format!("{:>key_w$} ", item.key), key_style));
        f.render_widget(Paragraph::new(Line::from(spans)).style(style), row);
        if on {
            hits.push((row, Hit::MenuItem(ms.menu, i)));
        }
    }
}

fn state_label(s: &RunState, th: &Theme) -> (String, Style) {
    match s {
        RunState::Paused => ("PAUSED".to_string(), th.pill[0]),
        RunState::Running => ("RUNNING".to_string(), th.pill[1]),
        RunState::Halted(c) => (format!("EXITED({c})"), th.pill[2]),
        RunState::Faulted => ("FAULT".to_string(), th.pill[3]),
    }
}

fn draw_status(f: &mut Frame, app: &App, area: Rect) {
    let th = app.theme;
    let Some(snap) = &app.snap else {
        let style = if app.msg_err { th.err } else { Style::new() };
        f.render_widget(Paragraph::new(format!(" {}", app.msg)).style(style), area);
        return;
    };
    let (label, pill) = state_label(&snap.state, &th);
    let detail = if !app.msg.is_empty() {
        app.msg.clone()
    } else if !snap.why.is_empty() {
        snap.why.clone()
    } else {
        snap.trap.clone()
    };
    let name = app.program.as_ref().map_or("", |p| p.name.as_str());
    let sound = sound_tag(app, snap);
    let right = if snap.state == RunState::Running && app.mips > 0.0 {
        format!("{sound}{name}  {:.1} MIPS ", app.mips)
    } else {
        format!("{sound}{name}  {} steps ", human(snap.steps))
    };
    let rw = (right.chars().count() as u16).min(area.width / 2);
    let left_w = area.width.saturating_sub(rw) as usize;
    // an error, or the reason the machine faulted, stands out
    let detail_style = if app.msg_err || (app.msg.is_empty() && snap.state == RunState::Faulted) { th.err } else { Style::new() };
    let line = Line::from(vec![
        Span::styled(format!(" {label} "), pill),
        Span::styled(format!(" {}", fit(&detail, left_w.saturating_sub(label.len() + 4))), detail_style),
    ]);
    f.render_widget(Paragraph::new(line), area);
    f.render_widget(Paragraph::new(fit(&right, rw as usize)).style(th.dim), Rect::new(area.right() - rw, area.y, rw, 1));
}

/// "♪ ALSA default 80%  " while the machine's sound goes somewhere (and how often it has stuttered).
fn sound_tag(app: &App, snap: &super::machine::Snapshot) -> String {
    if snap.sound.is_empty() {
        return String::new();
    }
    let vol = app.volume_now();
    let level = if vol == 0 { "muted".to_string() } else { format!("{vol}%") };
    let gaps = if snap.sound_glitches > 0 { format!(", {} gaps", snap.sound_glitches) } else { String::new() };
    format!("♪ {} {level}{gaps}  ", snap.sound)
}

/// A key and what it does. An empty key is plain text.
type Chip = (&'static str, &'static str);

/// What the keys do now, most important first (the last ones go when the screen is narrow), and
/// the few that are always worth showing at the right.
fn hints(app: &App) -> (Vec<Chip>, Vec<Chip>) {
    const ALWAYS: [Chip; 3] = [("F10", "Menu"), ("F1", "Help"), ("Ctrl-Q", "Quit")];
    let zoom = if app.zoom { "Unzoom" } else { "Zoom" };
    match &app.modal {
        Modal::Picker(..) => (vec![("Enter", "Open"), ("Tab", "Complete"), ("Alt-Up", "Parent"), ("Alt-H", "Hidden"), ("Esc", "Cancel")], vec![]),
        Modal::Settings(d) if d.button.is_some() => (vec![("Enter", "Press"), ("Tab", "Next"), ("Esc", "Cancel")], vec![]),
        Modal::Settings(_) => (vec![("Tab", "Next field"), ("Space", "Toggle"), ("F4", "Browse"), ("Enter", "OK"), ("Esc", "Cancel")], vec![]),
        Modal::Prompt(_) => (vec![("Enter", "OK"), ("Esc", "Cancel")], vec![]),
        Modal::Message(m) if m.lines.len() > m.rows => (vec![("Up/Down", "Scroll"), ("PgUp/PgDn", "Page"), ("Esc", "Close")], vec![]),
        Modal::Message(_) => (vec![("Enter", "Close")], vec![]),
        Modal::Confirm(c) => (vec![("Y", c.yes), ("N", "Cancel"), ("Tab", "Switch")], vec![]),
        Modal::Context(_) => (vec![("Enter", "Do it"), ("Up/Down", "Choose"), ("Esc", "Close")], vec![]),
        Modal::Palette(_) => (vec![("Enter", "Run"), ("Up/Down", "Choose"), ("Esc", "Close")], vec![]),
        Modal::None if app.menu.is_some() => (vec![("Left/Right", "Menu"), ("Up/Down", "Item"), ("Enter", "Pick"), ("Esc", "Close")], vec![]),
        Modal::None if app.snap.is_none() => {
            let mut v = vec![("F3", "Open a program")];
            if app.settings.boots() {
                v.push(("b", "Boot kernel"));
            }
            if !app.settings.recent.is_empty() {
                v.push(("1-9", "Open recent"));
            }
            (v, ALWAYS.to_vec())
        }
        Modal::None if app.focus == Focus::Console => {
            let mut v = vec![("", "keys go to the program"), ("F5", "Run"), ("F6", "Pause"), ("F7", "Step")];
            if app.layout == Lay::Debugger {
                v.push(("F2", "Pane"));
                v.push(("Alt-Z", zoom));
            }
            v.push(("F9", "Reset"));
            (v, ALWAYS.to_vec())
        }
        Modal::None => (
            vec![("s", "Step"), ("c", "Run"), ("p", "Pause"), ("b", "Break"), ("g", "Go to"), (".", "Follow pc"), ("f", "Lower pane"), ("z", zoom), ("Tab", "Pane")],
            ALWAYS.to_vec(),
        ),
    }
}

fn chip_width(c: &Chip) -> usize {
    if c.0.is_empty() {
        c.1.chars().count() + 2
    } else {
        c.0.chars().count() + 2 + 1 + c.1.chars().count() + 1
    }
}

fn chip_spans(c: &Chip, th: &Theme) -> Vec<Span<'static>> {
    if c.0.is_empty() {
        return vec![Span::styled(format!(" {} ", c.1), th.dim)];
    }
    vec![Span::styled(format!(" {} ", c.0), th.bar), Span::styled(format!(" {} ", c.1), th.hint_label)]
}

/// The hint line: keys as little buttons. What does not fit is left out, the end of the list first.
fn draw_hint(f: &mut Frame, app: &App, area: Rect) {
    let th = app.theme;
    let (left, right) = hints(app);
    let width = area.width as usize;
    let mut right_w = 0;
    let mut right_keep = Vec::new();
    // the always-shown keys: as many as fit, but never more than half the line
    for c in &right {
        let w = chip_width(c);
        if right_w + w <= width / 2 {
            right_w += w;
            right_keep.push(*c);
        }
    }
    let mut used = 0;
    let mut spans: Vec<Span> = Vec::new();
    for c in &left {
        let w = chip_width(c);
        if used + w + right_w > width {
            break;
        }
        used += w;
        spans.extend(chip_spans(c, &th));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
    if right_w > 0 {
        let rs: Vec<Span> = right_keep.iter().flat_map(|c| chip_spans(c, &th)).collect();
        f.render_widget(Paragraph::new(Line::from(rs)), Rect::new(area.right() - right_w as u16, area.y, right_w as u16, 1));
    }
}

/// The name in block letters, two rows tall.
const WORDMARK: [&str; 2] = ["█▀█ █▀▀ █▄▄ █▄▄ █   █▀▀", "█▀▀ ██▄ █▄█ █▄█ █▄▄ ██▄"];

fn draw_welcome(f: &mut Frame, app: &App, area: Rect, hits: &mut Hits) {
    let th = app.theme;
    let s = &app.settings;
    let boots = s.boots();
    let recent: Vec<&String> = s.recent.iter().take(9).collect();
    // the rows, from the top of the box: what they are is easiest to see in the order drawn
    let rows = |t: u16| {
        let open_y = 5 + t;
        let boot_y = open_y + 2;
        let recent_y = if boots { boot_y + 2 } else { open_y + 2 };
        let foot_y = recent_y + if recent.is_empty() { 0 } else { 1 + recent.len() as u16 + 1 };
        (open_y, boot_y, recent_y, foot_y)
    };
    // the name is drawn when there is room for it, above everything else
    let art = if area.height >= rows(2).3 + 4 { 2 } else { 0 };
    let (open_y, boot_y, recent_y, foot_y) = rows(art);
    let r = centered(area, 64, foot_y + 4);
    let block = Block::bordered().border_type(BorderType::Rounded).border_style(th.border_focus);
    let inner = block.inner(r);
    f.render_widget(block, r);
    let row = |y: u16| Rect::new(inner.x, inner.y + y, inner.width, 1);
    let ok = |y: u16| y < inner.height;
    if art > 0 {
        for (i, line) in WORDMARK.iter().enumerate() {
            if ok(1 + i as u16) {
                f.render_widget(Paragraph::new(Line::styled(*line, th.title_focus)).centered(), row(1 + i as u16));
            }
        }
    }
    if ok(1 + art) {
        f.render_widget(Paragraph::new(Line::styled("A 64-bit RISC-V computer (RV64IMAC, Sv39)", th.dim)).centered(), row(1 + art));
    }
    if ok(3 + art) {
        f.render_widget(Paragraph::new("No program is loaded.").centered(), row(3 + art));
    }
    // the buttons are as wide as the longer label, the main one lit
    let open_label = "Open a program...".to_string();
    let boot_label = boots.then(|| {
        let name = std::path::Path::new(s.kernel.trim()).file_name().map_or_else(|| s.kernel.clone(), |n| n.to_string_lossy().into_owned());
        format!("Boot {} (b)", fit(&name, 30))
    });
    let label_w = open_label.chars().count().max(boot_label.as_ref().map_or(0, |l| l.chars().count()));
    let centered_button = |f: &mut Frame, hits: &mut Hits, y: u16, label: &str, hit: Hit, style: Style| {
        if !ok(y) {
            return;
        }
        let bw = (label_w + 4) as u16;
        let b = Rect::new(inner.x + inner.width.saturating_sub(bw) / 2, inner.y + y, bw.min(inner.width), 1);
        f.render_widget(Paragraph::new(format!("  {label:^label_w$}  ")).style(style), b);
        hits.push((b, hit));
    };
    centered_button(f, hits, open_y, &open_label, Hit::OpenProgramButton, th.bar_lit);
    if let Some(label) = &boot_label {
        centered_button(f, hits, boot_y, label, Hit::BootButton, th.bar);
    }
    if !recent.is_empty() && ok(recent_y) {
        let rule = "─".repeat((inner.width as usize).saturating_sub(10));
        f.render_widget(Paragraph::new(Line::from(vec![Span::styled(" Recent ", th.dim), Span::styled(rule, th.border)])), row(recent_y));
        for (i, path) in recent.iter().enumerate() {
            let y = recent_y + 1 + i as u16;
            if !ok(y) {
                break;
            }
            let p = std::path::Path::new(path.as_str());
            let name = p.file_name().map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned());
            let dir = p.parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default();
            let room = (inner.width as usize).saturating_sub(5 + name.chars().count() + 2);
            let line = Line::from(vec![
                Span::styled(format!(" {} ", i + 1), th.accent),
                Span::raw(format!(" {name}")),
                Span::styled(format!("  {}", fit_end(&dir, room)), th.dim),
            ]);
            f.render_widget(Paragraph::new(line), row(y));
            hits.push((row(y), Hit::Recent(i)));
        }
    }
    if ok(foot_y) {
        f.render_widget(
            Paragraph::new(Line::styled(format!("RAM {}   disk {}", s.ram, if s.disk.is_empty() { "none" } else { s.disk.as_str() }), th.dim)).centered(),
            row(foot_y),
        );
    }
    if ok(foot_y + 1) {
        f.render_widget(Paragraph::new(Line::styled("F10 menus   Settings: File > Settings   F1 keys", th.dim)).centered(), row(foot_y + 1));
    }
}

// ------------------------------------------------------------------ panes

/// The debugger's right column (registers and the lower pane) needs this many columns in all.
const WIDE: u16 = 84;

fn draw_debugger(f: &mut Frame, app: &mut App, area: Rect, hits: &mut Hits) {
    let th = app.theme;
    app.debug_area = area;
    app.right_area = Rect::default();
    let wide = area.width >= WIDE;
    // zoomed: the focused pane alone. Narrow, the memory pane has no other place to be seen.
    if app.zoom || (!wide && app.focus == Focus::Memory) {
        match app.focus {
            Focus::Console => draw_console(f, app, area, hits),
            Focus::Disasm => draw_disasm(f, app, area, hits),
            Focus::Memory => match app.lower {
                Lower::Memory => draw_memory(f, app, area, hits),
                Lower::Screen => draw_screen(f, app, area, hits, Hit::LowerPane),
                Lower::Csrs => draw_csrs(f, app, area, hits),
                Lower::Breaks => draw_breaks(f, app, area, hits),
            },
        }
        return;
    }
    let (left, right) = if wide {
        let want = app.col_w.unwrap_or((area.width / 3).clamp(46, 80)).clamp(30, area.width.saturating_sub(30).max(30));
        let [l, r] = Layout::horizontal([Constraint::Min(30), Constraint::Length(want)]).areas(area);
        (l, Some(r))
    } else {
        (area, None)
    };
    // a booted kernel talks more than a program: it gets more of the screen
    let share = app.split.unwrap_or(if app.booted { 65 } else { 50 }) as u16;
    app.split_area = left;
    let [console, dis] = Layout::vertical([Constraint::Percentage(share), Constraint::Percentage(100 - share)]).areas(left);
    draw_console(f, app, console, hits);
    draw_disasm(f, app, dis, hits);
    // the border between them is a handle
    if console.height > 2 {
        hits.push((Rect::new(console.x, console.bottom() - 1, console.width, 1), Hit::Splitter));
    }
    if !wide && dis.width > 24 && dis.height > 2 {
        // say what is not there, and how to see it
        let note = " registers and memory: Alt-Z or a wider window ";
        let nw = (note.chars().count() as u16).min(dis.width - 4);
        f.render_widget(Paragraph::new(fit(note, nw as usize)).style(th.dim), Rect::new(dis.right() - nw - 2, dis.bottom() - 1, nw, 1));
    }
    if let Some(right) = right {
        app.right_area = right;
        let regs_h = app.regs_h.unwrap_or((area.height * 55 / 100).clamp(8, 20)).min(right.height.saturating_sub(4)).max(1);
        let [regs, lower] = Layout::vertical([Constraint::Length(regs_h), Constraint::Min(3)]).areas(right);
        draw_regs(f, app, regs, hits);
        match app.lower {
            Lower::Memory => draw_memory(f, app, lower, hits),
            Lower::Screen => draw_screen(f, app, lower, hits, Hit::LowerPane),
            Lower::Csrs => draw_csrs(f, app, lower, hits),
            Lower::Breaks => draw_breaks(f, app, lower, hits),
        }
        // the borders are handles: the left edge of the column, and the bottom of the registers
        if right.width > 2 {
            let edge = right.x.saturating_sub(1).max(area.x);
            hits.push((Rect::new(edge, right.y, right.x + 1 - edge, right.height), Hit::ColSplitter));
            if regs.height > 2 {
                hits.push((Rect::new(right.x + 1, regs.bottom() - 1, right.width - 1, 1), Hit::RegsSplitter));
            }
        }
    }
}

fn draw_console(f: &mut Frame, app: &mut App, area: Rect, hits: &mut Hits) {
    let th = app.theme;
    hits.push((area, Hit::Pane(Focus::Console)));
    let focused = app.focus == Focus::Console;
    let title = match app.console.title() {
        "" => " Console ".to_string(),
        t => format!(" Console: {} ", fit(t, area.width.saturating_sub(16) as usize)),
    };
    let block = pane(&th, title, focused);
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let (w, h) = (inner.width as usize, inner.height as usize);
    app.console_inner = inner;
    // the guest's screen is as big as the pane
    app.console.resize(w, h);
    app.console_scroll = app.console_scroll.min(app.console.max_scroll());
    if app.console_scroll > 0 {
        let t = format!(" scrolled back {} rows ", app.console_scroll);
        let tw = t.chars().count() as u16;
        if area.width > tw + 4 {
            f.render_widget(Paragraph::new(t).style(th.warn), Rect::new(area.right() - tw - 1, area.y, tw, 1));
        }
    }
    let (rows, cursor) = app.console.view(h, app.console_scroll);
    let start = app.console.view_start(h, app.console_scroll);
    let lines: Vec<Line> = rows
        .iter()
        .enumerate()
        .map(|(i, line)| {
            let at = cursor.filter(|&(r, _)| focused && r == i).map(|(_, c)| c);
            let mut spans: Vec<Span> = Vec::new();
            let (mut run, mut run_style) = (String::new(), Style::new());
            for (x, cell) in line.cells.iter().take(w).enumerate() {
                let mut style = cell_style(cell.attr);
                if at == Some(x) {
                    style = style.add_modifier(Modifier::REVERSED);
                }
                if app.is_selected(start + i, x) {
                    style = style.add_modifier(Modifier::REVERSED).add_modifier(Modifier::UNDERLINED);
                }
                if style != run_style && !run.is_empty() {
                    spans.push(Span::styled(std::mem::take(&mut run), run_style));
                }
                run_style = style;
                run.push(cell.ch);
            }
            if !run.is_empty() {
                spans.push(Span::styled(run, run_style));
            }
            Line::from(spans)
        })
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
}

fn cell_style(a: console::Attr) -> Style {
    let colour = |c: console::Colour| match c {
        console::Colour::Default => Color::Reset,
        console::Colour::Indexed(n) => match n {
            0 => Color::Black,
            1 => Color::Red,
            2 => Color::Green,
            3 => Color::Yellow,
            4 => Color::Blue,
            5 => Color::Magenta,
            6 => Color::Cyan,
            7 => Color::Gray,
            8 => Color::DarkGray,
            9 => Color::LightRed,
            10 => Color::LightGreen,
            11 => Color::LightYellow,
            12 => Color::LightBlue,
            13 => Color::LightMagenta,
            14 => Color::LightCyan,
            15 => Color::White,
            n => Color::Indexed(n),
        },
        console::Colour::Rgb(r, g, b) => Color::Rgb(r, g, b),
    };
    let mut m = Modifier::empty();
    for (flag, modifier) in [
        (console::BOLD, Modifier::BOLD),
        (console::DIM, Modifier::DIM),
        (console::ITALIC, Modifier::ITALIC),
        (console::UNDERLINE, Modifier::UNDERLINED),
        (console::BLINK, Modifier::SLOW_BLINK),
        (console::REVERSE, Modifier::REVERSED),
        (console::HIDDEN, Modifier::HIDDEN),
        (console::STRIKE, Modifier::CROSSED_OUT),
    ] {
        if a.flags & flag != 0 {
            m |= modifier;
        }
    }
    Style::new().fg(colour(a.fg)).bg(colour(a.bg)).add_modifier(m)
}

fn draw_regs(f: &mut Frame, app: &mut App, area: Rect, hits: &mut Hits) {
    let th = app.theme;
    hits.push((area, Hit::Regs));
    let Some(s) = &app.snap else { return };
    let block = pane(&th, " Registers ", false);
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.height == 0 {
        return;
    }
    let reg = |i: usize| {
        let style = if s.regs[i] != app.prev_regs[i] {
            th.changed
        } else if s.regs[i] == 0 {
            th.zero
        } else {
            Style::new()
        };
        // the digits that are only padding are faint, so the number in the register is what shows
        let digits = format!("{:016x}", s.regs[i]);
        let pad = digits.bytes().take(15).take_while(|&b| b == b'0').count();
        let (pad, rest) = digits.split_at(pad);
        vec![Span::styled(format!("{:<4} ", crate::disasm::reg_name(i)), th.accent), Span::styled(pad.to_string(), th.zero), Span::styled(rest.to_string(), style)]
    };
    let mut lines = vec![
        Line::from(vec![Span::styled("pc   ", th.accent), Span::raw(fit(&app.symbols.describe(s.pc), inner.width.saturating_sub(5) as usize))]),
        Line::raw(format!("mode {}  steps {}", prv_name(s.prv), s.steps)),
    ];
    let avail = (inner.height as usize).saturating_sub(lines.len());
    app.reg_scroll = app.reg_scroll.min(16usize.saturating_sub(avail));
    for r in app.reg_scroll..16 {
        let mut l = reg(r);
        l.push(Span::raw(" "));
        l.extend(reg(r + 16));
        lines.push(Line::from(l));
    }
    f.render_widget(Paragraph::new(lines), inner);
    // not all of them fit: say which way the rest is
    if avail < 16 && area.width > 14 {
        let (up, down) = (app.reg_scroll > 0, app.reg_scroll + avail < 16);
        let note = format!(" {}{} more ", if up { '▲' } else { ' ' }, if down { '▼' } else { ' ' });
        f.render_widget(Paragraph::new(note).style(th.dim), Rect::new(area.right() - 11, area.bottom() - 1, 9, 1));
    }
}

/// Is `s` a register's name?
fn is_reg(s: &str) -> bool {
    s == "fp" || (0..32).any(|i| crate::disasm::reg_name(i) == s)
}

/// Instructions that take an address as their last operand.
fn is_flow(mnemonic: &str) -> bool {
    let m = mnemonic.strip_prefix("c.").unwrap_or(mnemonic);
    matches!(m, "j" | "jal" | "call" | "tail" | "beq" | "bne" | "blt" | "bge" | "bltu" | "bgeu" | "bgt" | "ble" | "bgtu" | "bleu" | "beqz" | "bnez" | "bltz" | "bgez" | "blez" | "bgtz")
}

/// The address a branch or jump goes to, when the instruction says it as a number.
fn branch_target(text: &str) -> Option<u64> {
    let (mn, rest) = text.split_once(' ')?;
    if !is_flow(mn) {
        return None;
    }
    let last = rest.rsplit([' ', ',']).next()?;
    let n = u64::from_str_radix(last.strip_prefix("0x")?, 16).ok()?;
    (n >= 0x1000).then_some(n)
}

/// An instruction's text in colours: the mnemonic, registers, numbers, and the address a branch or jump goes to.
fn dis_spans(text: &str, th: &Theme) -> Vec<Span<'static>> {
    let (mn, rest) = text.split_once(' ').unwrap_or((text, ""));
    let flow = is_flow(mn);
    let mut spans = vec![Span::styled(mn.to_string(), th.mnemonic)];
    if rest.is_empty() {
        return spans;
    }
    spans.push(Span::raw(" "));
    let mut word = String::new();
    let mut plain = String::new();
    let end_word = |word: &mut String, plain: &mut String, spans: &mut Vec<Span<'static>>| {
        if word.is_empty() {
            return;
        }
        let style = if is_reg(word) {
            Some(th.reg)
        } else if word.starts_with(|c: char| c.is_ascii_digit()) {
            // a number: the address of a branch or jump is told from the offsets and constants
            let n = word.strip_prefix("0x").map_or_else(|| word.parse::<u64>().ok(), |h| u64::from_str_radix(h, 16).ok());
            Some(if flow && n.is_some_and(|n| n >= 0x1000) { th.target } else { th.imm })
        } else {
            None
        };
        match style {
            Some(st) => {
                if !plain.is_empty() {
                    spans.push(Span::raw(std::mem::take(plain)));
                }
                spans.push(Span::styled(std::mem::take(word), st));
            }
            None => plain.push_str(&std::mem::take(word)),
        }
    };
    for c in rest.chars() {
        if c.is_alphanumeric() || c == '_' || c == '.' {
            word.push(c);
        } else {
            end_word(&mut word, &mut plain, &mut spans);
            plain.push(c);
        }
    }
    end_word(&mut word, &mut plain, &mut spans);
    if !plain.is_empty() {
        spans.push(Span::raw(plain));
    }
    spans
}

fn draw_disasm(f: &mut Frame, app: &mut App, area: Rect, hits: &mut Hits) {
    let th = app.theme;
    hits.push((area, Hit::Pane(Focus::Disasm)));
    let focused = app.focus == Focus::Disasm;
    let title = if app.dis_anchor.is_some() { " Disassembly (. follows pc) " } else { " Disassembly " };
    let block = pane(&th, title, focused);
    let inner = block.inner(area);
    f.render_widget(block, area);
    app.dis_rows = inner.height as usize;
    let Some(s) = &app.snap else { return };
    let wide = s.dis.iter().any(|r| r.addr > u32::MAX as u64);
    let aw = if wide { 16 } else { 8 };
    let pc_style = if s.state == RunState::Faulted { th.pc_fault } else { th.pc };
    let mut lines = Vec::new();
    for (i, r) in s.dis.iter().take(inner.height as usize).enumerate() {
        if r.label {
            lines.push(Line::styled(format!("{:w$}{}", "", r.text, w = 2 + aw + 2), th.label));
            continue;
        }
        let at_pc = r.addr == s.pc;
        let cursor = app.dis_cursor == Some(r.addr) && !at_pc;
        let bp = s.breakpoints.contains(&r.addr);
        let mut spans = vec![Span::styled(if bp { "●" } else { " " }, th.bp), Span::styled(if at_pc { "▶" } else { " " }, if at_pc { pc_style } else { th.bp })];
        if at_pc {
            spans.push(Span::styled(format!("{:0aw$x}  {}  {}", r.addr, r.hex, r.text), pc_style));
        } else {
            spans.push(Span::styled(format!("{:0aw$x}  ", r.addr), th.dim));
            spans.push(Span::styled(format!("{}  ", r.hex), th.zero));
            spans.extend(dis_spans(&r.text, &th));
        }
        // where a branch or jump goes, by name when there is a symbol near it
        if let Some(name) = branch_target(&r.text).map(|t| app.symbols.describe(t)).and_then(|d| d.split_once(' ').map(|(_, n)| n.to_string())) {
            spans.push(Span::styled(format!("  {name}"), if at_pc { pc_style } else { th.dim }));
        }
        let mut line = Line::from(spans);
        if at_pc {
            // the whole row, so the pc is easy to find (the theme decides whether that is a background)
            line = line.style(pc_style);
        }
        if cursor {
            line = line.style(Style::new().add_modifier(Modifier::REVERSED));
        }
        lines.push(line);
        let gutter = (2 + aw as u16).min(inner.width);
        hits.push((Rect::new(inner.x + gutter, inner.y + i as u16, inner.width - gutter, 1), Hit::DisRow(r.addr)));
        hits.push((Rect::new(inner.x, inner.y + i as u16, gutter, 1), Hit::DisGutter(r.addr)));
    }
    f.render_widget(Paragraph::new(lines), inner);
}

fn draw_memory(f: &mut Frame, app: &mut App, area: Rect, hits: &mut Hits) {
    let th = app.theme;
    hits.push((area, Hit::Pane(Focus::Memory)));
    let focused = app.focus == Focus::Memory;
    let block = pane(&th, format!(" Memory @ {:#x} ", app.mem_addr), focused);
    let inner = block.inner(area);
    f.render_widget(block, area);
    // as many bytes to a row as fit: 12 columns of address and gaps, 4 for each byte (hex and text),
    // and an extra space between groups of 8 bytes
    app.mem_bpr = match inner.width as usize {
        w if w >= 12 + 4 * 32 + 3 => 32,
        w if w >= 12 + 4 * 16 + 1 => 16,
        _ => 8,
    };
    app.mem_rows = (inner.height as usize).max(1);
    let Some(s) = &app.snap else { return };
    let bpr = app.mem_bpr;
    // the bytes the last step changed (only when the same bytes are on show)
    let before = Some(&app.prev_mem).filter(|(a, m)| *a == s.mem_addr && m.len() == s.mem.len());
    // the snapshot may lag the requested address by a frame; draw what it actually holds
    let lines: Vec<Line> = s
        .mem
        .chunks(bpr)
        .take(inner.height as usize)
        .enumerate()
        .map(|(row, chunk)| {
            let mut spans = vec![Span::styled(format!("{:08x}  ", s.mem_addr as usize + row * bpr), th.dim)];
            for (i, &b) in chunk.iter().enumerate() {
                let changed = before.is_some_and(|(_, m)| m[row * bpr + i] != b);
                let style = if changed { th.changed } else if b == 0 { th.zero } else { Style::new() };
                spans.push(Span::styled(format!("{b:02x}"), style));
                if i + 1 < bpr {
                    spans.push(Span::raw(if (i + 1) % 8 == 0 { "  " } else { " " }));
                }
            }
            // a short last row keeps the text column where it is, with a rule in front of it
            let missing = bpr - chunk.len();
            let missing_gaps = (bpr - 1) / 8 - chunk.len().saturating_sub(1) / 8;
            spans.push(Span::raw(" ".repeat(missing * 3 + missing_gaps)));
            spans.push(Span::styled(" │ ", th.border));
            for &b in chunk {
                let printable = (0x20..0x7f).contains(&b);
                spans.push(Span::styled(if printable { (b as char).to_string() } else { ".".to_string() }, if printable { Style::new() } else { th.zero }));
            }
            Line::from(spans)
        })
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
}

/// The breakpoints, in address order: click one to see it in the listing, click its × to remove it.
fn draw_breaks(f: &mut Frame, app: &App, area: Rect, hits: &mut Hits) {
    let th = app.theme;
    hits.push((area, Hit::LowerPane));
    let n = app.snap.as_ref().map_or(0, |s| s.breakpoints.len());
    let block = pane(&th, format!(" Breakpoints ({n}) "), app.focus == Focus::Memory);
    let inner = block.inner(area);
    f.render_widget(block, area);
    let Some(s) = &app.snap else { return };
    if s.breakpoints.is_empty() {
        f.render_widget(Paragraph::new(" none: b sets one at the pc, a click on an address in the listing sets one there").style(th.dim).wrap(Wrap { trim: false }), inner);
        return;
    }
    let mut bps = s.breakpoints.clone();
    bps.sort_unstable();
    let aw = if bps.iter().any(|&a| a > u32::MAX as u64) { 16 } else { 8 };
    for (i, &a) in bps.iter().take(inner.height as usize).enumerate() {
        let row = Rect::new(inner.x, inner.y + i as u16, inner.width, 1);
        let text = format!(" × {a:0aw$x}  {}", app.symbols.describe(a));
        let style = if a == s.pc { th.pc } else { Style::new() };
        f.render_widget(Paragraph::new(fit(&text, inner.width as usize)).style(style), row);
        let del_w = 3.min(inner.width);
        hits.push((Rect::new(inner.x + del_w, row.y, inner.width - del_w, 1), Hit::BreakRow(a)));
        hits.push((Rect::new(inner.x, row.y, del_w, 1), Hit::BreakDel(a)));
    }
}

fn draw_csrs(f: &mut Frame, app: &App, area: Rect, hits: &mut Hits) {
    let th = app.theme;
    hits.push((area, Hit::LowerPane));
    let block = pane(&th, " CSRs ", app.focus == Focus::Memory);
    let inner = block.inner(area);
    f.render_widget(block, area);
    let Some(s) = &app.snap else { return };
    let mut lines: Vec<Line> = s.csrs.iter().map(|(n, v)| Line::from(vec![Span::styled(format!("{n:<9} "), th.accent), Span::raw(format!("{v:016x}"))])).collect();
    if !s.trap.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::styled(format!("last trap: {}", s.trap), th.warn));
    }
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

/// The frame's pixel at output position (`ox`, `oy`) when the frame is shown `f` times smaller (or, below 1,
/// larger): the average of the block of source pixels it stands for, sampled on a grid of at most 4 by 4.
fn sample(fb: &Fb, ox: usize, oy: usize, f: f64) -> (u8, u8, u8) {
    if f <= 1.0 {
        return fb.rgb((ox as f64 * f) as usize, (oy as f64 * f) as usize);
    }
    let range = |o: usize, limit: usize| {
        let a = ((o as f64 * f) as usize).min(limit.saturating_sub(1));
        let b = (((o + 1) as f64 * f).ceil() as usize).clamp(a + 1, limit.max(1));
        (a, b, (b - a).div_ceil(4))
    };
    let (x0, x1, sx) = range(ox, fb.width);
    let (y0, y1, sy) = range(oy, fb.height);
    let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
    let mut y = y0;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            let (pr, pg, pb) = fb.rgb(x, y);
            (r, g, b, n) = (r + pr as u32, g + pg as u32, b + pb as u32, n + 1);
            x += sx;
        }
        y += sy;
    }
    let n = n.max(1);
    ((r / n) as u8, (g / n) as u8, (b / n) as u8)
}

/// Draw the framebuffer with half-block characters: each cell is two pixels, the upper one as
/// the foreground of a `▀` and the lower one as its background. A frame bigger than the pane is
/// shown smaller, each cell the average of the pixels it stands for; a much smaller one is
/// enlarged by a whole number of times; the rest is shown 1:1.
fn draw_screen(f: &mut Frame, app: &App, area: Rect, hits: &mut Hits, hit: Hit) {
    let th = app.theme;
    hits.push((area, hit));
    let fb: Option<&std::sync::Arc<Fb>> = app.snap.as_ref().and_then(|s| s.fb.as_ref());
    let focused = hit == Hit::LowerPane && app.focus == Focus::Memory;
    let Some(fb) = fb else {
        let block = pane(&th, " Display ", focused);
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.width > 0 && inner.height > 0 {
            f.render_widget(Paragraph::new("the program has not turned the display on").style(th.dim).wrap(Wrap { trim: true }), inner);
        }
        return;
    };
    let block_for = |factor: f64| {
        let note = if factor > 1.05 { format!(" (1/{factor:.1})") } else if factor < 0.95 { format!(" (x{:.0})", 1.0 / factor) } else { String::new() };
        pane(&th, format!(" Display {}x{}{note} ", fb.width, fb.height), focused)
    };
    let inner0 = Block::bordered().inner(area);
    if inner0.width == 0 || inner0.height == 0 || fb.width == 0 || fb.height == 0 {
        let block = block_for(1.0);
        f.render_widget(block, area);
        return;
    }
    let (cols, rows) = (inner0.width as usize, inner0.height as usize * 2);
    let up = (cols / fb.width).min(rows / fb.height);
    let factor = if up >= 2 {
        1.0 / up as f64
    } else if fb.width <= cols && fb.height <= rows {
        1.0
    } else {
        (fb.width as f64 / cols as f64).max(fb.height as f64 / rows as f64)
    };
    let block = block_for(factor);
    let inner = block.inner(area);
    f.render_widget(block, area);
    let (w, h) = (((fb.width as f64 / factor) as usize).clamp(1, cols), ((fb.height as f64 / factor) as usize).clamp(1, rows));
    let cells_h = h.div_ceil(2);
    let (x0, y0) = ((cols - w) / 2, (inner.height as usize - cells_h.min(inner.height as usize)) / 2);
    let lines: Vec<Line> = (0..cells_h)
        .map(|cy| {
            let spans: Vec<Span> = (0..w)
                .map(|cx| {
                    let (tr, tg, tb) = sample(fb, cx, 2 * cy, factor);
                    let (br, bg, bb) = if 2 * cy + 1 < h { sample(fb, cx, 2 * cy + 1, factor) } else { (0, 0, 0) };
                    Span::styled("▀", Style::new().fg(Color::Rgb(tr, tg, tb)).bg(Color::Rgb(br, bg, bb)))
                })
                .collect();
            Line::from(spans)
        })
        .collect();
    let at = Rect::new(inner.x + x0 as u16, inner.y + y0 as u16, w as u16, cells_h.min(inner.height as usize) as u16);
    f.render_widget(Paragraph::new(lines), at);
}

// ------------------------------------------------------------------ dialogs

/// A button; returns nothing, records its hit.
fn button(f: &mut Frame, th: &Theme, hits: &mut Hits, r: Rect, label: &str, hit: Hit, primary: bool) {
    let style = if primary { th.bar_lit } else { th.bar };
    f.render_widget(Paragraph::new(format!("  {label}  ")).style(style), r);
    hits.push((r, hit));
}

fn begin_dialog(f: &mut Frame, th: &Theme, area: Rect, hits: &mut Hits, r: Rect, title: &str) -> Rect {
    hits.push((area, Hit::Backdrop));
    hits.push((r, Hit::Dialog));
    // what is behind a dialog is dimmed, so it is clear what has the keyboard
    f.buffer_mut().set_style(area, Style::new().add_modifier(Modifier::DIM));
    f.render_widget(Clear, r);
    let block = Block::bordered().border_type(BorderType::Rounded).title(Span::styled(format!(" {title} "), th.title_focus)).border_style(th.dialog);
    let inner = block.inner(r);
    f.render_widget(block, r);
    // a column of space at each side of the text
    Rect::new(inner.x + 1.min(inner.width / 2), inner.y, inner.width.saturating_sub(2), inner.height)
}

/// `text` after `label`, with the cursor (the character under it, or a space after the end) reversed.
fn input_line(label: &str, text: &str, cursor: usize, width: usize) -> Line<'static> {
    let room = width.saturating_sub(label.chars().count());
    let (shown, col) = input::view(text, cursor, room);
    let cs: Vec<char> = shown.chars().collect();
    let before: String = cs.iter().take(col).collect();
    let at = cs.get(col).copied().unwrap_or(' ').to_string();
    let after: String = cs.iter().skip(col + 1).collect();
    Line::from(vec![Span::raw(label.to_string()), Span::raw(before), Span::styled(at, REV), Span::raw(after)])
}

fn draw_picker(f: &mut Frame, th: &Theme, area: Rect, p: &mut Picker, hits: &mut Hits) {
    let w = area.width.saturating_sub(4).clamp(30, 78);
    let h = area.height.saturating_sub(2).clamp(10, 28);
    let r = centered(area, w, h);
    let inner = begin_dialog(f, th, area, hits, r, &p.title);
    if inner.height < 6 {
        return;
    }
    let iw = inner.width as usize;
    f.render_widget(
        Paragraph::new(Line::from(vec![Span::styled("Folder ", th.dim), Span::raw(fit_end(&p.dir.to_string_lossy(), iw.saturating_sub(7)))])),
        rect_in(inner, 0, 0, inner.width),
    );
    let list_h = inner.height - 4;
    let list = Rect::new(inner.x, inner.y + 1, inner.width, list_h);
    p.rows = list_h as usize;
    // keep the selection in view
    p.select(p.sel);
    let name_w = iw.saturating_sub(11);
    for (n, e) in p.entries.iter().enumerate().skip(p.scroll).take(list_h as usize) {
        let y = (n - p.scroll) as u16;
        let row = Rect::new(list.x, list.y + y, list.width, 1);
        let shown = if e.dir { format!("{}/", e.name) } else { e.name.clone() };
        let size = if e.dir { String::new() } else { crate::util::format_bytes(e.size) };
        let text = format!("{:<name_w$} {:>9}", fit(&shown, name_w), size);
        let base = if e.dir { th.accent.add_modifier(Modifier::BOLD) } else { Style::new() };
        let style = if n == p.sel { th.bar_lit } else { base };
        f.render_widget(Paragraph::new(text).style(style), row);
        hits.push((row, Hit::PickRow(n)));
    }
    if p.entries.is_empty() {
        f.render_widget(Paragraph::new("(empty)").style(th.dim), list);
    }
    let y = inner.y + 1 + list_h;
    if !p.error.is_empty() {
        f.render_widget(Paragraph::new(fit(&p.error, iw)).style(th.err), Rect::new(inner.x, y, inner.width, 1));
    }
    f.render_widget(Paragraph::new(input_line("Name: ", &p.name, p.cursor, iw)), Rect::new(inner.x, y + 1, inner.width, 1));
    // buttons
    let by = y + 2;
    let hid = Rect::new(inner.x, by, 20.min(inner.width), 1);
    f.render_widget(Paragraph::new(format!("[{}] hidden files", if p.hidden { 'x' } else { ' ' })), hid);
    hits.push((hid, Hit::PickHidden));
    let ok = if p.purpose.allows_new() { "Choose" } else { "Open" };
    let right = inner.right();
    button(f, th, hits, Rect::new(right.saturating_sub(10), by, 10, 1), "Cancel", Hit::PickCancel, false);
    button(f, th, hits, Rect::new(right.saturating_sub(10 + 1 + ok.len() as u16 + 4), by, ok.len() as u16 + 4, 1), ok, Hit::PickOk, true);
    button(f, th, hits, Rect::new(right.saturating_sub(10 + 1 + ok.len() as u16 + 4 + 1 + 6), by, 6, 1), "Up", Hit::PickUp, false);
}

/// A line of the settings dialog: a heading, or a field (its place in `FIELDS`).
enum SetRow {
    Head(&'static str),
    /// A blank line between groups.
    Gap,
    Field(usize),
}

fn draw_settings(f: &mut Frame, th: &Theme, area: Rect, d: &SettingsDlg, hits: &mut Hits) {
    let rows: Vec<SetRow> = FIELDS
        .iter()
        .enumerate()
        .flat_map(|(i, fld)| {
            let head = (i == 0 || FIELDS[i - 1].group() != fld.group()).then(|| SetRow::Head(fld.group()));
            let gap = (i > 0 && head.is_some()).then_some(SetRow::Gap);
            gap.into_iter().chain(head).chain(std::iter::once(SetRow::Field(i)))
        })
        .collect();
    let w = area.width.saturating_sub(4).clamp(40, 74);
    let h = (rows.len() as u16 + 8).min(area.height);
    let r = centered(area, w, h);
    let inner = begin_dialog(f, th, area, hits, r, "Settings");
    let iw = inner.width as usize;
    let label_w = 24usize;
    // more lines than rows: scroll so that the selected field is always shown, with its heading if it is the first of its group
    let visible = inner.height.saturating_sub(5) as usize;
    let sel_row = rows.iter().position(|r| matches!(r, SetRow::Field(i) if *i == d.sel)).unwrap_or(0);
    let mut first = (sel_row + 1).saturating_sub(visible.max(1));
    if first > 0 && first == sel_row && matches!(rows[first - 1], SetRow::Head(_)) {
        first -= 1;
    }
    // no blank line at the top of the list
    if first < sel_row && matches!(rows[first], SetRow::Gap) {
        first += 1;
    }
    for (n, row_def) in rows.iter().enumerate().skip(first).take(visible) {
        let y = inner.y + (n - first) as u16;
        let row = Rect::new(inner.x, y, inner.width, 1);
        let i = match row_def {
            SetRow::Head(name) => {
                let fill = iw.saturating_sub(name.chars().count() + 4);
                let line = Line::from(vec![Span::styled("── ", th.border), Span::styled(*name, th.accent), Span::styled(format!(" {}", "─".repeat(fill)), th.border)]);
                f.render_widget(Paragraph::new(line), row);
                continue;
            }
            SetRow::Gap => continue,
            SetRow::Field(i) => *i,
        };
        let fld = FIELDS[i];
        let on = fld.enabled(&d.s);
        let sel = d.sel == i;
        let browse_w = if fld.kind() == Kind::Path { 10 } else { 0 };
        let val_w = iw.saturating_sub(label_w + 1 + browse_w);
        let raw = d.value(fld);
        let editing = sel && matches!(fld.kind(), Kind::Text | Kind::Path);
        let vstyle = match (on, sel) {
            (false, _) => th.dim,
            (true, true) => th.bar_lit,
            (true, false) => Style::new().add_modifier(Modifier::UNDERLINED),
        };
        let lstyle = match (on, sel) {
            (false, _) => th.dim,
            (true, true) => th.accent.add_modifier(Modifier::BOLD),
            (true, false) => Style::new(),
        };
        // a mark after the name says that changing it restarts the machine
        let mut spans = vec![Span::styled(format!("{:<22}", fld.label()), lstyle), Span::styled(if fld.restarts() { "↻ " } else { "  " }, th.dim)];
        if editing {
            // the text with the cursor in it, as much of it as the field is wide
            let (v, col) = input::view(&raw, d.cursor, val_w.max(1));
            let cs: Vec<char> = v.chars().collect();
            let before: String = cs.iter().take(col).collect();
            let at = cs.get(col).copied().unwrap_or(' ').to_string();
            let after: String = cs.iter().skip(col + 1).collect();
            let pad = " ".repeat(val_w.saturating_sub(cs.len().max(col + 1)));
            spans.push(Span::styled(before, vstyle));
            spans.push(Span::styled(at, vstyle.add_modifier(Modifier::REVERSED)));
            spans.push(Span::styled(format!("{after}{pad}"), vstyle));
        } else {
            let shown = match fld.kind() {
                Kind::Bool => format!("[{}]", if raw == "yes" { 'x' } else { ' ' }),
                Kind::Choice => format!("< {raw} >"),
                _ => fit_end(&raw, val_w.saturating_sub(1)),
            };
            spans.push(Span::styled(fit(&format!("{shown:<val_w$}"), val_w), vstyle));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), row);
        if on {
            hits.push((row, Hit::SetField(i)));
        }
        if browse_w > 0 {
            let b = Rect::new(inner.right() - browse_w as u16 + 1, y, browse_w as u16 - 1, 1);
            f.render_widget(Paragraph::new(" Browse ").style(if on { th.bar } else { th.dim }), b);
            if on {
                hits.push((b, Hit::SetBrowse(i)));
            }
        }
    }
    let by = inner.bottom().saturating_sub(1);
    let hy = inner.bottom().saturating_sub(4);
    f.render_widget(Paragraph::new(d.field().help()).style(th.dim).wrap(Wrap { trim: true }), Rect::new(inner.x, hy, inner.width, 2));
    if !d.error.is_empty() {
        f.render_widget(Paragraph::new(fit(&d.error, iw)).style(th.err), Rect::new(inner.x, hy + 2, inner.width, 1));
    } else if iw > 40 {
        f.render_widget(Paragraph::new("↻ restarts the machine").style(th.dim), Rect::new(inner.x, by, 24, 1));
    }
    // the button with the keyboard is lit; with a field selected, OK is the one Enter presses
    let lit = d.button.unwrap_or(0);
    button(f, th, hits, Rect::new(inner.right().saturating_sub(10), by, 10, 1), "Cancel", Hit::SetCancel, lit == 1);
    button(f, th, hits, Rect::new(inner.right().saturating_sub(10 + 1 + 6), by, 6, 1), "OK", Hit::SetOk, lit == 0);
}

fn draw_prompt(f: &mut Frame, th: &Theme, area: Rect, p: &Prompt, hits: &mut Hits) {
    let w = area.width.saturating_sub(4).clamp(30, 64);
    let r = centered(area, w, 9);
    let inner = begin_dialog(f, th, area, hits, r, &p.title);
    f.render_widget(Paragraph::new(p.label.clone()).wrap(Wrap { trim: true }), Rect::new(inner.x, inner.y, inner.width, 3));
    f.render_widget(Paragraph::new(input_line("> ", &p.text, p.cursor, inner.width as usize)), Rect::new(inner.x, inner.y + 3, inner.width, 1));
    if !p.error.is_empty() {
        f.render_widget(Paragraph::new(fit(&p.error, inner.width as usize)).style(th.err), Rect::new(inner.x, inner.y + 4, inner.width, 1));
    }
    let by = inner.bottom().saturating_sub(1);
    button(f, th, hits, Rect::new(inner.right().saturating_sub(10), by, 10, 1), "Cancel", Hit::PromptCancel, false);
    button(f, th, hits, Rect::new(inner.right().saturating_sub(10 + 1 + 6), by, 6, 1), "OK", Hit::PromptOk, true);
}

fn draw_message(f: &mut Frame, th: &Theme, area: Rect, m: &mut Message, hits: &mut Hits) {
    let widest = m.lines.iter().map(|l| l.chars().count()).max().unwrap_or(10) as u16 + 4;
    // as tall as its text, but a long one leaves a margin and scrolls
    let h = (m.lines.len() as u16 + 4).min(area.height.saturating_sub(2).max(6)).min(area.height);
    let r = centered(area, widest.max(30).min(area.width.saturating_sub(2).max(1)), h);
    let inner = begin_dialog(f, th, area, hits, r, &m.title);
    m.rows = inner.height.saturating_sub(1) as usize;
    m.scroll_by(0);
    let lines: Vec<Line> = m.lines.iter().skip(m.scroll).take(m.rows).map(|l| Line::raw(l.clone())).collect();
    f.render_widget(Paragraph::new(lines), Rect::new(inner.x, inner.y, inner.width, inner.height.saturating_sub(1)));
    let by = inner.bottom().saturating_sub(1);
    if m.lines.len() > m.rows && inner.width > 24 {
        let end = (m.scroll + m.rows).min(m.lines.len());
        let more = format!("{}{} lines {}-{} of {}", if m.scroll > 0 { '↑' } else { ' ' }, if end < m.lines.len() { '↓' } else { ' ' }, m.scroll + 1, end, m.lines.len());
        f.render_widget(Paragraph::new(more).style(th.dim), Rect::new(inner.x, by, inner.width.saturating_sub(8), 1));
    }
    button(f, th, hits, Rect::new(inner.right().saturating_sub(6), by, 6, 1), "OK", Hit::MsgOk, true);
}

/// The right-click menu: next to where the mouse was, moved in if it would run off the screen.
fn draw_context(f: &mut Frame, th: &Theme, area: Rect, c: &Context, hits: &mut Hits) {
    let label_w = c.items.iter().map(|i| i.0.chars().count()).max().unwrap_or(0);
    let w = ((label_w + 4) as u16 + 2).min(area.width);
    let h = (c.items.len() as u16 + 2).min(area.height);
    let r = Rect::new(c.x.min(area.right().saturating_sub(w)).max(area.x), c.y.min(area.bottom().saturating_sub(h)).max(area.y), w, h);
    f.render_widget(Clear, r);
    let block = Block::bordered().border_type(BorderType::Rounded).style(th.bar).border_style(th.bar);
    let inner = block.inner(r);
    f.render_widget(block, r);
    for (i, (label, _, usable)) in c.items.iter().enumerate() {
        let row = Rect::new(inner.x, inner.y + i as u16, inner.width, 1);
        if row.bottom() > inner.bottom() {
            break;
        }
        let style = if !usable {
            th.bar_off
        } else if i == c.sel {
            th.bar_lit
        } else {
            th.bar
        };
        f.render_widget(Paragraph::new(fit(&format!("  {label} "), inner.width as usize)).style(style), row);
        hits.push((row, Hit::ContextItem(i)));
    }
}

fn draw_palette(f: &mut Frame, th: &Theme, area: Rect, p: &mut Palette, items: &[PaletteItem], hits: &mut Hits) {
    let w = area.width.saturating_sub(4).clamp(30, 64);
    let h = 14u16.min(area.height);
    let mut r = centered(area, w, h);
    r.y = (area.y + 2).min(area.bottom().saturating_sub(r.height));
    let inner = begin_dialog(f, th, area, hits, r, "Command palette");
    if inner.height < 2 || inner.width < 8 {
        return;
    }
    let iw = inner.width as usize;
    f.render_widget(Paragraph::new(input_line("> ", &p.text, p.cursor, iw)), Rect::new(inner.x, inner.y, inner.width, 1));
    let rows = inner.height as usize - 1;
    p.rows = rows;
    p.sel = p.sel.min(items.len().saturating_sub(1));
    if p.sel < p.scroll {
        p.scroll = p.sel;
    } else if p.sel >= p.scroll + rows {
        p.scroll = p.sel + 1 - rows;
    }
    if items.is_empty() {
        f.render_widget(Paragraph::new(" nothing matches").style(th.dim), Rect::new(inner.x, inner.y + 1, inner.width, 1));
    }
    let menu_w = items.iter().map(|i| i.menu.chars().count()).max().unwrap_or(0);
    for (n, it) in items.iter().enumerate().skip(p.scroll).take(rows) {
        let row = Rect::new(inner.x, inner.y + 1 + (n - p.scroll) as u16, inner.width, 1);
        // the menu names are right-aligned, so the colons and the commands line up
        let name = format!(" {:>menu_w$}: {}", it.menu, it.label);
        let key_w = it.key.chars().count();
        let left = fit(&name, iw.saturating_sub(key_w + 2));
        let pad = " ".repeat(iw.saturating_sub(left.chars().count() + key_w + 1));
        let style = if n == p.sel { th.bar_lit } else { Style::new() };
        let key_style = if n == p.sel { th.bar_lit } else { th.dim };
        // "File: Open program": the menu part is quiet, so the command is what you read
        let menu_len = (1 + menu_w + 2).min(left.chars().count());
        let menu_part: String = left.chars().take(menu_len).collect();
        let rest: String = left.chars().skip(menu_len).collect();
        let menu_style = if n == p.sel { style } else { th.dim };
        f.render_widget(
            Paragraph::new(Line::from(vec![Span::styled(menu_part, menu_style), Span::styled(format!("{rest}{pad}"), style), Span::styled(format!("{} ", it.key), key_style)])),
            row,
        );
        hits.push((row, Hit::PaletteRow(n)));
    }
}

fn draw_confirm(f: &mut Frame, th: &Theme, area: Rect, c: &Confirm, hits: &mut Hits) {
    let widest = c.lines.iter().map(|l| l.chars().count()).max().unwrap_or(10) as u16 + 4;
    let r = centered(area, widest.max(34).min(area.width.saturating_sub(2).max(1)), (c.lines.len() as u16 + 4).min(area.height));
    let inner = begin_dialog(f, th, area, hits, r, &c.title);
    let lines: Vec<Line> = c.lines.iter().map(|l| Line::raw(l.clone())).collect();
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), Rect::new(inner.x, inner.y, inner.width, inner.height.saturating_sub(1)));
    let by = inner.bottom().saturating_sub(1);
    let yes_w = c.yes.chars().count() as u16 + 4;
    button(f, th, hits, Rect::new(inner.right().saturating_sub(10), by, 10, 1), "Cancel", Hit::ConfirmNo, !c.yes_focused);
    button(f, th, hits, Rect::new(inner.right().saturating_sub(10 + 1 + yes_w), by, yes_w, 1), c.yes, Hit::ConfirmYes, c.yes_focused);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fb(width: usize, height: usize, f: impl Fn(usize, usize) -> (u8, u8, u8)) -> Fb {
        let mut pixels = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let (r, g, b) = f(x, y);
                pixels.extend_from_slice(&[b, g, r, 255]);
            }
        }
        Fb { width, height, pixels }
    }

    #[test]
    fn a_reduced_pixel_is_the_average_of_the_block_it_stands_for() {
        // a black and white checkerboard shown at half size is grey, not black or white
        let board = fb(8, 8, |x, y| if (x + y) % 2 == 0 { (255, 255, 255) } else { (0, 0, 0) });
        let (r, g, b) = sample(&board, 1, 1, 2.0);
        assert!((120..=135).contains(&r) && r == g && g == b, "{r} {g} {b}");
        // a flat colour stays that colour at any reduction, even a fractional one
        let flat = fb(10, 7, |_, _| (10, 20, 30));
        for f in [1.0, 1.5, 2.0, 3.3, 7.0] {
            assert_eq!(sample(&flat, 0, 0, f), (10, 20, 30), "{f}");
            assert_eq!(sample(&flat, 1, 0, f), (10, 20, 30), "{f}");
        }
        // enlarged (below 1), a pixel is the source pixel it falls in
        let two = fb(2, 1, |x, _| if x == 0 { (200, 0, 0) } else { (0, 200, 0) });
        assert_eq!(sample(&two, 0, 0, 0.5), (200, 0, 0));
        assert_eq!(sample(&two, 1, 0, 0.5), (200, 0, 0));
        assert_eq!(sample(&two, 2, 0, 0.5), (0, 200, 0));
        // the last output pixel of a reduction stays inside the frame
        let _ = sample(&board, 100, 100, 3.0);
    }

    #[test]
    fn counts_are_shortened() {
        assert_eq!(human(0), "0");
        assert_eq!(human(9_999), "9999");
        assert_eq!(human(12_345), "12.3k");
        assert_eq!(human(1_234_567), "1.2M");
        assert_eq!(human(3_200_000_000), "3.2G");
        assert_eq!(human(u64::MAX).chars().last(), Some('G'));
    }

    #[test]
    fn a_branch_says_where_it_goes_only_when_the_address_is_a_number() {
        assert_eq!(branch_target("beq t1, zero, 0x80000020"), Some(0x8000_0020));
        assert_eq!(branch_target("jal ra, 0x80000100"), Some(0x8000_0100));
        assert_eq!(branch_target("j 0x80000008"), Some(0x8000_0008));
        assert_eq!(branch_target("jalr ra, 8(t0)"), None, "a register and an offset, not an address");
        assert_eq!(branch_target("addi sp, sp, 0x10000"), None, "not a branch");
        assert_eq!(branch_target("beq a0, a1, 0x10"), None, "an offset, not an address");
        assert_eq!(branch_target("ret"), None);
    }

    #[test]
    fn instruction_text_is_split_into_what_it_is() {
        let th = Theme::dark();
        let parts = |t: &str| dis_spans(t, &th).into_iter().map(|s| (s.content.to_string(), s.style)).collect::<Vec<_>>();
        let p = parts("beq t1, zero, 0x80000010");
        assert_eq!(p[0], ("beq".to_string(), th.mnemonic));
        assert!(p.contains(&("t1".to_string(), th.reg)) && p.contains(&("zero".to_string(), th.reg)));
        assert!(p.contains(&("0x80000010".to_string(), th.target)));
        let p = parts("addi sp, sp, -16");
        assert!(p.contains(&("16".to_string(), th.imm)));
        let p = parts("sd ra, 8(sp)");
        assert!(p.contains(&("8".to_string(), th.imm)) && p.contains(&("sp".to_string(), th.reg)));
        assert_eq!(parts("ret").len(), 1);
        let whole: String = dis_spans(".short 0x0000", &th).iter().map(|s| s.content.to_string()).collect();
        assert_eq!(whole, ".short 0x0000", "nothing is lost in the split");
        for t in ["jal ra, 0x80000100 <main+8>", "c.addi4spn a0, sp, 16", "lw a5, 0(a4)", ""] {
            let whole: String = dis_spans(t, &th).iter().map(|s| s.content.to_string()).collect();
            assert_eq!(whole, t);
        }
    }
}
