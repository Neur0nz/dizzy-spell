//! Pictures of small letters, drawn as Windows draws them: fitted to the rows of pixels by the
//! font's own instructions, each row then either in a stroke or out of it.
//!
//! A font says in its `gasp` table up to which size it is to be drawn like that, 16 pixels for
//! IBM Plex. Smoothed from top to bottom too, as swash does at every size, the flat parts of
//! a letter are spread over two rows at such sizes, which reads as blur. DirectWrite, which
//! browsers and most programs on Windows draw text with, follows the table.
//!
//! New in dizzy-spell's copy (vendor/README.md).
use cosmic_text::skrifa::bitmap::BitmapFormat;
use cosmic_text::skrifa::instance::Size;
use cosmic_text::skrifa::outline::{
    DrawSettings, Engine, HintingInstance, HintingOptions, OutlinePen,
    SmoothMode, Target,
};
use cosmic_text::skrifa::raw::TableProvider;
use cosmic_text::skrifa::raw::tables::gasp::GaspRangeBehavior;
use cosmic_text::skrifa::{FontRef, GlyphId, MetadataProvider, Tag};
use cosmic_text::{CacheKey, CacheKeyFlags, Placement, SwashContent, SwashImage};

use super::glyph::Smoothing;

/// How many fonts at a size are kept ready: a window has a few sizes of a few weights.
const KEPT: usize = 12;

/// Draws small letters, and keeps what their fonts need to be told once for each size.
#[derive(Default)]
pub struct Fitter {
    fonts: Vec<(FontAt, Option<HintingInstance>)>,
    lines: Lines,
    crossings: Vec<Crossing>,
    spans: Vec<Span>,
}

/// A font at a size and a weight.
type FontAt = (cosmic_text::fontdb::ID, u32, u16);

impl Fitter {
    /// The picture of the glyph `key` names, of face `index` of the font file `data`; `None`
    /// for one that is to be smoothed from top to bottom too, that no instructions fit to the
    /// rows, of which this would lose the thin parts, or that has colours of its own.
    pub fn image(
        &mut self,
        data: &[u8],
        index: u32,
        key: CacheKey,
        smoothing: Smoothing,
    ) -> Option<SwashImage> {
        let font = FontRef::from_index(data, index).ok()?;
        let at = (key.font_id, key.font_size_bits, key.font_weight.0);

        let place = self.fonts.iter().position(|(kept, _)| *kept == at);
        let kept = match place {
            Some(place) => self.fonts.remove(place),
            None => (at, ready(&font, at)),
        };
        self.fonts.truncate(KEPT - 1);
        // The one used last comes first.
        self.fonts.insert(0, kept);
        let hinter = self.fonts[0].1.as_ref()?;

        let id = GlyphId::from(key.glyph_id);
        let glyph = font.outline_glyphs().get(id)?;
        if glyph.has_hinting() != Some(true)
            || font.color_glyphs().get(id).is_some()
        {
            return None;
        }

        self.lines.start(
            key.x_bin.as_float(),
            if key.flags.contains(CacheKeyFlags::FAKE_ITALIC) {
                super::glyph::SLANT.to_radians().tan()
            } else {
                0.0
            },
        );
        let _ = glyph
            .draw(DrawSettings::hinted(hinter, false), &mut self.lines)
            .ok()?;

        Some(self.picture(smoothing))
    }

    /// The picture of the outline in `lines`.
    fn picture(&mut self, smoothing: Smoothing) -> SwashImage {
        // How many places across a pixel are looked at, and how far into the pixel before
        // reaches what its first stripe is made of: each takes in a whole pixel's width, with
        // itself in the middle, or the letters would be coloured.
        let (samples, before) = match smoothing {
            Smoothing::Grey => (8, 0),
            Smoothing::Rgb | Smoothing::Bgr => (6, 2),
        };
        self.find_spans(samples as f32);

        let edge = |ends: Option<i32>| ends.unwrap_or(0);
        let left = edge(self.spans.iter().map(|s| s.from).min());
        let left = (left - before).div_euclid(samples);
        let right = edge(self.spans.iter().map(|s| s.to).max());
        let right = (right - 1 + before).div_euclid(samples) + 1;
        let top = edge(self.spans.iter().map(|s| s.row).max()) + 1;
        let bottom = edge(self.spans.iter().map(|s| s.row).min());

        let (width, height) = if self.spans.is_empty() {
            (0, 0)
        } else {
            ((right - left) as usize, (top - bottom) as usize)
        };
        let (channels, steps) = match smoothing {
            Smoothing::Grey => (1, 1),
            Smoothing::Rgb | Smoothing::Bgr => (4, 3),
        };
        let mut data = vec![0; width * height * channels];

        for span in &self.spans {
            let row = (top - 1 - span.row) as usize * width * channels;
            let first = (span.from - before).div_euclid(samples);
            let last = (span.to - 1 + before).div_euclid(samples);

            for x in first..=last {
                let pixel = row + (x - left) as usize * channels;

                for step in 0..steps {
                    let start = x * samples - before + step as i32 * 2;
                    let seen = (span.to.min(start + samples)
                        - span.from.max(start))
                    .max(0);
                    let channel = match smoothing {
                        Smoothing::Bgr => 2 - step,
                        _ => step,
                    };
                    data[pixel + channel] += seen as u8;
                }
            }
        }

        // From places covered to a share of 255.
        let samples = samples as u16;
        for value in &mut data {
            *value = ((u16::from(*value) * 255 + samples / 2) / samples) as u8;
        }

        SwashImage {
            content: if channels == 1 {
                SwashContent::Mask
            } else {
                SwashContent::SubpixelMask
            },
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

    /// Finds what of each row lies in the outline, measured in its middle.
    fn find_spans(&mut self, samples: f32) {
        self.crossings.clear();
        for &[(x0, y0), (x1, y1)] in &self.lines.lines {
            let (low, high) = (y0.min(y1), y0.max(y1));

            for row in (low - 0.5).ceil() as i32..(high - 0.5).ceil() as i32 {
                let along = (row as f32 + 0.5 - y0) / (y1 - y0);
                let x = x0 + along * (x1 - x0);

                self.crossings.push(Crossing {
                    row,
                    // The first place at or after it.
                    at: (x * samples - 0.5).ceil() as i32,
                    turn: if y1 > y0 { 1 } else { -1 },
                });
            }
        }
        self.crossings.sort_unstable_by_key(|c| (c.row, c.at));

        self.spans.clear();
        let mut inside = 0;
        let mut from = 0;
        for crossing in &self.crossings {
            if inside == 0 {
                from = crossing.at;
            }
            inside += crossing.turn;
            if inside == 0 && crossing.at > from {
                self.spans.push(Span {
                    row: crossing.row,
                    from,
                    to: crossing.at,
                });
            }
        }
    }
}

/// What fits the letters of `font` to the rows, if they are to be drawn that way.
fn ready(font: &FontRef<'_>, (_, size, weight): FontAt) -> Option<HintingInstance> {
    let size = f32::from_bits(size);
    let outlines = font.outline_glyphs();

    // The pictures some fonts of emoji bring are swash's to draw.
    let pictures = matches!(
        font.bitmap_strikes().format(),
        Some(BitmapFormat::Sbix | BitmapFormat::Cbdt)
    );

    if pictures || !in_whole_rows(font, size) || !outlines.prefer_interpreter() {
        return None;
    }

    let location =
        font.axes().location([(Tag::new(b"wght"), f32::from(weight))]);

    HintingInstance::new(
        &outlines,
        Size::new(size),
        &location,
        HintingOptions {
            engine: Engine::Interpreter,
            target: Target::Smooth {
                mode: SmoothMode::Lcd,
                symmetric_rendering: false,
                preserve_linear_metrics: true,
            },
        },
    )
    .ok()
    .filter(HintingInstance::is_enabled)
}

/// Whether `font` asks for no smoothing from top to bottom at this size.
fn in_whole_rows(font: &FontRef<'_>, size: f32) -> bool {
    let Ok(gasp) = font.gasp() else {
        return false;
    };
    let size = size.round() as u16;

    // The first version of the table knows nothing of this.
    gasp.version() > 0
        && gasp
            .gasp_ranges()
            .iter()
            .find(|range| size <= range.range_max_ppem())
            .is_some_and(|range| {
                let asked = range.range_gasp_behavior();

                asked.contains(GaspRangeBehavior::GASP_GRIDFIT)
                    && !asked.contains(GaspRangeBehavior::GASP_SYMMETRIC_SMOOTHING)
            })
}

/// Where an edge of the outline crosses the middle of a row, counted upwards.
struct Crossing {
    row: i32,
    at: i32,
    turn: i32,
}

/// A stretch of a row that lies in the outline.
struct Span {
    row: i32,
    from: i32,
    to: i32,
}

/// An outline in straight lines, moved and slanted.
#[derive(Default)]
struct Lines {
    lines: Vec<[(f32, f32); 2]>,
    first: (f32, f32),
    last: (f32, f32),
    aside: f32,
    slant: f32,
}

impl Lines {
    fn start(&mut self, aside: f32, slant: f32) {
        self.lines.clear();
        self.aside = aside;
        self.slant = slant;
    }

    fn at(&self, x: f32, y: f32) -> (f32, f32) {
        (x + y * self.slant + self.aside, y)
    }

    fn line(&mut self, to: (f32, f32)) {
        self.lines.push([self.last, to]);
        self.last = to;
    }

    /// Adds a curve as lines, more of them the greater its `bend`.
    fn curve(&mut self, bend: f32, point: impl Fn(f32) -> (f32, f32)) {
        /// Lines for a bend of one pixel, squared: they stay within 1/32 of a pixel.
        const FINENESS: f32 = 8.0;

        let count = (bend * FINENESS).sqrt().ceil().clamp(1.0, 32.0);
        for i in 1..=count as u32 {
            self.line(point(i as f32 / count));
        }
    }
}

/// How far `b` is from the middle of `a` and `c`, twice over.
fn bend(a: (f32, f32), b: (f32, f32), c: (f32, f32)) -> f32 {
    (a.0 - 2.0 * b.0 + c.0).hypot(a.1 - 2.0 * b.1 + c.1)
}

impl OutlinePen for Lines {
    fn move_to(&mut self, x: f32, y: f32) {
        self.first = self.at(x, y);
        self.last = self.first;
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.line(self.at(x, y));
    }

    fn quad_to(&mut self, bx: f32, by: f32, x: f32, y: f32) {
        let (a, b, c) = (self.last, self.at(bx, by), self.at(x, y));

        self.curve(bend(a, b, c), |t| {
            let s = 1.0 - t;
            let mix = |a, b, c| s * s * a + 2.0 * s * t * b + t * t * c;
            (mix(a.0, b.0, c.0), mix(a.1, b.1, c.1))
        });
    }

    fn curve_to(&mut self, bx: f32, by: f32, cx: f32, cy: f32, x: f32, y: f32) {
        let (a, b, c, d) =
            (self.last, self.at(bx, by), self.at(cx, cy), self.at(x, y));

        self.curve(3.0 * bend(a, b, c).max(bend(b, c, d)), |t| {
            let s = 1.0 - t;
            let mix = |a, b, c, d| {
                s * s * s * a
                    + 3.0 * s * t * (s * b + t * c)
                    + t * t * t * d
            };
            (mix(a.0, b.0, c.0, d.0), mix(a.1, b.1, c.1, d.1))
        });
    }

    fn close(&mut self) {
        if self.last != self.first {
            self.line(self.first);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::glyph::Rasterizer;
    use cosmic_text::{FontSystem, SubpixelBin, Weight, fontdb};

    const SANS: &[u8] =
        include_bytes!("../../../../crates/ui/fonts/IBMPlexSans-Regular.ttf");

    fn picture(
        letter: char,
        size: f32,
        aside: SubpixelBin,
        flags: CacheKeyFlags,
        smoothing: Smoothing,
    ) -> Option<SwashImage> {
        let mut db = fontdb::Database::new();
        db.load_font_data(SANS.to_vec());
        let key = CacheKey {
            font_id: db.faces().next().unwrap().id,
            glyph_id: FontRef::new(SANS)
                .unwrap()
                .charmap()
                .map(letter)
                .unwrap()
                .to_u32() as u16,
            font_size_bits: size.to_bits(),
            x_bin: aside,
            y_bin: SubpixelBin::Zero,
            font_weight: Weight::NORMAL,
            flags,
        };
        // It is what the renderers get.
        let mut fonts = FontSystem::new_with_locale_and_db("en".into(), db);
        assert!(Rasterizer::new().image(&mut fonts, key).is_some());
        Fitter::default().image(SANS, 0, key, smoothing)
    }

    /// Without the bytes a pixel of stripes has to spare.
    fn stripes(image: &SwashImage) -> Vec<u8> {
        let pixels = image.data.chunks_exact(4);
        pixels.flat_map(|p| p[..3].to_vec()).collect()
    }

    /// `text` as bytes, from hexadecimal digits.
    fn bytes(text: &str) -> Vec<u8> {
        let digits: Vec<u8> = text
            .chars()
            .filter_map(|c| c.to_digit(16).map(|d| d as u8))
            .collect();
        digits.chunks_exact(2).map(|d| d[0] * 16 + d[1]).collect()
    }

    /// An "e" of 12 pixels, as DirectWrite drew it on Windows 11 (its ClearType texture for
    /// `DWRITE_RENDERING_MODE1_NATURAL` with grid fitting, what it recommends for this font).
    #[test]
    fn a_letter_is_what_windows_draws() {
        let e = picture(
            'e',
            12.0,
            SubpixelBin::Zero,
            CacheKeyFlags::empty(),
            Smoothing::Rgb,
        )
        .unwrap();
        let windows = "
            0000000055aaffffffffffffffffaa550000000000
            002b80d5d5802b0000000000002b80d5d5802b0000
            0055aaffffffffffffffffffffffffffffaa550000
            2b80d5ffaa55000000000000000000000000000000
            002b80d5ffaa550000000000002b80d5d5802b0000
            0000000055aaffffffffffffffffaa550000000000";
        assert_eq!((e.placement.left, e.placement.top), (0, 6));
        assert_eq!((e.placement.width, e.placement.height), (7, 6));

        // An edge may be a place across to one side, a sixth of a pixel: Windows rounds where
        // it is by rules of its own.
        let (ours, windows) = (stripes(&e), bytes(windows));
        assert_eq!(ours.len(), windows.len());
        let apart = ours.iter().zip(&windows).map(|(o, w)| o.abs_diff(*w));
        assert!(apart.clone().all(|by| by <= 43), "{ours:?}");
        assert!(apart.filter(|by| *by > 0).count() <= 8, "{ours:?}");
    }

    /// Every row of an "E" is in one of its bars or between them.
    #[test]
    fn flat_strokes_fill_whole_rows() {
        for smoothing in [Smoothing::Grey, Smoothing::Rgb, Smoothing::Bgr] {
            let e = picture(
                'E',
                13.0,
                SubpixelBin::Two,
                CacheKeyFlags::empty(),
                smoothing,
            )
            .unwrap();
            let across = e.data.len() / e.placement.height as usize;
            let longest = |row: &[u8]| row.iter().filter(|c| **c == 255).count();
            let rows: Vec<_> = e.data.chunks_exact(across).map(longest).collect();
            let bar = rows[0];
            assert!(rows.iter().all(|r| *r <= bar / 2 || *r + 3 >= bar), "{rows:?}");
        }
    }

    /// Stripes that run the other way are the same picture with red and blue swapped.
    #[test]
    fn blue_first_is_red_first_swapped() {
        let picture = |smoothing| {
            picture('g', 13.0, SubpixelBin::One, CacheKeyFlags::FAKE_ITALIC, smoothing)
                .unwrap()
        };
        let (rgb, bgr) = (picture(Smoothing::Rgb), picture(Smoothing::Bgr));
        assert_eq!(rgb.placement.left, bgr.placement.left);
        assert_eq!(rgb.data.len(), bgr.data.len());
        for (rgb, bgr) in rgb.data.chunks_exact(4).zip(bgr.data.chunks_exact(4)) {
            assert_eq!([rgb[0], rgb[1], rgb[2]], [bgr[2], bgr[1], bgr[0]]);
        }
    }

    /// Larger letters are smoothed from top to bottom too, as the font asks.
    #[test]
    fn a_font_says_how_large_its_small_letters_are() {
        let drawn = |size| {
            let aside = SubpixelBin::Zero;
            picture('e', size, aside, CacheKeyFlags::empty(), Smoothing::Rgb)
                .is_some()
        };
        assert!(drawn(12.0) && drawn(16.25));
        assert!(!drawn(8.0) && !drawn(17.0) && !drawn(40.0));
    }

    #[test]
    fn a_space_has_an_empty_picture() {
        let aside = SubpixelBin::Three;
        let space =
            picture(' ', 13.0, aside, CacheKeyFlags::empty(), Smoothing::Rgb);
        assert!(space.is_none_or(|s| s.data.is_empty()));
    }
}
