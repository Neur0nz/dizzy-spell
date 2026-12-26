//! SPIKE: pictures of letters drawn by DirectWrite itself, in place of swash and `fitted`.
//!
//! Only the last step changes hands: cosmic-text still shapes and lays out, `Placer` still
//! places, and the renderers' atlas and shader still put the picture on the screen.
#![allow(unsafe_code)]
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicU8, Ordering};

use cosmic_text::fontdb::Source;
use cosmic_text::skrifa::raw::TableProvider;
use cosmic_text::skrifa::{FontRef, GlyphId, MetadataProvider};
use cosmic_text::{CacheKey, CacheKeyFlags, FontSystem, Placement, SwashContent, SwashImage, Weight};
use windows::Win32::Graphics::DirectWrite::*;
use windows::core::{HSTRING, Interface, Result};

use super::glyph::{SLANT, Smoothing};

static ON: AtomicU8 = AtomicU8::new(2);

/// Turns the native letters on or off; until then `DIZZY_NATIVE_TEXT=1` does.
pub fn set(on: bool) {
    ON.store(u8::from(on), Ordering::Relaxed);
}

/// Whether letters are drawn by DirectWrite.
pub fn on() -> bool {
    match ON.load(Ordering::Relaxed) {
        2 => {
            let on = std::env::var_os("DIZZY_NATIVE_TEXT").is_some_and(|v| v == "1");
            set(on);
            on
        }
        on => on == 1,
    }
}

type Face = (cosmic_text::fontdb::ID, u16);

/// Draws letters with DirectWrite, and keeps the fonts it opened.
#[derive(Default)]
pub struct Native {
    system: Option<Option<System>>,
    faces: Vec<(Face, Option<Opened>)>,
}

struct System {
    factory: IDWriteFactory6,
    memory: IDWriteInMemoryFontFileLoader,
    params: IDWriteRenderingParams,
}

struct Opened {
    face: IDWriteFontFace3,
    coloured: bool,
}

// SAFETY: DirectWrite's objects may be used from any thread.
unsafe impl Send for Native {}
// SAFETY: as above, and nothing is reached through a shared reference.
unsafe impl Sync for Native {}

impl System {
    fn new() -> Result<Self> {
        // SAFETY: plain calls; the loader is registered for as long as the shared factory lives.
        unsafe {
            let factory: IDWriteFactory6 = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let memory = factory.CreateInMemoryFontFileLoader()?;
            factory.RegisterFontFileLoader(&memory)?;
            let params = factory.cast::<IDWriteFactory>()?.CreateRenderingParams()?;
            Ok(Self { factory, memory, params })
        }
    }

    fn open(&self, fonts: &mut FontSystem, key: CacheKey) -> Option<Opened> {
        let info = fonts.db().face(key.font_id)?;
        let (index, own, source) = (info.index, info.weight, info.source.clone());
        let font = fonts.get_font(key.font_id, key.font_weight)?;
        let known = FontRef::from_index(font.data(), index).ok()?;
        let has_axis = known.axes().iter().any(|a| a.tag() == "wght");
        let thicker = !has_axis && key.font_weight >= Weight::SEMIBOLD && own < Weight(550);

        // SAFETY: every pointer is of a local that outlives the call; DirectWrite copies the
        // bytes of a font that is given without an owner.
        let face = unsafe {
            let file = match &source {
                Source::File(path) | Source::SharedFile(path, _) => {
                    self.factory.CreateFontFileReference(&HSTRING::from(path.as_path()), None)
                }
                Source::Binary(_) => self.memory.CreateInMemoryFontFileReference(
                    &self.factory,
                    font.data().as_ptr().cast(),
                    font.data().len() as u32,
                    None,
                ),
            }
            .ok()?;
            let axes = [DWRITE_FONT_AXIS_VALUE {
                axisTag: DWRITE_FONT_AXIS_TAG_WEIGHT,
                value: f32::from(key.font_weight.0),
            }];
            self.factory
                .CreateFontFaceReference(
                    &file,
                    index,
                    if thicker { DWRITE_FONT_SIMULATIONS_BOLD } else { DWRITE_FONT_SIMULATIONS_NONE },
                    if has_axis { &axes } else { &[] },
                )
                .and_then(|r| r.CreateFontFace())
                .ok()?
        };
        Some(Opened {
            face: face.cast().ok()?,
            coloured: known.colr().is_ok() || known.sbix().is_ok() || known.cbdt().is_ok(),
        })
    }
}

impl Native {
    /// The picture of the glyph `key` names; `None` for one with colours of its own, or where
    /// DirectWrite cannot open the font.
    pub fn image(
        &mut self,
        fonts: &mut FontSystem,
        key: CacheKey,
        smoothing: Smoothing,
    ) -> Option<SwashImage> {
        let system = self
            .system
            .get_or_insert_with(|| System::new().ok())
            .as_ref()?;
        let at = (key.font_id, key.font_weight.0);
        let place = match self.faces.iter().position(|(f, _)| *f == at) {
            Some(place) => place,
            None => {
                self.faces.push((at, system.open(fonts, key)));
                self.faces.len() - 1
            }
        };
        let opened = self.faces[place].1.as_ref()?;
        if opened.coloured {
            let font = fonts.get_font(key.font_id, key.font_weight)?;
            let index = fonts.db().face(key.font_id)?.index;
            let font = FontRef::from_index(font.data(), index).ok()?;
            let id = GlyphId::from(key.glyph_id);
            if font.color_glyphs().get(id).is_some()
                || font.sbix().is_ok()
                || font.cbdt().is_ok()
            {
                return None;
            }
        }
        system.draw(&opened.face, key, smoothing).ok()
    }
}

impl System {
    fn draw(&self, face: &IDWriteFontFace3, key: CacheKey, smoothing: Smoothing) -> Result<SwashImage> {
        let size = f32::from_bits(key.font_size_bits);
        let slant = key.flags.contains(CacheKeyFlags::FAKE_ITALIC).then(|| DWRITE_MATRIX {
            m11: 1.0,
            m12: 0.0,
            m21: -SLANT.to_radians().tan(),
            m22: 1.0,
            dx: 0.0,
            dy: 0.0,
        });
        let slant = slant.as_ref().map(std::ptr::from_ref);
        let grey = smoothing == Smoothing::Grey;
        let (glyph, advance, offset) = (key.glyph_id, 0.0f32, DWRITE_GLYPH_OFFSET::default());

        // SAFETY: the run and what it points to outlive every call it is given to, and `data`
        // is as large as the bounds need.
        unsafe {
            let (mut mode, mut fit) = (DWRITE_RENDERING_MODE1_DEFAULT, DWRITE_GRID_FIT_MODE_DEFAULT);
            face.GetRecommendedRenderingMode(
                size,
                96.0,
                96.0,
                slant,
                false,
                DWRITE_OUTLINE_THRESHOLD_ANTIALIASED,
                DWRITE_MEASURING_MODE_NATURAL,
                &self.params,
                &mut mode,
                &mut fit,
            )?;
            if mode == DWRITE_RENDERING_MODE1_OUTLINE {
                mode = DWRITE_RENDERING_MODE1_NATURAL_SYMMETRIC;
            }

            let mut run = DWRITE_GLYPH_RUN {
                fontFace: ManuallyDrop::new(Some(face.cast()?)),
                fontEmSize: size,
                glyphCount: 1,
                glyphIndices: &raw const glyph,
                glyphAdvances: &raw const advance,
                glyphOffsets: &raw const offset,
                isSideways: false.into(),
                bidiLevel: 0,
            };
            let analysis = self.factory.CreateGlyphRunAnalysis(
                &raw const run,
                slant,
                mode,
                DWRITE_MEASURING_MODE_NATURAL,
                fit,
                if grey {
                    DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE
                } else {
                    DWRITE_TEXT_ANTIALIAS_MODE_CLEARTYPE
                },
                key.x_bin.as_float(),
                0.0,
            );
            ManuallyDrop::drop(&mut run.fontFace);
            let analysis = analysis?;

            let kind = if grey { DWRITE_TEXTURE_ALIASED_1x1 } else { DWRITE_TEXTURE_CLEARTYPE_3x1 };
            let bounds = analysis.GetAlphaTextureBounds(kind)?;
            let width = (bounds.right - bounds.left).max(0) as u32;
            let height = (bounds.bottom - bounds.top).max(0) as u32;
            let mut data = vec![0; (width * height) as usize * if grey { 1 } else { 3 }];
            if !data.is_empty() {
                analysis.CreateAlphaTexture(kind, &raw const bounds, &mut data)?;
            }
            if !grey {
                let flip = smoothing == Smoothing::Bgr;
                data = data
                    .chunks_exact(3)
                    .flat_map(|p| if flip { [p[2], p[1], p[0], 0] } else { [p[0], p[1], p[2], 0] })
                    .collect();
            }
            Ok(SwashImage {
                content: if grey { SwashContent::Mask } else { SwashContent::SubpixelMask },
                placement: Placement { left: bounds.left, top: -bounds.top, width, height },
                data,
                ..SwashImage::new()
            })
        }
    }
}
