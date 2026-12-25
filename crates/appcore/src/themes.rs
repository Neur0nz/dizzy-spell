//! The choices of Settings > Appearance: a colour set, an accent, pure black and more contrast,
//! and the colours (`Tokens`) they come to in the light and the dark theme.
//!
//! A set is a few seeds, and the other colours follow from them, moved until they can be read
//! (`towards`): so any accent, also one the system gives, works on any set. The app's own look
//! (`Set::Dizzy`) is `tokens::LIGHT` and `tokens::DARK` as they stand.

use crate::store;
use crate::tokens::{Rgba, Tokens, DARK, LIGHT};

const WHITE: Rgba = Rgba::hex(0xffffff);
const BLACK: Rgba = Rgba::hex(0);

/// A family of colours with a light and a dark side.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Set {
    #[default]
    Dizzy,
    Paper,
    Pine,
    Catppuccin,
    Nord,
    Gruvbox,
}

impl Set {
    pub const ALL: [Set; 6] = [
        Set::Dizzy,
        Set::Paper,
        Set::Pine,
        Set::Catppuccin,
        Set::Nord,
        Set::Gruvbox,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Set::Dizzy => "Dizzy",
            Set::Paper => "Paper",
            Set::Pine => "Pine",
            Set::Catppuccin => "Catppuccin",
            Set::Nord => "Nord",
            Set::Gruvbox => "Gruvbox",
        }
    }

    /// Its name in the preferences file, and in Android's resources.
    pub fn id(self) -> &'static str {
        match self {
            Set::Dizzy => "dizzy",
            Set::Paper => "paper",
            Set::Pine => "pine",
            Set::Catppuccin => "catppuccin",
            Set::Nord => "nord",
            Set::Gruvbox => "gruvbox",
        }
    }

    /// Its colours, with nothing else chosen.
    pub fn tokens(self, dark: bool) -> Tokens {
        let seeds = match (self, dark) {
            (Set::Dizzy, false) => return LIGHT,
            (Set::Dizzy, true) => return DARK,
            (Set::Paper, false) => &PAPER.0,
            (Set::Paper, true) => &PAPER.1,
            (Set::Pine, false) => &PINE.0,
            (Set::Pine, true) => &PINE.1,
            (Set::Catppuccin, false) => &CATPPUCCIN.0,
            (Set::Catppuccin, true) => &CATPPUCCIN.1,
            (Set::Nord, false) => &NORD.0,
            (Set::Nord, true) => &NORD.1,
            (Set::Gruvbox, false) => &GRUVBOX.0,
            (Set::Gruvbox, true) => &GRUVBOX.1,
        };
        grow(seeds, dark)
    }
}

/// What the selected row, links, switches and the main button are coloured in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Accent {
    /// The set's own.
    #[default]
    Own,
    /// The one chosen in the system's settings; the set's own where it has none.
    System,
    Blue,
    Teal,
    Green,
    Orange,
    Rose,
    Violet,
    Graphite,
}

impl Accent {
    pub const ALL: [Accent; 9] = [
        Accent::Own,
        Accent::System,
        Accent::Blue,
        Accent::Teal,
        Accent::Green,
        Accent::Orange,
        Accent::Rose,
        Accent::Violet,
        Accent::Graphite,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Accent::Own => "Theme's own",
            Accent::System => "System's",
            Accent::Blue => "Blue",
            Accent::Teal => "Teal",
            Accent::Green => "Green",
            Accent::Orange => "Orange",
            Accent::Rose => "Rose",
            Accent::Violet => "Violet",
            Accent::Graphite => "Graphite",
        }
    }

    /// Its name in the preferences file.
    pub fn id(self) -> &'static str {
        match self {
            Accent::Own => "own",
            Accent::System => "system",
            Accent::Blue => "blue",
            Accent::Teal => "teal",
            Accent::Green => "green",
            Accent::Orange => "orange",
            Accent::Rose => "rose",
            Accent::Violet => "violet",
            Accent::Graphite => "graphite",
        }
    }

    /// The colour itself in the light and in the dark theme; none for `Own` and `System`, which
    /// have it from elsewhere.
    pub fn colours(self) -> Option<(Rgba, Rgba)> {
        let (light, dark) = match self {
            Accent::Own | Accent::System => return None,
            Accent::Blue => (0x1850b8, 0x7aa9ff),
            Accent::Teal => (0x0b6b70, 0x4fc4c4),
            Accent::Green => (0x23703f, 0x6fcf90),
            Accent::Orange => (0xa8480c, 0xff9f5e),
            Accent::Rose => (0xb0305f, 0xff8fb0),
            Accent::Violet => (0x6a3fc0, 0xb79bff),
            Accent::Graphite => (0x4b5563, 0xb4bcc9),
        };
        Some((Rgba::hex(light), Rgba::hex(dark)))
    }
}

/// What the system says of the look of apps.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct System {
    pub accent: Option<Rgba>,
    /// It asks for more contrast.
    pub contrast: bool,
}

impl System {
    /// As kept for the next start (`store::PREF_SYSTEM_LOOK`), whose first window opens before
    /// the system has answered: `1850b8,contrast`.
    pub fn format(self) -> String {
        let accent = self.accent.map(|c| {
            let b = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            format!("{:02x}{:02x}{:02x}", b(c.r), b(c.g), b(c.b))
        });
        let contrast = self.contrast.then(|| "contrast".to_string());
        let said: Vec<String> = accent.into_iter().chain(contrast).collect();
        said.join(",")
    }

    pub fn parse(said: &str) -> System {
        let mut system = System::default();
        for word in said.split(',') {
            if word == "contrast" {
                system.contrast = true;
            } else if word.len() == 6 {
                system.accent = u32::from_str_radix(word, 16).ok().map(Rgba::hex);
            }
        }
        system
    }
}

/// All that is chosen of the colours, but for light or dark.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Look {
    pub set: Set,
    pub accent: Accent,
    /// The dark theme on a black ground.
    pub black: bool,
    /// More contrast chosen here; the system can ask for it too (`more_contrast`).
    pub contrast: bool,
    pub system: System,
}

impl Look {
    /// The choices kept in the preferences, each its default where `said` has none.
    pub fn parse(said: impl Fn(&str) -> Option<String>) -> Look {
        let set = said(store::PREF_COLOURS);
        let accent = said(store::PREF_ACCENT);
        let on = |key| said(key).as_deref() == Some("on");
        Look {
            set: Set::ALL
                .into_iter()
                .find(|s| Some(s.id()) == set.as_deref())
                .unwrap_or_default(),
            accent: Accent::ALL
                .into_iter()
                .find(|a| Some(a.id()) == accent.as_deref())
                .unwrap_or_default(),
            black: on(store::PREF_BLACK),
            contrast: on(store::PREF_CONTRAST),
            system: said(store::PREF_SYSTEM_LOOK)
                .map(|s| System::parse(&s))
                .unwrap_or_default(),
        }
    }

    /// Each preference it is kept as, and its value.
    pub fn format(&self) -> [(&'static str, String); 5] {
        let switch = |on: bool| if on { "on" } else { "off" }.to_string();
        [
            (store::PREF_COLOURS, self.set.id().into()),
            (store::PREF_ACCENT, self.accent.id().into()),
            (store::PREF_BLACK, switch(self.black)),
            (store::PREF_CONTRAST, switch(self.contrast)),
            (store::PREF_SYSTEM_LOOK, self.system.format()),
        ]
    }

    pub fn more_contrast(&self) -> bool {
        self.contrast || self.system.contrast
    }

    /// The name of what is behind everything, which Android's start screen has as a style
    /// (`res/values/themes.xml`).
    pub fn ground(&self) -> String {
        match (self.more_contrast(), self.black) {
            (true, _) => "contrast".into(),
            (false, true) => format!("{}_black", self.set.id()),
            (false, false) => self.set.id().into(),
        }
    }

    /// The colours it comes to.
    pub fn tokens(&self, dark: bool) -> Tokens {
        let mut t = self.set.tokens(dark);
        if self.black && dark {
            t = blackened(t);
        }
        let accent = match self.accent {
            Accent::System => self.system.accent.map(|c| (c, c)),
            chosen => chosen.colours(),
        };
        if let Some((light, dark)) = accent {
            t = accented(t, light, dark);
        }
        if self.more_contrast() {
            t = contrasted(t);
        }
        t
    }
}

/// The theme of every window: light or dark, and the look.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Theming {
    pub dark: bool,
    /// Whether light or dark follows the system's (no choice kept, or "System" in Settings).
    pub follows: bool,
    pub look: Look,
}

impl Theming {
    pub fn tokens(&self) -> Tokens {
        self.look.tokens(self.dark)
    }
}

/// WCAG's relative luminance.
fn luminance(c: Rgba) -> f32 {
    let linear = |v: f32| match v {
        v if v <= 0.04045 => v / 12.92,
        v => ((v + 0.055) / 1.055).powf(2.4),
    };
    0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b)
}

/// WCAG's contrast ratio of two opaque colours, 1 to 21.
pub fn contrast(a: Rgba, b: Rgba) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// `c`, moved to `end` no further than it takes for a contrast of `want` with each of `on`.
fn towards(c: Rgba, end: Rgba, on: &[Rgba], want: f32) -> Rgba {
    (0..=50)
        .map(|i| c.mix(end, i as f32 / 50.0))
        .find(|&c| on.iter().all(|&g| contrast(c, g) >= want))
        .unwrap_or(end)
}

/// What a set gives of one side.
struct Seeds {
    ground: u32,
    surface: u32,
    raised: u32,
    sunken: u32,
    hairline: u32,
    border: u32,
    ink: u32,
    muted: u32,
    faint: u32,
    accent: u32,
    live: u32,
    busy: u32,
    danger: u32,
    /// Behind a match, and in the dark theme its letters and the search glass.
    mark: u32,
}

/// One side of a set, from its seeds.
fn grow(s: &Seeds, dark: bool) -> Tokens {
    let hex = Rgba::hex;
    let end = if dark { WHITE } else { BLACK };
    let (ground, surface) = (hex(s.ground), hex(s.surface));
    let (accent, mark) = (hex(s.accent), hex(s.mark));
    let both = [ground, surface];
    let ink = towards(hex(s.ink), end, &[surface, hex(s.sunken)], 9.0);
    let spell_soft = surface.mix(accent, if dark { 0.24 } else { 0.15 });
    let hover = match dark {
        true => surface.mix(ink, 0.05),
        false => surface.mix(accent, 0.06),
    };
    let under = [ground, surface, hex(s.sunken), spell_soft];
    let ink_muted = towards(hex(s.muted), ink, &under, 5.5);
    let ink_faint = towards(hex(s.faint), ink, &[ground, surface, hover], 4.5);
    let border_strong = towards(hex(s.border), ink, &[surface], 3.2);
    let spell = towards(accent, end, &both, 4.5);
    let status = |c: u32| towards(hex(c), end, &both, 4.5);
    let hairline = hex(s.hairline);
    let match_bg = surface.mix(mark, if dark { 0.26 } else { 0.32 });
    let match_ink = match dark {
        true => towards(mark, WHITE, &[match_bg], 5.5),
        false => ink,
    };
    let glass = if dark { mark } else { hex(s.busy) };
    let spark_strong = towards(glass, end, &[surface], 3.5);
    // A pale accent has dark words on it.
    let on_spell = match dark {
        true => towards(ground, BLACK, &[spell], 5.0),
        false => WHITE,
    };
    let overlay = match dark {
        true => surface.mix(ink, 0.065),
        false => surface,
    };
    Tokens {
        dark,
        ground,
        surface,
        surface_raised: hex(s.raised),
        surface_sunken: hex(s.sunken),
        hairline,
        border_strong,
        ink,
        ink_muted,
        ink_faint,
        spell,
        spell_fill: spell,
        on_spell,
        on_spell_muted: on_spell,
        spell_soft,
        spark: match_bg,
        on_spark: match_ink,
        spark_strong,
        spark_lit: spark_strong.mix(WHITE, 0.3),
        live: status(s.live),
        busy: status(s.busy),
        offline: ink_faint,
        danger: status(s.danger),
        cap_bg: if dark { hover } else { surface },
        cap_border: hairline.mix(border_strong, 0.3),
        cap_ink: ink_muted,
        match_bg,
        match_ink,
        hover,
        hover_overlay: if dark { overlay.mix(ink, 0.055) } else { hover },
        divider: hairline,
        overlay,
        overlay_edge: if dark {
            overlay.mix(ink, 0.11)
        } else {
            hairline
        },
        // Told apart with every kind of colour vision as they are: no set has its own.
        kinds: if dark { DARK.kinds } else { LIGHT.kinds },
    }
}

/// A dark `t` on black: what lies on the ground keeps some of its lift.
fn blackened(t: Tokens) -> Tokens {
    let dim = |c: Rgba, keep: f32| BLACK.mix(c, keep);
    Tokens {
        ground: BLACK,
        surface: BLACK,
        surface_raised: dim(t.surface_raised, 0.6),
        surface_sunken: dim(t.surface_sunken, 0.8),
        hairline: dim(t.hairline, 0.9),
        divider: dim(t.divider, 0.8),
        hover: dim(t.hover, 0.7),
        cap_bg: dim(t.cap_bg, 0.7),
        overlay: dim(t.overlay, 0.7),
        overlay_edge: dim(t.overlay_edge, 0.9),
        hover_overlay: dim(t.hover_overlay, 0.8),
        spell_soft: dim(t.spell_soft, 0.9),
        ..t
    }
}

/// `t` with another accent: `light` in a light theme and under white words, `dark` in a dark one.
fn accented(t: Tokens, light: Rgba, dark: Rgba) -> Tokens {
    let (accent, end) = if t.dark {
        (dark, WHITE)
    } else {
        (light, BLACK)
    };
    // The tints are of what can be seen: a system's accent may be black, or white.
    let spell = towards(accent, end, &[t.surface, t.ground], 4.5);
    let spell_soft = t.surface.mix(spell, if t.dark { 0.2 } else { 0.14 });
    let t = Tokens {
        spell,
        spell_fill: towards(light, BLACK, &[WHITE], 5.0),
        on_spell: WHITE,
        on_spell_muted: WHITE,
        spell_soft,
        ink_muted: towards(t.ink_muted, t.ink, &[spell_soft], 5.5),
        ..t
    };
    if t.dark {
        return t;
    }
    let hover = t.surface.mix(spell, 0.07);
    Tokens {
        hover,
        hover_overlay: hover,
        ink_faint: towards(t.ink_faint, t.ink, &[hover], 4.5),
        ..t
    }
}

/// `t` on black or white, with text at 7:1 or more and outlines that are plainly there.
fn contrasted(t: Tokens) -> Tokens {
    let hex = Rgba::hex;
    let end = if t.dark { WHITE } else { BLACK };
    let ground = if t.dark { BLACK } else { WHITE };
    let strong = |c: Rgba| towards(c, end, &[ground], 8.0);
    let spell = strong(t.spell);
    let marked = Tokens {
        ground,
        surface: ground,
        spell,
        spell_fill: towards(t.spell_fill, BLACK, &[WHITE], 7.0),
        on_spell: WHITE,
        on_spell_muted: WHITE,
        spark_strong: strong(t.spark_strong),
        spark_lit: strong(t.spark_lit),
        live: strong(t.live),
        busy: strong(t.busy),
        danger: strong(t.danger),
        match_bg: hex(0xffd84a),
        match_ink: BLACK,
        cap_bg: ground,
        ..t
    };
    if t.dark {
        Tokens {
            surface_raised: hex(0x101010),
            surface_sunken: hex(0x1c1c1c),
            hairline: hex(0x8a8a8a),
            divider: hex(0x8a8a8a),
            border_strong: hex(0xd0d0d0),
            ink: WHITE,
            ink_muted: hex(0xececec),
            ink_faint: hex(0xd4d4d4),
            offline: hex(0xd4d4d4),
            spell_soft: towards(spell, BLACK, &[WHITE], 10.0),
            hover: hex(0x262626),
            overlay: hex(0x0c0c0c),
            overlay_edge: hex(0xd0d0d0),
            hover_overlay: hex(0x2c2c2c),
            cap_border: hex(0xb0b0b0),
            cap_ink: WHITE,
            ..marked
        }
    } else {
        let hover = WHITE.mix(spell, 0.1);
        Tokens {
            surface_raised: WHITE,
            surface_sunken: hex(0xe8e8e8),
            hairline: hex(0x6a6a6a),
            divider: hex(0x6a6a6a),
            border_strong: hex(0x303030),
            ink: BLACK,
            ink_muted: hex(0x1f1f1f),
            ink_faint: hex(0x383838),
            offline: hex(0x383838),
            spell_soft: WHITE.mix(spell, 0.24),
            hover,
            overlay: WHITE,
            overlay_edge: hex(0x303030),
            hover_overlay: hover,
            cap_border: hex(0x505050),
            cap_ink: BLACK,
            ..marked
        }
    }
}

/// Warm, with teal.
static PAPER: (Seeds, Seeds) = (
    Seeds {
        ground: 0xefe7d8,
        surface: 0xfbf6ec,
        raised: 0xf5eee0,
        sunken: 0xe6dcc9,
        hairline: 0xdccfb8,
        border: 0x8a7c66,
        ink: 0x2a2118,
        muted: 0x5c4f3f,
        faint: 0x75664f,
        accent: 0x11605f,
        live: 0x3f7030,
        busy: 0x9a5200,
        danger: 0xad3022,
        mark: 0xf0c050,
    },
    Seeds {
        ground: 0x14110d,
        surface: 0x1b1713,
        raised: 0x231e19,
        sunken: 0x2d2720,
        hairline: 0x353028,
        border: 0x80735f,
        ink: 0xf3ebdd,
        muted: 0xc9bda9,
        faint: 0xa39782,
        accent: 0x62c4b9,
        live: 0x8cc07a,
        busy: 0xe8a552,
        danger: 0xf0806a,
        mark: 0xf0bf5a,
    },
);

/// Green.
static PINE: (Seeds, Seeds) = (
    Seeds {
        ground: 0xe6ede6,
        surface: 0xf8fbf7,
        raised: 0xeff5ee,
        sunken: 0xd9e4d9,
        hairline: 0xcad8ca,
        border: 0x728572,
        ink: 0x15211a,
        muted: 0x465a4c,
        faint: 0x5d7163,
        accent: 0x22683f,
        live: 0x1c7a50,
        busy: 0x96590a,
        danger: 0xb83a30,
        mark: 0xf2cd5c,
    },
    Seeds {
        ground: 0x0a120e,
        surface: 0x101a15,
        raised: 0x17241d,
        sunken: 0x203028,
        hairline: 0x263830,
        border: 0x64796c,
        ink: 0xe9f3ec,
        muted: 0xb2c5b8,
        faint: 0x8aa093,
        accent: 0x74cf98,
        live: 0x5cc6a0,
        busy: 0xeab04e,
        danger: 0xff8375,
        mark: 0xf2c75c,
    },
);

/// Catppuccin's Latte and Mocha, with its mauve (github.com/catppuccin/palette, MIT).
static CATPPUCCIN: (Seeds, Seeds) = (
    Seeds {
        ground: 0xe6e9ef,
        surface: 0xeff1f5,
        raised: 0xe6e9ef,
        sunken: 0xdce0e8,
        hairline: 0xccd0da,
        border: 0x8c8fa1,
        ink: 0x4c4f69,
        muted: 0x6c6f85,
        faint: 0x7c7f93,
        accent: 0x8839ef,
        live: 0x40a02b,
        busy: 0xfe640b,
        danger: 0xd20f39,
        mark: 0xdf8e1d,
    },
    Seeds {
        ground: 0x11111b,
        surface: 0x1e1e2e,
        raised: 0x262639,
        sunken: 0x313244,
        hairline: 0x313244,
        border: 0x6c7086,
        ink: 0xcdd6f4,
        muted: 0xa6adc8,
        faint: 0x9399b2,
        accent: 0xcba6f7,
        live: 0xa6e3a1,
        busy: 0xfab387,
        danger: 0xf38ba8,
        mark: 0xf9e2af,
    },
);

/// Nord (github.com/nordtheme/nord, MIT), whose light side is made here from its Snow Storm.
static NORD: (Seeds, Seeds) = (
    Seeds {
        ground: 0xe5e9f0,
        surface: 0xf7f9fb,
        raised: 0xeceff4,
        sunken: 0xdde3ec,
        hairline: 0xd8dee9,
        border: 0x7b88a1,
        ink: 0x2e3440,
        muted: 0x4c566a,
        faint: 0x616e88,
        accent: 0x4a6d99,
        live: 0x5c7a45,
        busy: 0xa8603f,
        danger: 0xad4a55,
        mark: 0xebcb8b,
    },
    Seeds {
        ground: 0x272c36,
        surface: 0x2e3440,
        raised: 0x353c4a,
        sunken: 0x3b4252,
        hairline: 0x434c5e,
        border: 0x7b88a1,
        ink: 0xeceff4,
        muted: 0xd8dee9,
        faint: 0xa3adbf,
        accent: 0x88c0d0,
        live: 0xa3be8c,
        busy: 0xebcb8b,
        danger: 0xe08b93,
        mark: 0xebcb8b,
    },
);

/// Gruvbox, medium contrast (github.com/morhetz/gruvbox, MIT).
static GRUVBOX: (Seeds, Seeds) = (
    Seeds {
        ground: 0xf2e5bc,
        surface: 0xfbf1c7,
        raised: 0xf6ebc0,
        sunken: 0xebdbb2,
        hairline: 0xd5c4a1,
        border: 0x928374,
        ink: 0x3c3836,
        muted: 0x504945,
        faint: 0x7c6f64,
        accent: 0x076678,
        live: 0x79740e,
        busy: 0xaf3a03,
        danger: 0x9d0006,
        mark: 0xfabd2f,
    },
    Seeds {
        ground: 0x1d2021,
        surface: 0x282828,
        raised: 0x32302f,
        sunken: 0x3c3836,
        hairline: 0x504945,
        border: 0x928374,
        ink: 0xebdbb2,
        muted: 0xd5c4a1,
        faint: 0xa89984,
        accent: 0x83a598,
        live: 0xb8bb26,
        busy: 0xfe8019,
        danger: 0xfb4934,
        mark: 0xfabd2f,
    },
);

#[cfg(test)]
mod tests {
    use super::*;

    /// Every look there is, with accents the system may give.
    fn looks() -> Vec<(String, Tokens)> {
        let mut all = Vec::new();
        let given = [0xffff00, 0x000000, 0xffffff, 0xff0000, 0x0078d4].map(Rgba::hex);
        let mut accents = Accent::ALL.map(|a| (a, None)).to_vec();
        accents.extend(given.map(|c| (Accent::System, Some(c))));
        for set in Set::ALL {
            for (accent, said) in &accents {
                for i in 0..8 {
                    let look = Look {
                        set,
                        accent: *accent,
                        black: i & 1 != 0,
                        contrast: i & 2 != 0,
                        system: System {
                            accent: *said,
                            contrast: false,
                        },
                    };
                    let dark = i & 4 != 0;
                    all.push((format!("{look:?}, dark: {dark}"), look.tokens(dark)));
                }
            }
        }
        all
    }

    #[test]
    fn every_look_can_be_read() {
        for (name, t) in looks() {
            let least = |what: &str, ink: Rgba, on: &[Rgba], want: f32| {
                for &g in on {
                    let got = contrast(ink, g);
                    assert!(got >= want, "{name}: {what} is {got:.2}:1 on {g:?}");
                }
            };
            let page = [t.ground, t.surface];
            let row = [t.surface, t.hover, t.spell_soft];
            least("ink", t.ink, &row, 5.5);
            least("ink", t.ink, &[t.surface_sunken, t.overlay], 8.0);
            least("ink-muted", t.ink_muted, &page, 5.5);
            least("ink-muted", t.ink_muted, &row, 5.4);
            // 4.4 on the light ground is the app's own look, as it was before there were sets.
            least("ink-faint", t.ink_faint, &page, 4.35);
            least("spell", t.spell, &page, 4.45);
            least("on-spell", t.on_spell, &[t.spell_fill], 4.95);
            least("match-ink", t.match_ink, &[t.match_bg], 5.4);
            least("border-strong", t.border_strong, &[t.surface], 3.1);
            for (what, c) in [("live", t.live), ("busy", t.busy), ("danger", t.danger)] {
                least(what, c, &page, 4.35);
            }
        }
    }

    /// More contrast is that: 7:1 for all text, 4.5:1 for outlines.
    #[test]
    fn more_contrast_is_more() {
        for set in Set::ALL {
            for dark in [false, true] {
                let look = Look {
                    set,
                    contrast: true,
                    ..Default::default()
                };
                let t = look.tokens(dark);
                for c in [
                    t.ink,
                    t.ink_muted,
                    t.ink_faint,
                    t.spell,
                    t.live,
                    t.busy,
                    t.danger,
                ] {
                    assert!(contrast(c, t.surface) >= 7.0, "{set:?} {dark} {c:?}");
                }
                for c in [t.hairline, t.divider, t.border_strong, t.overlay_edge] {
                    assert!(contrast(c, t.surface) >= 4.5, "{set:?} {dark} {c:?}");
                }
            }
        }
    }

    /// The selected row stands apart from the one under the pointer, and both from the rest.
    #[test]
    fn rows_are_told_apart() {
        for (name, t) in looks() {
            // A system accent of plain black or white is a grey tint: told by its bar.
            let apart =
                |a: Rgba, b: Rgba| (a.r - b.r).abs() + (a.g - b.g).abs() + (a.b - b.b).abs() > 0.02;
            assert!(apart(t.hover, t.surface), "{name}: hover");
            assert!(apart(t.spell_soft, t.surface), "{name}: selected");
            assert!(apart(t.spell_soft, t.hover), "{name}: selected and hover");
            assert!(apart(t.hover_overlay, t.overlay), "{name}: a menu's entry");
        }
    }

    #[test]
    fn nothing_chosen_is_the_apps_own_look() {
        let none = Look::parse(|_| None);
        assert_eq!(none, Look::default());
        assert_eq!(none.tokens(false), LIGHT);
        assert_eq!(none.tokens(true), DARK);
        // The system's accent counts only once chosen, and black only in the dark theme.
        let said = Look {
            black: true,
            system: System {
                accent: Some(Rgba::hex(0xff0000)),
                contrast: false,
            },
            ..none
        };
        assert_eq!(said.tokens(false), LIGHT);
        assert_eq!(said.tokens(true).surface, BLACK);
        // A system with no accent of its own leaves the set's.
        let asked = Look {
            accent: Accent::System,
            ..none
        };
        assert_eq!(asked.tokens(true), DARK);
        assert!(!said.more_contrast());
        let asks = System {
            contrast: true,
            ..System::default()
        };
        assert!(Look {
            system: asks,
            ..none
        }
        .more_contrast());
    }

    #[test]
    fn a_look_reads_back_as_it_was_kept() {
        for set in Set::ALL {
            for accent in Accent::ALL {
                let look = Look {
                    set,
                    accent,
                    black: set == Set::Nord,
                    contrast: accent == Accent::Teal,
                    system: System {
                        accent: (set == Set::Pine).then_some(Rgba::hex(0x0078d4)),
                        contrast: accent == Accent::Rose,
                    },
                };
                let kept: std::collections::HashMap<_, _> = look.format().into_iter().collect();
                assert_eq!(Look::parse(|k| kept.get(k).cloned()), look);
            }
        }
        // Spoilt, or of a later version: the default.
        assert_eq!(Look::parse(|_| Some("later".into())), Look::default());
        assert_eq!(System::parse("zzzzzz,12"), System::default());
    }
}
