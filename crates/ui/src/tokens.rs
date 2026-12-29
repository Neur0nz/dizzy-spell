//! The design tokens (`appcore::tokens`) in Iced's colours. Every colour and size in the
//! interface comes from here.

use iced::Color;

pub use appcore::tokens::*;

/// The interface's colours in one theme, as Iced colours.
pub type Tokens = Palette<Color>;

pub const LIGHT: Tokens = palette(&appcore::tokens::LIGHT);
pub const DARK: Tokens = palette(&appcore::tokens::DARK);
/// The faint ring around a menu, standing in for a shadow.
pub const SHADOW: Color = color(appcore::tokens::SHADOW);

/// The sizes for how the window is used: `TOUCH` on a touch screen (`system::touch`),
/// `DESKTOP` with a mouse. Every size that differs between the two is read here, so a change
/// to them (a text scale, say) is made in one place.
pub fn sizes() -> Sizes {
    Sizes::of(crate::system::touch()).with_text(crate::system::text_size)
}

/// The size of the captions that the widths of columns and labels were measured with: they are
/// drawn as much wider as the captions are larger.
pub const MEASURED_AT: f32 = 12.0;

/// How many pixels one of the results table's is: its widths were measured at `MEASURED_AT`
/// (`appcore::columns::Layout::scaled`).
pub fn table_unit() -> f32 {
    sizes().caption / MEASURED_AT
}

/// The widest a line's content gets in the first view, and what the columns the results table
/// starts with have plenty with: `CONTENT_MAX` in the table's pixels.
pub fn content_max() -> f32 {
    (CONTENT_MAX * table_unit()).round()
}

pub const fn color(c: Rgba) -> Color {
    Color {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a,
    }
}

/// `Palette::map` with `color`, also in a constant.
pub const fn palette(p: &appcore::tokens::Tokens) -> Tokens {
    Palette {
        dark: p.dark,
        ground: color(p.ground),
        surface: color(p.surface),
        surface_raised: color(p.surface_raised),
        surface_sunken: color(p.surface_sunken),
        hairline: color(p.hairline),
        border_strong: color(p.border_strong),
        ink: color(p.ink),
        ink_muted: color(p.ink_muted),
        ink_faint: color(p.ink_faint),
        spell: color(p.spell),
        spell_fill: color(p.spell_fill),
        on_spell: color(p.on_spell),
        on_spell_muted: color(p.on_spell_muted),
        spell_soft: color(p.spell_soft),
        spark: color(p.spark),
        on_spark: color(p.on_spark),
        spark_strong: color(p.spark_strong),
        spark_lit: color(p.spark_lit),
        live: color(p.live),
        busy: color(p.busy),
        offline: color(p.offline),
        danger: color(p.danger),
        cap_bg: color(p.cap_bg),
        cap_border: color(p.cap_border),
        cap_ink: color(p.cap_ink),
        match_bg: color(p.match_bg),
        match_ink: color(p.match_ink),
        hover: color(p.hover),
        hover_overlay: color(p.hover_overlay),
        divider: color(p.divider),
        overlay: color(p.overlay),
        overlay_edge: color(p.overlay_edge),
        kinds: {
            let mut kinds = [Color::BLACK; appcore::treemap::KINDS];
            let mut i = 0;
            while i < kinds.len() {
                kinds[i] = color(p.kinds[i]);
                i += 1;
            }
            kinds
        },
    }
}

/// Fading and blending Iced's colours, as `appcore::tokens::Tokens` does its own.
pub trait Shade {
    /// The same colours, `a` as opaque (a menu fading in). `surface.a` then says how far.
    fn faded(self, a: f32) -> Self;
    /// `t` of the way from these colours to `to`'s. It is `to`'s theme from the start: only
    /// the colours are on their way.
    fn blend(self, to: &Self, t: f32) -> Self;
}

impl Shade for Tokens {
    fn faded(self, a: f32) -> Tokens {
        if a >= 1.0 {
            return self;
        }
        self.map(None, |c, _| Color { a: c.a * a, ..c })
    }

    fn blend(self, to: &Tokens, t: f32) -> Tokens {
        self.map(Some(to), |a, b| crate::motion::mix(a, b, t))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const JSON: &str = include_str!("../../../docs/design/tokens.json");

    fn json() -> Value {
        serde_json::from_str(JSON).expect("docs/design/tokens.json parses")
    }

    /// The constants are the core's colours, each one through `color`.
    #[test]
    fn constants_are_the_cores_colours() {
        assert_eq!(LIGHT, appcore::tokens::LIGHT.map(None, |c, _| color(c)));
        assert_eq!(DARK, appcore::tokens::DARK.map(None, |c, _| color(c)));
    }

    /// Fading and blending here and in the core give the same colours.
    #[test]
    fn shade_matches_the_core() {
        let core = appcore::tokens::LIGHT;
        assert_eq!(LIGHT.faded(0.4), core.faded(0.4).map(None, |c, _| color(c)));
        assert_eq!(
            LIGHT.blend(&DARK, 0.3),
            core.blend(&appcore::tokens::DARK, 0.3)
                .map(None, |c, _| color(c))
        );
    }

    #[test]
    fn families_match_the_fonts() {
        let j = json();
        let families = j["type"]["families"].as_array().unwrap();
        let family = |n: &str| families.iter().find(|f| f["name"] == n).unwrap()["family"].clone();
        let named = |f: iced::Font| match f.family {
            iced::font::Family::Name(n) => n,
            _ => panic!("not a named font"),
        };
        assert_eq!(family("sans"), named(crate::SANS));
        assert_eq!(named(crate::SANS_SEMIBOLD), named(crate::SANS));
        assert_eq!(family("mono"), named(crate::MONO));
        assert_eq!(family("hebrew"), crate::fonts::HEBREW);
    }
}
