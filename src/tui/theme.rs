//! The colours and text styles of the interface, in one place. A theme is a set of named styles;
//! drawing asks for "the dim style" or "the changed-register style" and never for a colour, so
//! adding a theme (or making one for a terminal with unusual colours) is only a new function here.
//!
//! The 16 named colours follow the terminal's own palette, so the dark and light themes use them
//! where they can. What the terminal draws as "bright black" is often too faint to read (and in some
//! palettes it is the background), so the dim style is a grey from the 256-colour cube instead.

use ratatui::style::{Color, Modifier, Style};
use std::path::Path;
use std::str::FromStr;

/// The names a theme can be chosen by. `auto` is `mono` when `NO_COLOR` is set, else `dusk` when `$COLORTERM`
/// says the terminal does 24-bit colour (`truecolor` or `24bit`), else `dark`.
pub const THEMES: [&str; 7] = ["auto", "dark", "light", "contrast", "mono", "dusk", "custom"];

/// The name the file of a `custom` theme has, next to the settings file.
pub const CUSTOM_FILE: &str = "theme";

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Theme {
    /// Menu bar, dropdowns and buttons.
    pub bar: Style,
    /// The lit item of a bar, and the main button of a dialog.
    pub bar_lit: Style,
    /// An item of a bar that cannot be used now.
    pub bar_off: Style,
    /// Hints, notes and anything that should be there but not shout.
    pub dim: Style,
    pub err: Style,
    /// A note that needs a look: "scrolled back".
    pub warn: Style,
    /// A pane border, and the border and title of the pane that has the keyboard.
    pub border: Style,
    pub border_focus: Style,
    pub title_focus: Style,
    /// A dialog's border.
    pub dialog: Style,
    /// Names: registers, the "pc" label, folders.
    pub accent: Style,
    /// What changed since the last step (registers, memory bytes).
    pub changed: Style,
    /// Zero registers and zero bytes.
    pub zero: Style,
    /// The instruction the program counter is on, and the same when the machine has faulted.
    pub pc: Style,
    pub pc_fault: Style,
    /// A symbol line in the disassembly.
    pub label: Style,
    /// A breakpoint marker.
    pub bp: Style,
    /// Parts of an instruction.
    pub mnemonic: Style,
    pub reg: Style,
    pub imm: Style,
    pub target: Style,
    /// The words after a key in the hint line.
    pub hint_label: Style,
    /// The state at the left of the status line: paused, running, exited, faulted.
    pub pill: [Style; 4],
}

const fn fg(c: Color) -> Style {
    Style::new().fg(c)
}

const fn on(f: Color, b: Color) -> Style {
    Style::new().fg(f).bg(b)
}

/// A 24-bit colour from `0xRRGGBB`.
const fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

const GREY: Color = Color::Indexed(245);
const FAINT: Color = Color::Indexed(240);

impl Theme {
    /// The theme `name` stands for; an unknown name is `auto`.
    pub fn named(name: &str) -> Theme {
        match name {
            "dark" => Theme::dark(),
            "light" => Theme::light(),
            "contrast" => Theme::contrast(),
            "mono" => Theme::mono(),
            "dusk" => Theme::dusk(),
            _ => Theme::auto(std::env::var_os("NO_COLOR").as_deref(), std::env::var("COLORTERM").ok().as_deref()),
        }
    }

    /// What `auto` stands for: `mono` when `NO_COLOR` is set (and not empty), else `dusk` when
    /// `COLORTERM` says the terminal does 24-bit colour, else `dark`.
    fn auto(no_color: Option<&std::ffi::OsStr>, colorterm: Option<&str>) -> Theme {
        if no_color.is_some_and(|v| !v.is_empty()) {
            Theme::mono()
        } else if matches!(colorterm, Some("truecolor" | "24bit")) {
            Theme::dusk()
        } else {
            Theme::dark()
        }
    }

    /// Next (`forward`) or previous theme name after `name`, for the settings dialog.
    pub fn cycle(name: &str, forward: bool) -> &'static str {
        let i = THEMES.iter().position(|t| *t == name).unwrap_or(0);
        let n = THEMES.len();
        THEMES[if forward { (i + 1) % n } else { (i + n - 1) % n }]
    }

    /// The theme a setting stands for. `custom` reads the file `path` (see `from_text`).
    pub fn resolve(name: &str, path: Option<&Path>) -> Result<Theme, String> {
        if name != "custom" {
            return Ok(Theme::named(name));
        }
        let path = path.ok_or("no place to keep a theme file")?;
        let text = std::fs::read_to_string(path).map_err(|e| format!("custom theme {}: {e}", path.display()))?;
        Theme::from_text(&text).map_err(|e| format!("custom theme {}: {e}", path.display()))
    }

    /// A theme from text: one `name = style` per line, `#` for comments. `base = dark` (or light, contrast,
    /// mono, dusk) starts from one of the built-in themes, and should come first; the default base is `dark`.
    /// A style is a colour (a name like `cyan` or `lightred`, a number 0-255, or `#rrggbb`), then
    /// optionally `on` and a background, then any of bold, dim, italic, underline, reverse. For example:
    /// `border_focus = #ff8800 bold` or `bar = black on gray`.
    pub fn from_text(text: &str) -> Result<Theme, String> {
        let mut t = Theme::dark();
        for (n, line) in text.lines().enumerate() {
            let line = strip_comment(line);
            if line.is_empty() {
                continue;
            }
            let at = |e: String| format!("line {}: {e}", n + 1);
            let (name, value) = line.split_once('=').ok_or_else(|| at(format!("expected `name = style`, found `{line}`")))?;
            let (name, value) = (name.trim(), value.trim());
            if name == "base" {
                t = match value {
                    "dark" | "light" | "contrast" | "mono" | "dusk" => Theme::named(value),
                    _ => return Err(at(format!("base is dark, light, contrast, mono or dusk, not `{value}`"))),
                };
                continue;
            }
            let style = parse_style(value).map_err(at)?;
            *t.style_mut(name).ok_or_else(|| at(format!("no style called `{name}` (try {})", Theme::style_names().join(", "))))? = style;
        }
        Ok(t)
    }

    /// The style names a theme file can set.
    pub fn style_names() -> Vec<&'static str> {
        let mut t = Theme::dark();
        let mut v = Vec::new();
        for n in STYLE_NAMES {
            if t.style_mut(n).is_some() {
                v.push(n);
            }
        }
        v
    }

    fn style_mut(&mut self, name: &str) -> Option<&mut Style> {
        Some(match name {
            "bar" => &mut self.bar,
            "bar_lit" => &mut self.bar_lit,
            "bar_off" => &mut self.bar_off,
            "dim" => &mut self.dim,
            "err" => &mut self.err,
            "warn" => &mut self.warn,
            "border" => &mut self.border,
            "border_focus" => &mut self.border_focus,
            "title_focus" => &mut self.title_focus,
            "dialog" => &mut self.dialog,
            "accent" => &mut self.accent,
            "changed" => &mut self.changed,
            "zero" => &mut self.zero,
            "pc" => &mut self.pc,
            "pc_fault" => &mut self.pc_fault,
            "label" => &mut self.label,
            "bp" => &mut self.bp,
            "mnemonic" => &mut self.mnemonic,
            "reg" => &mut self.reg,
            "imm" => &mut self.imm,
            "target" => &mut self.target,
            "hint_label" => &mut self.hint_label,
            "paused" => &mut self.pill[0],
            "running" => &mut self.pill[1],
            "exited" => &mut self.pill[2],
            "faulted" => &mut self.pill[3],
            _ => return None,
        })
    }

    pub fn dark() -> Theme {
        Theme {
            bar: on(Color::Black, Color::Gray),
            bar_lit: on(Color::Black, Color::Cyan),
            bar_off: on(FAINT, Color::Gray),
            dim: fg(GREY),
            err: fg(Color::LightRed),
            warn: fg(Color::Yellow),
            border: fg(GREY),
            border_focus: fg(Color::Cyan),
            title_focus: fg(Color::Cyan).add_modifier(Modifier::BOLD),
            dialog: fg(Color::Cyan),
            accent: fg(Color::Cyan),
            changed: fg(Color::Yellow).add_modifier(Modifier::BOLD),
            zero: fg(FAINT),
            pc: fg(Color::LightGreen).add_modifier(Modifier::BOLD),
            pc_fault: fg(Color::LightRed).add_modifier(Modifier::BOLD),
            label: fg(Color::Yellow),
            bp: fg(Color::Red),
            mnemonic: fg(Color::LightBlue),
            reg: fg(Color::Green),
            imm: fg(Color::Magenta),
            target: fg(Color::Yellow),
            hint_label: fg(Color::Gray),
            pill: [on(Color::Black, Color::Yellow), on(Color::Black, Color::Green), on(Color::Black, Color::Cyan), on(Color::Black, Color::Red)],
        }
    }

    /// A true-colour theme for dark terminals: a muted blue-grey palette with one accent, where `dark`
    /// uses whatever the terminal's 16 colours happen to be. The menu bar and the dialogs are a dark
    /// surface a step lighter than the panes, not a bright bar, so the eye goes to the code and the
    /// pane that has the keyboard. Only the foreground of a pane is set, so the terminal's own
    /// background shows through (a dark one is assumed).
    pub fn dusk() -> Theme {
        let surface = rgb(0x262b3d);
        let text = rgb(0xa9b1d6);
        let accent = rgb(0x7aa2f7);
        let ink = rgb(0x16161e);
        let faint = rgb(0x464d6b);
        let red = rgb(0xf7768e);
        let amber = rgb(0xe0af68);
        let green = rgb(0x9ece6a);
        let cyan = rgb(0x7dcfff);
        Theme {
            bar: on(text, surface),
            bar_lit: on(ink, accent).add_modifier(Modifier::BOLD),
            bar_off: on(rgb(0x565f89), surface),
            dim: fg(rgb(0x6c7498)),
            err: fg(red),
            warn: fg(amber),
            border: fg(rgb(0x3b4261)),
            border_focus: fg(accent),
            title_focus: fg(accent).add_modifier(Modifier::BOLD),
            dialog: fg(accent),
            accent: fg(cyan),
            changed: fg(amber).add_modifier(Modifier::BOLD),
            zero: fg(faint),
            pc: on(green, rgb(0x1f2e2d)).add_modifier(Modifier::BOLD),
            pc_fault: on(red, rgb(0x321f2b)).add_modifier(Modifier::BOLD),
            label: fg(amber),
            bp: fg(red),
            mnemonic: fg(accent),
            reg: fg(rgb(0x73daca)),
            imm: fg(rgb(0xbb9af7)),
            target: fg(amber),
            hint_label: fg(rgb(0x8f98bd)),
            pill: [on(ink, amber), on(ink, green), on(ink, cyan), on(ink, red)],
        }
    }

    /// For a light background: no light colours (they vanish), and blue where the dark theme has cyan.
    pub fn light() -> Theme {
        Theme {
            bar: on(Color::White, Color::Indexed(238)),
            bar_lit: on(Color::White, Color::Blue),
            bar_off: on(Color::Indexed(247), Color::Indexed(238)),
            dim: fg(Color::Indexed(243)),
            err: fg(Color::Red),
            warn: fg(Color::Indexed(130)),
            border: fg(Color::Indexed(243)),
            border_focus: fg(Color::Blue),
            title_focus: fg(Color::Blue).add_modifier(Modifier::BOLD),
            dialog: fg(Color::Blue),
            accent: fg(Color::Blue),
            changed: fg(Color::Indexed(130)).add_modifier(Modifier::BOLD),
            zero: fg(Color::Indexed(249)),
            pc: fg(Color::Green).add_modifier(Modifier::BOLD),
            pc_fault: fg(Color::Red).add_modifier(Modifier::BOLD),
            label: fg(Color::Indexed(130)),
            bp: fg(Color::Red),
            mnemonic: fg(Color::Blue),
            reg: fg(Color::Indexed(28)),
            imm: fg(Color::Magenta),
            target: fg(Color::Indexed(130)),
            hint_label: fg(Color::Indexed(240)),
            pill: [on(Color::White, Color::Indexed(130)), on(Color::White, Color::Indexed(28)), on(Color::White, Color::Blue), on(Color::White, Color::Red)],
        }
    }

    /// Bold, bright and plain: for a screen that is hard to read, or a projector.
    pub fn contrast() -> Theme {
        let bold = Modifier::BOLD;
        Theme {
            bar: on(Color::Black, Color::White).add_modifier(bold),
            bar_lit: on(Color::Black, Color::Yellow).add_modifier(bold),
            bar_off: on(Color::Gray, Color::White),
            dim: fg(Color::Gray),
            err: fg(Color::LightRed).add_modifier(bold),
            warn: fg(Color::LightYellow).add_modifier(bold),
            border: fg(Color::White),
            border_focus: fg(Color::LightYellow).add_modifier(bold),
            title_focus: on(Color::Black, Color::LightYellow).add_modifier(bold),
            dialog: fg(Color::LightYellow).add_modifier(bold),
            accent: fg(Color::LightCyan).add_modifier(bold),
            changed: fg(Color::LightYellow).add_modifier(bold),
            zero: fg(Color::Gray),
            pc: on(Color::Black, Color::LightGreen).add_modifier(bold),
            pc_fault: on(Color::Black, Color::LightRed).add_modifier(bold),
            label: fg(Color::LightYellow),
            bp: fg(Color::LightRed).add_modifier(bold),
            mnemonic: fg(Color::LightCyan).add_modifier(bold),
            reg: fg(Color::LightGreen),
            imm: fg(Color::LightMagenta),
            target: fg(Color::LightYellow),
            hint_label: fg(Color::White),
            pill: [
                on(Color::Black, Color::LightYellow).add_modifier(bold),
                on(Color::Black, Color::LightGreen).add_modifier(bold),
                on(Color::Black, Color::LightCyan).add_modifier(bold),
                on(Color::Black, Color::LightRed).add_modifier(bold),
            ],
        }
    }

    /// No colours at all, only reverse, bold, dim and underline: for `NO_COLOR` and monochrome terminals.
    pub fn mono() -> Theme {
        let rev = Style::new().add_modifier(Modifier::REVERSED);
        let bold = Style::new().add_modifier(Modifier::BOLD);
        let dim = Style::new().add_modifier(Modifier::DIM);
        Theme {
            bar: rev,
            bar_lit: rev.add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            bar_off: rev.add_modifier(Modifier::DIM),
            dim,
            err: bold.add_modifier(Modifier::UNDERLINED),
            warn: bold,
            border: Style::new(),
            border_focus: bold,
            title_focus: rev.add_modifier(Modifier::BOLD),
            dialog: bold,
            accent: Style::new(),
            changed: bold.add_modifier(Modifier::UNDERLINED),
            zero: dim,
            pc: rev.add_modifier(Modifier::BOLD),
            pc_fault: rev.add_modifier(Modifier::BOLD | Modifier::SLOW_BLINK),
            label: bold,
            bp: bold,
            mnemonic: bold,
            reg: Style::new(),
            imm: Style::new(),
            target: Style::new().add_modifier(Modifier::UNDERLINED),
            hint_label: Style::new(),
            pill: [rev, rev.add_modifier(Modifier::BOLD), rev, rev.add_modifier(Modifier::BOLD | Modifier::SLOW_BLINK)],
        }
    }
}

const STYLE_NAMES: [&str; 26] = [
    "bar", "bar_lit", "bar_off", "dim", "err", "warn", "border", "border_focus", "title_focus", "dialog", "accent", "changed", "zero", "pc",
    "pc_fault", "label", "bp", "mnemonic", "reg", "imm", "target", "hint_label", "paused", "running", "exited", "faulted",
];

/// The line without its comment. `#` starts one at the start of a line, or when whitespace or the end
/// follows it (`dim = 244 # faint`); `#ff8800` is a colour.
fn strip_comment(line: &str) -> &str {
    let b = line.as_bytes();
    for (i, &c) in b.iter().enumerate() {
        if c == b'#' && (i == 0 || b[i - 1].is_ascii_whitespace()) && b.get(i + 1).is_none_or(|n| n.is_ascii_whitespace()) || c == b'#' && line[..i].trim().is_empty() {
            return line[..i].trim();
        }
    }
    line.trim()
}

/// `cyan`, `black on gray bold`, `#ff8800 underline`, `245 dim`.
fn parse_style(text: &str) -> Result<Style, String> {
    let mut style = Style::new();
    let mut words = text.split_whitespace().peekable();
    let colour = |w: &str| Color::from_str(w).map_err(|_| format!("`{w}` is not a colour (a name like cyan, a number 0-255 or #rrggbb)"));
    let mut first = true;
    while let Some(w) = words.next() {
        match w {
            "on" => {
                let bg = words.next().ok_or("`on` needs a background colour")?;
                style = style.bg(colour(bg)?);
            }
            "bold" => style = style.add_modifier(Modifier::BOLD),
            "dim" => style = style.add_modifier(Modifier::DIM),
            "italic" => style = style.add_modifier(Modifier::ITALIC),
            "underline" => style = style.add_modifier(Modifier::UNDERLINED),
            "reverse" => style = style.add_modifier(Modifier::REVERSED),
            "none" if first => {}
            _ if first => style = style.fg(colour(w)?),
            _ => return Err(format!("`{w}` is not bold, dim, italic, underline, reverse or `on colour`")),
        }
        first = false;
    }
    Ok(style)
}

impl Default for Theme {
    fn default() -> Theme {
        Theme::named("auto")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_name_has_a_theme_and_cycling_visits_them_all() {
        let mut name = "auto";
        let mut seen = Vec::new();
        for _ in 0..THEMES.len() {
            seen.push(name);
            let _ = Theme::named(name);
            name = Theme::cycle(name, true);
        }
        assert_eq!(name, "auto", "it comes back round");
        assert_eq!(seen, THEMES);
        assert_eq!(Theme::cycle("auto", false), "custom");
        assert_eq!(Theme::named("nonsense"), Theme::named("auto"));
    }

    #[test]
    fn auto_is_mono_without_colour_dusk_with_true_colour_and_dark_otherwise() {
        use std::ffi::OsStr;
        let auto = Theme::auto;
        assert_eq!(auto(None, None), Theme::dark());
        assert_eq!(auto(None, Some("256color")), Theme::dark());
        assert_eq!(auto(None, Some("truecolor")), Theme::dusk());
        assert_eq!(auto(None, Some("24bit")), Theme::dusk());
        assert_eq!(auto(Some(OsStr::new("1")), Some("truecolor")), Theme::mono(), "NO_COLOR wins");
        assert_eq!(auto(Some(OsStr::new("")), Some("truecolor")), Theme::dusk(), "an empty NO_COLOR does not count");
    }

    #[test]
    fn a_theme_file_changes_named_styles_from_a_base() {
        let t = Theme::from_text("# mine\nbase = light\nborder_focus = #ff8800 bold\nbar = black on gray\nzero = 244 dim # faint\npaused = white on red\n").unwrap();
        assert_eq!(t.border_focus, Style::new().fg(Color::Rgb(255, 136, 0)).add_modifier(Modifier::BOLD));
        assert_eq!(t.bar, Style::new().fg(Color::Black).bg(Color::Gray));
        assert_eq!(t.zero, Style::new().fg(Color::Indexed(244)).add_modifier(Modifier::DIM));
        assert_eq!(t.pill[0], Style::new().fg(Color::White).bg(Color::Red));
        assert_eq!(t.reg, Theme::light().reg, "what is not set comes from the base");
        assert_eq!(Theme::from_text("").unwrap(), Theme::dark());
        assert_eq!(Theme::from_text("  \n# nothing\n").unwrap(), Theme::dark());
    }

    #[test]
    fn a_bad_theme_file_says_which_line_and_what_is_wrong() {
        let e = |t: &str| Theme::from_text(t).unwrap_err();
        assert!(e("dim = cyan\nbogus = red").contains("line 2") && e("bogus = red").contains("no style called `bogus`"));
        assert!(e("dim = notacolour").contains("not a colour"));
        assert!(e("dim = cyan sparkly").contains("sparkly"));
        assert!(e("dim cyan").contains("expected"));
        assert!(e("base = purple").contains("base is"));
        assert!(e("dim = cyan on").contains("`on` needs"));
        // every name that is listed can be set
        for n in Theme::style_names() {
            Theme::from_text(&format!("{n} = red")).unwrap();
        }
        assert_eq!(Theme::style_names().len(), 26);
    }

    #[test]
    fn a_custom_theme_comes_from_its_file() {
        let dir = std::env::temp_dir().join(format!("pebble-theme-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(CUSTOM_FILE);
        assert!(Theme::resolve("custom", Some(&file)).unwrap_err().contains("custom theme"), "no file");
        std::fs::write(&file, "dim = green\n").unwrap();
        assert_eq!(Theme::resolve("custom", Some(&file)).unwrap().dim, Style::new().fg(Color::Green));
        assert_eq!(Theme::resolve("light", Some(&file)).unwrap(), Theme::light(), "other names ignore the file");
        std::fs::write(&file, "dim = nope\n").unwrap();
        assert!(Theme::resolve("custom", Some(&file)).unwrap_err().contains("line 1"));
        assert!(Theme::resolve("custom", None).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_mono_theme_has_no_colours() {
        let m = Theme::mono();
        let all = [m.bar, m.bar_lit, m.dim, m.err, m.border, m.border_focus, m.accent, m.changed, m.pc, m.mnemonic, m.reg, m.imm, m.target];
        assert!(all.iter().all(|s| s.fg.is_none() && s.bg.is_none()));
        assert!(m.pill.iter().all(|s| s.fg.is_none() && s.bg.is_none()));
    }
}
