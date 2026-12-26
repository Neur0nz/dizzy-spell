//! Where a glyph is drawn, and its picture: shared by `iced_tiny_skia` and, through
//! `cryoglyph`, `iced_wgpu`, so that text looks the same whatever draws it.
//!
//! New in dizzy-spell's copy (vendor/README.md).
use cosmic_text::{
    CacheKey, CacheKeyFlags, FontSystem, LayoutGlyph, LayoutRun, PhysicalGlyph,
    SwashImage, Weight,
};
use swash::scale::image::Content;
use swash::scale::{Render, ScaleContext, Source, StrikeWith};
use swash::zeno::{Angle, Format, Placement, Transform, Vector};

use super::fitted::Fitter;

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

/// How the edges of glyphs are smoothed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Smoothing {
    /// By shades of the text's colour, a whole pixel at a time.
    #[default]
    Grey,
    /// By the red, green and blue stripes of an LCD's pixels, in this order from the left.
    Rgb,
    /// By the stripes, blue first.
    Bgr,
}

static SMOOTHING: AtomicU8 = AtomicU8::new(0);

/// Sets how text is smoothed. To be called before the first renderer is made: the graphics
/// card's asks its device for what stripes need only if they are wanted by then.
pub fn set_smoothing(smoothing: Smoothing) {
    SMOOTHING.store(smoothing as u8, Ordering::Relaxed);
}

/// How text is smoothed.
pub fn smoothing() -> Smoothing {
    match SMOOTHING.load(Ordering::Relaxed) {
        1 => Smoothing::Rgb,
        2 => Smoothing::Bgr,
        _ => Smoothing::Grey,
    }
}

/// From this scale factor up a pixel is too small for its stripes to add anything, and
/// glyphs are smoothed by shades of grey.
const STRIPES_BELOW_SCALE: f32 = 2.0;

/// Below this scale factor a glyph smoothed by shades of grey starts on a whole pixel.
///
/// Drawn from a quarter of a pixel, it spreads each vertical stroke over two columns, which
/// reads as blur. From 150% up the offsets are too small to see, and make for even spacing.
const SNAP_BELOW_SCALE: f32 = 1.5;

/// In a glyph's key: its picture is made for an LCD's stripes. The bits are none of
/// cosmic-text's own.
const RGB: CacheKeyFlags = CacheKeyFlags::from_bits_retain(1 << 16);
const BGR: CacheKeyFlags = CacheKeyFlags::from_bits_retain(1 << 17);

/// Places the glyphs of a line, in order, on the pixels of the screen.
#[derive(Debug)]
pub struct Placer<'a> {
    text: &'a str,
    left: f32,
    baseline: f32,
    scale: f32,
    flags: CacheKeyFlags,
    snap: bool,
    /// The last cluster that was snapped, and how far that moved it.
    cluster: Option<(usize, f32)>,
}

impl<'a> Placer<'a> {
    /// Places the glyphs of `run`, of a text whose corner is at `left` and `top` in pixels,
    /// drawn at `scale`, smoothed as `smoothing` says.
    pub fn new(
        run: &LayoutRun<'a>,
        (left, top): (f32, f32),
        scale: f32,
        smoothing: Smoothing,
    ) -> Self {
        let flags = match smoothing {
            _ if scale >= STRIPES_BELOW_SCALE => CacheKeyFlags::empty(),
            Smoothing::Grey => CacheKeyFlags::empty(),
            Smoothing::Rgb => RGB,
            Smoothing::Bgr => BGR,
        };

        Self {
            text: run.text,
            left,
            baseline: baseline(top + run.line_y * scale),
            scale,
            flags,
            snap: flags.is_empty() && scale < SNAP_BELOW_SCALE,
            cluster: None,
        }
    }

    /// The pixel `glyph` starts at, on the baseline, and the key of its picture.
    pub fn place(&mut self, glyph: &LayoutGlyph) -> PhysicalGlyph {
        let mut x = (glyph.x + glyph.font_size * glyph.x_offset) * self.scale
            + self.left;
        let y = self.baseline
            + ((glyph.y - glyph.font_size * glyph.y_offset) * self.scale)
                .round();

        if self.snap {
            x += match self.cluster {
                // A letter and the marks on it move together.
                Some((start, shift)) if start == glyph.start => shift,
                _ => {
                    let shift =
                        if joins(self.text, glyph) { 0.0 } else { x.round() - x };
                    self.cluster = Some((glyph.start, shift));
                    shift
                }
            };
        }

        let (cache_key, x, y) = CacheKey::new(
            glyph.font_id,
            glyph.glyph_id,
            glyph.font_size * self.scale,
            (x, y),
            glyph.font_weight,
            glyph.cache_key_flags | self.flags,
        );

        PhysicalGlyph { cache_key, x, y }
    }
}

/// The row of pixels a line of text laid out at `y` stands on: the one above, not the nearest.
/// A font's box has more room over its letters than under them, so text in the middle of a
/// row or a button sits a little low there, and going up puts it back.
///
/// Upstream rounded a line's place in its text to the nearest and cut the text's own to the
/// one above, so the same height gave one row or the next by how it came about.
fn baseline(y: f32) -> f32 {
    /// What adding up the places of widgets may be short of a whole pixel.
    const SLACK: f32 = 0.02;

    (y + SLACK).floor()
}

/// Whether `glyph` is of a script whose letters touch: moved by themselves, they come apart
/// or overlap.
fn joins(text: &str, glyph: &LayoutGlyph) -> bool {
    let bytes = text.as_bytes();

    if bytes.get(glyph.start).is_none_or(u8::is_ascii) {
        return false;
    }

    text.get(glyph.start..)
        .and_then(|rest| rest.chars().next())
        .is_some_and(|c| {
            matches!(
                u32::from(c),
                // Arabic, Syriac and N'Ko.
                0x0600..=0x07FF | 0x0840..=0x08FF
                // The scripts of India that hang from a line: Devanagari, Bengali, Gurmukhi.
                | 0x0900..=0x0A7F
                // Mongolian.
                | 0x1800..=0x18AF
                // More Devanagari, and Phags-pa.
                | 0xA840..=0xA87F | 0xA8E0..=0xA8FF
                // Arabic's presentation forms.
                | 0xFB50..=0xFDFF | 0xFE70..=0xFEFE
                // Adlam.
                | 0x1E900..=0x1E95F
            )
        })
}

/// How the coverage of text is corrected for its colour, in Windows' own terms.
///
/// Blending runs on sRGB values (iced's `web-colors`), which draws the edges of light letters
/// too faint and those of dark ones too heavy; and thin strokes, which cover no pixel whole,
/// look paler than the colour asked for. DirectWrite makes up for both, by numbers that
/// Windows' ClearType tuner sets.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tone {
    /// How far from proportional a screen's light is to the values it is given.
    pub gamma: f32,
    /// How much thin dark strokes are strengthened, smoothed by an LCD's stripes.
    pub contrast: f32,
    /// The same, smoothed by shades of grey.
    pub grey_contrast: f32,
}

impl Default for Tone {
    /// What Windows sets until the tuner is run.
    fn default() -> Self {
        Self {
            gamma: 1.8,
            contrast: 0.5,
            grey_contrast: 1.0,
        }
    }
}

static TONE: OnceLock<Tone> = OnceLock::new();

/// Asks `find` how text's coverage is corrected, on the caller's thread, which may be one of its
/// own: [`tone`] waits for the answer. Once text was drawn it does nothing.
pub fn find_tone(find: impl FnOnce() -> Tone) {
    let _ = TONE.get_or_init(find);
}

/// How text's coverage is corrected.
pub fn tone() -> Tone {
    *TONE.get_or_init(Tone::default)
}

impl Tone {
    /// What [`Tone::corrected`] and `cryoglyph`'s shader need of the gamma: the factors of a
    /// polynomial that comes close to blending light itself.
    pub fn ratios(&self) -> [f32; 4] {
        // From Windows Terminal, src/renderer/atlas/dwrite.cpp, as is what is done with them.
        // Copyright (c) Microsoft Corporation, MIT license.
        const RATIOS: [[f32; 4]; 13] = [
            [0.0000, 0.0000, 0.0000, 0.0000], // 1.0
            [0.0166, -0.0807, 0.2227, -0.0751],
            [0.0350, -0.1760, 0.4325, -0.1370],
            [0.0543, -0.2821, 0.6302, -0.1876],
            [0.0739, -0.3963, 0.8167, -0.2287],
            [0.0933, -0.5161, 0.9926, -0.2616], // 1.5
            [0.1121, -0.6395, 1.1588, -0.2877],
            [0.1300, -0.7649, 1.3159, -0.3080],
            [0.1469, -0.8911, 1.4644, -0.3234],
            [0.1627, -1.0170, 1.6051, -0.3347],
            [0.1773, -1.1420, 1.7385, -0.3426], // 2.0
            [0.1908, -1.2652, 1.8650, -0.3476],
            [0.2031, -1.3864, 1.9851, -0.3501],
        ];

        let step = (self.gamma * 10.0).round().clamp(10.0, 22.0) as usize - 10;
        let [a, b, c, d] = RATIOS[step];
        let (squared, plain) = (65536.0 / (255.0 * 255.0), 256.0 / 255.0);

        [a * squared, b * plain, c * squared, d * plain]
    }

    /// The coverage to draw text of a colour with, for each a glyph's pixel may have: one for
    /// each of red, green and blue where they are covered each by its own, else one for all.
    ///
    /// `cryoglyph`'s shader does the same.
    pub fn corrected(
        &self,
        [r, g, b]: [f32; 3],
        by_stripes: bool,
    ) -> [[u8; 256]; 3] {
        let luma = 0.30 * r + 0.59 * g + 0.11 * b;
        let contrast =
            if by_stripes { self.contrast } else { self.grey_contrast };
        // Light text on a dark ground needs none, and would bloom.
        let contrast = contrast * (4.0 * (0.75 - luma)).clamp(0.0, 1.0);
        let ratios = self.ratios();

        let table = |light: f32| {
            std::array::from_fn(|c| {
                let c = c as f32 / 255.0;
                let c = c * (contrast + 1.0) / (c * contrast + 1.0);
                let bent = (ratios[0] * light + ratios[1]) * c
                    + (ratios[2] * light + ratios[3]);

                ((c + c * (1.0 - c) * bent) * 255.0).round() as u8
            })
        };

        if by_stripes {
            [table(r), table(g), table(b)]
        } else {
            [table(luma); 3]
        }
    }
}

/// How far italics lean, in degrees.
pub(super) const SLANT: f32 = 14.0;

/// How far each edge of a stroke moves out for bold text, as a share of the font's size: the
/// stroke gains twice that, about what IBM Plex Sans SemiBold's has over Regular's.
const THICKER: f32 = 1.0 / 48.0;

/// Makes the pictures of glyphs, and keeps what it knows of their fonts.
///
/// As cosmic-text's own `SwashCache` does, which makes none for an LCD's stripes. On Windows
/// DirectWrite makes them, all but those with colours of their own and those made bolder.
#[derive(Default)]
pub struct Rasterizer {
    context: ScaleContext,
    fitter: Fitter,
    #[cfg(windows)]
    native: super::native::Native,
}

impl std::fmt::Debug for Rasterizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rasterizer").finish_non_exhaustive()
    }
}

impl Rasterizer {
    /// Creates a [`Rasterizer`].
    pub fn new() -> Self {
        Self::default()
    }

    /// The picture of the glyph `key` names. One made for stripes has four bytes a pixel, a
    /// coverage for each of red, green and blue.
    pub fn image(
        &mut self,
        font_system: &mut FontSystem,
        key: CacheKey,
    ) -> Option<SwashImage> {
        let face = font_system.db().face(key.font_id)?;
        let (index, weight) = (face.index, face.weight);
        let font = font_system.get_font(key.font_id, key.font_weight)?;

        if let Some(emoji) = super::emoji::image(
            font.data(),
            index,
            key.glyph_id,
            f32::from_bits(key.font_size_bits),
            key.x_bin.as_float(),
        ) {
            return Some(emoji);
        }

        let smoothing = if key.flags.contains(RGB) {
            Smoothing::Rgb
        } else if key.flags.contains(BGR) {
            Smoothing::Bgr
        } else {
            Smoothing::Grey
        };
        let data = font.data();
        let font = font.as_swash();

        let axis = swash::tag_from_bytes(b"wght");
        let axis = font.variations().find_by_tag(axis);
        // Bold letters of a font that has none are the regular ones, thickened: of a system
        // font for some script only the regular file is loaded, and upstream drew a match
        // in a Chinese name no bolder than the rest.
        let thicker = if axis.is_none()
            && key.font_weight >= Weight::SEMIBOLD
            && weight < Weight(550)
        {
            f32::from_bits(key.font_size_bits) * THICKER
        } else {
            0.0
        };

        // DirectWrite would thicken letters too, but sideways only: the flat strokes of a match
        // in a Chinese name stay thin, and it hardly stands out.
        #[cfg(windows)]
        if thicker == 0.0
            && let Some(image) = self.native.image(font_system, key, smoothing)
        {
            return Some(image);
        }

        if thicker == 0.0
            && let Some(image) = self.fitter.image(data, index, key, smoothing)
        {
            return Some(image);
        }

        let mut scaler = self
            .context
            .builder(font)
            .size(f32::from_bits(key.font_size_bits))
            .hint(!key.flags.contains(CacheKeyFlags::DISABLE_HINTING));

        if let Some(axis) = axis {
            let value = f32::from(key.font_weight.0)
                .clamp(axis.min_value(), axis.max_value());
            scaler =
                scaler.variations([swash::Setting {
                tag: axis.tag(),
                value,
            }]);
        }

        let slant = key.flags.contains(CacheKeyFlags::FAKE_ITALIC).then(|| {
            Transform::skew(Angle::from_degrees(SLANT), Angle::ZERO)
        });

        let mut scaler = scaler.build();
        let mut draw = |aside: f32| {
            Render::new(&[
                Source::ColorOutline(0),
                Source::ColorBitmap(StrikeWith::BestFit),
                Source::Outline,
            ])
            .format(Format::Alpha)
            .offset(Vector::new(
                key.x_bin.as_float() + aside,
                key.y_bin.as_float(),
            ))
            .embolden(thicker)
            .transform(slant)
            .render(&mut scaler, key.glyph_id)
        };

        // What the stripe a third of a pixel to the left covers is what the whole pixel would
        // of a glyph a third to the right.
        let first = match smoothing {
            Smoothing::Rgb => 1.0 / 3.0,
            Smoothing::Bgr => -1.0 / 3.0,
            Smoothing::Grey => return draw(0.0),
        };

        let green = draw(0.0)?;
        if green.content != Content::Mask {
            // An emoji.
            return Some(green);
        }

        Some(striped([&draw(first)?, &green, &draw(-first)?]))
    }
}

/// One picture of three of the same glyph, each a coverage for one of a pixel's stripes.
///
/// swash makes such a picture too, but no larger than the glyph: what a stripe covers beyond
/// its edges was cut off, which left them coloured.
fn striped(stripes: [&SwashImage; 3]) -> SwashImage {
    let seen = |i: &&SwashImage| i.placement.width > 0 && i.placement.height > 0;
    let edges = |edge: fn(&Placement) -> i32| {
        stripes.into_iter().filter(seen).map(move |i| edge(&i.placement))
    };

    let left = edges(|p| p.left).min().unwrap_or(0);
    let top = edges(|p| p.top).max().unwrap_or(0);
    let right = edges(|p| p.left + p.width as i32).max().unwrap_or(0);
    let bottom = edges(|p| p.top - p.height as i32).min().unwrap_or(0);

    let width = (right - left) as usize;
    let height = (top - bottom) as usize;
    let mut data = vec![0; width * height * 4];

    for (channel, stripe) in stripes.into_iter().enumerate().filter(|(_, i)| seen(i))
    {
        let at = &stripe.placement;
        let across = (at.left - left) as usize;
        let down = (top - at.top) as usize;

        for (y, row) in stripe.data.chunks_exact(at.width as usize).enumerate() {
            let start = ((y + down) * width + across) * 4 + channel;

            for (to, from) in data[start..].iter_mut().step_by(4).zip(row) {
                *to = *from;
            }
        }
    }

    SwashImage {
        content: Content::SubpixelMask,
        placement: Placement {
            left,
            top,
            width: width as u32,
            height: height as u32,
        },
        data,
        ..SwashImage::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cosmic_text::{Attrs, Buffer, Family, Metrics, Shaping, fontdb};

    const SANS: &[u8] =
        include_bytes!("../../../../crates/ui/fonts/IBMPlexSans-Regular.ttf");

    fn plex() -> FontSystem {
        let mut db = fontdb::Database::new();
        db.load_font_data(SANS.to_vec());
        FontSystem::new_with_locale_and_db("en-US".into(), db)
    }

    /// `text` at 13 pixels in Plex Sans, each glyph where `smoothing` puts it.
    fn placed(
        fonts: &mut FontSystem,
        text: &str,
        at: (f32, f32),
        scale: f32,
        smoothing: Smoothing,
    ) -> Vec<PhysicalGlyph> {
        let mut buffer = Buffer::new(fonts, Metrics::new(13.0, 17.0));
        let sans = Attrs::new().family(Family::Name("IBM Plex Sans"));
        buffer.set_text(fonts, text, &sans, Shaping::Advanced, None);
        buffer.shape_until_scroll(fonts, false);
        let run = buffer.layout_runs().next().unwrap();
        let mut placer = Placer::new(&run, at, scale, smoothing);
        run.glyphs.iter().map(|g| placer.place(g)).collect()
    }

    /// The left edge of a stroke covers a pixel's right stripe before its left one.
    #[test]
    fn a_stroke_covers_the_stripes_it_reaches_first() {
        let mut fonts = plex();
        let mut pictures = Rasterizer::new();
        for (smoothing, right) in [(Smoothing::Rgb, 2), (Smoothing::Bgr, 0)] {
            let l = placed(&mut fonts, "l", (0.0, 0.0), 1.0, smoothing);
            let image = pictures.image(&mut fonts, l[0].cache_key).unwrap();
            assert_eq!(image.content, Content::SubpixelMask);
            let width = image.placement.width as usize * 4;
            // A row through the stem.
            let row = &image.data[width * 3..width * 4];
            let edge = row.chunks_exact(4).find(|p| p[..3] != [0; 3]).unwrap();
            assert!(edge[right] > edge[2 - right], "{smoothing:?}: {edge:?}");
            // As much of every stripe is covered in all: the text has no colour of its own.
            let sums: [i32; 3] = std::array::from_fn(|c| {
                row.iter().skip(c).step_by(4).map(|&v| i32::from(v)).sum()
            });
            assert!(sums.iter().all(|s| (s - sums[1]).abs() <= 3), "{sums:?}");
        }
    }

    /// Glyphs keep to whole pixels where only shades of grey smooth them on a coarse screen.
    #[test]
    fn grey_glyphs_start_on_whole_pixels_at_a_small_scale() {
        let mut fonts = plex();
        let mut offsets = |scale, smoothing| {
            let glyphs =
                placed(&mut fonts, "illustration", (0.3, 0.0), scale, smoothing);
            glyphs.iter().any(|g| g.cache_key.x_bin.as_float() != 0.0)
        };
        assert!(!offsets(1.0, Smoothing::Grey));
        assert!(offsets(1.5, Smoothing::Grey));
        assert!(offsets(1.0, Smoothing::Rgb));
    }

    /// A pixel of a fine screen is drawn the same with stripes asked for or not.
    #[test]
    fn a_fine_screen_has_no_use_for_stripes() {
        let mut fonts = plex();
        let mut keys = |smoothing| {
            let glyphs = placed(&mut fonts, "abc", (0.0, 0.0), 2.0, smoothing);
            glyphs.iter().map(|g| g.cache_key).collect::<Vec<_>>()
        };
        assert_eq!(keys(Smoothing::Rgb), keys(Smoothing::Grey));
    }

    /// Texts laid out at one height stand on one row, whatever share of it is their own.
    #[test]
    fn a_baseline_goes_by_where_it_ends_up() {
        assert_eq!(baseline(12.0), 12.0);
        assert_eq!(baseline(11.999), 12.0);
        assert_eq!(baseline(12.9), 12.0);

        let mut fonts = plex();
        let mut baseline = |top| {
            placed(&mut fonts, "a", (0.0, top), 1.0, Smoothing::Grey)[0].y
        };
        let first = baseline(0.0);
        let steps: Vec<_> =
            (1..=10).map(|t| baseline(t as f32 / 10.0) - first).collect();
        assert_eq!(steps[9], 1);
        assert!(steps.is_sorted(), "{steps:?}");
    }

    #[test]
    fn letters_that_touch_are_told_from_those_that_do_not() {
        let mut fonts = plex();
        let mut glyph = |text: &str| {
            let mut buffer = Buffer::new(&mut fonts, Metrics::new(13.0, 17.0));
            buffer.set_text(
                &mut fonts,
                text,
                &Attrs::new(),
                Shaping::Advanced,
                None,
            );
            buffer.shape_until_scroll(&mut fonts, false);
            let run = buffer.layout_runs().next().unwrap();
            joins(run.text, &run.glyphs[0])
        };
        assert!(glyph("\u{0645}"));
        assert!(glyph("\u{0939}"));
        assert!(!glyph("m"));
        assert!(!glyph("\u{05E9}"));
        assert!(!glyph("\u{4E2D}"));
    }

    /// Bold text in a font with regular letters alone is thickened, and italics are the same
    /// letters slanted, whatever script they are in.
    #[test]
    fn a_font_makes_do_for_bold_and_italic() {
        let mut fonts = plex();
        let mut pictures = Rasterizer::new();
        let key =
            placed(&mut fonts, "l", (0.0, 0.0), 1.0, Smoothing::Grey)[0].cache_key;
        let mut ink = |key| -> u32 {
            let image = pictures.image(&mut fonts, key).unwrap();
            image.data.iter().map(|&c| u32::from(c)).sum()
        };
        let regular = ink(key);
        let bold = ink(CacheKey {
            font_weight: Weight::SEMIBOLD,
            ..key
        });
        assert!(bold > regular * 11 / 10, "{regular} {bold}");

        let italic = crate::text::to_attributes(crate::core::Font {
            style: crate::core::font::Style::Italic,
            ..crate::core::Font::DEFAULT
        });
        assert_eq!(italic.style, cosmic_text::Style::Normal);
        assert!(italic.cache_key_flags.contains(CacheKeyFlags::FAKE_ITALIC));
    }

    /// By what Windows sets, dark text is drawn a little lighter than its coverage and light
    /// text a good deal heavier; thin strokes in shades of grey need more of a push.
    #[test]
    fn coverage_is_corrected_as_windows_does_it() {
        let tone = Tone::default();
        let half = |light, by_stripes| tone.corrected([light; 3], by_stripes)[1][128];
        assert_eq!([half(0.0, true), half(0.0, false)], [101, 118]);
        assert_eq!([half(1.0, true), half(1.0, false)], [178, 178]);

        for light in [0.0, 0.3, 0.6, 1.0] {
            for table in tone.corrected([light, 0.5, 1.0 - light], true) {
                assert_eq!((table[0], table[255]), (0, 255));
                assert!(table.is_sorted());
            }
        }
        // A screen that shows light as it is told, and no contrast asked for.
        let plain = Tone { gamma: 1.0, contrast: 0.0, grey_contrast: 0.0 };
        let table = plain.corrected([0.2; 3], false)[0];
        assert!((0..256).all(|c| usize::from(table[c]) == c));
    }
}
