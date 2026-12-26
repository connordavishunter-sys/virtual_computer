//! Drawing. Every clickable thing is recorded in `App::hits` as it is drawn, so what the mouse
//! hits is always what is on the screen.

use super::app::{prv_name, App, Focus, Hit, Layout as Lay, Lower, Message, Modal, Prompt, MENUS};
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
        Modal::Message(m) => {
            draw_message(f, area, &m, &mut hits);
            Modal::Message(m)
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
        f.render_widget(Paragraph::new(format!(" {}", app.msg)), area);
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
    let line = Line::from(vec![
        Span::styled(format!(" {label} "), Style::new().fg(Color::Black).bg(color)),
        Span::raw(format!(" {}", fit(&detail, left_w.saturating_sub(label.len() + 4)))),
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

fn draw_hint(f: &mut Frame, app: &App, area: Rect) {
    let text = match &app.modal {
        Modal::Picker(..) => " Enter open  Tab complete  Alt-Up parent  Alt-H hidden files  Esc cancel  (or use the mouse)",
        Modal::Settings(_) => " Tab/Up/Down field  Space toggle  F4 browse  Enter OK  Esc cancel",
        Modal::Prompt(_) => " Enter OK  Esc cancel",
        Modal::Message(_) => " Enter or Esc closes",
        Modal::None if app.menu.is_some() => " Left/Right menu  Up/Down item  Enter pick  Esc close",
        Modal::None if app.snap.is_none() => " F3 open a program  F10 menu  F1 keys  Ctrl-Q quit",
        Modal::None if app.focus == Focus::Console => " CONSOLE: keys go to the program   F2 next pane  F5 run  F6 pause  F7 step  F9 reset  F10 menu  Ctrl-Q quit",
        Modal::None => " s step  c run  p pause  b break  g go to  . follow pc  f lower pane  Tab next pane  F10 menu  q quit",
    };
    f.render_widget(Paragraph::new(text).style(DIM), area);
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

fn draw_debugger(f: &mut Frame, app: &mut App, area: Rect, hits: &mut Hits) {
    let wide = area.width >= 84;
    let (left, right) = if wide {
        let [l, r] = Layout::horizontal([Constraint::Min(30), Constraint::Length(46)]).areas(area);
        (l, Some(r))
    } else {
        (area, None)
    };
    let [console, dis] = Layout::vertical([Constraint::Percentage(50), Constraint::Percentage(50)]).areas(left);
    draw_console(f, app, console, hits);
    draw_disasm(f, app, dis, hits);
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
    let block = Block::bordered().title(" Console ").border_style(border(focused));
    let inner = block.inner(area);
    f.render_widget(block, area);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let (w, h) = (inner.width as usize, inner.height as usize);
    app.console_scroll = app.console_scroll.min(app.console.rows_at(w).saturating_sub(h));
    if app.console_scroll > 0 {
        let t = format!(" scrolled back {} rows ", app.console_scroll);
        let tw = t.chars().count() as u16;
        if area.width > tw + 4 {
            f.render_widget(Paragraph::new(t).style(Style::new().fg(Color::Yellow)), Rect::new(area.right() - tw - 1, area.y, tw, 1));
        }
    }
    let (rows, cursor) = app.console.view(w, h, app.console_scroll);
    let lines: Vec<Line> = rows
        .iter()
        .enumerate()
        .map(|(i, s)| match cursor {
            Some((cr, cc)) if focused && i == cr => {
                let chars: Vec<char> = s.chars().collect();
                let before: String = chars.iter().take(cc).collect();
                let at = chars.get(cc).copied().unwrap_or(' ');
                let after: String = chars.iter().skip(cc + 1).collect();
                Line::from(vec![Span::raw(before), Span::styled(at.to_string(), REV), Span::raw(after)])
            }
            _ => Line::raw(s.clone()),
        })
        .collect();
    f.render_widget(Paragraph::new(lines), inner);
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

fn input_line(label: &str, text: &str, width: usize) -> Line<'static> {
    let room = width.saturating_sub(label.chars().count() + 1);
    Line::from(vec![Span::raw(label.to_string()), Span::raw(fit_end(text, room)), Span::styled(" ", REV)])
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
    f.render_widget(Paragraph::new(input_line("Name: ", &p.name, iw)), Rect::new(inner.x, y + 1, inner.width, 1));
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
        let shown = match fld.kind() {
            Kind::Bool => format!("[{}] {}", if raw == "yes" { 'x' } else { ' ' }, raw),
            Kind::Choice => format!("< {raw} >"),
            _ => fit_end(&raw, val_w.saturating_sub(1)),
        };
        let cursor = sel && matches!(fld.kind(), Kind::Text | Kind::Path);
        let vstyle = match (on, sel) {
            (false, _) => DIM,
            (true, true) => BAR_LIT,
            (true, false) => Style::new().add_modifier(Modifier::UNDERLINED),
        };
        let lstyle = if on { Style::new() } else { DIM };
        let value = format!("{:<val_w$}", format!("{shown}{}", if cursor { "_" } else { "" }));
        f.render_widget(
            Paragraph::new(Line::from(vec![Span::styled(format!("{:<label_w$} ", fld.label()), lstyle), Span::styled(fit(&value, val_w), vstyle)])),
            row,
        );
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
    f.render_widget(Paragraph::new(input_line("> ", &p.text, inner.width as usize)), Rect::new(inner.x, inner.y + 3, inner.width, 1));
    if !p.error.is_empty() {
        f.render_widget(Paragraph::new(fit(&p.error, inner.width as usize)).style(ERR), Rect::new(inner.x, inner.y + 4, inner.width, 1));
    }
    let by = inner.bottom().saturating_sub(1);
    button(f, hits, Rect::new(inner.right().saturating_sub(10), by, 10, 1), "Cancel", Hit::PromptCancel, false);
    button(f, hits, Rect::new(inner.right().saturating_sub(10 + 1 + 6), by, 6, 1), "OK", Hit::PromptOk, true);
}

fn draw_message(f: &mut Frame, area: Rect, m: &Message, hits: &mut Hits) {
    let widest = m.lines.iter().map(|l| l.chars().count()).max().unwrap_or(10) as u16 + 4;
    let r = centered(area, widest.max(30).min(area.width.saturating_sub(2).max(1)), (m.lines.len() as u16 + 4).min(area.height));
    let inner = begin_dialog(f, area, hits, r, &m.title);
    let lines: Vec<Line> = m.lines.iter().map(|l| Line::raw(l.clone())).collect();
    f.render_widget(Paragraph::new(lines), Rect::new(inner.x, inner.y, inner.width, inner.height.saturating_sub(1)));
    button(f, hits, Rect::new(inner.right().saturating_sub(6), inner.bottom().saturating_sub(1), 6, 1), "OK", Hit::MsgOk, true);
}
