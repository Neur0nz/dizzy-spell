//! A spreadsheet drawn in the preview pane: cells with their fonts, colours, fills and borders,
//! merged cells, text that runs on into empty neighbours as it does in Excel, and column letters
//! and row numbers that stay in view while the grid scrolls under them.
//!
//! The grid is one widget that draws straight to the renderer, and only the part in view: a
//! sheet read deeper on scroll holds thousands of cells, and laying each out as a widget of its
//! own would cost every frame. `Drawn` is the sheet laid out once (offsets of every row and
//! column, each cell's box and look); the widget only culls and paints.

use std::cell::RefCell;
use std::collections::HashMap;

use iced::advanced::graphics::text::{current_version, Version};
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Quad, Renderer as _};
use iced::advanced::text::{self, Paragraph as _, Renderer as _};
use iced::advanced::widget::{tree, Operation, Tree, Widget};
use iced::alignment::Vertical;
use iced::{mouse, Border, Color, Element, Font, Length, Pixels, Point, Rectangle, Size};

use crate::found::{At, Find, Marking};
use crate::select::{Pos, Selected, Told};
use crate::tokens::Tokens;

type Paragraph = <iced::Renderer as text::Renderer>::Paragraph;

/// Room for the row numbers at the left and the column letters on top.
pub const HEAD_W: f32 = 34.0;
pub const HEAD_H: f32 = 18.0;
pub const HEAD: Size = Size::new(HEAD_W, HEAD_H);
/// Inner margin of a cell's text.
const PAD: f32 = 3.0;
/// A sheet's points shown at this many pixels: a little under 4/3, the pane is narrow.
pub const PX_PER_PT: f32 = 1.1;
/// A cell's text when the sheet names no size: Excel's 11 points.
pub const DEFAULT_PT: f32 = 11.0;
/// The row numbers and column letters.
const HEAD_SIZE: f32 = 10.0;
/// Room for text that does not wrap.
const UNBOUNDED: f32 = 4096.0;

/// One side of a cell's border.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Edge {
    /// `None` = the sheet's automatic colour (black on paper, the ink here).
    pub color: Option<Color>,
    pub width: f32,
    pub double: bool,
}

/// How a cell looks. Shared: most cells of a sheet use a handful of looks.
#[derive(Debug, Clone, PartialEq)]
pub struct Look {
    pub font: Font,
    /// Pixels.
    pub size: f32,
    pub ink: Option<Color>,
    pub fill: Option<Color>,
    /// Top, right, bottom, left.
    pub edges: [Option<Edge>; 4],
    pub align_y: Vertical,
    /// Pixels before the text, on the side it is aligned to.
    pub indent: f32,
    pub wrap: bool,
    pub underline: bool,
    pub strike: bool,
}

impl Default for Look {
    fn default() -> Self {
        Look {
            font: crate::sans(),
            size: DEFAULT_PT * PX_PER_PT,
            ink: None,
            fill: None,
            edges: [None; 4],
            indent: 0.0,
            align_y: Vertical::Bottom,
            wrap: false,
            underline: false,
            strike: false,
        }
    }
}

/// A cell placed on the grid: indexes into `Drawn::xs` and `ys`, spanning `cols` by `rows`
/// when merged.
#[derive(Debug, Clone, PartialEq)]
pub struct Placed {
    pub row: u32,
    pub col: u32,
    pub rows: u32,
    pub cols: u32,
    /// As it shows, and what the file has where that is not the same (`data::shown_lines`).
    pub text: String,
    pub own: Option<Box<str>>,
    pub look: u32,
    /// Where the text sits, with "General" resolved for the value (numbers to the right).
    pub align_x: text::Alignment,
    /// A colour from the number format (`[Red]`), which beats the look's.
    pub ink: Option<Color>,
    /// Columns past its own that its text may run into (empty neighbours), and the same to the
    /// left for right-aligned and centred text.
    pub spill_right: u32,
    pub spill_left: u32,
}

/// A sheet laid out for drawing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Drawn {
    /// Left edge of every shown column and the right edge of the last, from 0 (the row
    /// numbers lie before 0).
    pub xs: Vec<f32>,
    /// Top edge of every shown row and the bottom of the last.
    pub ys: Vec<f32>,
    /// "A", "B", ... for each column; "1", "2", ... for each row: the sheet's own, so a sheet
    /// starting at C7 or with hidden columns shows where it is.
    pub col_names: Vec<String>,
    pub row_names: Vec<String>,
    /// In row order, then column order.
    pub cells: Vec<Placed>,
    /// The indexes in `cells` of those more than one row high.
    pub tall: Vec<u32>,
    /// And of all merged ones.
    pub merged: Vec<u32>,
    pub looks: Vec<Look>,
}

impl Drawn {
    pub fn width(&self) -> f32 {
        HEAD_W + self.xs.last().copied().unwrap_or(0.0)
    }
    pub fn height(&self) -> f32 {
        HEAD_H + self.ys.last().copied().unwrap_or(0.0)
    }

    /// Where cell `i` of `cells` is in the grid, with the row number and column letter that stay
    /// in view before it.
    pub fn spot(&self, i: usize) -> Option<Rectangle> {
        let p = self.cells.get(i)?;
        let (x, y) = (self.xs[p.col as usize], self.ys[p.row as usize]);
        let right = (p.col + p.cols) as usize;
        let foot = (p.row + p.rows) as usize;
        let size = Size::new(
            HEAD_W + self.xs[right.min(self.xs.len() - 1)] - x,
            HEAD_H + self.ys[foot.min(self.ys.len() - 1)] - y,
        );
        Some(Rectangle::new(Point::new(x, y), size))
    }

    /// The cells that reach into rows `r0..r1`: merged ones that start above them, then the
    /// rest in the order of `cells`.
    pub fn in_rows(&self, r0: usize, r1: usize) -> impl Iterator<Item = &Placed> {
        let at = |r: usize| self.cells.partition_point(|p| (p.row as usize) < r);
        let (first, end) = (at(r0), at(r1).max(at(r0)));
        let above = self.tall.partition_point(|&i| (i as usize) < first);
        self.tall[..above]
            .iter()
            .map(|&i| &self.cells[i as usize])
            .filter(move |p| (p.row + p.rows) as usize > r0)
            .chain(&self.cells[first..end])
    }
}

/// A block of cells: its first and last row, and its first and last column.
type Block = ([u32; 2], [u32; 2]);

impl Drawn {
    /// The cell at `p` of the grid, or the nearest to it: from where to where it goes, all of a
    /// merged one. Of a cell's place `nth` is its column, and it is from 0 to 1 in that.
    fn cell_at(&self, p: Point) -> Option<(Pos, Pos)> {
        let within = |edges: &[f32], at: f32| {
            let cells = edges.len().checked_sub(2)?;
            Some(
                edges
                    .partition_point(|&e| e <= at)
                    .saturating_sub(1)
                    .min(cells) as u32,
            )
        };
        let (row, col) = (within(&self.ys, p.y)?, within(&self.xs, p.x)?);
        let ([r0, r1], [c0, c1]) = self.whole(([row, row], [col, col]));
        let pos = |row, nth, at| Pos {
            row: row as usize,
            nth: nth as usize,
            at,
        };
        Some((pos(r0, c0, 0), pos(r1, c1, 1)))
    }

    /// The cells selected: all between two corners.
    fn block(&self, s: &Selected) -> Block {
        let last = |at: usize, edges: &[f32]| at.min(edges.len().saturating_sub(2)) as u32;
        let (a, b) = (last(s.nths.0, &self.xs), last(s.nths.1, &self.xs));
        let rows = [last(s.from.row, &self.ys), last(s.to.row, &self.ys)];
        self.whole((rows, [a, b]))
    }

    /// `block`, grown until no merged cell is in it in part.
    fn whole(&self, block: Block) -> Block {
        let (mut rows, mut cols) = block;
        loop {
            let was = (rows, cols);
            for p in self.merged.iter().map(|&i| &self.cells[i as usize]) {
                let (r, c) = (p.row + p.rows - 1, p.col + p.cols - 1);
                if p.row <= rows[1] && r >= rows[0] && p.col <= cols[1] && c >= cols[0] {
                    rows = [rows[0].min(p.row), rows[1].max(r)];
                    cols = [cols[0].min(p.col), cols[1].max(c)];
                }
            }
            if was == (rows, cols) {
                return was;
            }
        }
    }

    /// The cells selected as spreadsheets take them: tabs between those of a row, and a line for
    /// each row. One alone is its text as it is.
    pub fn copied(&self, s: &Selected) -> String {
        let (rows, cols) = self.block(s);
        let cells = self.in_rows(rows[0] as usize, rows[1] as usize + 1);
        let cells = cells.filter(|p| (cols[0]..=cols[1]).contains(&p.col) && !p.text.is_empty());
        let mut all = String::new();
        let (mut row, mut col) = (rows[0], cols[0]);
        for p in cells {
            let text = p.own.as_deref().unwrap_or(&p.text);
            let end = [p.row + p.rows - 1, p.col + p.cols - 1];
            if ([p.row, p.col], end) == ([rows[0], cols[0]], [rows[1], cols[1]]) {
                return text.to_string();
            }
            if row < p.row {
                all.extend((row..p.row).map(|_| '\n'));
                (row, col) = (p.row, cols[0]);
            }
            all.extend((col..p.col).map(|_| '\t'));
            col = p.col;
            if text.contains(['\t', '\n', '\r', '"']) {
                all.push('"');
                all.push_str(&text.replace('"', "\"\""));
                all.push('"');
            } else {
                all.push_str(text);
            }
        }
        if !all.is_empty() {
            all.extend((row..rows[1]).map(|_| '\n'));
        }
        all
    }
}

/// The shown columns `[a, b)` that overlap `[from, to)` on an axis of edges.
fn span(edges: &[f32], from: f32, to: f32) -> (usize, usize) {
    if edges.len() < 2 {
        return (0, 0);
    }
    let a = edges.partition_point(|&e| e <= from).saturating_sub(1);
    let b = edges.partition_point(|&e| e < to).min(edges.len() - 1);
    (a, b.max(a))
}

/// Where the matches in a cell are, each with whether it is the current one.
type Marks = Vec<(Rectangle, bool)>;

/// The cells with a match drawn so far, laid out. A renderer draws a paragraph after the widget
/// is done, so it has to be kept.
#[derive(Default)]
struct Marked {
    of: Option<Of>,
    /// By row and column.
    cells: HashMap<(u32, u32), (Paragraph, Marks)>,
}

/// What `Marked` holds for: the sheet by its address, and what else tells how a cell looks.
#[derive(PartialEq)]
struct Of {
    sheet: usize,
    find: Find,
    on: Option<(usize, usize)>,
    ink: Color,
    fonts: Version,
}

/// More cells than this are let go before the next frame: some screens of them.
const KEEP_MARKED: usize = 2_000;

pub struct Grid<'a> {
    drawn: &'a Drawn,
    t: Tokens,
    marking: Marking<'a>,
}

/// `drawn`, with what `marking` says marked in its cells.
pub fn grid<'a>(drawn: &'a Drawn, t: Tokens, marking: Marking<'a>) -> Grid<'a> {
    Grid { drawn, t, marking }
}

/// Light text on a dark fill, dark on a light one.
fn on(fill: Color) -> Color {
    if luma(fill) > 0.5 {
        Color::BLACK
    } else {
        Color::WHITE
    }
}

fn luma(c: Color) -> f32 {
    0.2126 * c.r + 0.7152 * c.g + 0.0722 * c.b
}

impl Grid<'_> {
    /// A cell's ink: its own, unless that would vanish into the dark theme's ground (sheets are
    /// made on white paper: black ink there means "the ink").
    fn ink(&self, look: &Look, own: Option<Color>) -> Color {
        match (own.or(look.ink), look.fill) {
            (Some(ink), Some(fill)) => {
                if (luma(ink) - luma(fill)).abs() < 0.15 {
                    on(fill)
                } else {
                    ink
                }
            }
            (None, Some(fill)) => on(fill),
            // Black (or near) ink is the paper's default: the theme's ink on a dark ground.
            (Some(ink), None) if self.t.dark && ink.r.max(ink.g).max(ink.b) < 0.3 => self.t.ink,
            (Some(ink), None) if !self.t.dark && luma(ink) > 0.85 => self.t.ink,
            (Some(ink), None) => ink,
            (None, None) => self.t.ink,
        }
    }

    /// A cell's text laid out from its left with `hits` marked, `on` as the current one, and where
    /// in it those are.
    fn marked(
        &self,
        p: &Placed,
        (hits, on): (&[(usize, usize)], Option<usize>),
        width: f32,
        ink: Color,
    ) -> (Paragraph, Marks) {
        let look = &self.drawn.looks[p.look as usize];
        let spans: Vec<text::Span<'_, (), Font>> =
            vec![text::Span::new(p.text.as_str()).color(ink)];
        let (spans, marked) = crate::found::mark_at(self.t, spans, hits, on);
        let para = Paragraph::with_spans(text::Text {
            content: spans.as_slice(),
            bounds: Size::new(width, UNBOUNDED),
            size: Pixels(look.size),
            line_height: text::LineHeight::Relative(1.2),
            font: look.font,
            align_x: text::Alignment::Default,
            align_y: Vertical::Top,
            shaping: text::Shaping::Advanced,
            wrapping: if look.wrap {
                text::Wrapping::WordOrGlyph
            } else {
                text::Wrapping::None
            },
        });
        let bounds = |&(i, on): &(usize, bool)| {
            let bounds = para.span_bounds(i).into_iter();
            bounds.map(move |b| (b, on))
        };
        let marks = marked.iter().flat_map(bounds).collect();
        (para, marks)
    }

    fn edge_color(&self, e: &Edge) -> Color {
        match e.color {
            Some(c) if !(self.t.dark && c.r.max(c.g).max(c.b) < 0.3) => c,
            _ => self.t.ink_muted,
        }
    }
}

fn quad(renderer: &mut iced::Renderer, r: Rectangle, color: Color) {
    renderer.fill_quad(
        Quad {
            bounds: r,
            border: Border::default(),
            ..Quad::default()
        },
        color,
    );
}

#[derive(Default)]
struct State {
    marked: RefCell<Marked>,
    told: Told,
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for Grid<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        _renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        let told = &mut tree.state.downcast_mut::<State>().told;
        told.operate(operation, layout.bounds(), |p, _| {
            self.drawn.cell_at(Point::new(p.x - HEAD_W, p.y - HEAD_H))
        });
    }

    fn size(&self) -> Size<Length> {
        Size::new(
            Length::Fixed(self.drawn.width()),
            Length::Fixed(self.drawn.height()),
        )
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        _limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(Size::new(self.drawn.width(), self.drawn.height()))
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let d = self.drawn;
        let t = self.t;
        let b = layout.bounds();
        let Some(view) = b.intersection(viewport) else {
            return;
        };
        // The grid's origin: cell (0, 0)'s top left.
        let ox = b.x + HEAD_W;
        let oy = b.y + HEAD_H;
        // The part of the grid in view, under the sticky headers, in grid coordinates.
        let hx = view.x.max(b.x) + HEAD_W;
        let hy = view.y.max(b.y) + HEAD_H;
        let cells_view = Rectangle::new(
            Point::new(hx, hy),
            Size::new(
                (view.x + view.width - hx).max(0.0),
                (view.y + view.height - hy).max(0.0),
            ),
        );
        let (c0, c1) = span(&d.xs, hx - ox, view.x + view.width - ox);
        let (r0, r1) = span(&d.ys, hy - oy, view.y + view.height - oy);
        let cell_rect = |r: u32, c: u32, rows: u32, cols: u32| {
            let (r, c) = (r as usize, c as usize);
            let r2 = (r + rows as usize).min(d.ys.len() - 1);
            let c2 = (c + cols as usize).min(d.xs.len() - 1);
            Rectangle::new(
                Point::new(ox + d.xs[c], oy + d.ys[r]),
                Size::new(d.xs[c2] - d.xs[c], d.ys[r2] - d.ys[r]),
            )
        };

        let State { marked, told } = tree.state.downcast_ref::<State>();
        let mut marked = marked.borrow_mut();
        let of = Of {
            sheet: std::ptr::from_ref(d) as usize,
            find: self.marking.find.clone(),
            on: self.marking.on.map(|at| (at.row, at.nth)),
            ink: t.match_ink,
            fonts: current_version(),
        };
        if marked.of.as_ref() != Some(&of) || marked.cells.len() > KEEP_MARKED {
            *marked = Marked {
                of: Some(of),
                cells: HashMap::new(),
            };
        }
        let kept = &mut marked.cells;
        renderer.with_layer(cells_view, |renderer| {
            quad(renderer, cells_view, t.surface);
            // Grid lines, under fills and merged cells as in Excel.
            let line = Color {
                a: 0.55,
                ..t.divider
            };
            for &x in &d.xs[c0..=c1] {
                let x = ox + x;
                quad(
                    renderer,
                    Rectangle::new(
                        Point::new(x, cells_view.y),
                        Size::new(1.0, cells_view.height),
                    ),
                    line,
                );
            }
            for &y in &d.ys[r0..=r1] {
                let y = oy + y;
                quad(
                    renderer,
                    Rectangle::new(
                        Point::new(cells_view.x, y),
                        Size::new(cells_view.width, 1.0),
                    ),
                    line,
                );
            }
            let visible = d.in_rows(r0, r1).filter(|p| {
                (p.col + p.cols + p.spill_right) as usize > c0
                    && (p.col.saturating_sub(p.spill_left) as usize) < c1
            });
            let mut texts = Vec::new();
            for p in visible {
                let look = &d.looks[p.look as usize];
                let r = cell_rect(p.row, p.col, p.rows, p.cols);
                if let Some(fill) = look.fill {
                    quad(renderer, r, fill);
                } else if p.rows > 1 || p.cols > 1 {
                    // A merged cell hides the lines inside it.
                    quad(
                        renderer,
                        Rectangle::new(
                            Point::new(r.x + 1.0, r.y + 1.0),
                            Size::new(r.width - 1.0, r.height - 1.0),
                        ),
                        t.surface,
                    );
                }
                if !p.text.is_empty() {
                    texts.push(p);
                }
            }
            // Text over every fill, so a fill to the right does not cover text running on.
            for p in texts {
                let look = &d.looks[p.look as usize];
                let r = cell_rect(p.row, p.col, p.rows, p.cols);
                let clip = cell_rect(
                    p.row,
                    p.col - p.spill_left,
                    p.rows,
                    p.cols + p.spill_left + p.spill_right,
                );
                let Some(clip) = clip.intersection(&cells_view) else {
                    continue;
                };
                let x = match p.align_x {
                    text::Alignment::Center => r.center_x(),
                    text::Alignment::Right => r.x + r.width - PAD - look.indent,
                    _ => r.x + PAD + look.indent,
                };
                let y = match look.align_y {
                    Vertical::Top => r.y + 1.0,
                    Vertical::Center => r.center_y(),
                    Vertical::Bottom => r.y + r.height - 1.0,
                };
                // Finite bounds: an infinite width lays text out a glyph per line.
                let width = if look.wrap {
                    (r.width - 2.0 * PAD - look.indent).max(1.0)
                } else {
                    UNBOUNDED
                };
                let ink = self.ink(look, p.ink);
                let hits = match kept.contains_key(&(p.row, p.col)) {
                    false => self.marking.find.all(&p.text),
                    true => Vec::new(),
                };
                if !hits.is_empty() {
                    let cell = |at: &At| d.cells.get(at.row).is_some_and(|c| std::ptr::eq(c, p));
                    let on = self.marking.on.filter(cell).map(|at| at.nth);
                    let marked = self.marked(p, (&hits, on), width, ink);
                    kept.insert((p.row, p.col), marked);
                }
                let content = text::Text {
                    content: p.text.clone(),
                    bounds: Size::new(width, UNBOUNDED),
                    size: Pixels(look.size),
                    line_height: text::LineHeight::Relative(1.2),
                    font: look.font,
                    align_x: p.align_x,
                    align_y: look.align_y,
                    shaping: text::Shaping::Advanced,
                    wrapping: if look.wrap {
                        text::Wrapping::WordOrGlyph
                    } else {
                        text::Wrapping::None
                    },
                };
                // The software renderer clips text to its layer only, not to the clip given
                // with it: text that may reach past its cell gets a layer of its own. Few do,
                // so the GPU keeps batching the rest.
                let lines = 1 + p.text.matches('\n').count();
                let reach = p.text.chars().count() as f32 * look.size * 0.62 + 2.0 * PAD;
                let tall = look.size * 1.2 * lines as f32 > r.height;
                if let Some((para, marks)) = kept.get(&(p.row, p.col)) {
                    // Its place is its top left; the text's, the side it is aligned to.
                    let size = para.min_bounds();
                    let corner = Point::new(
                        match p.align_x {
                            text::Alignment::Center => x - size.width / 2.0,
                            text::Alignment::Right => x - size.width,
                            _ => x,
                        },
                        match look.align_y {
                            Vertical::Top => y,
                            Vertical::Center => y - size.height / 2.0,
                            Vertical::Bottom => y - size.height,
                        },
                    );
                    renderer.with_layer(clip, |renderer| {
                        for (mark, on) in marks {
                            let mark = Quad {
                                bounds: *mark + (corner - Point::ORIGIN),
                                border: crate::styles::hit_edge(t, *on),
                                ..Quad::default()
                            };
                            renderer.fill_quad(mark, t.match_bg);
                        }
                        renderer.fill_paragraph(para, corner, ink, clip.expand(1.0));
                    });
                } else if look.wrap || tall || reach > clip.width {
                    // tiny-skia masks text only when its own clip is not within the layer's.
                    let wider = clip.expand(1.0);
                    renderer.with_layer(clip, |renderer| {
                        renderer.fill_text(content, Point::new(x, y), ink, wider)
                    });
                } else {
                    renderer.fill_text(content, Point::new(x, y), ink, clip);
                }
                if look.underline || look.strike {
                    // The text's width is not known here without laying it out: underline the
                    // cell's text box as far as the cell goes, as a close stand-in.
                    let w =
                        (p.text.chars().count() as f32 * look.size * 0.5).min(r.width - 2.0 * PAD);
                    let x0 = match p.align_x {
                        text::Alignment::Center => r.center_x() - w / 2.0,
                        text::Alignment::Right => r.x + r.width - PAD - look.indent - w,
                        _ => r.x + PAD + look.indent,
                    };
                    let base = match look.align_y {
                        Vertical::Top => r.y + 1.0 + look.size * 1.1,
                        Vertical::Center => r.center_y() + look.size * 0.5,
                        Vertical::Bottom => r.y + r.height - 1.0 - look.size * 0.1,
                    };
                    let mut mark = |y: f32| {
                        if let Some(m) =
                            Rectangle::new(Point::new(x0, y), Size::new(w, 1.0)).intersection(&clip)
                        {
                            quad(renderer, m, ink);
                        }
                    };
                    if look.underline {
                        mark(base);
                    }
                    if look.strike {
                        mark(base - look.size * 0.4);
                    }
                }
            }
            // Borders last: on top of the fills of both cells they part.
            for p in d.in_rows(r0, r1).filter(|p| (p.col as usize) < c1) {
                let look = &d.looks[p.look as usize];
                if look.edges.iter().all(Option::is_none) {
                    continue;
                }
                let r = cell_rect(p.row, p.col, p.rows, p.cols);
                for (side, e) in look.edges.iter().enumerate() {
                    let Some(e) = e else { continue };
                    let w = e.width.max(1.0);
                    let color = self.edge_color(e);
                    let lines: &[f32] = if e.double { &[0.0, 2.0] } else { &[0.0] };
                    for &off in lines {
                        let bar = match side {
                            0 => Rectangle::new(
                                Point::new(r.x, r.y + off),
                                Size::new(r.width + 1.0, w),
                            ),
                            1 => Rectangle::new(
                                Point::new(r.x + r.width - off, r.y),
                                Size::new(w, r.height + 1.0),
                            ),
                            2 => Rectangle::new(
                                Point::new(r.x, r.y + r.height - off),
                                Size::new(r.width + 1.0, w),
                            ),
                            _ => Rectangle::new(
                                Point::new(r.x + off, r.y),
                                Size::new(w, r.height + 1.0),
                            ),
                        };
                        quad(renderer, bar, color);
                    }
                }
            }
            if let Some(selected) = told.selected.filter(|_| d.xs.len() > 1 && d.ys.len() > 1) {
                let ([r, r2], [c, c2]) = d.block(&selected);
                let chosen = Quad {
                    bounds: cell_rect(r, c, r2 - r + 1, c2 - c + 1),
                    border: iced::border::color(t.spell).width(1.5),
                    ..Quad::default()
                };
                renderer.fill_quad(chosen, crate::styles::selected(t));
            }
        });

        // The headers stay in view: letters along the top, numbers down the left.
        let head = t.surface_sunken;
        let head_ink = t.ink_muted;
        let label = |renderer: &mut iced::Renderer, s: &str, at: Point, clip: Rectangle| {
            renderer.fill_text(
                text::Text {
                    content: s.to_string(),
                    bounds: Size::new(UNBOUNDED, UNBOUNDED),
                    size: Pixels(HEAD_SIZE),
                    line_height: text::LineHeight::Relative(1.2),
                    font: crate::sans(),
                    align_x: text::Alignment::Center,
                    align_y: Vertical::Center,
                    shaping: text::Shaping::Basic,
                    wrapping: text::Wrapping::None,
                },
                at,
                head_ink,
                clip,
            );
        };
        let top = Rectangle::new(
            Point::new(hx, view.y.max(b.y)),
            Size::new(cells_view.width, HEAD_H),
        );
        renderer.with_layer(top, |renderer| {
            quad(renderer, top, head);
            for c in c0..c1 {
                let x0 = ox + d.xs[c];
                let x1 = ox + d.xs[c + 1];
                quad(
                    renderer,
                    Rectangle::new(Point::new(x0, top.y), Size::new(1.0, HEAD_H)),
                    t.divider,
                );
                label(
                    renderer,
                    &d.col_names[c],
                    Point::new((x0 + x1) / 2.0, top.center_y()),
                    top.expand(1.0),
                );
            }
            quad(
                renderer,
                Rectangle::new(
                    Point::new(top.x, top.y + HEAD_H - 1.0),
                    Size::new(top.width, 1.0),
                ),
                t.divider,
            );
        });
        let left = Rectangle::new(
            Point::new(view.x.max(b.x), hy),
            Size::new(HEAD_W, cells_view.height),
        );
        renderer.with_layer(left, |renderer| {
            quad(renderer, left, head);
            for r in r0..r1 {
                let y0 = oy + d.ys[r];
                let y1 = oy + d.ys[r + 1];
                quad(
                    renderer,
                    Rectangle::new(Point::new(left.x, y0), Size::new(HEAD_W, 1.0)),
                    t.divider,
                );
                label(
                    renderer,
                    &d.row_names[r],
                    Point::new(left.center_x(), (y0 + y1) / 2.0),
                    left.expand(1.0),
                );
            }
            quad(
                renderer,
                Rectangle::new(
                    Point::new(left.x + HEAD_W - 1.0, left.y),
                    Size::new(1.0, left.height),
                ),
                t.divider,
            );
        });
        let corner = Rectangle::new(
            Point::new(view.x.max(b.x), view.y.max(b.y)),
            Size::new(HEAD_W, HEAD_H),
        );
        renderer.with_layer(corner, |renderer| quad(renderer, corner, head));
    }
}

impl<'a, Message: 'a> From<Grid<'a>> for Element<'a, Message> {
    fn from(g: Grid<'a>) -> Self {
        Element::new(g)
    }
}

/// "A".."Z", "AA".. for a zero-based column.
pub fn col_name(mut c: u32) -> String {
    let mut s = Vec::new();
    loop {
        s.push(b'A' + (c % 26) as u8);
        if c < 26 {
            break;
        }
        c = c / 26 - 1;
    }
    s.reverse();
    String::from_utf8(s).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_names() {
        assert_eq!(col_name(0), "A");
        assert_eq!(col_name(25), "Z");
        assert_eq!(col_name(26), "AA");
        assert_eq!(col_name(51), "AZ");
        assert_eq!(col_name(52), "BA");
        assert_eq!(col_name(701), "ZZ");
        assert_eq!(col_name(702), "AAA");
    }

    #[test]
    fn spans_cover_what_is_in_view() {
        let e = [0.0, 10.0, 20.0, 30.0];
        assert_eq!(span(&e, 0.0, 30.0), (0, 3));
        assert_eq!(span(&e, 15.0, 25.0), (1, 3));
        assert_eq!(span(&e, 10.0, 20.0), (1, 2));
        assert_eq!(span(&e, 40.0, 50.0), (3, 3));
        assert_eq!(span(&[0.0], 0.0, 1.0), (0, 0));
    }

    /// How many dark pixels a sheet has whose one cell holds `words`, aligned to `side`.
    fn ink_of(words: &str, side: text::Alignment) -> usize {
        use iced::advanced::{layout::Limits, renderer::Headless, renderer::Style, widget::Tree};

        let crate::preview::Body::Sheet(sheet) = crate::view::testing::sheet_body(words) else {
            unreachable!()
        };
        let mut drawn = sheet.drawn.clone();
        drawn.cells[0].align_x = side;
        let find = crate::found::Find::default();
        let mut el: Element<'_, crate::Message> =
            grid(&drawn, crate::tokens::LIGHT, Marking::of(&find)).into();
        let mut r = crate::view::testing::renderer();
        let mut tree = Tree::new(el.as_widget());
        let size = Size::new(300.0, 100.0);
        let limits = Limits::new(Size::ZERO, size);
        let node = el.as_widget_mut().layout(&mut tree, &r, &limits);
        el.as_widget().draw(
            &tree,
            &mut r,
            &iced::Theme::Light,
            &Style::default(),
            Layout::new(&node),
            mouse::Cursor::Unavailable,
            &Rectangle::new(Point::ORIGIN, size),
        );
        let pixels = r.screenshot(Size::new(300, 100), 1.0, Color::WHITE);
        let dark = |p: &&[u8]| p[..3].iter().all(|&c| c < 110);
        pixels.chunks(4).filter(dark).count()
    }

    #[test]
    fn a_hebrew_cell_is_drawn_whatever_side_it_is_aligned_to() {
        use text::Alignment::{Center, Left, Right};
        for side in [Left, Center, Right] {
            let blank = ink_of(" ", side);
            let hebrew = ink_of("\u{5e9}\u{5dc}\u{5d5}\u{5dd}", side);
            assert!(hebrew > blank + 20, "{side:?}: {hebrew} against {blank}");
        }
    }
}
