//! Line editing for the text fields (settings, file name, address prompt): a cursor that moves,
//! insertion and deletion at the cursor, word and line commands. The text stays a plain `String`
//! and the cursor is a character index kept next to it; an index past the end means the end.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn chars(s: &str) -> usize {
    s.chars().count()
}

/// The byte offset of character `ci` (the end of the text if it is past it).
fn byte_at(s: &str, ci: usize) -> usize {
    s.char_indices().nth(ci).map_or(s.len(), |(b, _)| b)
}

/// The start of the word before `at` (skipping spaces and separators first).
fn word_start(s: &str, at: usize) -> usize {
    let v: Vec<char> = s.chars().collect();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut i = at.min(v.len());
    while i > 0 && !word(v[i - 1]) {
        i -= 1;
    }
    while i > 0 && word(v[i - 1]) {
        i -= 1;
    }
    i
}

/// The end of the word after `at`.
fn word_end(s: &str, at: usize) -> usize {
    let v: Vec<char> = s.chars().collect();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut i = at.min(v.len());
    while i < v.len() && !word(v[i]) {
        i += 1;
    }
    while i < v.len() && word(v[i]) {
        i += 1;
    }
    i
}

/// Remove characters `from..to`.
fn remove(text: &mut String, from: usize, to: usize) {
    let (a, b) = (byte_at(text, from), byte_at(text, to));
    text.replace_range(a..b, "");
}

/// Put `s` (its first line, without control characters) at the cursor.
pub fn insert_str(text: &mut String, cursor: &mut usize, s: &str) {
    let s: String = s.lines().next().unwrap_or("").chars().filter(|c| !c.is_control()).collect();
    *cursor = (*cursor).min(chars(text));
    text.insert_str(byte_at(text, *cursor), &s);
    *cursor += chars(&s);
}

/// Apply an editing key to `text`. Returns whether the key was an editing key (and so changed
/// the cursor or the text), so a caller can pass the others on.
pub fn edit(text: &mut String, cursor: &mut usize, k: &KeyEvent) -> bool {
    let n = chars(text);
    *cursor = (*cursor).min(n);
    let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
    let alt = k.modifiers.contains(KeyModifiers::ALT);
    let c = *cursor;
    match k.code {
        KeyCode::Left if ctrl || alt => *cursor = word_start(text, c),
        KeyCode::Right if ctrl || alt => *cursor = word_end(text, c),
        KeyCode::Left => *cursor = c.saturating_sub(1),
        KeyCode::Right => *cursor = (c + 1).min(n),
        KeyCode::Home => *cursor = 0,
        KeyCode::End => *cursor = n,
        KeyCode::Char('a') if ctrl => *cursor = 0,
        KeyCode::Char('e') if ctrl => *cursor = n,
        KeyCode::Char('b') if ctrl => *cursor = c.saturating_sub(1),
        KeyCode::Char('f') if ctrl => *cursor = (c + 1).min(n),
        KeyCode::Char('b') if alt => *cursor = word_start(text, c),
        KeyCode::Char('f') if alt => *cursor = word_end(text, c),
        KeyCode::Backspace if ctrl || alt => {
            let to = word_start(text, c);
            remove(text, to, c);
            *cursor = to;
        }
        KeyCode::Char('w') if ctrl => {
            let to = word_start(text, c);
            remove(text, to, c);
            *cursor = to;
        }
        KeyCode::Backspace => {
            if c > 0 {
                remove(text, c - 1, c);
                *cursor = c - 1;
            }
        }
        KeyCode::Delete => remove(text, c, (c + 1).min(n)),
        KeyCode::Char('d') if ctrl => remove(text, c, (c + 1).min(n)),
        KeyCode::Char('u') if ctrl => {
            remove(text, 0, c);
            *cursor = 0;
        }
        KeyCode::Char('k') if ctrl => remove(text, c, n),
        KeyCode::Char(ch) if !ctrl && !alt => {
            text.insert(byte_at(text, c), ch);
            *cursor = c + 1;
        }
        _ => return false,
    }
    true
}

/// What to draw of a field `width` cells wide: the part of the text that holds the cursor, and
/// the cursor's column in it. The tail of a long text shows until the cursor leaves it.
pub fn view(text: &str, cursor: usize, width: usize) -> (String, usize) {
    let w = width.max(1);
    let v: Vec<char> = text.chars().collect();
    let cursor = cursor.min(v.len());
    let start = (v.len() + 1).saturating_sub(w).min(cursor);
    let mut shown: Vec<char> = v[start..].iter().take(w).copied().collect();
    let col = cursor - start;
    if start > 0 && col > 0 {
        shown[0] = '…';
    }
    (shown.into_iter().collect(), col)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }
    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    #[test]
    fn typing_and_deleting_happen_at_the_cursor() {
        let (mut t, mut c) = (String::from("héllo"), 5);
        edit(&mut t, &mut c, &key(KeyCode::Left));
        edit(&mut t, &mut c, &key(KeyCode::Left));
        edit(&mut t, &mut c, &key(KeyCode::Char('X')));
        assert_eq!((t.as_str(), c), ("hélXlo", 4));
        edit(&mut t, &mut c, &key(KeyCode::Backspace));
        edit(&mut t, &mut c, &key(KeyCode::Delete));
        assert_eq!((t.as_str(), c), ("hélo", 3));
        edit(&mut t, &mut c, &key(KeyCode::Home));
        edit(&mut t, &mut c, &key(KeyCode::Backspace));
        assert_eq!((t.as_str(), c), ("hélo", 0), "nothing before the start");
        edit(&mut t, &mut c, &key(KeyCode::End));
        assert_eq!(c, 4);
    }

    #[test]
    fn word_and_line_commands() {
        let (mut t, mut c) = (String::from("console=ttyS0 earlycon"), 22);
        edit(&mut t, &mut c, &ctrl('w'));
        assert_eq!((t.as_str(), c), ("console=ttyS0 ", 14));
        edit(&mut t, &mut c, &KeyEvent::new(KeyCode::Left, KeyModifiers::CONTROL));
        assert_eq!(c, 8, "to the start of ttyS0");
        edit(&mut t, &mut c, &ctrl('k'));
        assert_eq!(t, "console=");
        edit(&mut t, &mut c, &ctrl('u'));
        assert_eq!((t.as_str(), c), ("", 0));
    }

    #[test]
    fn other_keys_are_not_taken() {
        let (mut t, mut c) = (String::new(), 0);
        assert!(!edit(&mut t, &mut c, &key(KeyCode::Enter)));
        assert!(!edit(&mut t, &mut c, &key(KeyCode::F(4))));
        assert!(!edit(&mut t, &mut c, &ctrl('q')));
    }

    #[test]
    fn a_paste_goes_in_at_the_cursor_on_one_line() {
        let (mut t, mut c) = (String::from("ad"), 1);
        insert_str(&mut t, &mut c, "bc\nsecond line");
        assert_eq!((t.as_str(), c), ("abcd", 3));
    }

    #[test]
    fn the_view_keeps_the_cursor_in_sight() {
        assert_eq!(view("abc", 3, 10), ("abc".to_string(), 3));
        let (s, col) = view("0123456789", 10, 5);
        assert_eq!((s.as_str(), col), ("…789", 4));
        let (s, col) = view("0123456789", 2, 5);
        assert_eq!((s.as_str(), col), ("23456", 0));
        let (_, col) = view("", 0, 0);
        assert_eq!(col, 0);
    }
}
