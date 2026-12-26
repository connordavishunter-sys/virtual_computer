//! The console's terminal emulator: escape sequences, the screen, the scrollback and the replies.

use pebble::tui::console::{Colour, Console, BOLD, REVERSE, UNDERLINE};

/// The screen as text, one string per row, with trailing blanks removed.
fn screen(c: &Console) -> Vec<String> {
    let (_, rows) = c.size();
    c.view(rows, 0).0.iter().map(|l| l.text().trim_end().to_string()).collect()
}

fn term(cols: usize, rows: usize, input: &str) -> Console {
    let mut c = Console::with_size(cols, rows);
    c.feed(input.as_bytes());
    c
}

#[test]
fn cursor_movement_and_addressing() {
    let c = term(10, 4, "\x1b[2;3Hx\x1b[Ay\x1b[B\x1b[2Cz");
    assert_eq!(screen(&c), ["   y", "  x   z", "", ""]);
    // clamped at the edges, and the defaults are 1
    let c = term(10, 4, "\x1b[99;99Hq\x1b[99A\x1b[99D*\x1b[H.");
    assert_eq!(screen(&c)[0], ".");
    assert_eq!(screen(&c)[3], "         q");
    let c = term(10, 4, "abc\x1b[2Gx\x1b[3dy\x1b[1;1H\x1b[Cz");
    assert_eq!(screen(&c), ["azc", "", "  y", ""]);
    assert_eq!(c.cursor_pos(), (0, 2));
    // save and restore
    let c = term(10, 4, "ab\x1b7\x1b[3;5Hcd\x1b8ef");
    assert_eq!(screen(&c), ["abef", "", "    cd", ""]);
    let c = term(10, 4, "ab\x1b[s\x1b[3;5Hcd\x1b[uef");
    assert_eq!(screen(&c)[0], "abef");
}

#[test]
fn erasing() {
    let base = "\x1b[1;1Habcdef\x1b[2;1Hghijkl\x1b[3;1Hmnopqr";
    let c = term(6, 3, &format!("{base}\x1b[2;3H\x1b[K"));
    assert_eq!(screen(&c), ["abcdef", "gh", "mnopqr"]);
    let c = term(6, 3, &format!("{base}\x1b[2;3H\x1b[1K"));
    assert_eq!(screen(&c), ["abcdef", "   jkl", "mnopqr"]);
    let c = term(6, 3, &format!("{base}\x1b[2;3H\x1b[J"));
    assert_eq!(screen(&c), ["abcdef", "gh", ""]);
    let c = term(6, 3, &format!("{base}\x1b[2;3H\x1b[1J"));
    assert_eq!(screen(&c), ["", "   jkl", "mnopqr"]);
    let c = term(6, 3, &format!("{base}\x1b[2J"));
    assert_eq!(screen(&c), ["", "", ""]);
    let c = term(6, 3, &format!("{base}\x1b[2;2H\x1b[3X"));
    assert_eq!(screen(&c)[1], "g   kl");
}

#[test]
fn inserting_and_deleting() {
    let c = term(8, 3, "abcdef\x1b[1;3H\x1b[2@");
    assert_eq!(screen(&c)[0], "ab  cdef");
    let c = term(8, 3, "abcdef\x1b[1;3H\x1b[2P");
    assert_eq!(screen(&c)[0], "abef");
    // the characters pushed off the right edge are gone
    let c = term(6, 3, "abcdef\x1b[1;2H\x1b[2@");
    assert_eq!(screen(&c)[0], "a  bcd");
    // lines
    let c = term(4, 4, "1\r\n2\r\n3\r\n4\x1b[2;1H\x1b[L");
    assert_eq!(screen(&c), ["1", "", "2", "3"]);
    let c = term(4, 4, "1\r\n2\r\n3\r\n4\x1b[2;1H\x1b[M");
    assert_eq!(screen(&c), ["1", "3", "4", ""]);
    // insert mode
    let c = term(6, 2, "abcd\x1b[1;2H\x1b[4hX\x1b[4lY");
    assert_eq!(screen(&c)[0], "aXYcd");
}

#[test]
fn colours_and_attributes() {
    let mut c = Console::with_size(20, 2);
    c.feed(b"a\x1b[1;31mb\x1b[0mc\x1b[38;5;200;48;2;1;2;3md\x1b[39;49;4;7me\x1b[22;24;27m\x1b[92;104mf\x1b[38:2::9:8:7mg");
    let (rows, _) = c.view(2, 0);
    let cell = |i: usize| rows[0].cells[i];
    assert_eq!(cell(0).attr.flags, 0);
    assert_eq!((cell(1).attr.fg, cell(1).attr.flags), (Colour::Indexed(1), BOLD));
    assert_eq!(cell(2).attr.fg, Colour::Default);
    assert_eq!((cell(3).attr.fg, cell(3).attr.bg), (Colour::Indexed(200), Colour::Rgb(1, 2, 3)));
    assert_eq!(cell(4).attr.flags, UNDERLINE | REVERSE);
    assert_eq!((cell(5).attr.fg, cell(5).attr.bg, cell(5).attr.flags), (Colour::Indexed(10), Colour::Indexed(12), 0));
    assert_eq!(cell(6).attr.fg, Colour::Rgb(9, 8, 7));
    // an empty SGR resets
    let mut c = Console::with_size(20, 2);
    c.feed(b"\x1b[1;32m\x1b[mx");
    assert_eq!(c.view(2, 0).0[0].cells[0].attr, Default::default());
    // erased cells take the current background
    let mut c = Console::with_size(6, 2);
    c.feed(b"\x1b[44m\x1b[2J");
    assert_eq!(c.view(2, 0).0[1].cells[3].attr.bg, Colour::Indexed(4));
}

#[test]
fn scrolling_regions_and_the_scrollback() {
    // a region: only its rows scroll, and nothing goes to the scrollback
    let c = term(4, 5, "a\r\nb\r\nc\r\nd\r\ne\x1b[2;4r\x1b[4;1H\n");
    assert_eq!(screen(&c), ["a", "c", "d", "", "e"]);
    assert_eq!(c.max_scroll(), 0);
    let c = term(4, 5, "a\r\nb\r\nc\r\nd\r\ne\x1b[2;4r\x1b[2;1H\x1bM");
    assert_eq!(screen(&c), ["a", "", "b", "c", "e"]);
    let c = term(4, 3, "1\r\n2\r\n3\x1b[S");
    assert_eq!(screen(&c), ["2", "3", ""]);
    let c = term(4, 3, "1\r\n2\r\n3\x1b[T");
    assert_eq!(screen(&c), ["", "1", "2"]);
    // the whole screen scrolling keeps what leaves it
    let mut c = Console::with_size(4, 2);
    for i in 0..10 {
        c.feed(format!("{i}\r\n").as_bytes());
    }
    assert!(c.max_scroll() >= 9);
    assert_eq!(c.text(), "0\n1\n2\n3\n4\n5\n6\n7\n8\n9");
    c.feed(b"\x1b[3J");
    assert_eq!(c.max_scroll(), 0);
}

#[test]
fn wrapping_is_deferred_and_can_be_switched_off() {
    // the last column takes a character without wrapping; the next one wraps
    let c = term(4, 3, "abcd");
    assert_eq!(c.cursor_pos(), (0, 3));
    assert_eq!(screen(&c), ["abcd", "", ""]);
    let c = term(4, 3, "abcde");
    assert_eq!(screen(&c), ["abcd", "e", ""]);
    assert_eq!(c.text(), "abcde");
    // a line feed after a full line is one line feed, not two
    let c = term(4, 3, "abcd\r\nx");
    assert_eq!(screen(&c), ["abcd", "x", ""]);
    let c = term(4, 3, "\x1b[?7labcdef");
    assert_eq!(screen(&c), ["abcf", "", ""]);
}

#[test]
fn the_alternate_screen_leaves_the_main_one_alone() {
    let mut c = Console::with_size(10, 3);
    c.feed(b"main\r\nscreen");
    c.feed(b"\x1b[?1049h\x1b[2J\x1b[Hfull screen app");
    assert!(c.on_alternate_screen());
    assert_eq!(screen(&c)[0], "full scree");
    assert_eq!(c.max_scroll(), 0, "no history on the alternate screen");
    c.feed(b"\x1b[?1049l");
    assert!(!c.on_alternate_screen());
    assert_eq!(screen(&c), ["main", "screen", ""]);
    assert_eq!(c.cursor_pos(), (1, 6), "the cursor comes back too");
}

#[test]
fn reports_to_the_guest() {
    let mut c = Console::with_size(40, 12);
    c.feed(b"\x1b[5;7H\x1b[6n");
    assert_eq!(c.take_replies(), b"\x1b[5;7R");
    assert!(c.take_replies().is_empty(), "taken once");
    c.feed(b"\x1b[5n\x1b[c\x1b[18t");
    assert_eq!(c.take_replies(), b"\x1b[0n\x1b[?1;2c\x1b[8;12;40t");
    // how vi and resize find the size: go to the far corner and ask
    c.feed(b"\x1b[999;999H\x1b[6n");
    assert_eq!(c.take_replies(), b"\x1b[12;40R");
}

#[test]
fn modes_the_keyboard_and_paste_need() {
    let mut c = Console::new();
    assert!(!c.app_cursor() && !c.bracketed_paste());
    c.feed(b"\x1b[?1h\x1b[?2004h");
    assert!(c.app_cursor() && c.bracketed_paste());
    c.feed(b"\x1b[?1l\x1b[?2004l");
    assert!(!c.app_cursor() && !c.bracketed_paste());
    // the cursor can be hidden
    c.feed(b"\x1b[?25l");
    assert!(c.view(24, 0).1.is_none());
    c.feed(b"\x1b[?25h");
    assert!(c.view(24, 0).1.is_some());
}

#[test]
fn strings_and_the_title() {
    let mut c = Console::with_size(20, 2);
    c.feed(b"a\x1b]0;my title\x07b\x1b]2;two\x1b\\c\x1bP1$r0m\x1b\\d\x1b_apc\x1b\\e");
    assert_eq!(c.title(), "two");
    assert_eq!(screen(&c)[0], "abcde");
    // a sequence cut in the middle is finished by the next write; a cancelled one is dropped
    let mut c = Console::with_size(20, 2);
    c.feed(b"\x1b[3");
    c.feed(b"1mx\x1b[4\x18y\x1b[\x1bZq");
    assert_eq!(screen(&c)[0], "xyq"); // (ESC Z, a terminal-identification request, is not a letter either)
    // junk that is not a sequence we know is skipped, not printed
    let c = term(20, 2, "a\x1b[?9999zb\x1b[1;2;3;4;5;6;7;8;9;10;11;12;13;14;15;16;17;18;19;20;21;22;23;24;25;26;27;28;29;30;31;32;33;34;35;36;37;38;39;40;41;42;43;44;45;46;47;48;49;50;51mc\x07");
    assert_eq!(screen(&c)[0], "abc");
}

#[test]
fn line_drawing_characters() {
    let c = term(10, 2, "\x1b(0lqk\x1b(B lqk");
    assert_eq!(screen(&c)[0], "┌─┐ lqk");
    let c = term(10, 2, "\x0e\x1b)0q\x0fq");
    assert_eq!(screen(&c)[0], "─q");
}

#[test]
fn resizing_keeps_what_was_written() {
    let mut c = Console::with_size(10, 3);
    c.feed(b"0123456789\r\nline two\r\nthree");
    c.resize(4, 3);
    // nothing is lost by a narrow screen
    assert_eq!(c.text(), "0123456789\nline two\nthree");
    c.resize(10, 3);
    assert_eq!(screen(&c), ["0123456789", "line two", "three"]);
    // a shorter screen pushes the top into the scrollback; a taller one gets it back
    c.resize(10, 2);
    assert_eq!(screen(&c), ["line two", "three"]);
    assert_eq!(c.max_scroll(), 1);
    c.resize(10, 3);
    assert_eq!(screen(&c), ["0123456789", "line two", "three"]);
    assert_eq!(c.cursor_pos().0, 2, "the cursor stays with its line");
    // blank rows under the cursor go before text does
    let mut c = Console::with_size(10, 6);
    c.feed(b"a\r\nb");
    c.resize(10, 2);
    assert_eq!(c.max_scroll(), 0);
    assert_eq!(screen(&c), ["a", "b"]);
}

#[test]
fn a_reset_and_newline_mode() {
    let mut c = Console::with_size(10, 3);
    c.feed(b"\x1b[1;31mx\x1b[?25l\x1bc");
    assert_eq!(screen(&c), ["", "", ""]);
    assert!(c.view(3, 0).1.is_some());
    c.feed(b"a");
    assert_eq!(c.view(3, 0).0[0].cells[0].attr, Default::default());
    // a bare line feed returns the carriage unless asked not to
    assert_eq!(screen(&term(10, 3, "ab\ncd"))[1], "cd");
    assert_eq!(screen(&term(10, 3, "\x1b[20lab\ncd"))[1], "  cd");
}

#[test]
fn random_bytes_never_break_it() {
    let mut c = Console::with_size(13, 5);
    let mut x = 0x2545f4914f6cdd1du64;
    for round in 0..200 {
        let mut buf = Vec::new();
        for _ in 0..400 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            // plenty of escapes, digits, separators and finals among the noise
            let pool = b"\x1b\x1b[[;;0123456789?!?mHJKLMPX@ABCDrhlsu()#78cn \x08\t\r\n\xc3\xa9\xff";
            buf.push(if x % 3 == 0 { (x >> 16) as u8 } else { pool[(x >> 8) as usize % pool.len()] });
        }
        c.feed(&buf);
        if round % 17 == 0 {
            c.resize(3 + (x as usize >> 20) % 30, 1 + (x as usize >> 30) % 9);
        }
        let (cols, rows) = c.size();
        let (r, col) = c.cursor_pos();
        assert!(r < rows && col < cols, "cursor {r},{col} outside {cols}x{rows}");
        let _ = c.text();
        let _ = c.view(rows, round % 5);
        c.take_replies();
    }
}
