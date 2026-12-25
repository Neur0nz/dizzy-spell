//! Draw paragraphs.
use crate::core;
use crate::core::alignment;
use crate::core::text::{
    Alignment, Hit, LineHeight, Shaping, Span, Text, Wrapping,
};
use crate::core::{Font, Pixels, Point, Rectangle, Size};
use crate::text;

use std::fmt;
use std::sync::{self, Arc};

/// A bunch of text.
#[derive(Clone, PartialEq)]
pub struct Paragraph(Arc<Internal>);

#[derive(Clone)]
struct Internal {
    buffer: cosmic_text::Buffer,
    font: Font,
    shaping: Shaping,
    wrapping: Wrapping,
    align_x: Alignment,
    align_y: alignment::Vertical,
    bounds: Size,
    min_bounds: Size,
    version: text::Version,
}

impl Paragraph {
    /// Creates a new empty [`Paragraph`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the buffer of the [`Paragraph`].
    pub fn buffer(&self) -> &cosmic_text::Buffer {
        &self.internal().buffer
    }

    /// The box of each grapheme (extended clusters) of the first line, in logical order:
    /// `(left x, right x, right to left)`.
    ///
    /// Added for dizzy-spell's query field, which moves its caret and selects by what is on
    /// screen in mixed-direction text. A glyph that holds several graphemes (a ligature) is
    /// split evenly between them, first grapheme at its leading edge; graphemes of several
    /// glyphs (marks) get their union. A grapheme with no glyph gets an empty box where the
    /// one before it ends.
    pub fn grapheme_boxes(&self) -> Vec<(f32, f32, bool)> {
        use unicode_segmentation::UnicodeSegmentation;

        let Some(run) = self.internal().buffer.layout_runs().next() else {
            return Vec::new();
        };
        let starts: Vec<usize> = run
            .text
            .grapheme_indices(true)
            .map(|(at, _)| at)
            .collect();
        let mut boxes: Vec<Option<(f32, f32, bool)>> = vec![None; starts.len()];

        for glyph in run.glyphs.iter() {
            let first = starts
                .partition_point(|&s| s <= glyph.start)
                .saturating_sub(1);
            let last = starts.partition_point(|&s| s < glyph.end).max(first + 1);
            let count = (last - first) as f32;
            let x0 = glyph.x + glyph.x_offset * glyph.font_size;
            let rtl = glyph.level.is_rtl();

            for (m, slot) in boxes[first..last.min(starts.len())]
                .iter_mut()
                .enumerate()
            {
                let (a, b) = (
                    glyph.w * m as f32 / count,
                    glyph.w * (m + 1) as f32 / count,
                );
                let (l, r) = if rtl {
                    (x0 + glyph.w - b, x0 + glyph.w - a)
                } else {
                    (x0 + a, x0 + b)
                };
                *slot = Some(match *slot {
                    Some((l0, r0, rtl0)) => (l0.min(l), r0.max(r), rtl0),
                    None => (l, r, rtl),
                });
            }
        }

        let mut end = 0.0;
        boxes
            .into_iter()
            .map(|b| {
                let b = b.unwrap_or((end, end, false));
                end = if b.2 { b.0 } else { b.1 };
                b
            })
            .collect()
    }

    /// Creates a [`Weak`] reference to the [`Paragraph`].
    ///
    /// This is useful to avoid cloning the [`Paragraph`] when
    /// referential guarantees are unnecessary. For instance,
    /// when creating a rendering tree.
    pub fn downgrade(&self) -> Weak {
        let paragraph = self.internal();

        Weak {
            raw: Arc::downgrade(paragraph),
            min_bounds: paragraph.min_bounds,
            size: paragraph.buffer.metrics().font_size,
            align_x: paragraph.align_x,
            align_y: paragraph.align_y,
        }
    }

    fn internal(&self) -> &Arc<Internal> {
        &self.0
    }
}

impl core::text::Paragraph for Paragraph {
    type Font = Font;

    fn with_text(text: Text<&str>) -> Self {
        log::trace!("Allocating plain paragraph: {}", text.content);

        let mut font_system =
            text::font_system().write().expect("Write font system");

        let mut buffer = cosmic_text::Buffer::new(
            font_system.raw(),
            cosmic_text::Metrics::new(
                text.size.into(),
                text.line_height.to_absolute(text.size).into(),
            ),
        );

        buffer.set_size(
            font_system.raw(),
            Some(text.bounds.width),
            Some(text.bounds.height),
        );

        buffer.set_wrap(font_system.raw(), text::to_wrap(text.wrapping));

        buffer.set_text(
            font_system.raw(),
            text.content,
            &text::to_attributes(text.font),
            text::to_shaping(text.shaping, text.content),
            None,
        );

        let min_bounds =
            text::align(&mut buffer, font_system.raw(), text.align_x);
        text::note_missing(&buffer);

        Self(Arc::new(Internal {
            buffer,
            font: text.font,
            align_x: text.align_x,
            align_y: text.align_y,
            shaping: text.shaping,
            wrapping: text.wrapping,
            bounds: text.bounds,
            min_bounds,
            version: font_system.version(),
        }))
    }

    fn with_spans<Link>(text: Text<&[Span<'_, Link>]>) -> Self {
        log::trace!("Allocating rich paragraph: {} spans", text.content.len());

        let mut font_system =
            text::font_system().write().expect("Write font system");

        let mut buffer = cosmic_text::Buffer::new(
            font_system.raw(),
            cosmic_text::Metrics::new(
                text.size.into(),
                text.line_height.to_absolute(text.size).into(),
            ),
        );

        buffer.set_size(
            font_system.raw(),
            Some(text.bounds.width),
            Some(text.bounds.height),
        );

        buffer.set_wrap(font_system.raw(), text::to_wrap(text.wrapping));

        buffer.set_rich_text(
            font_system.raw(),
            text.content.iter().enumerate().map(|(i, span)| {
                let attrs = text::to_attributes(span.font.unwrap_or(text.font));

                let attrs = match (span.size, span.line_height) {
                    (None, None) => attrs,
                    _ => {
                        let size = span.size.unwrap_or(text.size);

                        attrs.metrics(cosmic_text::Metrics::new(
                            size.into(),
                            span.line_height
                                .unwrap_or(text.line_height)
                                .to_absolute(size)
                                .into(),
                        ))
                    }
                };

                let attrs = if let Some(color) = span.color {
                    attrs.color(text::to_color(color))
                } else {
                    attrs
                };

                (span.text.as_ref(), attrs.metadata(i))
            }),
            &text::to_attributes(text.font),
            cosmic_text::Shaping::Advanced,
            None,
        );

        let min_bounds =
            text::align(&mut buffer, font_system.raw(), text.align_x);
        text::note_missing(&buffer);

        Self(Arc::new(Internal {
            buffer,
            font: text.font,
            align_x: text.align_x,
            align_y: text.align_y,
            shaping: text.shaping,
            wrapping: text.wrapping,
            bounds: text.bounds,
            min_bounds,
            version: font_system.version(),
        }))
    }

    fn resize(&mut self, new_bounds: Size) {
        let paragraph = Arc::make_mut(&mut self.0);

        let mut font_system =
            text::font_system().write().expect("Write font system");

        paragraph.buffer.set_size(
            font_system.raw(),
            Some(new_bounds.width),
            Some(new_bounds.height),
        );

        let min_bounds = text::align(
            &mut paragraph.buffer,
            font_system.raw(),
            paragraph.align_x,
        );

        paragraph.bounds = new_bounds;
        paragraph.min_bounds = min_bounds;
    }

    fn compare(&self, text: Text<()>) -> core::text::Difference {
        let font_system = text::font_system().read().expect("Read font system");
        let paragraph = self.internal();
        let metrics = paragraph.buffer.metrics();

        if paragraph.version != font_system.version
            || metrics.font_size != text.size.0
            || metrics.line_height != text.line_height.to_absolute(text.size).0
            || paragraph.font != text.font
            || paragraph.shaping != text.shaping
            || paragraph.wrapping != text.wrapping
            || paragraph.align_x != text.align_x
            || paragraph.align_y != text.align_y
        {
            core::text::Difference::Shape
        } else if paragraph.bounds != text.bounds {
            core::text::Difference::Bounds
        } else {
            core::text::Difference::None
        }
    }

    fn size(&self) -> Pixels {
        Pixels(self.0.buffer.metrics().font_size)
    }

    fn font(&self) -> Font {
        self.0.font
    }

    fn line_height(&self) -> LineHeight {
        LineHeight::Absolute(Pixels(self.0.buffer.metrics().line_height))
    }

    fn align_x(&self) -> Alignment {
        self.internal().align_x
    }

    fn align_y(&self) -> alignment::Vertical {
        self.internal().align_y
    }

    fn wrapping(&self) -> Wrapping {
        self.0.wrapping
    }

    fn shaping(&self) -> Shaping {
        self.0.shaping
    }

    fn bounds(&self) -> Size {
        self.0.bounds
    }

    fn min_bounds(&self) -> Size {
        self.internal().min_bounds
    }

    fn hit_test(&self, point: Point) -> Option<Hit> {
        let cursor = self.internal().buffer.hit(point.x, point.y)?;

        Some(Hit::CharOffset(cursor.index))
    }

    fn hit_span(&self, point: Point) -> Option<usize> {
        let internal = self.internal();

        let cursor = internal.buffer.hit(point.x, point.y)?;
        let line = internal.buffer.lines.get(cursor.line)?;

        if cursor.index >= line.text().len() {
            return None;
        }

        let index = match cursor.affinity {
            cosmic_text::Affinity::Before => cursor.index.saturating_sub(1),
            cosmic_text::Affinity::After => cursor.index,
        };

        let mut hit = None;
        let glyphs = line
            .layout_opt()
            .as_ref()?
            .iter()
            .flat_map(|line| line.glyphs.iter());

        for glyph in glyphs {
            if glyph.start <= index && index < glyph.end {
                hit = Some(glyph);
                break;
            }
        }

        Some(hit?.metadata)
    }

    fn span_bounds(&self, index: usize) -> Vec<Rectangle> {
        let internal = self.internal();

        internal
            .buffer
            .layout_runs()
            .flat_map(|run| span_stretches(&run, index))
            .collect()
    }

    fn grapheme_position(&self, line: usize, index: usize) -> Option<Point> {
        let run = self.internal().buffer.layout_runs().nth(line)?;
        let (x, y) = caret_x(&run, index)?;

        Some(Point::new(x, y))
    }
}

impl Default for Paragraph {
    fn default() -> Self {
        Self(Arc::new(Internal::default()))
    }
}

impl fmt::Debug for Paragraph {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let paragraph = self.internal();

        f.debug_struct("Paragraph")
            .field("font", &paragraph.font)
            .field("shaping", &paragraph.shaping)
            .field("horizontal_alignment", &paragraph.align_x)
            .field("vertical_alignment", &paragraph.align_y)
            .field("bounds", &paragraph.bounds)
            .field("min_bounds", &paragraph.min_bounds)
            .finish()
    }
}

impl PartialEq for Internal {
    fn eq(&self, other: &Self) -> bool {
        self.font == other.font
            && self.shaping == other.shaping
            && self.align_x == other.align_x
            && self.align_y == other.align_y
            && self.bounds == other.bounds
            && self.min_bounds == other.min_bounds
            && self.buffer.metrics() == other.buffer.metrics()
    }
}

impl Default for Internal {
    fn default() -> Self {
        Self {
            buffer: cosmic_text::Buffer::new_empty(cosmic_text::Metrics {
                font_size: 1.0,
                line_height: 1.0,
            }),
            font: Font::default(),
            shaping: Shaping::default(),
            wrapping: Wrapping::default(),
            align_x: Alignment::Default,
            align_y: alignment::Vertical::Top,
            bounds: Size::ZERO,
            min_bounds: Size::ZERO,
            version: text::Version::default(),
        }
    }
}

/// A weak reference to a [`Paragraph`].
#[derive(Debug, Clone)]
pub struct Weak {
    raw: sync::Weak<Internal>,
    /// The minimum bounds of the [`Paragraph`].
    pub min_bounds: Size,
    /// The size of the [`Paragraph`]'s text (dizzy-spell patch): how far its glyphs may reach
    /// outside its bounds goes by it.
    pub size: f32,
    /// The horizontal alignment of the [`Paragraph`].
    pub align_x: Alignment,
    /// The vertical alignment of the [`Paragraph`].
    pub align_y: alignment::Vertical,
}

impl Weak {
    /// Tries to update the reference into a [`Paragraph`].
    pub fn upgrade(&self) -> Option<Paragraph> {
        self.raw.upgrade().map(Paragraph)
    }
}

/// Patched for dizzy-spell: two weak references are equal when they are to the same living
/// paragraph. Upstream 0.14 took two paragraphs of the same font and size for the same one,
/// whatever they said, so when a list scrolled by a row and "3.7 KB" came where "4.1 KB" had
/// been, the software renderer left the old number on screen. A paragraph laid out again is a
/// new one (`Arc::make_mut` with weak references to it moves it), so the same one says the same.
impl PartialEq for Weak {
    fn eq(&self, other: &Self) -> bool {
        self.raw.strong_count() > 0 && self.raw.ptr_eq(&other.raw)
    }
}

/// The rectangles of the glyphs of span `index` in `run`: one for each stretch of them that
/// sits side by side on screen, from left to right.
///
/// Patched for dizzy-spell: upstream 0.14 took the span's glyphs as one unbroken stretch of
/// the glyph list and grew a rectangle rightwards from the first, as if all text ran left to
/// right. But a span that crosses a change of direction is split on screen, its glyphs are
/// not together in the list, and in a right-to-left line the list runs right to left. Here the
/// glyphs are walked in visual order (cosmic-text lists them left to right in a left-to-right
/// line and right to left in a right-to-left one), and a stretch ends at a visible glyph of
/// another span. Glyphs with no width (bidi marks, zero-width spaces) neither start nor end a
/// stretch, so the invisible marks around a piece of text do not leave a box of their own.
/// A rectangle covers the glyphs' advances, as upstream's did.
fn span_stretches(
    run: &cosmic_text::LayoutRun<'_>,
    index: usize,
) -> Vec<Rectangle> {
    let mut bounds = Vec::new();
    let mut current: Option<Rectangle> = None;

    let left_to_right: &mut dyn Iterator<Item = &cosmic_text::LayoutGlyph> =
        if run.rtl {
            &mut run.glyphs.iter().rev()
        } else {
            &mut run.glyphs.iter()
        };

    for glyph in left_to_right.filter(|glyph| glyph.w > 0.0) {
        if glyph.metadata != index {
            bounds.extend(current.take());
            continue;
        }

        let height = glyph.line_height_opt.unwrap_or(run.line_height);

        match current.as_mut() {
            None => {
                current = Some(Rectangle::new(
                    Point::new(glyph.x, run.line_top + glyph.y),
                    Size::new(glyph.w, height),
                ));
            }
            Some(stretch) => {
                let right = stretch.x + stretch.width;
                stretch.width = (glyph.x + glyph.w).max(right) - stretch.x;
                stretch.height = stretch.height.max(height);
            }
        }
    }

    bounds.extend(current);
    bounds
}

/// Where the caret before grapheme `index` (counted in logical order) of `run` sits, as the x
/// of its edge and the y of the run.
///
/// Patched for dizzy-spell: glyphs come in visual order, and a right-to-left glyph's logical
/// start is its right edge. The caret stands at the leading edge of the grapheme after it, or
/// past the trailing edge of the last grapheme when it is at the end.
fn caret_x(run: &cosmic_text::LayoutRun<'_>, index: usize) -> Option<(f32, f32)> {
    use unicode_segmentation::UnicodeSegmentation;

    let first = run.glyphs.first()?;
    let y = first.y - first.y_offset * first.font_size;
    let x0 = |g: &cosmic_text::LayoutGlyph| g.x + g.x_offset * g.font_size;

    // The byte where the caret stands in the line's text.
    let byte = run
        .text
        .grapheme_indices(false)
        .nth(index)
        .map_or(run.text.len(), |(at, _)| at);

    // The glyph that holds that byte; at the end of the text, the logically last glyph.
    let (glyph, at_end) = match run
        .glyphs
        .iter()
        .find(|g| g.start <= byte && byte < g.end)
    {
        Some(g) => (g, false),
        None => (run.glyphs.iter().max_by_key(|g| g.end)?, true),
    };

    // How far into the glyph the caret is, for ligatures that hold several graphemes.
    let cluster = &run.text[glyph.start..glyph.end];
    let count = cluster.graphemes(false).count().max(1) as f32;
    let before = if at_end {
        count
    } else {
        run.text[glyph.start..byte].graphemes(false).count() as f32
    };
    let part = glyph.w * (before / count);

    let x = if glyph.level.is_rtl() {
        x0(glyph) + glyph.w - part
    } else {
        x0(glyph) + part
    };

    Some((x, y))
}
