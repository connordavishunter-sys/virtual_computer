//! A very small terminal for the guest's console output: printable text, `\n`, `\r`, backspace
//! and tab. No escape sequences. It keeps a scrollback.

pub struct Console {
    lines: Vec<Vec<char>>,
    col: usize,
    pending: Vec<u8>,
}

const SCROLLBACK: usize = 5000;

impl Console {
    pub fn new() -> Console {
        Console { lines: vec![Vec::new()], col: 0, pending: Vec::new() }
    }

    /// Add output bytes (UTF-8; a sequence cut in two is completed by the next call).
    pub fn feed(&mut self, bytes: &[u8]) {
        self.pending.extend_from_slice(bytes);
        let data = std::mem::take(&mut self.pending);
        let mut rest = &data[..];
        while !rest.is_empty() {
            match std::str::from_utf8(rest) {
                Ok(s) => {
                    s.chars().for_each(|c| self.put(c));
                    break;
                }
                Err(e) => {
                    let (good, bad) = rest.split_at(e.valid_up_to());
                    std::str::from_utf8(good).unwrap_or("").chars().for_each(|c| self.put(c));
                    match e.error_len() {
                        Some(n) => {
                            self.put('\u{fffd}');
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

    fn put(&mut self, c: char) {
        match c {
            '\n' => {
                self.lines.push(Vec::new());
                self.col = 0;
                if self.lines.len() > SCROLLBACK {
                    self.lines.remove(0);
                }
            }
            '\r' => self.col = 0,
            '\u{8}' | '\u{7f}' => self.col = self.col.saturating_sub(1),
            '\t' => self.col = (self.col / 8 + 1) * 8,
            c if c.is_control() => {}
            c => {
                let line = self.lines.last_mut().unwrap();
                while line.len() < self.col {
                    line.push(' ');
                }
                if self.col < line.len() {
                    line[self.col] = c;
                } else {
                    line.push(c);
                }
                self.col += 1;
            }
        }
    }

    pub fn clear(&mut self) {
        *self = Console::new();
    }

    /// Everything written so far as plain text.
    pub fn text(&self) -> String {
        let mut s: Vec<String> = self.lines.iter().map(|l| l.iter().collect::<String>().trim_end().to_string()).collect();
        while s.last().is_some_and(|l| l.is_empty()) {
            s.pop();
        }
        s.join("\n")
    }

    /// How many visual rows there are at `width` columns.
    pub fn rows_at(&self, width: usize) -> usize {
        let width = width.max(1);
        self.lines.iter().map(|l| l.len().max(1).div_ceil(width)).sum()
    }

    /// `height` visual rows at `width` columns, ending `offset` rows above the newest, plus the
    /// cursor's (row, col) in them (None when scrolled back so that it is out of view).
    pub fn view(&self, width: usize, height: usize, offset: usize) -> (Vec<String>, Option<(usize, usize)>) {
        let width = width.max(1);
        let want = height + offset;
        let mut tail: Vec<Vec<String>> = Vec::new();
        let mut total = 0;
        for (i, line) in self.lines.iter().enumerate().rev() {
            let is_last = i + 1 == self.lines.len();
            let cells = if is_last { line.len().max(self.col + 1) } else { line.len().max(1) };
            let n = cells.div_ceil(width);
            let chunks: Vec<String> = (0..n).map(|r| line.iter().skip(r * width).take(width).collect()).collect();
            total += n;
            tail.push(chunks);
            if total >= want {
                break;
            }
        }
        let mut rows: Vec<String> = tail.into_iter().rev().flatten().collect();
        // the cursor sits on the last line, `col` cells in
        let cursor_row = rows.len().saturating_sub(self.last_line_rows(width)) + self.col / width;
        let hidden_below = offset.min(rows.len());
        rows.truncate(rows.len() - hidden_below);
        let skip = rows.len().saturating_sub(height);
        rows.drain(..skip);
        let cursor = (offset == 0 && !rows.is_empty()).then(|| (cursor_row.saturating_sub(skip).min(rows.len() - 1), self.col % width));
        (rows, cursor)
    }

    fn last_line_rows(&self, width: usize) -> usize {
        let line = self.lines.last().map_or(0, |l| l.len());
        line.max(self.col + 1).div_ceil(width)
    }
}

impl Default for Console {
    fn default() -> Self {
        Console::new()
    }
}
