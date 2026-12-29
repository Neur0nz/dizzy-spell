//! Design tokens from the Dizzy Spell design system (docs/design/tokens.json).
//! Every colour and size in the interface comes from here. The colours are plain `Rgba`; each
//! toolkit turns a `Palette<Rgba>` into its own colour type once (`Palette::map`), in its
//! adapter (`crates/ui/src/tokens.rs` for Iced).

/// A colour, each channel from 0 to 1 (sRGB, alpha not premultiplied).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    /// 0x1850b8, opaque.
    pub const fn hex(v: u32) -> Rgba {
        Rgba {
            r: ((v >> 16) & 0xff) as f32 / 255.0,
            g: ((v >> 8) & 0xff) as f32 / 255.0,
            b: (v & 0xff) as f32 / 255.0,
            a: 1.0,
        }
    }

    pub const fn alpha(self, a: f32) -> Rgba {
        Rgba { a, ..self }
    }

    /// `t` of the way from `self` to `to`.
    pub fn mix(self, to: Rgba, t: f32) -> Rgba {
        Rgba {
            r: self.r + (to.r - self.r) * t,
            g: self.g + (to.g - self.g) * t,
            b: self.b + (to.b - self.b) * t,
            a: self.a + (to.a - self.a) * t,
        }
    }
}

const fn hex(v: u32) -> Rgba {
    Rgba::hex(v)
}

const fn alpha(c: Rgba, a: f32) -> Rgba {
    c.alpha(a)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Palette<C> {
    pub dark: bool,
    pub ground: C,
    pub surface: C,
    pub surface_raised: C,
    pub surface_sunken: C,
    pub hairline: C,
    pub border_strong: C,
    pub ink: C,
    pub ink_muted: C,
    pub ink_faint: C,
    pub spell: C,
    pub spell_fill: C,
    pub on_spell: C,
    pub on_spell_muted: C,
    pub spell_soft: C,
    pub spark: C,
    pub on_spark: C,
    pub spark_strong: C,
    /// The search glass under the pointer.
    pub spark_lit: C,
    pub live: C,
    pub busy: C,
    pub offline: C,
    pub danger: C,
    /// Key caps.
    pub cap_bg: C,
    pub cap_border: C,
    pub cap_ink: C,
    /// The match in a name: a softer highlight than `spark`, with semibold text (v2).
    pub match_bg: C,
    pub match_ink: C,
    /// A row under the pointer.
    pub hover: C,
    /// An entry of an `overlay` under the pointer.
    pub hover_overlay: C,
    /// Lines between the window's parts.
    pub divider: C,
    /// Menus, tooltips and other layers floating over the window: lighter than anything under
    /// them in the dark theme, where a shadow cannot show.
    pub overlay: C,
    /// The rim of an `overlay`.
    pub overlay_edge: C,
    /// The disk space window's boxes, by the kind of file (`KIND_NAMES`). Told apart in pairs
    /// with every kind of colour vision: a new value needs that checked again.
    pub kinds: [C; crate::treemap::KINDS],
}

/// The kinds of `Palette::kinds`, in the order of `engine::SpaceKind::ALL`.
pub const KIND_NAMES: [&str; crate::treemap::KINDS] = [
    "kind-media",
    "kind-pictures",
    "kind-code",
    "kind-documents",
    "kind-archives",
    "kind-apps",
    "kind-other",
];

/// The interface's colours in one theme, as `Rgba`.
pub type Tokens = Palette<Rgba>;

impl<C: Copy> Palette<C> {
    /// Every colour applied `f` to: for a fade or a blend of two themes.
    pub fn map<D>(self, other: Option<&Palette<C>>, f: impl Fn(C, C) -> D) -> Palette<D> {
        let o = other.copied().unwrap_or(self);
        Palette {
            dark: o.dark,
            ground: f(self.ground, o.ground),
            surface: f(self.surface, o.surface),
            surface_raised: f(self.surface_raised, o.surface_raised),
            surface_sunken: f(self.surface_sunken, o.surface_sunken),
            hairline: f(self.hairline, o.hairline),
            border_strong: f(self.border_strong, o.border_strong),
            ink: f(self.ink, o.ink),
            ink_muted: f(self.ink_muted, o.ink_muted),
            ink_faint: f(self.ink_faint, o.ink_faint),
            spell: f(self.spell, o.spell),
            spell_fill: f(self.spell_fill, o.spell_fill),
            on_spell: f(self.on_spell, o.on_spell),
            on_spell_muted: f(self.on_spell_muted, o.on_spell_muted),
            spell_soft: f(self.spell_soft, o.spell_soft),
            spark: f(self.spark, o.spark),
            on_spark: f(self.on_spark, o.on_spark),
            spark_strong: f(self.spark_strong, o.spark_strong),
            spark_lit: f(self.spark_lit, o.spark_lit),
            live: f(self.live, o.live),
            busy: f(self.busy, o.busy),
            offline: f(self.offline, o.offline),
            danger: f(self.danger, o.danger),
            cap_bg: f(self.cap_bg, o.cap_bg),
            cap_border: f(self.cap_border, o.cap_border),
            cap_ink: f(self.cap_ink, o.cap_ink),
            match_bg: f(self.match_bg, o.match_bg),
            match_ink: f(self.match_ink, o.match_ink),
            hover: f(self.hover, o.hover),
            hover_overlay: f(self.hover_overlay, o.hover_overlay),
            divider: f(self.divider, o.divider),
            overlay: f(self.overlay, o.overlay),
            overlay_edge: f(self.overlay_edge, o.overlay_edge),
            kinds: std::array::from_fn(|i| f(self.kinds[i], o.kinds[i])),
        }
    }
}

impl Tokens {
    /// The same colours, `a` as opaque (a menu fading in). `surface.a` then says how far.
    pub fn faded(self, a: f32) -> Tokens {
        if a >= 1.0 {
            return self;
        }
        self.map(None, |c, _| alpha(c, c.a * a))
    }

    /// `t` of the way from these colours to `to`'s. It is `to`'s theme from the start: only
    /// the colours are on their way.
    pub fn blend(self, to: &Tokens, t: f32) -> Tokens {
        self.map(Some(to), |a, b| a.mix(b, t))
    }
}

pub const LIGHT: Tokens = Tokens {
    dark: false,
    ground: hex(0xeef1f5),
    surface: hex(0xffffff),
    surface_raised: hex(0xf6f8fa),
    surface_sunken: hex(0xe3e7ed),
    hairline: hex(0xd3d8e0),
    border_strong: hex(0x7a8394),
    ink: hex(0x14181f),
    ink_muted: hex(0x4f5969),
    ink_faint: hex(0x667080),
    spell: hex(0x1850b8),
    spell_fill: hex(0x1850b8),
    on_spell: hex(0xffffff),
    on_spell_muted: hex(0xdbe6fb),
    spell_soft: hex(0xdfe9fb),
    spark: hex(0xffe08a),
    on_spark: hex(0x14181f),
    spark_strong: hex(0xb26a00),
    spark_lit: hex(0xdb8400),
    live: hex(0x1b7f4b),
    busy: hex(0xa15c00),
    offline: hex(0x667080),
    danger: hex(0xc0362c),
    cap_bg: hex(0xffffff),
    cap_border: hex(0xc3cad5),
    cap_ink: hex(0x4f5969),
    match_bg: hex(0xfff0c2),
    match_ink: hex(0x14181f),
    hover: hex(0xeef3fc),
    hover_overlay: hex(0xeef3fc),
    divider: hex(0xe3e7ed),
    overlay: hex(0xffffff),
    overlay_edge: hex(0xd3d8e0),
    kinds: [
        hex(0xeaa6ff),
        hex(0x6fe3a1),
        hex(0x7591ef),
        hex(0xe4b53c),
        hex(0xe47562),
        hex(0xaaadb0),
        hex(0xcee1f1),
    ],
};

pub const DARK: Tokens = Tokens {
    dark: true,
    ground: hex(0x0b0d10),
    surface: hex(0x111317),
    surface_raised: hex(0x181b20),
    surface_sunken: hex(0x20242b),
    hairline: hex(0x262a31),
    border_strong: hex(0x6b7280),
    ink: hex(0xf3f5f8),
    ink_muted: hex(0xb8bfca),
    ink_faint: hex(0x9098a5),
    spell: hex(0x7aa9ff),
    spell_fill: hex(0x2356c2),
    on_spell: hex(0xffffff),
    on_spell_muted: hex(0xdbe6fb),
    spell_soft: hex(0x1c2b48),
    spark: hex(0x4a3600),
    on_spark: hex(0xffd27a),
    spark_strong: hex(0xf2b544),
    spark_lit: hex(0xffd27a),
    live: hex(0x4cc38a),
    busy: hex(0xf0a64a),
    offline: hex(0x9098a5),
    danger: hex(0xff7b72),
    cap_bg: hex(0x1a1d22),
    cap_border: hex(0x3a3f48),
    cap_ink: hex(0xcfd5de),
    match_bg: hex(0x4a3600),
    match_ink: hex(0xffd27a),
    hover: hex(0x1a1d22),
    hover_overlay: hex(0x2a2f37),
    divider: hex(0x23272e),
    overlay: hex(0x1f2329),
    overlay_edge: hex(0x363c46),
    kinds: [
        hex(0x684f9d),
        hex(0x36715a),
        hex(0x1d89c1),
        hex(0xa67a02),
        hex(0x812d05),
        hex(0x9d9ea2),
        hex(0x363e4e),
    ],
};

/// The faint ring around a menu, standing in for a shadow.
pub const SHADOW: Rgba = alpha(hex(0x14181f), 0.08);

// Sizes.
/// A line of the first view, and a result row until the person gives the rows another height
/// (`results::List::row`).
pub const ROW: f32 = 28.0;
/// The least a row with a second line has: the selected one where its folder has no room beside
/// the name and stands under it. Rows made this high all have the room for one.
pub const ROW_TALL: f32 = 44.0;
/// The header over the results, its hairline included.
pub const HEADER: f32 = 28.0;
pub const CONTROL: f32 = 24.0;
pub const KEY_CAP: f32 = 18.0;
pub const QUERY_LINE: f32 = 56.0;
pub const FOOTER: f32 = 32.0;
pub const ICON: f32 = 16.0;
/// Padding around the list, and inside each row.
pub const LIST_PAD: f32 = 6.0;
pub const ROW_PAD: f32 = 10.0;
/// A line of the first view stops here, so its time never drifts away from the name. The results
/// table fills its list; this is the room its first columns have plenty with, past which a
/// preview beside it takes the window's.
pub const CONTENT_MAX: f32 = 1100.0;
/// The preview pane: its width, the window width from which it is on by default, and the
/// width under which it lies over the list instead of beside it.
pub const PANE: f32 = 420.0;
/// The narrowest the pane can be dragged.
pub const PANE_MIN: f32 = 300.0;
pub const PREVIEW_FROM: f32 = 1200.0;
pub const NARROW: f32 = 900.0;
/// The name gets at most this share of a row that also shows its folder.
pub const NAME_SHARE: f32 = 0.6;
/// A folder narrower than this is left out of the row (it stays in the preview).
pub const FOLDER_MIN: f32 = 120.0;
pub const MENU_W: f32 = 360.0;

// Spacing: every gap and padding in the interface is one of these steps (or a named size
// above, such as `ROW_PAD`). The design system's scale (2, 4, 8, 12, 16, 24) plus 6, the
// list's own rhythm.
/// Between two key caps; between a mark and its words.
pub const SPACE_XXS: f32 = 2.0;
/// Inside key caps and chips; between action buttons.
pub const SPACE_XS: f32 = 4.0;
/// Between the items of a list or menu, and around them (`LIST_PAD`).
pub const SPACE_SM: f32 = 6.0;
/// Between columns; inside buttons; between an icon and its words.
pub const SPACE_MD: f32 = 8.0;
/// Left and right padding of rows and bands; between groups in a row.
pub const SPACE_LG: f32 = 12.0;
/// Between the sections of a panel.
pub const SPACE_XL: f32 = 16.0;
/// Outer margin of a page or dialog; before a settings section.
pub const SPACE_XXL: f32 = 24.0;

// Type sizes. The faces are `SANS`, `SANS_SEMIBOLD` and `MONO` in the window crate. At a display
// scale of 100% an "x" of 16 px is 8 pixels high, one of 13 or 14 px only 7.
pub const BODY: f32 = 16.0;
pub const CAPTION: f32 = 14.0;
pub const HEADING: f32 = 18.0;
pub const QUERY: f32 = 20.0;

// Touch sizes: what a finger needs (Android, or `DIZZY_TOUCH=1`). Material 3 and Android's
// accessibility guidance: a 48 dp target at least, two-line list items 64-72 dp with 16 sp
// names and 14 sp secondary text. Read them through `Sizes` (`DESKTOP` or `TOUCH`), so one
// view serves both.
/// The smallest area a finger can hit: every control on a touch screen catches taps in at
/// least this much, whatever it draws.
pub const TOUCH_TARGET: f32 = 48.0;
/// A one-line row on a touch screen: a first-view line, a menu entry, a settings line.
pub const TOUCH_ROW: f32 = 48.0;
/// A result row on a touch screen: name, and its folder under it.
pub const TOUCH_ROW_TALL: f32 = 64.0;
/// How much higher the result rows are for a person who wants larger photos (`Table::large`).
pub const TOUCH_ROW_MORE: f32 = 24.0;
/// A button or segment as drawn on a touch screen; padding takes its target to
/// `TOUCH_TARGET`.
pub const TOUCH_CONTROL: f32 = 40.0;
/// File icons in a touch screen's rows.
pub const TOUCH_ICON: f32 = 24.0;
/// The place at the start of a phone's row, for a photo's picture or an icon in its middle, so
/// that names stand in one line whatever the rows are.
pub const TOUCH_LEAD: f32 = 40.0;
/// Names in rows, menu entries, settings text on a touch screen.
pub const TOUCH_BODY: f32 = 16.0;
/// Folders, counts, hints and button labels on a touch screen.
pub const TOUCH_CAPTION: f32 = 14.0;
/// The preview's title and section titles on a touch screen.
pub const TOUCH_HEADING: f32 = 18.0;
/// The search field and the settings page title on a touch screen, whose line has less room.
pub const TOUCH_QUERY: f32 = 18.0;

/// The sizes that differ between a mouse and a finger. A view reads them from `DESKTOP` or
/// `TOUCH` (in the Iced window, `tokens::sizes()` picks, and may scale the text), never from the constants, so one
/// layout serves both.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sizes {
    /// A one-line row: a first-view line, a menu entry, a result row on the desktop until it is
    /// given another height.
    pub row: f32,
    /// A row with a second line (folder or quote) under its name.
    pub row_tall: f32,
    /// The header over a table's rows, its hairline included.
    pub header: f32,
    /// A button, chip or segment as drawn.
    pub control: f32,
    /// The least height or width that catches a tap or click on a control.
    pub target: f32,
    /// File icons in rows.
    pub icon: f32,
    /// Names, menu entries, settings text.
    pub body: f32,
    /// Folders, counts, hints, button labels.
    pub caption: f32,
    /// The preview's title, section titles.
    pub heading: f32,
    /// The search field, the settings page title, the answer to a sum.
    pub query: f32,
}

/// A mouse and keyboard.
pub const DESKTOP: Sizes = Sizes {
    row: ROW,
    row_tall: ROW_TALL,
    header: HEADER,
    control: CONTROL,
    target: CONTROL,
    icon: ICON,
    body: BODY,
    caption: CAPTION,
    heading: HEADING,
    query: QUERY,
};

/// A finger.
pub const TOUCH: Sizes = Sizes {
    row: TOUCH_ROW,
    row_tall: TOUCH_ROW_TALL,
    // A title to tap over the hairline.
    header: TOUCH_TARGET + 1.0,
    control: TOUCH_CONTROL,
    target: TOUCH_TARGET,
    icon: TOUCH_ICON,
    body: TOUCH_BODY,
    caption: TOUCH_CAPTION,
    heading: TOUCH_HEADING,
    query: TOUCH_QUERY,
};

impl Sizes {
    /// `TOUCH` for a finger, `DESKTOP` for a mouse.
    pub const fn of(touch: bool) -> Sizes {
        if touch {
            TOUCH
        } else {
            DESKTOP
        }
    }

    /// These sizes with the person's text size: `text` takes a design size to the size it
    /// draws at (Android's sp to dp, which grows small text more than large from Android 14).
    /// Only text grows; widths stay. Rows and controls grow by as much as the lines of text
    /// in them do, so the text keeps the padding it was designed with, and never shrink.
    pub fn with_text(self, text: impl Fn(f32) -> f32) -> Sizes {
        let (body, caption, heading) = (text(self.body), text(self.caption), text(self.heading));
        let grow = |was: f32, now: f32| (line(now) - line(was)).max(0.0);
        let body_grows = grow(self.body, body);
        let caption_grows = grow(self.caption, caption);
        Sizes {
            row: self.row + body_grows,
            // A name over its folder.
            row_tall: self.row_tall + body_grows + caption_grows,
            header: self.header + caption_grows,
            control: self.control + caption_grows,
            target: self.target.max(self.control + caption_grows),
            icon: self.icon,
            body,
            caption,
            heading,
            query: text(self.query),
        }
    }
}

/// The height of a line of text at `size`: Iced's default line height, 1.3 times the size.
pub fn line(size: f32) -> f32 {
    (size * 1.3).ceil()
}

pub const RADIUS_SM: f32 = 4.0;
pub const RADIUS_MD: f32 = 6.0;
pub const RADIUS_LG: f32 = 10.0;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::themes::{Look, Set};
    use serde_json::Value;

    #[test]
    fn larger_text_grows_rows_and_keeps_widths() {
        assert_eq!(TOUCH.with_text(|s| s), TOUCH);
        let big = TOUCH.with_text(|s| s * 2.0);
        assert_eq!(big.body, 32.0);
        assert_eq!(big.icon, TOUCH.icon);
        // Two lines of text grow the two-line row by both lines' growth.
        let grown = line(32.0) - line(16.0) + line(28.0) - line(14.0);
        assert_eq!(big.row_tall, TOUCH.row_tall + grown);
        assert!(big.target >= big.control);
        // Smaller text never shrinks a row below a finger's.
        let small = TOUCH.with_text(|s| s * 0.85);
        assert_eq!(small.row, TOUCH.row);
        assert_eq!(small.row_tall, TOUCH.row_tall);
    }

    const JSON: &str = include_str!("../../../docs/design/tokens.json");
    const SOURCE: &str = include_str!("tokens.rs");

    fn json() -> Value {
        serde_json::from_str(JSON).expect("docs/design/tokens.json parses")
    }

    /// `SPACE_SM` or `spell_soft` as the JSON names it: `space-sm`, `spell-soft`.
    fn kebab(rust: &str) -> String {
        rust.to_ascii_lowercase().replace('_', "-")
    }

    fn hex_of(c: Rgba) -> String {
        let b = |v: f32| (v * 255.0).round() as u8;
        format!("#{:02x}{:02x}{:02x}", b(c.r), b(c.g), b(c.b))
    }

    /// Android's start screen is the window's own colour in every look, by the name it is asked
    /// for (`Look::ground`).
    #[test]
    fn androids_first_colours_are_the_surfaces() {
        let styles = include_str!("../../android/app/src/main/res/values/themes.xml");
        let light = include_str!("../../android/app/src/main/res/values/colors.xml");
        let dark = include_str!("../../android/app/src/main/res/values-night/colors.xml");
        for set in Set::ALL {
            for (black, contrast) in [(false, false), (true, false), (false, true), (true, true)] {
                let look = Look {
                    set,
                    black,
                    contrast,
                    ..Look::default()
                };
                let ground = look.ground();
                let style = format!(r#"<style name="Theme.DizzySpell.{ground}">"#);
                let style = styles.split(&style).nth(1);
                let style = style.unwrap_or_else(|| panic!("themes.xml has no style {ground}"));
                let style = &style[..style.find("</style>").expect("the style ends")];
                let behind = format!(r#""android:windowBackground">@color/surface_{ground}<"#);
                assert!(style.contains(&behind), "{ground}'s style has no {behind}");
                for (xml, is_dark) in [(light, false), (dark, true)] {
                    let surface = hex_of(look.tokens(is_dark).surface);
                    let line = format!(r#"<color name="surface_{ground}">{surface}<"#);
                    assert!(xml.contains(&line), "colors.xml has no {line}");
                }
            }
        }
    }

    /// Every colour of a theme by its Rust name. The pattern has no `..`, so a new field
    /// fails to compile here until it is listed (and then must be in the JSON).
    fn colours(t: &Tokens) -> Vec<(&'static str, Rgba)> {
        let Palette {
            dark: _,
            ground,
            surface,
            surface_raised,
            surface_sunken,
            hairline,
            border_strong,
            ink,
            ink_muted,
            ink_faint,
            spell,
            spell_fill,
            on_spell,
            on_spell_muted,
            spell_soft,
            spark,
            on_spark,
            spark_strong,
            spark_lit,
            live,
            busy,
            offline,
            danger,
            cap_bg,
            cap_border,
            cap_ink,
            match_bg,
            match_ink,
            hover,
            hover_overlay,
            divider,
            overlay,
            overlay_edge,
            kinds,
        } = *t;
        let mut all = vec![
            ("ground", ground),
            ("surface", surface),
            ("surface_raised", surface_raised),
            ("surface_sunken", surface_sunken),
            ("hairline", hairline),
            ("border_strong", border_strong),
            ("ink", ink),
            ("ink_muted", ink_muted),
            ("ink_faint", ink_faint),
            ("spell", spell),
            ("spell_fill", spell_fill),
            ("on_spell", on_spell),
            ("on_spell_muted", on_spell_muted),
            ("spell_soft", spell_soft),
            ("spark", spark),
            ("on_spark", on_spark),
            ("spark_strong", spark_strong),
            ("spark_lit", spark_lit),
            ("live", live),
            ("busy", busy),
            ("offline", offline),
            ("danger", danger),
            ("cap_bg", cap_bg),
            ("cap_border", cap_border),
            ("cap_ink", cap_ink),
            ("match_bg", match_bg),
            ("match_ink", match_ink),
            ("hover", hover),
            ("hover_overlay", hover_overlay),
            ("divider", divider),
            ("overlay", overlay),
            ("overlay_edge", overlay_edge),
        ];
        all.extend(KIND_NAMES.into_iter().zip(kinds));
        all
    }

    /// Every number constant, by name and section of tokens.json.
    fn numbers() -> Vec<(&'static str, &'static str, f32)> {
        vec![
            ("spacing", "SPACE_XXS", SPACE_XXS),
            ("spacing", "SPACE_XS", SPACE_XS),
            ("spacing", "SPACE_SM", SPACE_SM),
            ("spacing", "SPACE_MD", SPACE_MD),
            ("spacing", "SPACE_LG", SPACE_LG),
            ("spacing", "SPACE_XL", SPACE_XL),
            ("spacing", "SPACE_XXL", SPACE_XXL),
            ("radius", "RADIUS_SM", RADIUS_SM),
            ("radius", "RADIUS_MD", RADIUS_MD),
            ("radius", "RADIUS_LG", RADIUS_LG),
            ("size", "ROW", ROW),
            ("size", "ROW_TALL", ROW_TALL),
            ("size", "HEADER", HEADER),
            ("size", "CONTROL", CONTROL),
            ("size", "KEY_CAP", KEY_CAP),
            ("size", "QUERY_LINE", QUERY_LINE),
            ("size", "FOOTER", FOOTER),
            ("size", "ICON", ICON),
            ("size", "LIST_PAD", LIST_PAD),
            ("size", "ROW_PAD", ROW_PAD),
            ("size", "CONTENT_MAX", CONTENT_MAX),
            ("size", "PANE", PANE),
            ("size", "PANE_MIN", PANE_MIN),
            ("size", "PREVIEW_FROM", PREVIEW_FROM),
            ("size", "NARROW", NARROW),
            ("size", "NAME_SHARE", NAME_SHARE),
            ("size", "FOLDER_MIN", FOLDER_MIN),
            ("size", "MENU_W", MENU_W),
            ("size", "TOUCH_TARGET", TOUCH_TARGET),
            ("size", "TOUCH_ROW", TOUCH_ROW),
            ("size", "TOUCH_ROW_TALL", TOUCH_ROW_TALL),
            ("size", "TOUCH_ROW_MORE", TOUCH_ROW_MORE),
            ("size", "TOUCH_CONTROL", TOUCH_CONTROL),
            ("size", "TOUCH_ICON", TOUCH_ICON),
            ("size", "TOUCH_LEAD", TOUCH_LEAD),
            ("type", "BODY", BODY),
            ("type", "CAPTION", CAPTION),
            ("type", "HEADING", HEADING),
            ("type", "QUERY", QUERY),
            ("type", "TOUCH_BODY", TOUCH_BODY),
            ("type", "TOUCH_CAPTION", TOUCH_CAPTION),
            ("type", "TOUCH_HEADING", TOUCH_HEADING),
            ("type", "TOUCH_QUERY", TOUCH_QUERY),
        ]
    }

    fn tokens<'a>(j: &'a Value, section: &str) -> &'a Vec<Value> {
        j[section]["tokens"]
            .as_array()
            .unwrap_or_else(|| panic!("tokens.json has no {section}.tokens"))
    }

    #[test]
    fn colours_match_both_themes() {
        let j = json();
        let list = tokens(&j, "color");
        let light = colours(&LIGHT);
        let dark = colours(&DARK);
        for ((name, l), (_, d)) in light.iter().zip(&dark) {
            let k = kebab(name);
            let e = list
                .iter()
                .find(|e| e["name"] == k.as_str())
                .unwrap_or_else(|| panic!("colour {k} missing from tokens.json"));
            assert_eq!(e["value"]["light"], hex_of(*l).as_str(), "{k} (light)");
            assert_eq!(e["value"]["dark"], hex_of(*d).as_str(), "{k} (dark)");
        }
        for e in list {
            let n = e["name"].as_str().unwrap();
            assert!(
                light.iter().any(|(r, _)| kebab(r) == n),
                "tokens.json colour {n} is not in tokens.rs"
            );
        }
    }

    #[test]
    fn shadow_matches() {
        let j = json();
        let e = &tokens(&j, "shadow")[0];
        assert_eq!(e["name"], "shadow");
        let c = SHADOW;
        let b = |v: f32| (v * 255.0).round() as u8;
        let want = format!("rgba({}, {}, {}, {})", b(c.r), b(c.g), b(c.b), c.a);
        assert_eq!(e["value"], want.as_str());
    }

    #[test]
    fn numbers_match() {
        let j = json();
        let table = numbers();
        for &(section, name, v) in &table {
            let k = kebab(name);
            if section == "type" {
                let groups = j["type"]["groups"].as_array().unwrap();
                let styles: Vec<&Value> = groups
                    .iter()
                    .flat_map(|g| g["styles"].as_array().unwrap())
                    .filter(|s| s["name"] == k.as_str())
                    .collect();
                assert!(
                    !styles.is_empty(),
                    "type style {k} missing from tokens.json"
                );
                for s in styles {
                    assert_eq!(
                        s["fontSize"].as_f64().map(|x| x as f32),
                        Some(v),
                        "type {k}"
                    );
                }
            } else {
                let e = tokens(&j, section)
                    .iter()
                    .find(|e| e["name"] == k.as_str())
                    .unwrap_or_else(|| panic!("{section} {k} missing from tokens.json"));
                assert_eq!(
                    e["value"].as_f64().map(|x| x as f32),
                    Some(v),
                    "{section} {k}"
                );
            }
        }
        // Nothing in the JSON that tokens.rs no longer has.
        for section in ["spacing", "radius", "size"] {
            for e in tokens(&j, section) {
                let n = e["name"].as_str().unwrap();
                assert!(
                    table.iter().any(|&(s, r, _)| s == section && kebab(r) == n),
                    "tokens.json {section} {n} is not in tokens.rs"
                );
            }
        }
        for g in j["type"]["groups"].as_array().unwrap() {
            for s in g["styles"].as_array().unwrap() {
                let n = s["name"].as_str().unwrap();
                assert!(
                    table.iter().any(|&(s, r, _)| s == "type" && kebab(r) == n),
                    "tokens.json type style {n} is not in tokens.rs"
                );
            }
        }
    }

    #[test]
    fn touch_sizes_meet_the_android_minimums() {
        let t = Sizes::of(true);
        assert!(t.target >= 48.0 && t.row >= 48.0, "48 dp targets");
        assert!(
            (64.0..=72.0).contains(&t.row_tall),
            "two-line rows 64-72 dp"
        );
        assert!(
            t.body >= 16.0 && t.caption >= 14.0,
            "16 sp names, 14 sp secondary"
        );
        assert_eq!(Sizes::of(false), DESKTOP);
    }

    /// Every `pub const NAME: f32` in this file is in the table above, so it is checked.
    #[test]
    fn every_number_constant_is_checked() {
        let table = numbers();
        for line in SOURCE.lines() {
            let Some(rest) = line.strip_prefix("pub const ") else {
                continue;
            };
            let Some((name, ty)) = rest.split_once(':') else {
                continue;
            };
            if ty.trim_start().starts_with("f32") {
                assert!(
                    table.iter().any(|&(_, r, _)| r == name),
                    "{name} is not compared with tokens.json"
                );
            }
        }
    }
}
