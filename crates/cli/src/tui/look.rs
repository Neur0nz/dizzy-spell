//! The colours of the terminal interface: those chosen in the window's Settings, on the terminal's
//! own background.

use appcore::tokens::{Rgba, Tokens};
use ratatui::style::{Color, Modifier, Style};

/// How many colours the terminal shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    Full,
    /// The 256 of xterm.
    Indexed,
    /// The person's own sixteen.
    Sixteen,
    /// None: `NO_COLOR` is set.
    None,
}

impl Depth {
    /// What the environment says (`var` reads a variable, none when it is empty).
    pub fn of(var: impl Fn(&str) -> Option<String>) -> Depth {
        if var("NO_COLOR").is_some() {
            return Depth::None;
        }
        let full = |v: String| v == "truecolor" || v == "24bit";
        // Windows' console has shown all of them since 2016, and names none in the environment.
        if cfg!(windows) || var("COLORTERM").is_some_and(full) || var("WT_SESSION").is_some() {
            return Depth::Full;
        }
        match var("TERM") {
            Some(t) if t.contains("256color") => Depth::Indexed,
            _ => Depth::Sixteen,
        }
    }
}

/// The style of each part of the screen.
#[derive(Debug, Clone, Copy)]
pub struct Look {
    /// Names, and what is typed.
    pub ink: Style,
    /// Sizes and dates, keys' words.
    pub muted: Style,
    /// Folders, counts, hints.
    pub faint: Style,
    /// The mark before the query.
    pub glass: Style,
    /// The bar at the selected row, and the suggestion Tab takes.
    pub accent: Style,
    pub live: Style,
    pub busy: Style,
    pub danger: Style,
    /// Edges.
    pub line: Style,
    /// Laid over what a line holds: the selected row, the titles and the bottom bar, a filter in
    /// the query.
    pub selected: Style,
    pub band: Style,
    pub filter: Style,
    /// The matched letters of a name.
    pub hit: Style,
}

impl Look {
    /// `t`: the window's colours, for a terminal that shows enough of them.
    pub fn new(t: &Tokens, depth: Depth) -> Look {
        let plain = Style::new();
        match depth {
            Depth::Full => Look::of(t, rgb),
            Depth::Indexed => Look::of(t, indexed),
            Depth::Sixteen => Look {
                ink: plain,
                muted: plain,
                faint: plain.add_modifier(Modifier::DIM),
                glass: plain.fg(Color::Yellow),
                accent: plain.fg(Color::Blue),
                live: plain.fg(Color::Green),
                busy: plain.fg(Color::Yellow),
                danger: plain.fg(Color::Red),
                line: plain.add_modifier(Modifier::DIM),
                selected: plain.add_modifier(Modifier::REVERSED),
                band: plain,
                filter: plain.add_modifier(Modifier::UNDERLINED),
                hit: plain.fg(Color::Yellow).add_modifier(Modifier::BOLD),
            },
            Depth::None => Look {
                ink: plain,
                muted: plain,
                faint: plain,
                glass: plain,
                accent: plain,
                live: plain,
                busy: plain,
                danger: plain.add_modifier(Modifier::BOLD),
                line: plain,
                selected: plain.add_modifier(Modifier::REVERSED),
                band: plain,
                filter: plain.add_modifier(Modifier::UNDERLINED),
                hit: plain.add_modifier(Modifier::BOLD | Modifier::UNDERLINED),
            },
        }
    }

    fn of(t: &Tokens, color: fn(Rgba) -> Color) -> Look {
        let fg = |c| Style::new().fg(color(c));
        let bg = |c| Style::new().bg(color(c));
        Look {
            ink: fg(t.ink),
            muted: fg(t.ink_muted),
            faint: fg(t.ink_faint),
            glass: fg(t.spark_strong).add_modifier(Modifier::BOLD),
            accent: fg(t.spell),
            live: fg(t.live),
            busy: fg(t.busy),
            danger: fg(t.danger),
            line: fg(t.border_strong),
            selected: bg(t.spell_soft),
            band: bg(t.surface_raised),
            filter: bg(t.surface_sunken),
            hit: fg(t.match_ink)
                .bg(color(t.match_bg))
                .add_modifier(Modifier::BOLD),
        }
    }
}

fn bytes(c: Rgba) -> [u8; 3] {
    [c.r, c.g, c.b].map(|v| (v * 255.0).round() as u8)
}

fn rgb(c: Rgba) -> Color {
    let [r, g, b] = bytes(c);
    Color::Rgb(r, g, b)
}

/// The nearest of xterm's 6x6x6 cube and its 24 greys.
fn indexed(c: Rgba) -> Color {
    const STEPS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let want = bytes(c);
    let far = |have: [u8; 3]| -> u32 {
        let d = |i: usize| u32::from(want[i].abs_diff(have[i])).pow(2);
        d(0) + d(1) + d(2)
    };
    let near = |v: u8| (0..6).min_by_key(|&i| v.abs_diff(STEPS[i])).unwrap_or(0);
    let [r, g, b] = want.map(near);
    let cube = (far([STEPS[r], STEPS[g], STEPS[b]]), 16 + 36 * r + 6 * g + b);
    let greys = (0..24).map(|i| (far([8 + 10 * i as u8; 3]), 232 + i));
    let best = greys.chain([cube]).min().unwrap_or(cube);
    Color::Indexed(best.1 as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_environment_says_how_many_colours_there_are() {
        let of = |vars: &[(&str, &str)]| {
            Depth::of(|k| {
                let found = vars.iter().find(|(n, _)| *n == k);
                found.map(|(_, v)| v.to_string())
            })
        };
        assert_eq!(
            of(&[("COLORTERM", "truecolor"), ("NO_COLOR", "1")]),
            Depth::None
        );
        assert_eq!(of(&[("COLORTERM", "truecolor")]), Depth::Full);
        if cfg!(unix) {
            assert_eq!(of(&[("TERM", "xterm-256color")]), Depth::Indexed);
            assert_eq!(of(&[("TERM", "linux")]), Depth::Sixteen);
        }
    }

    #[test]
    fn a_colour_takes_the_nearest_of_256() {
        assert_eq!(indexed(Rgba::hex(0xffffff)), Color::Indexed(231));
        assert_eq!(indexed(Rgba::hex(0x121212)), Color::Indexed(233));
        assert_eq!(indexed(Rgba::hex(0x5f87af)), Color::Indexed(67));
    }
}
