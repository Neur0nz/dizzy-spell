use crate::clip::Pixels;
use crate::core::text::{Alignment, Shaping};
use crate::core::{self, alignment};
use crate::core::{Color, Font, Point, Rectangle, Transformation};
use crate::graphics::text::cache::{self, Cache};
use crate::graphics::text::editor;
use crate::graphics::text::font_system;
use crate::graphics::text::glyph;
use crate::graphics::text::paragraph;

use rustc_hash::{FxHashMap, FxHashSet};
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::hash_map;

#[derive(Debug)]
pub struct Pipeline {
    glyph_cache: GlyphCache,
    inks: Inks,
    cache: RefCell<Cache>,
}

impl Pipeline {
    pub fn new() -> Self {
        Pipeline {
            glyph_cache: GlyphCache::new(),
            inks: Inks::default(),
            cache: RefCell::new(Cache::new()),
        }
    }

    // TODO: Shared engine
    #[allow(dead_code)]
    pub fn load_font(&mut self, bytes: Cow<'static, [u8]>) {
        font_system()
            .write()
            .expect("Write font system")
            .load_font(bytes);

        self.cache = RefCell::new(Cache::new());
    }

    pub fn draw_paragraph(
        &mut self,
        paragraph: &paragraph::Weak,
        position: Point,
        color: Color,
        pixels: &mut tiny_skia::PixmapMut<'_>,
        clip: Pixels,
        transformation: Transformation,
    ) {
        let Some(paragraph) = paragraph.upgrade() else {
            return;
        };

        let mut font_system = font_system().write().expect("Write font system");

        draw(
            font_system.raw(),
            (&mut self.glyph_cache, &mut self.inks),
            paragraph.buffer(),
            position,
            color,
            pixels,
            clip,
            transformation,
        );
    }

    pub fn draw_editor(
        &mut self,
        editor: &editor::Weak,
        position: Point,
        color: Color,
        pixels: &mut tiny_skia::PixmapMut<'_>,
        clip: Pixels,
        transformation: Transformation,
    ) {
        let Some(editor) = editor.upgrade() else {
            return;
        };

        let mut font_system = font_system().write().expect("Write font system");

        draw(
            font_system.raw(),
            (&mut self.glyph_cache, &mut self.inks),
            editor.buffer(),
            position,
            color,
            pixels,
            clip,
            transformation,
        );
    }

    pub fn draw_cached(
        &mut self,
        content: &str,
        bounds: Rectangle,
        color: Color,
        size: core::Pixels,
        line_height: core::Pixels,
        font: Font,
        align_x: Alignment,
        align_y: alignment::Vertical,
        shaping: Shaping,
        pixels: &mut tiny_skia::PixmapMut<'_>,
        clip: Pixels,
        transformation: Transformation,
    ) {
        let line_height = f32::from(line_height);

        let mut font_system = font_system().write().expect("Write font system");
        let font_system = font_system.raw();

        let key = cache::Key {
            bounds: bounds.size(),
            content,
            font,
            size: size.into(),
            line_height,
            shaping,
            align_x,
        };

        let (_, entry) = self.cache.get_mut().allocate(font_system, key);

        let width = entry.min_bounds.width;
        let height = entry.min_bounds.height;

        let x = match align_x {
            Alignment::Default | Alignment::Left | Alignment::Justified => {
                bounds.x
            }
            Alignment::Center => bounds.x - width / 2.0,
            Alignment::Right => bounds.x - width,
        };

        let y = match align_y {
            alignment::Vertical::Top => bounds.y,
            alignment::Vertical::Center => bounds.y - height / 2.0,
            alignment::Vertical::Bottom => bounds.y - height,
        };

        draw(
            font_system,
            (&mut self.glyph_cache, &mut self.inks),
            &entry.buffer,
            Point::new(x, y),
            color,
            pixels,
            clip,
            transformation,
        );
    }

    pub fn draw_raw(
        &mut self,
        buffer: &cosmic_text::Buffer,
        position: Point,
        color: Color,
        pixels: &mut tiny_skia::PixmapMut<'_>,
        clip: Pixels,
        transformation: Transformation,
    ) {
        let mut font_system = font_system().write().expect("Write font system");

        draw(
            font_system.raw(),
            (&mut self.glyph_cache, &mut self.inks),
            buffer,
            position,
            color,
            pixels,
            clip,
            transformation,
        );
    }

    pub fn trim_cache(&mut self) {
        self.cache.get_mut().trim();
        self.glyph_cache.trim();
    }
}

fn draw(
    font_system: &mut cosmic_text::FontSystem,
    (glyph_cache, inks): (&mut GlyphCache, &mut Inks),
    buffer: &cosmic_text::Buffer,
    position: Point,
    color: Color,
    pixels: &mut tiny_skia::PixmapMut<'_>,
    clip: Pixels,
    transformation: Transformation,
) {
    let position = position * transformation;
    let scale = transformation.scale_factor();

    let mut ink = inks.of(color);

    for run in buffer.layout_runs() {
        // Lines well outside the clip: a partial redraw often needs one line of many.
        let top = position.y + run.line_top * scale;
        let height = run.line_height * scale;

        if top + 2.0 * height < clip.top as f32
            || top - height > clip.bottom as f32
        {
            continue;
        }

        let mut placer = glyph::Placer::new(
            &run,
            (position.x, position.y),
            scale,
            glyph::smoothing(),
        );

        for glyph in run.glyphs {
            let physical_glyph = placer.place(glyph);

            // A span's own colour fades with the text's.
            let color = glyph.color_opt.map_or(color, |own| {
                let own = from_color(own);
                own.scale_alpha(color.a)
            });

            if let Some((coverage, placement)) =
                glyph_cache.allocate(physical_glyph.cache_key, font_system)
            {
                if color != ink.color {
                    ink = inks.of(color);
                }

                blend(
                    pixels,
                    clip,
                    (
                        physical_glyph.x + placement.left,
                        physical_glyph.y - placement.top,
                    ),
                    (placement.width as usize, placement.height as usize),
                    coverage,
                    ink,
                );
            }
        }
    }
}

/// The colours text was drawn in last, the latest first.
#[derive(Default)]
struct Inks(Vec<Ink>);

impl std::fmt::Debug for Inks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inks").finish_non_exhaustive()
    }
}

impl Inks {
    /// A window draws with a few colours, most of its texts with one of two or three.
    const KEPT: usize = 12;

    fn of(&mut self, color: Color) -> &Ink {
        let same = |ink: &Ink| {
            (ink.color.r, ink.color.g, ink.color.b)
                == (color.r, color.g, color.b)
        };

        let mut ink = match self.0.iter().position(same) {
            Some(place) => self.0.remove(place),
            None => Ink::new(color),
        };
        // Text that fades keeps its colour.
        ink.color = color;
        ink.opacity = color.a.clamp(0.0, 1.0);

        self.0.truncate(Self::KEPT - 1);
        self.0.insert(0, ink);
        &self.0[0]
    }
}

/// A text colour at each coverage a glyph's pixel may have, premultiplied.
struct Ink {
    color: Color,
    levels: Box<[u32; 256]>,
    /// The colour as the pixels hold it, and the share of a pixel each of its channels takes
    /// at each coverage, for pixels whose stripes are covered each by its own amount.
    channels: [u8; 4],
    covered: Box<[[u8; 256]; 3]>,
    opacity: f32,
}

impl Ink {
    fn new(color: Color) -> Self {
        let [r, g, b, _a] = color.into_rgba8();
        let light = [color.r, color.g, color.b];
        let tone = glyph::tone();
        let [grey, ..] = tone.corrected(light, false);
        let [red, green, blue] = tone.corrected(light, true);

        Self {
            color,
            // Red and blue swapped, as `softbuffer` takes them.
            levels: Box::new(std::array::from_fn(|coverage| {
                bytemuck::cast(
                    tiny_skia::ColorU8::from_rgba(b, g, r, grey[coverage])
                        .premultiply(),
                )
            })),
            channels: [b, g, r, 255],
            covered: Box::new([blue, green, red]),
            opacity: color.a.clamp(0.0, 1.0),
        }
    }
}

/// Draws a glyph's picture at `x`, `y`, inside `clip`.
///
/// Upstream drew each glyph with `PixmapMut::draw_pixmap`, which sets up a floating point
/// pipeline per glyph and, for text that crossed the clip's edge, reads a mask (dizzy-spell
/// patch). The pixels are the same for the same coverage.
fn blend(
    pixels: &mut tiny_skia::PixmapMut<'_>,
    clip: Pixels,
    (x, y): (i32, i32),
    (width, height): (usize, usize),
    picture: &Picture,
    ink: &Ink,
) {
    let left = x.max(clip.left).max(0);
    let top = y.max(clip.top).max(0);
    let right = (x + width as i32)
        .min(clip.right)
        .min(pixels.width() as i32);
    let bottom = (y + height as i32)
        .min(clip.bottom)
        .min(pixels.height() as i32);

    if left >= right || top >= bottom {
        return;
    }

    let stride = pixels.width() as usize;
    let target: &mut [u32] = bytemuck::cast_slice_mut(pixels.data_mut());

    for line in top..bottom {
        let from = (line - y) as usize * width;
        let from = from + (left - x) as usize..from + (right - x) as usize;
        let row = line as usize * stride;
        let row = &mut target[row + left as usize..row + right as usize];

        match picture {
            Picture::Mask(coverage) if ink.opacity == 1.0 => {
                for (pixel, coverage) in row.iter_mut().zip(&coverage[from]) {
                    match coverage {
                        0 => {}
                        _ => {
                            *pixel =
                                over(ink.levels[*coverage as usize], *pixel)
                        }
                    }
                }
            }
            Picture::Mask(coverage) => {
                for (pixel, coverage) in row.iter_mut().zip(&coverage[from]) {
                    if *coverage != 0 {
                        *pixel = faded_over(
                            ink.levels[*coverage as usize],
                            *pixel,
                            ink.opacity,
                        );
                    }
                }
            }
            Picture::Stripes(coverage) => {
                for (pixel, coverage) in row.iter_mut().zip(&coverage[from]) {
                    if *coverage != [0; 3] {
                        *pixel = stripes_over(ink, *coverage, *pixel);
                    }
                }
            }
            Picture::Color(colors) => {
                for (pixel, color) in row.iter_mut().zip(&colors[from]) {
                    *pixel = faded_over(*color, *pixel, ink.opacity);
                }
            }
        }
    }
}

/// `source` over `target`, both premultiplied, each channel rounded to the nearest.
#[inline]
fn over(source: u32, target: u32) -> u32 {
    const LOW: u32 = 0x00FF_00FF;

    let rest = 255 - (source >> 24);
    let scale = |channels: u32| {
        let v = channels * rest + 0x0080_0080;
        ((v + ((v >> 8) & LOW)) >> 8) & LOW
    };

    source + (scale(target & LOW) | (scale((target >> 8) & LOW) << 8))
}

/// [`over`], with `source` at `opacity`.
fn faded_over(source: u32, target: u32, opacity: f32) -> u32 {
    let source: [u8; 4] = bytemuck::cast(source);
    let target: [u8; 4] = bytemuck::cast(target);
    let rest = 1.0 - f32::from(source[3]) / 255.0 * opacity;

    bytemuck::cast::<[u8; 4], u32>(std::array::from_fn(|i| {
        let value =
            f32::from(source[i]) * opacity + f32::from(target[i]) * rest;
        (value + 0.5) as u8
    }))
}

/// `ink` over `target`, whose blue, green and red (as `softbuffer` takes them) it covers each
/// by its own amount.
fn stripes_over(ink: &Ink, coverage: [u8; 3], target: u32) -> u32 {
    let mut pixel: [u8; 4] = bytemuck::cast(target);

    for (channel, coverage) in coverage.into_iter().enumerate() {
        let covered = f32::from(ink.covered[channel][coverage as usize])
            / 255.0
            * ink.opacity;
        let under = f32::from(pixel[channel]);

        pixel[channel] = (under
            + (f32::from(ink.channels[channel]) - under) * covered
            + 0.5) as u8;
    }

    bytemuck::cast(pixel)
}

fn from_color(color: cosmic_text::Color) -> Color {
    let [r, g, b, a] = color.as_rgba();

    Color::from_rgba8(r, g, b, a as f32 / 255.0)
}

/// A glyph's picture.
///
/// Upstream kept one per colour, already coloured: text whose colour fades was drawn from its
/// outline again in every frame of the fade (dizzy-spell patch).
#[derive(Debug, Clone)]
enum Picture {
    /// How much of each pixel the glyph covers.
    Mask(Vec<u8>),
    /// How much of each pixel's blue, green and red stripe it covers.
    Stripes(Vec<[u8; 3]>),
    /// A colour glyph (an emoji), premultiplied.
    Color(Vec<u32>),
}

#[derive(Default)]
struct GlyphCache {
    /// `None` for a glyph with nothing to draw (a space).
    entries: FxHashMap<
        cosmic_text::CacheKey,
        Option<(Picture, cosmic_text::Placement)>,
    >,
    recently_used: FxHashSet<cosmic_text::CacheKey>,
    trim_count: usize,
    rasterizer: glyph::Rasterizer,
}

impl std::fmt::Debug for GlyphCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GlyphCache")
            .field("entries", &self.entries.len())
            .finish_non_exhaustive()
    }
}

impl GlyphCache {
    const TRIM_INTERVAL: usize = 300;
    const CAPACITY_LIMIT: usize = 16 * 1024;

    fn new() -> Self {
        GlyphCache::default()
    }

    fn allocate(
        &mut self,
        key: cosmic_text::CacheKey,
        font_system: &mut cosmic_text::FontSystem,
    ) -> Option<(&Picture, cosmic_text::Placement)> {
        if let hash_map::Entry::Vacant(entry) = self.entries.entry(key) {
            // TODO: Outline support
            let image = self.rasterizer.image(font_system, key);

            let _ = entry.insert(image.and_then(|image| {
                let picture = match image.content {
                    _ if image.data.is_empty() => return None,
                    cosmic_text::SwashContent::Mask => {
                        Picture::Mask(image.data)
                    }
                    cosmic_text::SwashContent::Color => Picture::Color(
                        image
                            .data
                            .chunks_exact(4)
                            .map(|p| {
                                bytemuck::cast(
                                    tiny_skia::ColorU8::from_rgba(
                                        p[2], p[1], p[0], p[3],
                                    )
                                    .premultiply(),
                                )
                            })
                            .collect(),
                    ),
                    cosmic_text::SwashContent::SubpixelMask => {
                        Picture::Stripes(
                            image
                                .data
                                .chunks_exact(4)
                                .map(|p| [p[2], p[1], p[0]])
                                .collect(),
                        )
                    }
                };

                Some((picture, image.placement))
            }));
        }

        let _ = self.recently_used.insert(key);

        self.entries
            .get(&key)?
            .as_ref()
            .map(|(picture, placement)| (picture, *placement))
    }

    pub fn trim(&mut self) {
        if self.trim_count > Self::TRIM_INTERVAL
            || self.recently_used.len() >= Self::CAPACITY_LIMIT
        {
            self.entries
                .retain(|key, _| self.recently_used.contains(key));

            self.recently_used.clear();

            self.entries.shrink_to(Self::CAPACITY_LIMIT);
            self.recently_used.shrink_to(Self::CAPACITY_LIMIT);

            self.trim_count = 0;
        } else {
            self.trim_count += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pixel whose stripes are covered alike is one covered as a whole, if all of the
    /// colour's channels are corrected alike, and red is covered by what is said of red.
    #[test]
    fn stripes_cover_each_its_own_channel() {
        for opacity in [1.0, 0.6] {
            let ink = Ink::new(Color::from_rgba8(235, 235, 235, opacity));
            let target = bytemuck::cast([200u8, 40, 90, 255]);

            for c in 0..=255 {
                let whole = faded_over(ink.levels[c as usize], target, opacity);
                let whole: [u8; 4] = bytemuck::cast(whole);
                let stripes: [u8; 4] =
                    bytemuck::cast(stripes_over(&ink, [c; 3], target));
                let off = whole.iter().zip(stripes).map(|(a, b)| a.abs_diff(b));
                assert!(off.max() <= Some(1), "{c}: {whole:?} {stripes:?}");
            }

            let ink = Ink::new(Color::from_rgba8(240, 180, 9, opacity));
            let red: [u8; 4] =
                bytemuck::cast(stripes_over(&ink, [0, 0, 255], target));
            assert_eq!((red[0], red[1], red[3]), (200, 40, 255));
            assert!(red[2] > 90);
        }
    }

    /// Text that fades is drawn in its colour at each strength, and a colour back in use as it
    /// was.
    #[test]
    fn an_ink_kept_is_the_ink_made() {
        let mut inks = Inks::default();
        for i in 0..40u8 {
            let color =
                Color::from_rgba8(i % 15 * 17, 90, 9, f32::from(i % 4) / 4.0);
            let made = Ink::new(color);
            let kept = inks.of(color);
            assert_eq!((kept.color, kept.opacity), (made.color, made.opacity));
            assert_eq!(kept.levels, made.levels);
            assert_eq!(kept.covered, made.covered);
        }
        assert!(inks.0.len() <= Inks::KEPT);
    }

    /// Every coverage over every shade, against the call it replaces.
    #[test]
    fn a_blended_glyph_is_what_draw_pixmap_drew() {
        for (r, g, b, opacity) in [
            (0, 0, 0, 1.0),
            (255, 255, 255, 1.0),
            (31, 97, 203, 1.0),
            (31, 97, 203, 0.6),
            (240, 180, 9, 0.25),
        ] {
            let mut ours = tiny_skia::Pixmap::new(256, 256).unwrap();
            for (y, row) in ours.data_mut().chunks_exact_mut(1024).enumerate() {
                for pixel in row.chunks_exact_mut(4) {
                    pixel.copy_from_slice(&[y as u8, 255 - y as u8, 77, 255]);
                }
            }
            let mut theirs = ours.clone();

            let coverage: Vec<u8> =
                (0..256 * 256).map(|i| (i % 256) as u8).collect();
            let ink = Ink::new(Color::from_rgba8(r, g, b, opacity));

            let colored: Vec<u32> = coverage
                .iter()
                .map(|coverage| ink.levels[*coverage as usize])
                .collect();
            theirs.draw_pixmap(
                3,
                2,
                tiny_skia::PixmapRef::from_bytes(
                    bytemuck::cast_slice(&colored),
                    256,
                    256,
                )
                .unwrap(),
                &tiny_skia::PixmapPaint {
                    opacity,
                    ..Default::default()
                },
                tiny_skia::Transform::identity(),
                None,
            );

            let clip = Pixels {
                left: 0,
                top: 0,
                right: 256,
                bottom: 256,
            };
            let picture = Picture::Mask(coverage);
            blend(&mut ours.as_mut(), clip, (3, 2), (256, 256), &picture, &ink);

            let off = ours
                .data()
                .iter()
                .zip(theirs.data())
                .map(|(a, b)| a.abs_diff(*b))
                .max();
            // Halves may round either way where the opacity is a fraction.
            let allowed = u8::from(opacity < 1.0);
            assert!(off <= Some(allowed), "{r} {g} {b} {opacity}: {off:?}");
        }
    }
}
