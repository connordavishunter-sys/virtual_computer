//! A terminal emulator for the guest's console: a VT100/xterm-style screen with a scrollback.
//!
//! The guest writes bytes (UTF-8 text and escape sequences); [`Console::feed`] runs them through a
//! small parser that moves a cursor over a grid of [`Cell`]s. What it understands:
//!
//! - controls: `BS`, `HT`, `LF`/`VT`/`FF` (a line feed also returns the carriage, as the UART consoles
//!   this machine grew up with expect; `CSI 20 l` turns that off), `CR`, `SO`/`SI`
//! - `ESC`: `7` `8` save and restore the cursor, `D` `E` `M` index, next line, reverse index, `c` reset,
//!   `(` `)` with `0` or `B` for the line-drawing character set, `#8` fill with `E`
//! - `CSI`: cursor movement `A B C D E F G H f d a e I Z`, erasing `J K X`, inserting and deleting
//!   `@ P L M`, scrolling `S T` and `r` (a scroll region), `s` `u`, tab stops are every 8 columns,
//!   colours and attributes `m` (16, 256 and true colour, bold, dim, italic, underline, reverse,
//!   strike), reports `n` `c` `t`, and the modes `h` `l`: 4 insert, 20 newline, `?1` application cursor
//!   keys, `?6` origin, `?7` auto-wrap, `?25` cursor, `?47` `?1047` `?1049` the alternate screen,
//!   `?2004` bracketed paste
//! - `OSC` 0, 1 and 2 set the window title; other strings (`DCS`, `APC`, other `OSC`) are skipped
//!
//! The grid is as large as the pane showing it ([`Console::resize`]). Rows that scroll off the top of the
//! main screen go to the scrollback. A row keeps what was written to it when the pane shrinks, so
//! nothing is lost by a narrow window (the text, and a copy of it, come out whole again). Characters
//! are one cell wide each: no double-width forms, no combining marks.
//!
//! Some things come back to the guest: [`Console::take_replies`] holds the answers to its questions
//! (where is the cursor, what are you), which the interface types into the guest's keyboard. That is how
//! `resize`, `vi` and friends learn the size of the screen the guest cannot be told about otherwise.

use std::collections::VecDeque;

/// A colour: the terminal's own default, one of the 256 indexed colours, or true colour.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Colour {
    #[default]
    Default,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

pub const BOLD: u8 = 1;
pub const DIM: u8 = 2;
pub const ITALIC: u8 = 4;
pub const UNDERLINE: u8 = 8;
pub const BLINK: u8 = 16;
pub const REVERSE: u8 = 32;
pub const HIDDEN: u8 = 64;
pub const STRIKE: u8 = 128;

/// Colours and attributes of a cell.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Attr {
    pub fg: Colour,
    pub bg: Colour,
    pub flags: u8,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Cell {
    pub ch: char,
    pub attr: Attr,
}

impl Cell {
    pub const BLANK: Cell = Cell { ch: ' ', attr: Attr { fg: Colour::Default, bg: Colour::Default, flags: 0 } };
}

/// One row. It is never shorter than the screen is wide, and may be longer (a row keeps its cells when the
/// screen narrows). `wrapped` means the text went on to the next row because it did not fit.
#[derive(Clone, Debug)]
pub struct Line {
    pub cells: Vec<Cell>,
    pub wrapped: bool,
}

impl Line {
    fn blank(cols: usize, attr: Attr) -> Line {
        Line { cells: vec![Cell { ch: ' ', attr }; cols], wrapped: false }
    }

    pub fn text(&self) -> String {
        self.cells.iter().map(|c| c.ch).collect()
    }
}

const SCROLLBACK: usize = 5000;
const MAX_CSI: usize = 80;
const MAX_STRING: usize = 512;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Ground,
    Esc,
    /// `ESC` and an intermediate byte (a character set, `#`)
    EscInter,
    Csi,
    /// an operating system command, to `BEL` or `ESC \`; `true` after an `ESC` inside it
    Osc(bool),
    /// device control, application program command and the like: skipped to `ESC \`
    Str(bool),
}

/// What `ESC 7` saves.
#[derive(Clone, Copy)]
struct Saved {
    row: usize,
    col: usize,
    wrap_next: bool,
    pen: Attr,
    origin: bool,
    gl: usize,
    graphics: [bool; 2],
}

pub struct Console {
    cols: usize,
    rows: usize,
    screen: Vec<Line>,
    scrollback: VecDeque<Line>,
    /// the main screen, while the alternate one is showing
    main_screen: Option<Vec<Line>>,
    row: usize,
    col: usize,
    /// the cursor is past the last column: the next character wraps first
    wrap_next: bool,
    pen: Attr,
    saved: Saved,
    /// the scroll region, first and last row
    top: usize,
    bottom: usize,
    autowrap: bool,
    origin: bool,
    insert: bool,
    newline: bool,
    cursor_visible: bool,
    app_cursor: bool,
    bracketed_paste: bool,
    gl: usize,
    graphics: [bool; 2],
    state: State,
    inter: Vec<char>,
    csi: String,
    string: String,
    pending: Vec<u8>,
    replies: Vec<u8>,
    title: String,
}

impl Console {
    pub fn new() -> Console {
        Console::with_size(80, 24)
    }

    pub fn with_size(cols: usize, rows: usize) -> Console {
        let (cols, rows) = (cols.max(1), rows.max(1));
        let saved = Saved { row: 0, col: 0, wrap_next: false, pen: Attr::default(), origin: false, gl: 0, graphics: [false; 2] };
        Console {
            cols,
            rows,
            screen: (0..rows).map(|_| Line::blank(cols, Attr::default())).collect(),
            scrollback: VecDeque::new(),
            main_screen: None,
            row: 0,
            col: 0,
            wrap_next: false,
            pen: Attr::default(),
            saved,
            top: 0,
            bottom: rows - 1,
            autowrap: true,
            origin: false,
            insert: false,
            newline: true,
            cursor_visible: true,
            app_cursor: false,
            bracketed_paste: false,
            gl: 0,
            graphics: [false; 2],
            state: State::Ground,
            inter: Vec::new(),
            csi: String::new(),
            string: String::new(),
            pending: Vec::new(),
            replies: Vec::new(),
            title: String::new(),
        }
    }

    // ------------------------------------------------------------ what the interface asks

    pub fn size(&self) -> (usize, usize) {
        (self.cols, self.rows)
    }

    /// The cursor's (row, column) on the screen, counting from 0.
    pub fn cursor_pos(&self) -> (usize, usize) {
        (self.row, self.col)
    }

    /// Do the arrow keys send `ESC O A` (application mode) instead of `ESC [ A`?
    pub fn app_cursor(&self) -> bool {
        self.app_cursor
    }

    /// Has the guest asked for pastes to be wrapped in `ESC [ 200 ~` and `ESC [ 201 ~`?
    pub fn bracketed_paste(&self) -> bool {
        self.bracketed_paste
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    /// Is the alternate screen (a full-screen program: `vi`, `top`, `less`) showing?
    pub fn on_alternate_screen(&self) -> bool {
        self.main_screen.is_some()
    }

    /// The answers the guest asked for since the last call, to be typed into its keyboard.
    pub fn take_replies(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.replies)
    }

    /// How many rows the view can be scrolled back (the alternate screen has no history).
    pub fn max_scroll(&self) -> usize {
        if self.main_screen.is_some() {
            0
        } else {
            self.scrollback.len()
        }
    }

    /// Make the screen `cols` by `rows`. Rows keep their cells; a shorter screen pushes its top rows into the
    /// scrollback (after dropping blank rows below the cursor), a taller one pulls them back.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        let (cols, rows) = (cols.max(1), rows.max(1));
        if (cols, rows) == (self.cols, self.rows) {
            return;
        }
        let attr = Attr::default();
        for l in self.screen.iter_mut().chain(self.main_screen.iter_mut().flatten()) {
            if l.cells.len() < cols {
                l.cells.resize(cols, Cell { ch: ' ', attr });
            }
        }
        for l in self.scrollback.iter_mut() {
            if l.cells.len() < cols {
                l.cells.resize(cols, Cell::BLANK);
            }
        }
        self.cols = cols;
        let on_main = self.main_screen.is_none();
        while self.screen.len() > rows {
            let blank_below = self.screen.len() - 1 > self.row && self.screen.last().is_some_and(|l| l.cells.iter().all(|c| c.ch == ' '));
            if blank_below {
                self.screen.pop();
            } else {
                let l = self.screen.remove(0);
                if on_main {
                    self.push_scrollback(l);
                }
                self.row = self.row.saturating_sub(1);
            }
        }
        while self.screen.len() < rows {
            if on_main && !self.scrollback.is_empty() {
                let l = self.scrollback.pop_back().unwrap();
                self.screen.insert(0, l);
                self.row += 1;
            } else {
                self.screen.push(Line::blank(cols, attr));
            }
        }
        if let Some(main) = &mut self.main_screen {
            main.truncate(rows);
            while main.len() < rows {
                main.push(Line::blank(cols, attr));
            }
        }
        self.rows = rows;
        self.top = 0;
        self.bottom = rows - 1;
        self.row = self.row.min(rows - 1);
        self.col = self.col.min(cols - 1);
        self.wrap_next = false;
    }

    /// Forget everything on the screen and in the scrollback (the size stays).
    pub fn clear(&mut self) {
        *self = Console::with_size(self.cols, self.rows);
    }

    /// Everything written so far as plain text: the scrollback, then the screen, without the blanks at the
    /// ends of lines, and with rows that were only split by the width of the screen joined again.
    pub fn text(&self) -> String {
        let mut out: Vec<String> = Vec::new();
        let mut cur = String::new();
        for l in self.scrollback.iter().chain(self.screen.iter()) {
            cur.extend(l.cells.iter().map(|c| c.ch));
            if l.wrapped {
                continue;
            }
            out.push(cur.trim_end().to_string());
            cur.clear();
        }
        if !cur.is_empty() {
            out.push(cur.trim_end().to_string());
        }
        while out.last().is_some_and(|l| l.is_empty()) {
            out.pop();
        }
        out.join("\n")
    }

    /// Where `view(height, offset)` starts, counting rows from the oldest one kept.
    pub fn view_start(&self, height: usize, offset: usize) -> usize {
        let sb = if self.main_screen.is_some() { 0 } else { self.scrollback.len() };
        let end = (sb + self.screen.len()).saturating_sub(offset.min(sb));
        end.saturating_sub(height)
    }

    /// A row by its place counting from the oldest row kept (the numbering `view_start` uses).
    pub fn line_at(&self, i: usize) -> Option<&Line> {
        let sb = if self.main_screen.is_some() { 0 } else { self.scrollback.len() };
        if i < sb {
            self.scrollback.get(i)
        } else {
            self.screen.get(i - sb)
        }
    }

    /// How many rows there are to see, scrolled-back ones included.
    pub fn line_count(&self) -> usize {
        (if self.main_screen.is_some() { 0 } else { self.scrollback.len() }) + self.screen.len()
    }

    /// `height` rows ending `offset` rows above the bottom of the screen (0 is the live screen), and the
    /// cursor's (row, column) in them when it is visible there.
    pub fn view(&self, height: usize, offset: usize) -> (Vec<&Line>, Option<(usize, usize)>) {
        let sb = if self.main_screen.is_some() { 0 } else { self.scrollback.len() };
        let total = sb + self.screen.len();
        let end = total.saturating_sub(offset.min(sb));
        let start = end.saturating_sub(height);
        let rows: Vec<&Line> = (start..end).map(|i| if i < sb { &self.scrollback[i] } else { &self.screen[i - sb] }).collect();
        let at = sb + self.row;
        let cursor = (self.cursor_visible && at >= start && at < end).then(|| (at - start, self.col));
        (rows, cursor)
    }

    // ------------------------------------------------------------ input

    /// Add output bytes (UTF-8; a sequence cut in two is completed by the next call).
    pub fn feed(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        let data = std::mem::take(&mut self.pending);
        let mut rest = &data[..];
        while !rest.is_empty() {
            match std::str::from_utf8(rest) {
                Ok(s) => {
                    s.chars().for_each(|c| self.process(c));
                    break;
                }
                Err(e) => {
                    let (good, bad) = rest.split_at(e.valid_up_to());
                    std::str::from_utf8(good).unwrap_or("").chars().for_each(|c| self.process(c));
                    match e.error_len() {
                        Some(n) => {
                            self.process('\u{fffd}');
                            rest = &bad[n..];
                        }
                        None => {
                            self.pending = bad.to_vec();
                            break;
                        }
                    }
                }
            }
        }
    }

    fn process(&mut self, c: char) {
        match self.state {
            State::Osc(esc) | State::Str(esc) => return self.in_string(c, esc),
            _ => {}
        }
        // controls act in every state; these two end a sequence, ESC starts one
        match c {
            '\u{18}' | '\u{1a}' => {
                self.state = State::Ground;
                return;
            }
            '\u{1b}' => {
                self.state = State::Esc;
                self.inter.clear();
                return;
            }
            c if (c as u32) < 0x20 => return self.control(c),
            c if c.is_control() => return, // DEL and the C1 controls
            _ => {}
        }
        match self.state {
            State::Ground => self.put(c),
            State::Esc => self.esc(c),
            State::EscInter => {
                if ('\u{20}'..='\u{2f}').contains(&c) {
                    self.inter.push(c);
                } else {
                    self.esc_inter(c);
                }
            }
            State::Csi => {
                if ('\u{40}'..='\u{7e}').contains(&c) {
                    self.state = State::Ground;
                    let s = std::mem::take(&mut self.csi);
                    self.dispatch_csi(&s, c);
                } else if self.csi.len() < MAX_CSI {
                    self.csi.push(c);
                } else {
                    self.csi = "!".repeat(MAX_CSI + 1); // too long to mean anything: it will be ignored
                }
            }
            State::Osc(_) | State::Str(_) => unreachable!(),
        }
    }

    fn in_string(&mut self, c: char, esc: bool) {
        let osc = matches!(self.state, State::Osc(_));
        if esc {
            // ESC \ ends the string; ESC and anything else abandons it and starts a new sequence
            self.state = State::Ground;
            if c == '\\' {
                if osc {
                    self.finish_osc();
                }
            } else {
                self.state = State::Esc;
                self.inter.clear();
                self.process(c);
            }
            return;
        }
        match c {
            '\u{1b}' => self.state = if osc { State::Osc(true) } else { State::Str(true) },
            '\u{7}' if osc => {
                self.state = State::Ground;
                self.finish_osc();
            }
            '\u{18}' | '\u{1a}' => self.state = State::Ground,
            c => {
                if osc && self.string.len() < MAX_STRING {
                    self.string.push(c);
                }
            }
        }
    }

    fn finish_osc(&mut self) {
        let s = std::mem::take(&mut self.string);
        let Some((code, text)) = s.split_once(';') else { return };
        if matches!(code, "0" | "1" | "2") {
            self.title = text.chars().filter(|c| !c.is_control()).collect();
        }
    }

    fn control(&mut self, c: char) {
        match c {
            '\n' | '\u{b}' | '\u{c}' => {
                self.index();
                if self.newline {
                    self.col = 0;
                }
                self.wrap_next = false;
            }
            '\r' => {
                self.col = 0;
                self.wrap_next = false;
            }
            '\u{8}' => {
                self.col = self.col.saturating_sub(1);
                self.wrap_next = false;
            }
            '\t' => {
                self.col = ((self.col / 8 + 1) * 8).min(self.cols - 1);
                self.wrap_next = false;
            }
            '\u{e}' => self.gl = 1,
            '\u{f}' => self.gl = 0,
            _ => {}
        }
    }

    fn esc(&mut self, c: char) {
        self.state = State::Ground;
        match c {
            '[' => {
                self.state = State::Csi;
                self.csi.clear();
            }
            ']' => {
                self.state = State::Osc(false);
                self.string.clear();
            }
            'P' | 'X' | '^' | '_' => self.state = State::Str(false),
            '\u{20}'..='\u{2f}' => {
                self.state = State::EscInter;
                self.inter.push(c);
            }
            '7' => self.save_cursor(),
            '8' => self.restore_cursor(),
            'D' => self.index(),
            'E' => {
                self.index();
                self.col = 0;
                self.wrap_next = false;
            }
            'M' => self.reverse_index(),
            'c' => self.reset(),
            _ => {} // '=' '>' (keypad modes), 'H' (set a tab stop), and what is not known
        }
    }

    fn esc_inter(&mut self, c: char) {
        self.state = State::Ground;
        let inter = std::mem::take(&mut self.inter);
        match (inter.as_slice(), c) {
            (['('], c) => self.graphics[0] = c == '0',
            ([')'], c) => self.graphics[1] = c == '0',
            (['#'], '8') => {
                for r in 0..self.rows {
                    for cell in &mut self.screen[r].cells[..self.cols] {
                        *cell = Cell { ch: 'E', attr: Attr::default() };
                    }
                }
                self.row = 0;
                self.col = 0;
                self.wrap_next = false;
            }
            _ => {}
        }
    }

    // ------------------------------------------------------------ writing to the screen

    fn put(&mut self, c: char) {
        let c = if self.graphics[self.gl] { line_drawing(c) } else { c };
        if self.wrap_next {
            if self.autowrap {
                self.screen[self.row].wrapped = true;
                self.index();
                self.col = 0;
            }
            self.wrap_next = false;
        }
        let cols = self.cols;
        let line = &mut self.screen[self.row];
        if self.insert {
            line.cells.insert(self.col, Cell::BLANK);
            line.cells.remove(cols);
        }
        line.cells[self.col] = Cell { ch: c, attr: self.pen };
        if self.col + 1 >= cols {
            self.wrap_next = self.autowrap;
        } else {
            self.col += 1;
        }
    }

    fn blank_attr(&self) -> Attr {
        Attr { fg: Colour::Default, bg: self.pen.bg, flags: 0 }
    }

    fn push_scrollback(&mut self, l: Line) {
        self.scrollback.push_back(l);
        if self.scrollback.len() > SCROLLBACK {
            self.scrollback.pop_front();
        }
    }

    /// Move down a row, scrolling the region when at its bottom.
    fn index(&mut self) {
        if self.row == self.bottom {
            self.scroll_up(1);
        } else if self.row + 1 < self.rows {
            self.row += 1;
        }
    }

    fn reverse_index(&mut self) {
        if self.row == self.top {
            self.scroll_down(1);
        } else {
            self.row = self.row.saturating_sub(1);
        }
        self.wrap_next = false;
    }

    fn scroll_up(&mut self, n: usize) {
        let n = n.min(self.bottom - self.top + 1);
        for _ in 0..n {
            let gone = self.screen.remove(self.top);
            self.screen.insert(self.bottom, Line::blank(self.cols, self.blank_attr()));
            if self.top == 0 && self.main_screen.is_none() {
                self.push_scrollback(gone);
            }
        }
    }

    fn scroll_down(&mut self, n: usize) {
        let n = n.min(self.bottom - self.top + 1);
        for _ in 0..n {
            self.screen.remove(self.bottom);
            self.screen.insert(self.top, Line::blank(self.cols, self.blank_attr()));
        }
    }

    fn save_cursor(&mut self) {
        self.saved = Saved { row: self.row, col: self.col, wrap_next: self.wrap_next, pen: self.pen, origin: self.origin, gl: self.gl, graphics: self.graphics };
    }

    fn restore_cursor(&mut self) {
        let s = self.saved;
        self.row = s.row.min(self.rows - 1);
        self.col = s.col.min(self.cols - 1);
        self.wrap_next = s.wrap_next;
        self.pen = s.pen;
        self.origin = s.origin;
        self.gl = s.gl;
        self.graphics = s.graphics;
    }

    fn reset(&mut self) {
        let (cols, rows) = (self.cols, self.rows);
        let scrollback = std::mem::take(&mut self.scrollback);
        let (title, replies) = (std::mem::take(&mut self.title), std::mem::take(&mut self.replies));
        *self = Console::with_size(cols, rows);
        self.scrollback = scrollback;
        self.title = title;
        self.replies = replies;
    }

    fn erase_cells(&mut self, row: usize, from: usize, to: usize) {
        let attr = self.blank_attr();
        let line = &mut self.screen[row];
        let to = to.min(line.cells.len());
        for c in &mut line.cells[from.min(to)..to] {
            *c = Cell { ch: ' ', attr };
        }
        if to >= line.cells.len() || to >= self.cols {
            line.wrapped = false;
        }
    }

    fn enter_alternate(&mut self, save: bool) {
        if self.main_screen.is_some() {
            return;
        }
        if save {
            self.save_cursor();
        }
        let blank: Vec<Line> = (0..self.rows).map(|_| Line::blank(self.cols, Attr::default())).collect();
        self.main_screen = Some(std::mem::replace(&mut self.screen, blank));
        self.top = 0;
        self.bottom = self.rows - 1;
    }

    fn leave_alternate(&mut self, restore: bool) {
        if let Some(main) = self.main_screen.take() {
            self.screen = main;
            self.top = 0;
            self.bottom = self.rows - 1;
            if restore {
                self.restore_cursor();
            }
        }
    }

    // ------------------------------------------------------------ control sequences

    fn dispatch_csi(&mut self, body: &str, fin: char) {
        let mut chars = body.chars().peekable();
        let private = chars.next_if(|c| matches!(c, '<' | '=' | '>' | '?'));
        let rest: String = chars.collect();
        let (nums, inter) = match rest.find(|c: char| ('\u{20}'..='\u{2f}').contains(&c)) {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (&rest[..], ""),
        };
        if nums.chars().any(|c| !(c.is_ascii_digit() || c == ';' || c == ':')) || body.len() > MAX_CSI {
            return;
        }
        // parameters, each with its colon-separated parts; an empty one is 0
        let params: Vec<Vec<u32>> = if nums.is_empty() {
            Vec::new()
        } else {
            nums.split(';').take(32).map(|g| g.split(':').take(8).map(|n| n.parse::<u32>().unwrap_or(0).min(65535)).collect()).collect()
        };
        let p = |i: usize, default: usize| params.get(i).and_then(|g| g.first()).copied().filter(|&n| n != 0).map_or(default, |n| n as usize);
        let first = params.first().and_then(|g| g.first()).copied().unwrap_or(0);

        if private.is_some() || !inter.is_empty() {
            match (private, inter, fin) {
                (Some('?'), "", 'h') => params.iter().for_each(|g| self.dec_mode(g[0], true)),
                (Some('?'), "", 'l') => params.iter().for_each(|g| self.dec_mode(g[0], false)),
                (None, "!", 'p') => self.reset(),
                _ => {}
            }
            return;
        }

        let (rows, cols) = (self.rows, self.cols);
        match fin {
            'A' => self.move_to(self.row.saturating_sub(p(0, 1)), self.col, true),
            'B' | 'e' => self.move_to(self.row + p(0, 1), self.col, true),
            'C' | 'a' => self.move_to(self.row, self.col + p(0, 1), false),
            'D' => self.move_to(self.row, self.col.saturating_sub(p(0, 1)), false),
            'E' => self.move_to(self.row + p(0, 1), 0, true),
            'F' => self.move_to(self.row.saturating_sub(p(0, 1)), 0, true),
            'G' | '`' => self.move_to(self.row, p(0, 1) - 1, false),
            'H' | 'f' => {
                let r = p(0, 1) - 1 + if self.origin { self.top } else { 0 };
                self.move_to_abs(r, p(1, 1) - 1);
            }
            'd' => {
                let r = p(0, 1) - 1 + if self.origin { self.top } else { 0 };
                self.move_to_abs(r, self.col);
            }
            'I' => {
                for _ in 0..p(0, 1) {
                    self.col = ((self.col / 8 + 1) * 8).min(cols - 1);
                }
                self.wrap_next = false;
            }
            'Z' => {
                for _ in 0..p(0, 1) {
                    self.col = if self.col == 0 { 0 } else { (self.col - 1) / 8 * 8 };
                }
                self.wrap_next = false;
            }
            'J' => match first {
                0 => {
                    self.erase_cells(self.row, self.col, usize::MAX);
                    for r in self.row + 1..rows {
                        self.erase_cells(r, 0, usize::MAX);
                    }
                }
                1 => {
                    for r in 0..self.row {
                        self.erase_cells(r, 0, usize::MAX);
                    }
                    self.erase_cells(self.row, 0, self.col + 1);
                }
                2 => (0..rows).for_each(|r| self.erase_cells(r, 0, usize::MAX)),
                3 => self.scrollback.clear(),
                _ => {}
            },
            'K' => match first {
                0 => self.erase_cells(self.row, self.col, usize::MAX),
                1 => self.erase_cells(self.row, 0, self.col + 1),
                2 => self.erase_cells(self.row, 0, usize::MAX),
                _ => {}
            },
            'X' => self.erase_cells(self.row, self.col, self.col + p(0, 1)),
            '@' => {
                let n = p(0, 1).min(cols - self.col);
                let attr = self.blank_attr();
                let line = &mut self.screen[self.row];
                for _ in 0..n {
                    line.cells.insert(self.col, Cell { ch: ' ', attr });
                    line.cells.remove(cols);
                }
            }
            'P' => {
                let n = p(0, 1).min(cols - self.col);
                let attr = self.blank_attr();
                let line = &mut self.screen[self.row];
                for _ in 0..n {
                    line.cells.remove(self.col);
                    line.cells.insert(cols - 1, Cell { ch: ' ', attr });
                }
            }
            'L' if (self.top..=self.bottom).contains(&self.row) => {
                let n = p(0, 1).min(self.bottom - self.row + 1);
                for _ in 0..n {
                    self.screen.remove(self.bottom);
                    self.screen.insert(self.row, Line::blank(cols, self.blank_attr()));
                }
                self.col = 0;
                self.wrap_next = false;
            }
            'M' if (self.top..=self.bottom).contains(&self.row) => {
                let n = p(0, 1).min(self.bottom - self.row + 1);
                for _ in 0..n {
                    self.screen.remove(self.row);
                    self.screen.insert(self.bottom, Line::blank(cols, self.blank_attr()));
                }
                self.col = 0;
                self.wrap_next = false;
            }
            'S' => self.scroll_up(p(0, 1)),
            'T' => self.scroll_down(p(0, 1)),
            'r' => {
                let (t, b) = (p(0, 1) - 1, p(1, rows) - 1);
                if t < b.min(rows - 1) {
                    self.top = t;
                    self.bottom = b.min(rows - 1);
                    self.move_to_abs(if self.origin { self.top } else { 0 }, 0);
                }
            }
            's' => self.save_cursor(),
            'u' => self.restore_cursor(),
            'm' => self.sgr(&params),
            'h' | 'l' => {
                let on = fin == 'h';
                for g in &params {
                    match g[0] {
                        4 => self.insert = on,
                        20 => self.newline = on,
                        _ => {}
                    }
                }
            }
            'n' => match first {
                5 => self.replies.extend_from_slice(b"\x1b[0n"),
                6 => {
                    let r = self.row + 1 - if self.origin { self.top } else { 0 };
                    self.replies.extend_from_slice(format!("\x1b[{};{}R", r, self.col + 1).as_bytes());
                }
                _ => {}
            },
            'c' if first == 0 => self.replies.extend_from_slice(b"\x1b[?1;2c"),
            't' if first == 18 => self.replies.extend_from_slice(format!("\x1b[8;{rows};{cols}t").as_bytes()),
            _ => {}
        }
    }

    /// Move to a position relative to the cursor, kept inside the scroll region when `vertical` and the
    /// cursor starts inside it.
    fn move_to(&mut self, row: usize, col: usize, vertical: bool) {
        let (lo, hi) = if vertical && (self.top..=self.bottom).contains(&self.row) { (self.top, self.bottom) } else { (0, self.rows - 1) };
        self.row = row.clamp(lo, hi);
        self.col = col.min(self.cols - 1);
        self.wrap_next = false;
    }

    /// Move to a screen position (inside the region in origin mode).
    fn move_to_abs(&mut self, row: usize, col: usize) {
        let (lo, hi) = if self.origin { (self.top, self.bottom) } else { (0, self.rows - 1) };
        self.row = row.clamp(lo, hi);
        self.col = col.min(self.cols - 1);
        self.wrap_next = false;
    }

    fn dec_mode(&mut self, n: u32, on: bool) {
        match n {
            1 => self.app_cursor = on,
            6 => {
                self.origin = on;
                self.move_to_abs(if on { self.top } else { 0 }, 0);
            }
            7 => self.autowrap = on,
            25 => self.cursor_visible = on,
            47 | 1047 => {
                if on {
                    self.enter_alternate(false)
                } else {
                    self.leave_alternate(false)
                }
            }
            1049 => {
                if on {
                    self.enter_alternate(true)
                } else {
                    self.leave_alternate(true)
                }
            }
            2004 => self.bracketed_paste = on,
            _ => {}
        }
    }

    fn sgr(&mut self, params: &[Vec<u32>]) {
        if params.is_empty() {
            self.pen = Attr::default();
            return;
        }
        let mut i = 0;
        while i < params.len() {
            let g = &params[i];
            let n = g[0];
            i += 1;
            let flag = |s: &mut Console, f: u8, on: bool| {
                if on {
                    s.pen.flags |= f
                } else {
                    s.pen.flags &= !f
                }
            };
            match n {
                0 => self.pen = Attr::default(),
                1 => flag(self, BOLD, true),
                2 => flag(self, DIM, true),
                3 => flag(self, ITALIC, true),
                4 => flag(self, UNDERLINE, g.get(1) != Some(&0)),
                5 | 6 => flag(self, BLINK, true),
                7 => flag(self, REVERSE, true),
                8 => flag(self, HIDDEN, true),
                9 => flag(self, STRIKE, true),
                21 => flag(self, UNDERLINE, true),
                22 => flag(self, BOLD | DIM, false),
                23 => flag(self, ITALIC, false),
                24 => flag(self, UNDERLINE, false),
                25 => flag(self, BLINK, false),
                27 => flag(self, REVERSE, false),
                28 => flag(self, HIDDEN, false),
                29 => flag(self, STRIKE, false),
                30..=37 => self.pen.fg = Colour::Indexed((n - 30) as u8),
                40..=47 => self.pen.bg = Colour::Indexed((n - 40) as u8),
                90..=97 => self.pen.fg = Colour::Indexed((n - 90 + 8) as u8),
                100..=107 => self.pen.bg = Colour::Indexed((n - 100 + 8) as u8),
                39 => self.pen.fg = Colour::Default,
                49 => self.pen.bg = Colour::Default,
                38 | 48 => {
                    // 38;5;N or 38;2;R;G;B, or the same with colons (where 38:2 may have a colour space id)
                    let colour = if g.len() > 1 {
                        match g[1] {
                            5 => g.get(2).map(|&v| Colour::Indexed(v.min(255) as u8)),
                            2 if g.len() >= 5 => Some(Colour::Rgb(g[g.len() - 3].min(255) as u8, g[g.len() - 2].min(255) as u8, g[g.len() - 1].min(255) as u8)),
                            _ => None,
                        }
                    } else {
                        let base = i;
                        let v = |k: usize| params.get(base + k).map_or(0, |g| g[0].min(255) as u8);
                        match params.get(i).map(|g| g[0]) {
                            Some(5) => {
                                i += 2;
                                Some(Colour::Indexed(v(1)))
                            }
                            Some(2) => {
                                i += 4;
                                Some(Colour::Rgb(v(1), v(2), v(3)))
                            }
                            _ => None,
                        }
                    };
                    if let Some(c) = colour {
                        if n == 38 {
                            self.pen.fg = c
                        } else {
                            self.pen.bg = c
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

impl Default for Console {
    fn default() -> Self {
        Console::new()
    }
}

/// The DEC special graphics set (`ESC ( 0`): line drawing and a few symbols.
fn line_drawing(c: char) -> char {
    match c {
        '`' => '◆',
        'a' => '▒',
        'f' => '°',
        'g' => '±',
        'h' => '░',
        'i' => '▒',
        'j' => '┘',
        'k' => '┐',
        'l' => '┌',
        'm' => '└',
        'n' => '┼',
        'o' => '⎺',
        'p' => '⎻',
        'q' => '─',
        'r' => '⎼',
        's' => '⎽',
        't' => '├',
        'u' => '┤',
        'v' => '┴',
        'w' => '┬',
        'x' => '│',
        'y' => '≤',
        'z' => '≥',
        '{' => 'π',
        '|' => '≠',
        '}' => '£',
        '~' => '·',
        '0' => '█',
        '+' => '→',
        ',' => '←',
        '-' => '↑',
        '.' => '↓',
        c => c,
    }
}
