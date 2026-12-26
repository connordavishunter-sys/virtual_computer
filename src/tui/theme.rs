//! The colours and text styles of the interface, in one place. A theme is a set of named styles;
//! drawing asks for "the dim style" or "the changed-register style" and never for a colour, so
//! adding a theme (or making one for a terminal with unusual colours) is only a new function here.
//!
//! The 16 named colours follow the terminal's own palette, so the dark and light themes use them
//! where they can. What the terminal draws as "bright black" is often too faint to read (and in some
//! palettes it is the background), so the dim style is a grey from the 256-colour cube instead.

use ratatui::style::{Color, Modifier, Style};

/// The names a theme can be chosen by (`auto` is `dark`, or `mono` when `NO_COLOR` is set).
pub const THEMES: [&str; 5] = ["auto", "dark", "light", "contrast", "mono"];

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
            _ if std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) => Theme::mono(),
            _ => Theme::dark(),
        }
    }

    /// Next (`forward`) or previous theme name after `name`, for the settings dialog.
    pub fn cycle(name: &str, forward: bool) -> &'static str {
        let i = THEMES.iter().position(|t| *t == name).unwrap_or(0);
        let n = THEMES.len();
        THEMES[if forward { (i + 1) % n } else { (i + n - 1) % n }]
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
        assert_eq!(Theme::cycle("auto", false), "mono");
        assert_eq!(Theme::named("nonsense"), Theme::named("auto"));
    }

    #[test]
    fn the_mono_theme_has_no_colours() {
        let m = Theme::mono();
        let all = [m.bar, m.bar_lit, m.dim, m.err, m.border, m.border_focus, m.accent, m.changed, m.pc, m.mnemonic, m.reg, m.imm, m.target];
        assert!(all.iter().all(|s| s.fg.is_none() && s.bg.is_none()));
        assert!(m.pill.iter().all(|s| s.fg.is_none() && s.bg.is_none()));
    }
}
