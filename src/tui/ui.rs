//! Drawing. Every clickable thing is recorded in `App::hits` as it is drawn, so what the mouse
//! hits is always what is on the screen.

use super::console;
use super::app::{prv_name, App, Confirm, Focus, Hit, Layout as Lay, Lower, Message, Modal, Prompt, MENUS};
use super::input;
use super::machine::{Fb, RunState};
use super::picker::Picker;
use super::settings::{Kind, SettingsDlg, FIELDS};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};
use ratatui::Frame;

type Hits = Vec<(Rect, Hit)>;

const BAR: Style = Style::new().fg(Color::Black).bg(Color::Gray);
const BAR_LIT: Style = Style::new().fg(Color::Black).bg(Color::Cyan);
const DIM: Style = Style::new().fg(Color::DarkGray);
const REV: Style = Style::new().add_modifier(Modifier::REVERSED);
const ERR: Style = Style::new().fg(Color::Red);

fn border(focused: bool) -> Style {
    Style::new().fg(if focused { Color::Cyan } else { Color::DarkGray })
}

/// `s` cut to `w` characters, with `…` where it was cut.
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
    let [bar, main, status, hint] = Layout::vertical([Constraint::Length(1), Constraint::Min(1), Constraint::Length(1), Constraint::Length(1)]).areas(area);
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
            draw_picker(f, area, &mut p, &mut hits);
            Modal::Picker(p, ret)
        }
        Modal::Settings(d) => {
            draw_settings(f, area, &d, &mut hits);
            Modal::Settings(d)
        }
        Modal::Prompt(p) => {
            draw_prompt(f, area, &p, &mut hits);
            Modal::Prompt(p)
        }
        Modal::Message(mut m) => {
            draw_message(f, area, &mut m, &mut hits);
            Modal::Message(m)
        }
        Modal::Confirm(c) => {
            draw_confirm(f, area, &c, &mut hits);
            Modal::Confirm(c)
        }
    };
    app.hits = hits;
}

// ------------------------------------------------------------------ chrome

fn draw_menubar(f: &mut Frame, app: &App, area: Rect, hits: &mut Hits, title_x: &mut Vec<u16>) {
    f.render_widget(Paragraph::new("").style(BAR), area);
    let mut x = area.x;
    for (i, m) in MENUS.iter().enumerate() {
        let w = m.title.chars().count() as u16 + 2;
        let r = Rect::new(x, area.y, w, 1);
        let lit = app.menu.is_some_and(|s| s.menu == i);
        let base = if lit { BAR_LIT } else { BAR };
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
    let right = format!("Pebble {} ", env!("CARGO_PKG_VERSION"));
    let rw = right.chars().count() as u16;
    if area.width > x - area.x + rw + 1 {
        f.render_widget(Paragraph::new(right).style(BAR), Rect::new(area.right() - rw, area.y, rw, 1));
    }
}

fn draw_dropdown(f: &mut Frame, app: &App, area: Rect, title_x: &[u16], hits: &mut Hits) {
    let Some(ms) = app.menu else { return };
    let def = &MENUS[ms.menu];
    let label_w = def.items.iter().map(|i| i.label.chars().count()).max().unwrap_or(0);
    let key_w = def.items.iter().map(|i| i.key.chars().count()).max().unwrap_or(0);
    let inner_w = (2 + label_w + 2 + key_w + 1) as u16;
    let w = (inner_w + 2).min(area.width);
    let h = (def.items.len() as u16 + 2).min(area.height.saturating_sub(1));
    let x = title_x[ms.menu].min(area.right().saturating_sub(w));
    let r = Rect::new(x, area.y + 1, w, h);
    f.render_widget(Clear, r);
    let block = Block::bordered().style(BAR).border_style(BAR);
    let inner = block.inner(r);
    f.render_widget(block, r);
    for (i, item) in def.items.iter().enumerate() {
        let row = Rect::new(inner.x, inner.y + i as u16, inner.width, 1);
        if row.bottom() > inner.bottom() {
            break;
        }
        let Some(a) = item.action else {
            f.render_widget(Paragraph::new("─".repeat(inner.width as usize)).style(BAR), row);
            continue;
        };
        let on = app.enabled(a);
        let style = if !on {
            BAR.fg(Color::DarkGray)
        } else if ms.item == i {
            BAR_LIT
        } else {
            BAR
        };
        let mark = if app.checked(a) { '•' } else { ' ' };
        let text = format!("{mark} {:<label_w$}  {:>key_w$} ", item.label, item.key);
        f.render_widget(Paragraph::new(fit(&text, inner.width as usize)).style(style), row);
        if on {
            hits.push((row, Hit::MenuItem(ms.menu, i)));
        }
    }
}

fn state_label(s: &RunState) -> (String, Color) {
    match s {
        RunState::Paused => ("PAUSED".to_string(), Color::Yellow),
        RunState::Running => ("RUNNING".to_string(), Color::Green),
        RunState::Halted(c) => (format!("EXITED({c})"), Color::Cyan),
        RunState::Faulted => ("FAULT".to_string(), Color::Red),
    }
}

fn draw_status(f: &mut Frame, app: &App, area: Rect) {
    let Some(snap) = &app.snap else {
        let style = if app.msg_err { ERR } else { Style::new() };
        f.render_widget(Paragraph::new(format!(" {}", app.msg)).style(style), area);
        return;
    };
    let (label, color) = state_label(&snap.state);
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
        format!("{sound}{name}  {} steps ", snap.steps)
    };
    let rw = (right.chars().count() as u16).min(area.width / 2);
    let left_w = area.width.saturating_sub(rw) as usize;
    // an error, or the reason the machine faulted, stands out
    let detail_style = if app.msg_err || (app.msg.is_empty() && snap.state == RunState::Faulted) { ERR } else { Style::new() };
    let line = Line::from(vec![
        Span::styled(format!(" {label} "), Style::new().fg(Color::Black).bg(color)),
        Span::styled(format!(" {}", fit(&detail, left_w.saturating_sub(label.len() + 4))), detail_style),
    ]);
    f.render_widget(Paragraph::new(line), area);
    f.render_widget(Paragraph::new(fit(&right, rw as usize)).style(DIM), Rect::new(area.right() - rw, area.y, rw, 1));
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
        Modal::Settings(_) => (vec![("Tab", "Next field"), ("Space", "Toggle"), ("F4", "Browse"), ("Enter", "OK"), ("Esc", "Cancel")], vec![]),
        Modal::Prompt(_) => (vec![("Enter", "OK"), ("Esc", "Cancel")], vec![]),
        Modal::Message(m) if m.lines.len() > m.rows => (vec![("Up/Down", "Scroll"), ("PgUp/PgDn", "Page"), ("Esc", "Close")], vec![]),
        Modal::Message(_) => (vec![("Enter", "Close")], vec![]),
        Modal::Confirm(c) => (vec![("Y", c.yes), ("N", "Cancel")], vec![]),
        Modal::None if app.menu.is_some() => (vec![("Left/Right", "Menu"), ("Up/Down", "Item"), ("Enter", "Pick"), ("Esc", "Close")], vec![]),
        Modal::None if app.snap.is_none() => (vec![("F3", "Open a program")], ALWAYS.to_vec()),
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

fn chip_spans(c: &Chip) -> Vec<Span<'static>> {
    if c.0.is_empty() {
        return vec![Span::styled(format!(" {} ", c.1), DIM)];
    }
    vec![Span::styled(format!(" {} ", c.0), BAR), Span::styled(format!(" {} ", c.1), Style::new().fg(Color::Gray))]
}

/// The hint line: keys as little buttons. What does not fit is left out, the end of the list first.
fn draw_hint(f: &mut Frame, app: &App, area: Rect) {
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
        spans.extend(chip_spans(c));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
    if right_w > 0 {
        let rs: Vec<Span> = right_keep.iter().flat_map(chip_spans).collect();
        f.render_widget(Paragraph::new(Line::from(rs)), Rect::new(area.right() - right_w as u16, area.y, right_w as u16, 1));
    }
}

fn draw_welcome(f: &mut Frame, app: &App, area: Rect, hits: &mut Hits) {
    let r = centered(area, 60, 13);
    let block = Block::bordered().title(" Pebble ").border_style(border(true));
    let inner = block.inner(r);
    f.render_widget(block, r);
    let s = &app.settings;
    let lines = vec![
        Line::from(""),
        Line::from("A 64-bit RISC-V computer (RV64IMAC, Sv39)").centered(),
        Line::from(""),
        Line::from("No program is loaded.").centered(),
        Line::from(""),
        Line::from(""),
        Line::from(""),
        Line::styled(
            format!("RAM {}   disk {}", s.ram, if s.disk.is_empty() { "none" } else { s.disk.as_str() }),
            DIM,
        )
        .centered(),
        Line::styled("F10 menus   Settings: File > Settings   F1 keys", DIM).centered(),
    ];
    f.render_widget(Paragraph::new(lines), inner);
    let label = " Open a program... ";
    let bw = label.chars().count() as u16 + 2;
    let b = Rect::new(inner.x + inner.width.saturating_sub(bw) / 2, inner.y + 5, bw.min(inner.width), 1);
    f.render_widget(Paragraph::new(format!("[{label}]")).style(BAR_LIT), b);
    hits.push((b, Hit::OpenProgramButton));
    let _ = area;
}

// ------------------------------------------------------------------ panes

/// The debugger's right column (registers and the lower pane) needs this many columns in all.
const WIDE: u16 = 84;

fn draw_debugger(f: &mut Frame, app: &mut App, area: Rect, hits: &mut Hits) {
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
            },
        }
        return;
    }
    let (left, right) = if wide {
        let [l, r] = Layout::horizontal([Constraint::Min(30), Constraint::Length(46)]).areas(area);
        (l, Some(r))
    } else {
        (area, None)
    };
    // a booted kernel talks more than a program: it gets more of the screen
    let share = if app.booted { 65 } else { 50 };
    let [console, dis] = Layout::vertical([Constraint::Percentage(share), Constraint::Percentage(100 - share)]).areas(left);
    draw_console(f, app, console, hits);
    draw_disasm(f, app, dis, hits);
    if !wide && dis.width > 24 && dis.height > 2 {
        // say what is not there, and how to see it
        let note = " registers and memory: Alt-Z or a wider window ";
        let nw = (note.chars().count() as u16).min(dis.width - 4);
        f.render_widget(Paragraph::new(fit(note, nw as usize)).style(DIM), Rect::new(dis.right() - nw - 2, dis.bottom() - 1, nw, 1));
    }
    if let Some(right) = right {
        let regs_h = (area.height * 55 / 100).clamp(8, 20);
        let [regs, lower] = Layout::vertical([Constraint::Length(regs_h), Constraint::Min(3)]).areas(right);
        draw_regs(f, app, regs, hits);
        match app.lower {
            Lower::Memory => draw_memory(f, app, lower, hits),
            Lower::Screen => draw_screen(f, app, lower, hits, Hit::LowerPane),
            Lower::Csrs => draw_csrs(f, app, lower, hits),
        }
    }
}

fn draw_console(f: &mut Frame, app: &mut App, area: Rect, hits: &mut Hits) {
    hits.push((area, Hit::Pane(Focus::Console)));
    let focused = app.focus == Focus::Console;
    let title = match app.console.title() {
        "" => " Console ".to_string(),
        t => format!(" Console: {} ", fit(t, area.width.saturating_sub(16) as usize)),
    };
    let block = Block::bordered().title(title).border_style(border(focused));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let (w, h) = (inner.width as usize, inner.height as usize);
    // the guest's screen is as big as the pane
    app.console.resize(w, h);
    app.console_scroll = app.console_scroll.min(app.console.max_scroll());
    if app.console_scroll > 0 {
        let t = format!(" scrolled back {} rows ", app.console_scroll);
        let tw = t.chars().count() as u16;
        if area.width > tw + 4 {
            f.render_widget(Paragraph::new(t).style(Style::new().fg(Color::Yellow)), Rect::new(area.right() - tw - 1, area.y, tw, 1));
        }
    }
    let (rows, cursor) = app.console.view(h, app.console_scroll);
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
    hits.push((area, Hit::Regs));
    let Some(s) = &app.snap else { return };
    let block = Block::bordered().title(" Registers ").border_style(border(false));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.height == 0 {
        return;
    }
    let reg = |i: usize| {
        let changed = s.regs[i] != app.prev_regs[i];
        let style = if changed { Style::new().fg(Color::Yellow).add_modifier(Modifier::BOLD) } else { Style::new() };
        vec![Span::styled(format!("{:<4} ", crate::disasm::reg_name(i)), Style::new().fg(Color::Cyan)), Span::styled(format!("{:016x}", s.regs[i]), style)]
    };
    let mut lines = vec![
        Line::from(vec![Span::styled("pc   ", Style::new().fg(Color::Cyan)), Span::raw(fit(&app.symbols.describe(s.pc), inner.width.saturating_sub(5) as usize))]),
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
}

fn draw_disasm(f: &mut Frame, app: &mut App, area: Rect, hits: &mut Hits) {
    hits.push((area, Hit::Pane(Focus::Disasm)));
    let focused = app.focus == Focus::Disasm;
    let title = if app.dis_anchor.is_some() { " Disassembly (. follows pc) " } else { " Disassembly " };
    let block = Block::bordered().title(title).border_style(border(focused));
    let inner = block.inner(area);
    f.render_widget(block, area);
    app.dis_rows = inner.height as usize;
    let Some(s) = &app.snap else { return };
    let wide = s.dis.iter().any(|r| r.addr > u32::MAX as u64);
    let aw = if wide { 16 } else { 8 };
    let pc_color = if s.state == RunState::Faulted { Color::Red } else { Color::Green };
    let mut lines = Vec::new();
    for (i, r) in s.dis.iter().take(inner.height as usize).enumerate() {
        if r.label {
            lines.push(Line::styled(format!("{:w$}{}", "", r.text, w = 2 + aw + 2), Style::new().fg(Color::Yellow)));
            continue;
        }
        let at_pc = r.addr == s.pc;
        let bp = s.breakpoints.contains(&r.addr);
        let gutter = format!("{}{}", if bp { '●' } else { ' ' }, if at_pc { '▶' } else { ' ' });
        let style = if at_pc { Style::new().fg(pc_color).add_modifier(Modifier::BOLD) } else { Style::new() };
        lines.push(Line::from(vec![
            Span::styled(gutter, Style::new().fg(Color::Red)),
            Span::styled(format!("{:0aw$x}  ", r.addr), if at_pc { style } else { Style::new().fg(Color::DarkGray) }),
            Span::styled(format!("{}  {}", r.hex, r.text), style),
        ]));
        hits.push((Rect::new(inner.x, inner.y + i as u16, (2 + aw as u16).min(inner.width), 1), Hit::DisGutter(r.addr)));
    }
    f.render_widget(Paragraph::new(lines), inner);
}

fn draw_memory(f: &mut Frame, app: &mut App, area: Rect, hits: &mut Hits) {
    hits.push((area, Hit::Pane(Focus::Memory)));
    let focused = app.focus == Focus::Memory;
    let block = Block::bordered().title(format!(" Memory @ {:#x} ", app.mem_addr)).border_style(border(focused));
    let inner = block.inner(area);
    f.render_widget(block, area);
    app.mem_bpr = if inner.width as usize >= 12 + 4 * 16 { 16 } else { 8 };
    app.mem_rows = (inner.height as usize).max(1);
    let Some(s) = &app.snap else { return };
    let bpr = app.mem_bpr;
    // the snapshot may lag the requested address by a frame; draw what it actually holds
    let lines: Vec<Line> = s
        .mem
        .chunks(bpr)
        .take(inner.height as usize)
        .enumerate()
        .map(|(i, chunk)| {
            let hex: Vec<String> = chunk.iter().map(|b| format!("{b:02x}")).collect();
            let text: String = chunk.iter().map(|&b| if (0x20..0x7f).contains(&b) { b as char } else { '.' }).collect();
            let width = bpr * 3 - 1;
            Line::raw(format!("{:08x}  {:<width$}  {}", s.mem_addr as usize + i * bpr, hex.join(" "), text))
        })
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
}

fn draw_csrs(f: &mut Frame, app: &App, area: Rect, hits: &mut Hits) {
    hits.push((area, Hit::LowerPane));
    let block = Block::bordered().title(" CSRs ").border_style(border(false));
    let inner = block.inner(area);
    f.render_widget(block, area);
    let Some(s) = &app.snap else { return };
    let mut lines: Vec<Line> = s.csrs.iter().map(|(n, v)| Line::raw(format!("{n:<9} {v:016x}"))).collect();
    if !s.trap.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::styled(format!("last trap: {}", s.trap), Style::new().fg(Color::Yellow)));
    }
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inner);
}

/// Draw the framebuffer with half-block characters: each cell is two pixels, the upper one as
/// the foreground of a `▀` and the lower one as its background. A frame bigger than the pane is
/// shown at a whole-number reduction (nearest pixel), smaller ones at 1:1.
fn draw_screen(f: &mut Frame, app: &App, area: Rect, hits: &mut Hits, hit: Hit) {
    hits.push((area, hit));
    let fb: Option<&std::sync::Arc<Fb>> = app.snap.as_ref().and_then(|s| s.fb.as_ref());
    let title = match fb {
        Some(fb) => format!(" Display {}x{} ", fb.width, fb.height),
        None => " Display ".to_string(),
    };
    let block = Block::bordered().title(title).border_style(border(false));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let Some(fb) = fb else {
        let msg = "the program has not turned the display on";
        f.render_widget(Paragraph::new(msg).style(DIM).wrap(Wrap { trim: true }), inner);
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
                    Span::styled("▀", Style::new().fg(Color::Rgb(tr, tg, tb)).bg(Color::Rgb(br, bg, bb)))
                })
                .collect();
            Line::from(spans)
        })
        .collect();
    let area = Rect::new(inner.x + x0 as u16, inner.y + y0 as u16, w.min(cols) as u16, cells_h.min(inner.height as usize) as u16);
    f.render_widget(Paragraph::new(lines), area);
}

// ------------------------------------------------------------------ dialogs

/// A button; returns nothing, records its hit.
fn button(f: &mut Frame, hits: &mut Hits, r: Rect, label: &str, hit: Hit, primary: bool) {
    let style = if primary { BAR_LIT } else { BAR };
    f.render_widget(Paragraph::new(format!("[ {label} ]")).style(style), r);
    hits.push((r, hit));
}

fn begin_dialog(f: &mut Frame, area: Rect, hits: &mut Hits, r: Rect, title: &str) -> Rect {
    hits.push((area, Hit::Backdrop));
    hits.push((r, Hit::Dialog));
    f.render_widget(Clear, r);
    let block = Block::bordered().title(format!(" {title} ")).border_style(Style::new().fg(Color::Cyan));
    let inner = block.inner(r);
    f.render_widget(block, r);
    inner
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

fn draw_picker(f: &mut Frame, area: Rect, p: &mut Picker, hits: &mut Hits) {
    let w = area.width.saturating_sub(4).clamp(30, 78);
    let h = area.height.saturating_sub(2).clamp(10, 28);
    let r = centered(area, w, h);
    let inner = begin_dialog(f, area, hits, r, &p.title);
    if inner.height < 6 {
        return;
    }
    let iw = inner.width as usize;
    f.render_widget(
        Paragraph::new(Line::from(vec![Span::styled("Folder ", DIM), Span::raw(fit_end(&p.dir.to_string_lossy(), iw.saturating_sub(7)))])),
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
        let base = if e.dir { Style::new().fg(Color::Cyan).add_modifier(Modifier::BOLD) } else { Style::new() };
        let style = if n == p.sel { base.add_modifier(Modifier::REVERSED) } else { base };
        f.render_widget(Paragraph::new(text).style(style), row);
        hits.push((row, Hit::PickRow(n)));
    }
    if p.entries.is_empty() {
        f.render_widget(Paragraph::new("(empty)").style(DIM), list);
    }
    let y = inner.y + 1 + list_h;
    if !p.error.is_empty() {
        f.render_widget(Paragraph::new(fit(&p.error, iw)).style(ERR), Rect::new(inner.x, y, inner.width, 1));
    }
    f.render_widget(Paragraph::new(input_line("Name: ", &p.name, p.cursor, iw)), Rect::new(inner.x, y + 1, inner.width, 1));
    // buttons
    let by = y + 2;
    let hid = Rect::new(inner.x, by, 20.min(inner.width), 1);
    f.render_widget(Paragraph::new(format!("[{}] hidden files", if p.hidden { 'x' } else { ' ' })), hid);
    hits.push((hid, Hit::PickHidden));
    let ok = if p.purpose.allows_new() { "Choose" } else { "Open" };
    let right = inner.right();
    button(f, hits, Rect::new(right.saturating_sub(10), by, 10, 1), "Cancel", Hit::PickCancel, false);
    button(f, hits, Rect::new(right.saturating_sub(10 + 1 + ok.len() as u16 + 4), by, ok.len() as u16 + 4, 1), ok, Hit::PickOk, true);
    button(f, hits, Rect::new(right.saturating_sub(10 + 1 + ok.len() as u16 + 4 + 1 + 6), by, 6, 1), "Up", Hit::PickUp, false);
}

fn draw_settings(f: &mut Frame, area: Rect, d: &SettingsDlg, hits: &mut Hits) {
    let w = area.width.saturating_sub(4).clamp(40, 74);
    let h = (FIELDS.len() as u16 + 8).min(area.height);
    let r = centered(area, w, h);
    let inner = begin_dialog(f, area, hits, r, "Settings");
    let iw = inner.width as usize;
    let label_w = 24usize;
    // more fields than rows: scroll so that the selected one is always shown
    let visible = inner.height.saturating_sub(5) as usize;
    let first = (d.sel + 1).saturating_sub(visible.max(1));
    for (i, fld) in FIELDS.iter().enumerate().skip(first).take(visible) {
        let y = inner.y + (i - first) as u16;
        let row = Rect::new(inner.x, y, inner.width, 1);
        let on = fld.enabled(&d.s);
        let sel = d.sel == i;
        let browse_w = if fld.kind() == Kind::Path { 10 } else { 0 };
        let val_w = iw.saturating_sub(label_w + 1 + browse_w);
        let raw = d.value(*fld);
        let editing = sel && matches!(fld.kind(), Kind::Text | Kind::Path);
        let vstyle = match (on, sel) {
            (false, _) => DIM,
            (true, true) => BAR_LIT,
            (true, false) => Style::new().add_modifier(Modifier::UNDERLINED),
        };
        let lstyle = if on { Style::new() } else { DIM };
        let mut spans = vec![Span::styled(format!("{:<label_w$} ", fld.label()), lstyle)];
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
                Kind::Bool => format!("[{}] {}", if raw == "yes" { 'x' } else { ' ' }, raw),
                Kind::Choice => format!("< {raw} >"),
                _ => fit_end(&raw, val_w.saturating_sub(1)),
            };
            spans.push(Span::styled(fit(&format!("{shown:<val_w$}"), val_w), vstyle));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), row);
        hits.push((row, Hit::SetField(i)));
        if browse_w > 0 {
            let b = Rect::new(inner.right() - browse_w as u16 + 1, y, browse_w as u16 - 1, 1);
            f.render_widget(Paragraph::new("[Browse]").style(BAR), b);
            hits.push((b, Hit::SetBrowse(i)));
        }
    }
    let by = inner.bottom().saturating_sub(1);
    let hy = inner.bottom().saturating_sub(4);
    f.render_widget(Paragraph::new(d.field().help()).style(DIM).wrap(Wrap { trim: true }), Rect::new(inner.x, hy, inner.width, 2));
    if !d.error.is_empty() {
        f.render_widget(Paragraph::new(fit(&d.error, iw)).style(ERR), Rect::new(inner.x, hy + 2, inner.width, 1));
    }
    button(f, hits, Rect::new(inner.right().saturating_sub(10), by, 10, 1), "Cancel", Hit::SetCancel, false);
    button(f, hits, Rect::new(inner.right().saturating_sub(10 + 1 + 6), by, 6, 1), "OK", Hit::SetOk, true);
}

fn draw_prompt(f: &mut Frame, area: Rect, p: &Prompt, hits: &mut Hits) {
    let w = area.width.saturating_sub(4).clamp(30, 64);
    let r = centered(area, w, 9);
    let inner = begin_dialog(f, area, hits, r, &p.title);
    f.render_widget(Paragraph::new(p.label.clone()).wrap(Wrap { trim: true }), Rect::new(inner.x, inner.y, inner.width, 3));
    f.render_widget(Paragraph::new(input_line("> ", &p.text, p.cursor, inner.width as usize)), Rect::new(inner.x, inner.y + 3, inner.width, 1));
    if !p.error.is_empty() {
        f.render_widget(Paragraph::new(fit(&p.error, inner.width as usize)).style(ERR), Rect::new(inner.x, inner.y + 4, inner.width, 1));
    }
    let by = inner.bottom().saturating_sub(1);
    button(f, hits, Rect::new(inner.right().saturating_sub(10), by, 10, 1), "Cancel", Hit::PromptCancel, false);
    button(f, hits, Rect::new(inner.right().saturating_sub(10 + 1 + 6), by, 6, 1), "OK", Hit::PromptOk, true);
}

fn draw_message(f: &mut Frame, area: Rect, m: &mut Message, hits: &mut Hits) {
    let widest = m.lines.iter().map(|l| l.chars().count()).max().unwrap_or(10) as u16 + 4;
    // as tall as its text, but a long one leaves a margin and scrolls
    let h = (m.lines.len() as u16 + 4).min(area.height.saturating_sub(2).max(6)).min(area.height);
    let r = centered(area, widest.max(30).min(area.width.saturating_sub(2).max(1)), h);
    let inner = begin_dialog(f, area, hits, r, &m.title);
    m.rows = inner.height.saturating_sub(1) as usize;
    m.scroll_by(0);
    let lines: Vec<Line> = m.lines.iter().skip(m.scroll).take(m.rows).map(|l| Line::raw(l.clone())).collect();
    f.render_widget(Paragraph::new(lines), Rect::new(inner.x, inner.y, inner.width, inner.height.saturating_sub(1)));
    let by = inner.bottom().saturating_sub(1);
    if m.lines.len() > m.rows && inner.width > 24 {
        let end = (m.scroll + m.rows).min(m.lines.len());
        let more = format!("{}{} lines {}-{} of {}", if m.scroll > 0 { '↑' } else { ' ' }, if end < m.lines.len() { '↓' } else { ' ' }, m.scroll + 1, end, m.lines.len());
        f.render_widget(Paragraph::new(more).style(DIM), Rect::new(inner.x, by, inner.width.saturating_sub(8), 1));
    }
    button(f, hits, Rect::new(inner.right().saturating_sub(6), by, 6, 1), "OK", Hit::MsgOk, true);
}

fn draw_confirm(f: &mut Frame, area: Rect, c: &Confirm, hits: &mut Hits) {
    let widest = c.lines.iter().map(|l| l.chars().count()).max().unwrap_or(10) as u16 + 4;
    let r = centered(area, widest.max(34).min(area.width.saturating_sub(2).max(1)), (c.lines.len() as u16 + 4).min(area.height));
    let inner = begin_dialog(f, area, hits, r, &c.title);
    let lines: Vec<Line> = c.lines.iter().map(|l| Line::raw(l.clone())).collect();
    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), Rect::new(inner.x, inner.y, inner.width, inner.height.saturating_sub(1)));
    let by = inner.bottom().saturating_sub(1);
    let yes_w = c.yes.chars().count() as u16 + 4;
    button(f, hits, Rect::new(inner.right().saturating_sub(10), by, 10, 1), "Cancel", Hit::ConfirmNo, false);
    button(f, hits, Rect::new(inner.right().saturating_sub(10 + 1 + yes_w), by, yes_w, 1), c.yes, Hit::ConfirmYes, true);
}
