//! Pictures of letters made by Windows itself, with DirectWrite.
//!
//! Only the last step is its own: cosmic-text still picks fonts and lays text out, `Placer` still
//! puts each glyph on the screen's pixels, and the renderers still blend the picture with what
//! is there. What this does not draw is left to swash and [`super::fitted`], as on other systems.
//!
//! New in dizzy-spell's copy (vendor/README.md).
#![allow(unsafe_code)]
use std::mem::ManuallyDrop;
use std::sync::OnceLock;

use cosmic_text::fontdb::{self, Source};
use cosmic_text::skrifa::raw::TableProvider;
use cosmic_text::skrifa::{FontRef, GlyphId, MetadataProvider, Tag};
use cosmic_text::{
    CacheKey, CacheKeyFlags, FontSystem, Placement, SwashContent, SwashImage,
};
use windows::Win32::Graphics::DirectWrite::*;
use windows::core::{HSTRING, Interface, Result};

use super::glyph::{SLANT, Smoothing};

/// How much wider DirectWrite's bold strokes are made, as a share of the font's size: by itself
/// it thickens a font's regular letters by less than a bold font's have over them, and less the
/// larger they are, so that a match in a Chinese name hardly stood out.
const BOLDER: f32 = 1.0 / 48.0;

/// Draws glyphs with DirectWrite, and keeps the fonts it opened for that.
#[derive(Default)]
pub struct Native {
    /// `None` for a font that DirectWrite does not open.
    fonts: Vec<((fontdb::ID, u16), Option<Opened>)>,
}

/// A font at a weight.
struct Opened {
    face: IDWriteFontFace3,
    /// Whether some of its glyphs have colours of their own.
    coloured: bool,
}

// SAFETY: DirectWrite's objects are free-threaded: they belong to no COM apartment and may be
// used from any thread.
unsafe impl Send for Opened {}
// SAFETY: as above.
unsafe impl Sync for Opened {}

impl Native {
    /// The picture of the glyph `key` names, as [`super::glyph::Rasterizer::image`] describes it.
    /// `None` for one with colours of its own, or that DirectWrite cannot draw. `bolder` thickens
    /// it, for a font that has no letters of the weight asked for.
    pub fn image(
        &mut self,
        fonts: &mut FontSystem,
        key: CacheKey,
        bolder: bool,
        smoothing: Smoothing,
    ) -> Option<SwashImage> {
        let windows = DirectWrite::get()?;
        let at = (key.font_id, key.font_weight.0);

        let place = match self.fonts.iter().position(|(kept, _)| *kept == at) {
            Some(place) => place,
            None => {
                self.fonts.push((at, windows.open(fonts, key, bolder)));
                self.fonts.len() - 1
            }
        };
        let opened = self.fonts[place].1.as_ref()?;

        if opened.coloured && has_colours(fonts, key)? {
            return None;
        }

        let draw = |aside: f32| {
            windows.draw(&opened.face, key, aside, smoothing).ok().flatten()
        };
        if bolder {
            let more = f32::from_bits(key.font_size_bits) * BOLDER / 2.0;
            Some(both(&draw(-more)?, &draw(more)?))
        } else {
            draw(0.0)
        }
    }
}

/// One picture of two of the same glyph, a little apart.
fn both(a: &SwashImage, b: &SwashImage) -> SwashImage {
    let (p, q) = (a.placement, b.placement);
    let left = p.left.min(q.left);
    let top = p.top.max(q.top);
    let right = (p.left + p.width as i32).max(q.left + q.width as i32);
    let bottom = (p.top - p.height as i32).min(q.top - q.height as i32);

    let samples = if a.content == SwashContent::Mask { 1 } else { 4 };
    let width = (right - left) as usize * samples;
    let mut data = vec![0; width * (top - bottom) as usize];

    for image in [a, b] {
        let at = &image.placement;
        let across = (at.left - left) as usize * samples;
        let rows = image.data.chunks_exact(at.width as usize * samples);

        for (row, to) in
            rows.zip(data.chunks_exact_mut(width).skip((top - at.top) as usize))
        {
            for (to, from) in to[across..].iter_mut().zip(row) {
                *to = (*to).max(*from);
            }
        }
    }

    SwashImage {
        content: a.content,
        placement: Placement {
            left,
            top,
            width: (right - left) as u32,
            height: (top - bottom) as u32,
        },
        data,
        ..SwashImage::new()
    }
}

/// Whether the glyph `key` names is one of a font's coloured ones.
fn has_colours(fonts: &mut FontSystem, key: CacheKey) -> Option<bool> {
    let index = fonts.db().face(key.font_id)?.index;
    let font = fonts.get_font(key.font_id, key.font_weight)?;
    let font = FontRef::from_index(font.data(), index).ok()?;

    Some(
        has_pictures(&font)
            || font.color_glyphs().get(GlyphId::from(key.glyph_id)).is_some(),
    )
}

/// Whether `font` is one of emoji that brings pictures of them.
fn has_pictures(font: &FontRef<'_>) -> bool {
    font.sbix().is_ok() || font.cbdt().is_ok()
}

/// What of DirectWrite every font needs: one for the whole program.
struct DirectWrite {
    factory: IDWriteFactory6,
    /// Opens fonts that are in memory.
    memory: IDWriteInMemoryFontFileLoader,
    /// The person's own settings (Windows' ClearType tuner).
    params: IDWriteRenderingParams,
}

// SAFETY: as for `Opened`.
unsafe impl Send for DirectWrite {}
// SAFETY: as for `Opened`.
unsafe impl Sync for DirectWrite {}

impl DirectWrite {
    /// `None` before Windows 10 version 1803, which has no `IDWriteFactory6`.
    fn get() -> Option<&'static Self> {
        static ONE: OnceLock<Option<DirectWrite>> = OnceLock::new();

        ONE.get_or_init(|| Self::new().ok()).as_ref()
    }

    fn new() -> Result<Self> {
        // SAFETY: calls that take no pointers of ours. The loader stays registered, as the
        // factory lives as long as the program.
        unsafe {
            let factory: IDWriteFactory6 =
                DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let memory = factory.CreateInMemoryFontFileLoader()?;
            factory.RegisterFontFileLoader(&memory)?;
            let params =
                factory.cast::<IDWriteFactory>()?.CreateRenderingParams()?;

            Ok(Self {
                factory,
                memory,
                params,
            })
        }
    }

    /// Opens the font `key` names, at its weight.
    fn open(
        &self,
        fonts: &mut FontSystem,
        key: CacheKey,
        bolder: bool,
    ) -> Option<Opened> {
        let info = fonts.db().face(key.font_id)?;
        let (index, source) = (info.index, info.source.clone());
        let bytes = fonts.get_font(key.font_id, key.font_weight)?;
        let bytes = bytes.data();
        let font = FontRef::from_index(bytes, index).ok()?;

        let weight = [DWRITE_FONT_AXIS_VALUE {
            axisTag: DWRITE_FONT_AXIS_TAG_WEIGHT,
            value: f32::from(key.font_weight.0),
        }];
        let has_weights =
            font.axes().iter().any(|axis| axis.tag() == Tag::new(b"wght"));

        // SAFETY: the pointer and the length are those of `bytes`, which DirectWrite copies, as
        // it is given no owner to keep them alive.
        let face = unsafe {
            let file = match &source {
                Source::File(path) | Source::SharedFile(path, _) => {
                    self.factory.CreateFontFileReference(
                        &HSTRING::from(path.as_path()),
                        None,
                    )
                }
                Source::Binary(_) => {
                    self.memory.CreateInMemoryFontFileReference(
                        &self.factory,
                        bytes.as_ptr().cast(),
                        u32::try_from(bytes.len()).ok()?,
                        None,
                    )
                }
            }
            .ok()?;

            self.factory
                .CreateFontFaceReference(
                    &file,
                    index,
                    if bolder {
                        DWRITE_FONT_SIMULATIONS_BOLD
                    } else {
                        DWRITE_FONT_SIMULATIONS_NONE
                    },
                    if has_weights { &weight } else { &[] },
                )
                .and_then(|font| font.CreateFontFace())
                .ok()?
        };

        Some(Opened {
            face: face.cast().ok()?,
            coloured: has_pictures(&font) || font.colr().is_ok(),
        })
    }

    /// The picture of the glyph `key` names, moved `aside` by a part of a pixel.
    ///
    /// `None` for a glyph that DirectWrite gives no picture of: a space, one so large that it is
    /// better filled as a shape, or now and then one that does have ink. swash tells them apart.
    fn draw(
        &self,
        face: &IDWriteFontFace3,
        key: CacheKey,
        aside: f32,
        smoothing: Smoothing,
    ) -> Result<Option<SwashImage>> {
        let size = f32::from_bits(key.font_size_bits);
        let slant = key.flags.contains(CacheKeyFlags::FAKE_ITALIC).then(|| {
            DWRITE_MATRIX {
                m11: 1.0,
                m22: 1.0,
                // Up is less here.
                m21: -SLANT.to_radians().tan(),
                ..DWRITE_MATRIX::default()
            }
        });
        let slant = slant.as_ref().map(std::ptr::from_ref);

        // Both kinds hold one byte a sample: one for a pixel, or one for each of its stripes.
        let (smoothed, texture, samples) = match smoothing {
            Smoothing::Grey => (
                DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE,
                DWRITE_TEXTURE_ALIASED_1x1,
                1,
            ),
            Smoothing::Rgb | Smoothing::Bgr => (
                DWRITE_TEXT_ANTIALIAS_MODE_CLEARTYPE,
                DWRITE_TEXTURE_CLEARTYPE_3x1,
                3,
            ),
        };
        let (glyph, advance) = (key.glyph_id, 0.0);

        // SAFETY: every pointer is to a local that outlives the call it is given to, and `data`
        // is as large as `bounds` asks for.
        let (bounds, data) = unsafe {
            let (mut mode, mut fit) =
                (DWRITE_RENDERING_MODE1_DEFAULT, DWRITE_GRID_FIT_MODE_DEFAULT);
            face.GetRecommendedRenderingMode(
                size,
                96.0,
                96.0,
                slant,
                false,
                DWRITE_OUTLINE_THRESHOLD_ANTIALIASED,
                DWRITE_MEASURING_MODE_NATURAL,
                &self.params,
                &raw mut mode,
                &raw mut fit,
            )?;
            if mode == DWRITE_RENDERING_MODE1_OUTLINE {
                return Ok(None);
            }
            // Its picture is not smoothed at all.
            if mode == DWRITE_RENDERING_MODE1_ALIASED {
                mode = DWRITE_RENDERING_MODE1_NATURAL;
            }

            let mut run = DWRITE_GLYPH_RUN {
                fontFace: ManuallyDrop::new(Some(face.cast()?)),
                fontEmSize: size,
                glyphCount: 1,
                glyphIndices: &raw const glyph,
                glyphAdvances: &raw const advance,
                ..DWRITE_GLYPH_RUN::default()
            };
            let analysis = self.factory.CreateGlyphRunAnalysis(
                &raw const run,
                slant,
                mode,
                DWRITE_MEASURING_MODE_NATURAL,
                fit,
                smoothed,
                key.x_bin.as_float() + aside,
                0.0,
            );
            ManuallyDrop::drop(&mut run.fontFace);
            let analysis = analysis?;

            let bounds = analysis.GetAlphaTextureBounds(texture)?;
            if bounds.right <= bounds.left || bounds.bottom <= bounds.top {
                return Ok(None);
            }
            let across = (bounds.right - bounds.left) as usize;
            let down = (bounds.bottom - bounds.top) as usize;
            let mut data = vec![0; across * down * samples];
            analysis.CreateAlphaTexture(texture, &raw const bounds, &mut data)?;

            (bounds, data)
        };

        let four = |of: fn(&[u8]) -> [u8; 4]| {
            data.chunks_exact(3).flat_map(of).collect()
        };
        let (content, data) = match smoothing {
            Smoothing::Grey => (SwashContent::Mask, data),
            Smoothing::Rgb => {
                (SwashContent::SubpixelMask, four(|p| [p[0], p[1], p[2], 0]))
            }
            Smoothing::Bgr => {
                (SwashContent::SubpixelMask, four(|p| [p[2], p[1], p[0], 0]))
            }
        };

        Ok(Some(SwashImage {
            content,
            placement: Placement {
                left: bounds.left,
                top: -bounds.top,
                width: (bounds.right - bounds.left) as u32,
                height: (bounds.bottom - bounds.top) as u32,
            },
            data,
            ..SwashImage::new()
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::fitted::Fitter;
    use crate::text::glyph::Rasterizer;
    use cosmic_text::{SubpixelBin, Weight};

    const SANS: &[u8] =
        include_bytes!("../../../../crates/ui/fonts/IBMPlexSans-Regular.ttf");

    fn plex() -> FontSystem {
        let mut db = fontdb::Database::new();
        db.load_font_data(SANS.to_vec());
        FontSystem::new_with_locale_and_db("en".into(), db)
    }

    fn key(fonts: &FontSystem, letter: char, size: f32) -> CacheKey {
        let letter = FontRef::new(SANS).unwrap().charmap().map(letter);
        CacheKey {
            font_id: fonts.db().faces().next().unwrap().id,
            glyph_id: letter.unwrap().to_u32() as u16,
            font_size_bits: size.to_bits(),
            x_bin: SubpixelBin::Two,
            y_bin: SubpixelBin::Zero,
            font_weight: Weight::NORMAL,
            flags: CacheKeyFlags::empty(),
        }
    }

    fn drawn(key: CacheKey, bolder: bool, smoothing: Smoothing) -> SwashImage {
        // The key's font is the only one there is, in each font system alike.
        Native::default()
            .image(&mut plex(), key, bolder, smoothing)
            .expect("DirectWrite draws it")
    }

    fn ink(image: &SwashImage) -> u32 {
        image.data.iter().map(|c| u32::from(*c)).sum()
    }

    /// A letter is where `fitted` puts it, which was measured on DirectWrite, and as dark.
    #[test]
    fn a_letter_is_where_it_was() {
        for smoothing in [Smoothing::Grey, Smoothing::Rgb, Smoothing::Bgr] {
            for letter in ['e', 'g', 'M', '1', '.'] {
                let key = key(&plex(), letter, 14.0);
                let native = drawn(key, false, smoothing);
                let fitted =
                    Fitter::default().image(SANS, 0, key, smoothing).unwrap();

                assert_eq!(native.content, fitted.content);
                let (n, f) = (native.placement, fitted.placement);
                assert_eq!((n.top, n.height), (f.top, f.height), "{letter}");
                assert!(n.left.abs_diff(f.left) <= 1, "{letter}: {n:?} {f:?}");
                assert_eq!(
                    native.data.len(),
                    (n.width * n.height) as usize
                        * if smoothing == Smoothing::Grey { 1 } else { 4 }
                );
                let (n, f) = (ink(&native), ink(&fitted));
                assert!(n.abs_diff(f) <= f / 6, "{letter}: {n} for {f}");
            }
        }
    }

    /// Stripes that run the other way are the same picture with red and blue swapped.
    #[test]
    fn blue_first_is_red_first_swapped() {
        let key = key(&plex(), 'g', 14.0);
        let (rgb, bgr) =
            (drawn(key, false, Smoothing::Rgb), drawn(key, false, Smoothing::Bgr));
        assert_eq!(rgb.placement.left, bgr.placement.left);
        assert_eq!(rgb.data.len(), bgr.data.len());
        for (rgb, bgr) in rgb.data.chunks_exact(4).zip(bgr.data.chunks_exact(4)) {
            assert_eq!([rgb[0], rgb[1], rgb[2]], [bgr[2], bgr[1], bgr[0]]);
        }
    }

    /// Bold letters made of regular ones are heavier, and italics lean to the right.
    #[test]
    fn a_font_makes_do_for_bold_and_italic() {
        let upright = key(&plex(), 'l', 40.0);
        let regular = drawn(upright, false, Smoothing::Grey);
        let bold = drawn(upright, true, Smoothing::Grey);
        assert!(ink(&bold) > ink(&regular) * 5 / 4);

        let italic = CacheKey {
            flags: CacheKeyFlags::FAKE_ITALIC,
            ..upright
        };
        let italic = drawn(italic, false, Smoothing::Grey);
        let first = |image: &SwashImage, row: usize| {
            let width = image.placement.width as usize;
            let row = &image.data[row * width..][..width];
            row.iter().position(|c| *c > 127).unwrap() as i32
                + image.placement.left
        };
        let last = italic.placement.height as usize - 2;
        assert!(first(&italic, 1) >= first(&italic, last) + 4);
    }

    /// Whoever draws it, a letter is there at any size, and a space has a picture with nothing
    /// in it.
    #[test]
    fn letters_of_any_size_have_ink() {
        let mut fonts = plex();
        let mut pictures = Rasterizer::new();
        for size in [9.0, 16.0, 60.0, 100.0, 150.0, 300.0, 600.0] {
            let mut picture = |letter| {
                let key = key(&fonts, letter, size);
                pictures.image(&mut fonts, key).unwrap()
            };
            let (o, dot) = (picture('o'), picture('.'));
            let height = o.placement.height as f32 / size;
            assert!((0.4..0.8).contains(&height), "{size}: {:?}", o.placement);
            assert!(o.data.contains(&255) || size < 16.0, "{size}");
            assert!(ink(&dot) > 0, "{size}");
            assert!(picture(' ').data.is_empty(), "{size}");
        }
    }
}
