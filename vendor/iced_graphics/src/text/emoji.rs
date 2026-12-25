//! Pictures of the colour glyphs that are drawn with gradients (version 1 of OpenType's `COLR`
//! table), which swash does not draw: Noto Color Emoji as Fedora and others install it, whose
//! emoji came out as nothing at all.
//!
//! New in dizzy-spell's copy (vendor/README.md).
use cosmic_text::skrifa::color::{
    Brush, ColorGlyphFormat, ColorPainter, ColorStop, CompositeMode, Extend,
    Transform as Matrix,
};
use cosmic_text::skrifa::instance::{Location, LocationRef, Size};
use cosmic_text::skrifa::metrics::BoundingBox;
use cosmic_text::skrifa::outline::{DrawSettings, OutlinePen};
use cosmic_text::skrifa::{FontRef, GlyphId, MetadataProvider, OutlineGlyphCollection};
use cosmic_text::{Placement, SwashContent, SwashImage};
use tiny_skia::{
    BlendMode, Color, FillRule, GradientStop, LinearGradient, Mask, Paint,
    Path, PathBuilder, Pixmap, PixmapPaint, Point, RadialGradient, Rect,
    Shader, SpreadMode, Transform,
};

/// The largest picture made, in pixels a side.
const LARGEST: f32 = 1024.0;

/// The picture of `glyph` in face `index` of the font file `data`, `size` pixels high and moved
/// right by `aside`, if the font draws it with gradients.
pub fn image(
    data: &[u8],
    index: u32,
    glyph: u16,
    size: f32,
    aside: f32,
) -> Option<SwashImage> {
    let font = FontRef::from_index(data, index).ok()?;
    let glyph = GlyphId::from(glyph);
    let picture = font
        .color_glyphs()
        .get_with_format(glyph, ColorGlyphFormat::ColrV1)?;

    let metrics = font.metrics(Size::unscaled(), LocationRef::default());
    let units = f32::from(metrics.units_per_em);
    let scale = size / units;
    let bounds = picture
        .bounding_box(LocationRef::default(), Size::unscaled())
        .unwrap_or(BoundingBox {
            x_min: 0.0,
            y_min: metrics.descent,
            x_max: font
                .glyph_metrics(Size::unscaled(), LocationRef::default())
                .advance_width(glyph)
                .unwrap_or(units),
            y_max: metrics.ascent,
        });

    let left = (bounds.x_min * scale + aside).floor();
    let top = (bounds.y_max * scale).ceil();
    let width = (bounds.x_max * scale + aside).ceil() - left;
    let height = top - (bounds.y_min * scale).floor();

    if !(1.0..=LARGEST).contains(&width) || !(1.0..=LARGEST).contains(&height) {
        return None;
    }

    let palette = swash::FontRef::from_index(data, index as usize)
        .and_then(|font| font.color_palettes().next());
    let mut painter = Painter {
        outlines: font.outline_glyphs(),
        colors: palette.map_or_else(Vec::new, |palette| {
            (0..palette.len())
                .map(|i| {
                    let [r, g, b, a] = palette.get(i);
                    Color::from_rgba8(r, g, b, a)
                })
                .collect()
        }),
        transforms: vec![Transform::from_row(
            scale,
            0.0,
            0.0,
            -scale,
            aside - left,
            top,
        )],
        clips: Vec::new(),
        layers: vec![Pixmap::new(width as u32, height as u32)?],
    };
    picture.paint(LocationRef::default(), &mut painter).ok()?;

    let drawn = painter.layers.swap_remove(0);

    Some(SwashImage {
        content: SwashContent::Color,
        placement: Placement {
            left: left as i32,
            top: top as i32,
            width: drawn.width(),
            height: drawn.height(),
        },
        data: drawn
            .pixels()
            .iter()
            .flat_map(|p| {
                let p = p.demultiply();
                [p.red(), p.green(), p.blue(), p.alpha()]
            })
            .collect(),
        ..SwashImage::new()
    })
}

struct Painter<'a> {
    outlines: OutlineGlyphCollection<'a>,
    colors: Vec<Color>,
    /// Each with those before it.
    transforms: Vec<Transform>,
    /// Each with those before it; `None` for one that leaves nothing.
    clips: Vec<Option<Mask>>,
    layers: Vec<Pixmap>,
}

impl Painter<'_> {
    fn transform(&self) -> Transform {
        self.transforms.last().copied().unwrap_or_default()
    }

    fn outline(&self, glyph: GlyphId) -> Option<Path> {
        let mut pen = Pen(PathBuilder::new());
        let location = Location::default();
        let _ = self
            .outlines
            .get(glyph)?
            .draw(DrawSettings::unhinted(Size::unscaled(), &location), &mut pen)
            .ok()?;

        pen.0.finish()
    }

    fn clip(&mut self, path: Option<Path>) {
        let transform = self.transform();
        let size = self.layers[0].width();
        let height = self.layers[0].height();

        let clip = path.and_then(|path| match self.clips.last() {
            Some(None) => None,
            Some(Some(around)) => {
                let mut clip = around.clone();
                clip.intersect_path(&path, FillRule::Winding, true, transform);
                Some(clip)
            }
            None => {
                let mut clip = Mask::new(size, height)?;
                clip.fill_path(&path, FillRule::Winding, true, transform);
                Some(clip)
            }
        });
        self.clips.push(clip);
    }

    fn color(&self, palette_index: u16, alpha: f32) -> Color {
        // One not in the palette stands for the text's own colour, which a picture cannot know.
        let mut color = self
            .colors
            .get(usize::from(palette_index))
            .copied()
            .unwrap_or(Color::BLACK);
        color.apply_opacity(alpha.clamp(0.0, 1.0));
        color
    }

    fn stops(&self, stops: &[ColorStop]) -> Vec<GradientStop> {
        stops
            .iter()
            .map(|s| {
                GradientStop::new(s.offset, self.color(s.palette_index, s.alpha))
            })
            .collect()
    }

    fn shader(
        &self,
        brush: &Brush<'_>,
        transform: Transform,
    ) -> Option<Shader<'static>> {
        let last = |stops: &[ColorStop]| {
            let stop = stops.last()?;
            Some(Shader::SolidColor(
                self.color(stop.palette_index, stop.alpha),
            ))
        };

        match brush {
            Brush::Solid {
                palette_index,
                alpha,
            } => Some(Shader::SolidColor(self.color(*palette_index, *alpha))),
            Brush::LinearGradient {
                p0,
                p1,
                color_stops,
                extend,
            } => LinearGradient::new(
                Point::from_xy(p0.x, p0.y),
                Point::from_xy(p1.x, p1.y),
                self.stops(color_stops),
                spread(*extend),
                transform,
            )
            .or_else(|| last(color_stops)),
            Brush::RadialGradient {
                c0,
                r0,
                c1,
                r1,
                color_stops,
                extend,
            } => {
                // tiny-skia's starts from a point, so the colours start where the first
                // circle would have grown to.
                let from = (r0 / r1).clamp(0.0, 1.0);
                let mut stops = color_stops.to_vec();
                for stop in &mut stops {
                    stop.offset = from + stop.offset * (1.0 - from);
                }

                RadialGradient::new(
                    Point::from_xy(c0.x, c0.y),
                    Point::from_xy(c1.x, c1.y),
                    *r1,
                    self.stops(&stops),
                    spread(*extend),
                    transform,
                )
                .or_else(|| last(color_stops))
            }
            // tiny-skia has none that goes around; a colour from its middle stands in.
            Brush::SweepGradient { color_stops, .. } => {
                last(&color_stops[..color_stops.len().div_ceil(2)])
            }
        }
    }

    fn draw(&mut self, path: &Path, brush: &Brush<'_>, brushed: Transform) {
        let clip = match self.clips.last() {
            Some(None) => return,
            Some(Some(clip)) => Some(clip),
            None => None,
        };
        let Some(shader) = self.shader(brush, brushed) else {
            return;
        };
        let transform = self.transform();

        if let Some(layer) = self.layers.last_mut() {
            layer.fill_path(
                path,
                &Paint {
                    shader,
                    anti_alias: true,
                    ..Paint::default()
                },
                FillRule::Winding,
                transform,
                clip,
            );
        }
    }
}

impl ColorPainter for Painter<'_> {
    fn push_transform(&mut self, transform: Matrix) {
        self.transforms
            .push(self.transform().pre_concat(matrix(transform)));
    }

    fn pop_transform(&mut self) {
        let _ = self.transforms.pop();
    }

    fn push_clip_glyph(&mut self, glyph: GlyphId) {
        let path = self.outline(glyph);
        self.clip(path);
    }

    fn push_clip_box(&mut self, clip: BoundingBox) {
        let rect =
            Rect::from_ltrb(clip.x_min, clip.y_min, clip.x_max, clip.y_max);
        self.clip(rect.map(PathBuilder::from_rect));
    }

    fn pop_clip(&mut self) {
        let _ = self.clips.pop();
    }

    fn fill(&mut self, brush: Brush<'_>) {
        // All of the picture, in the units the brush is in.
        let (width, height) = (self.layers[0].width(), self.layers[0].height());
        let all = Rect::from_xywh(0.0, 0.0, width as f32, height as f32)
            .zip(self.transform().invert())
            .and_then(|(all, back)| PathBuilder::from_rect(all).transform(back));

        if let Some(all) = all {
            self.draw(&all, &brush, Transform::identity());
        }
    }

    fn fill_glyph(
        &mut self,
        glyph: GlyphId,
        brushed: Option<Matrix>,
        brush: Brush<'_>,
    ) {
        if let Some(path) = self.outline(glyph) {
            self.draw(&path, &brush, brushed.map_or_else(Transform::identity, matrix));
        }
    }

    fn push_layer(&mut self, _mode: CompositeMode) {
        let layer = self.layers[0].width();
        let height = self.layers[0].height();
        // The size is that of a picture already made.
        self.layers
            .push(Pixmap::new(layer, height).expect("a layer's picture"));
    }

    fn pop_layer_with_mode(&mut self, mode: CompositeMode) {
        if self.layers.len() < 2 {
            return;
        }
        let Some(layer) = self.layers.pop() else {
            return;
        };
        let clip = match self.clips.last() {
            Some(None) => return,
            Some(Some(clip)) => Some(clip),
            None => None,
        };

        if let Some(under) = self.layers.last_mut() {
            under.draw_pixmap(
                0,
                0,
                layer.as_ref(),
                &PixmapPaint {
                    blend_mode: blend(mode),
                    ..PixmapPaint::default()
                },
                Transform::identity(),
                clip,
            );
        }
    }
}

struct Pen(PathBuilder);

impl OutlinePen for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y);
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y);
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.0.quad_to(cx, cy, x, y);
    }

    fn curve_to(&mut self, ax: f32, ay: f32, bx: f32, by: f32, x: f32, y: f32) {
        self.0.cubic_to(ax, ay, bx, by, x, y);
    }

    fn close(&mut self) {
        self.0.close();
    }
}

fn matrix(m: Matrix) -> Transform {
    Transform::from_row(m.xx, m.yx, m.xy, m.yy, m.dx, m.dy)
}

fn spread(extend: Extend) -> SpreadMode {
    match extend {
        Extend::Repeat => SpreadMode::Repeat,
        Extend::Reflect => SpreadMode::Reflect,
        _ => SpreadMode::Pad,
    }
}

fn blend(mode: CompositeMode) -> BlendMode {
    match mode {
        CompositeMode::Clear => BlendMode::Clear,
        CompositeMode::Src => BlendMode::Source,
        CompositeMode::Dest => BlendMode::Destination,
        CompositeMode::DestOver => BlendMode::DestinationOver,
        CompositeMode::SrcIn => BlendMode::SourceIn,
        CompositeMode::DestIn => BlendMode::DestinationIn,
        CompositeMode::SrcOut => BlendMode::SourceOut,
        CompositeMode::DestOut => BlendMode::DestinationOut,
        CompositeMode::SrcAtop => BlendMode::SourceAtop,
        CompositeMode::DestAtop => BlendMode::DestinationAtop,
        CompositeMode::Xor => BlendMode::Xor,
        CompositeMode::Plus => BlendMode::Plus,
        CompositeMode::Screen => BlendMode::Screen,
        CompositeMode::Overlay => BlendMode::Overlay,
        CompositeMode::Darken => BlendMode::Darken,
        CompositeMode::Lighten => BlendMode::Lighten,
        CompositeMode::ColorDodge => BlendMode::ColorDodge,
        CompositeMode::ColorBurn => BlendMode::ColorBurn,
        CompositeMode::HardLight => BlendMode::HardLight,
        CompositeMode::SoftLight => BlendMode::SoftLight,
        CompositeMode::Difference => BlendMode::Difference,
        CompositeMode::Exclusion => BlendMode::Exclusion,
        CompositeMode::Multiply => BlendMode::Multiply,
        CompositeMode::HslHue => BlendMode::Hue,
        CompositeMode::HslSaturation => BlendMode::Saturation,
        CompositeMode::HslColor => BlendMode::Color,
        CompositeMode::HslLuminosity => BlendMode::Luminosity,
        _ => BlendMode::SourceOver,
    }
}
