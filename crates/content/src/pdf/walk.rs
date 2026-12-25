//! Walks a page's content for the text it shows.
//!
//! This is the part of hayro-interpret that text needs: the text operators, the forms
//! (`Do`) and annotations that hold more of them, where each is put on the page, and the layers
//! that may be hidden. Colours, paths, clips, shadings, patterns, soft masks and images are
//! passed over. hayro-interpret reads each of them to hand to whoever draws: over the pdf.js
//! test files that was a third of the time (2026-12-22). What it shows is the same, in the same
//! order (`tests/pdf_text.rs` compares the two).

use std::borrow::Cow;
use std::collections::HashSet;
use std::rc::Rc;

use hayro_syntax::object::dict::keys::*;
use hayro_syntax::object::{
    dict_or_stream, Array, Dict, MaybeRef, Name, Object, ObjectIdentifier, Rect, Stream,
};
use hayro_syntax::page::{Page, Resources};
use hayro_syntax::xref::XRef;
use hayro_syntax::Pdf;

use super::font::{Font, Fonts};
use super::ops::{Op, Ops, Piece};
use super::{stream, Lines};

/// How deep forms may nest: hayro's limit.
const DEEPEST_FORM: u32 = 50;
/// How many states a page may save: hayro's limit. Past it they are counted, not kept.
const MOST_STATES: usize = 1 << 16;

/// A page with fewer letters than this may be a scan: scanners and their apps put a page number or
/// their own name on it.
const SCAN_LETTERS: usize = 100;

/// Hands every page's text to `lines`, until it has enough. `scan` reads those that are pictures.
pub(super) fn pages(
    pdf: &Pdf,
    scan: &mut dyn FnMut(usize) -> Option<String>,
    lines: &mut Lines<'_>,
) {
    let mut walk = Walk {
        fonts: Fonts::new(),
        layers: Layers::read(pdf.xref()),
        states: Vec::new(),
        uncounted: 0,
        depth: 0,
        open: None,
        pictures: 0.0,
        lines,
    };
    for (i, page) in pdf.pages().iter().enumerate() {
        if walk.lines.full() {
            break;
        }
        let before = walk.lines.out.text.len();
        walk.page(page);
        walk.lines.page_end();
        let (w, h) = page.render_dimensions();
        if walk.pictures * 2.0 >= f64::from(w) * f64::from(h) {
            let text = walk.lines.out.text[before..].chars();
            if text.filter(|c| c.is_alphanumeric()).count() < SCAN_LETTERS {
                walk.lines.scanned(scan(i));
            }
        }
    }
}

struct Walk<'a, 'l, 'o> {
    fonts: Fonts<'a>,
    layers: Layers,
    /// The saved text states, the current one last.
    states: Vec<State<'a>>,
    /// States saved past [`MOST_STATES`].
    uncounted: usize,
    depth: u32,
    /// The last glyph, when only its shape says where it ends.
    open: Option<Open<'a>>,
    /// How much of the page its images take, those in strips or on top of each other together.
    pictures: f64,
    lines: &'l mut Lines<'o>,
}

/// The text state: what `q` saves of it.
#[derive(Clone)]
struct State<'a> {
    font: Option<Rc<Font<'a>>>,
    size: f32,
    char_space: f32,
    word_space: f32,
    /// In hundredths.
    scale: f32,
    leading: f32,
    rise: f32,
    /// The text matrix and the line's.
    matrix: Matrix,
    line: Matrix,
    /// From the content's units to the page's (`cm`, and a form's own matrix).
    page: Matrix,
}

/// As PDF writes them: a b c d e f.
type Matrix = [f64; 6];

const UPRIGHT: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// `m`, and then `n`.
fn then(m: Matrix, n: Matrix) -> Matrix {
    let [x, y] = [m[4], m[5]];
    [
        m[0] * n[0] + m[1] * n[2],
        m[0] * n[1] + m[1] * n[3],
        m[2] * n[0] + m[3] * n[2],
        m[2] * n[1] + m[3] * n[3],
        x * n[0] + y * n[2] + n[4],
        x * n[1] + y * n[3] + n[5],
    ]
}

impl State<'_> {
    fn new() -> Self {
        State {
            font: None,
            size: 1.0,
            char_space: 0.0,
            word_space: 0.0,
            scale: 100.0,
            leading: 0.0,
            rise: 0.0,
            matrix: UPRIGHT,
            line: UPRIGHT,
            page: UPRIGHT,
        }
    }

    fn next_line(&mut self, x: f64, y: f64) {
        let m = &mut self.line;
        m[4] += m[0] * x + m[2] * y;
        m[5] += m[1] * x + m[3] * y;
        self.matrix = self.line;
    }
}

/// A glyph without a width, whose end is the right edge of its shape.
struct Open<'a> {
    font: Rc<Font<'a>>,
    code: u32,
    x: f64,
    /// Thousandths of the font size to page units.
    unit: f64,
    size: f64,
    /// Where the glyph before it ended.
    before: f64,
}

impl Open<'_> {
    /// Finds where the glyph ended, before the next one on its line.
    #[cold]
    fn close(self, lines: &mut Lines<'_>) {
        let edge = self.font.right_edge(self.code);
        let end = edge.map_or(self.x + self.size * 0.25, |e| self.x + self.unit * e);
        // An accent or a vowel point goes back over its letter, and the letter still ends where
        // it did.
        let over = self.before - self.x < self.size * 2.0;
        lines.end = if over { end.max(self.before) } else { end };
    }
}

/// What the strings of one instruction have in common.
///
/// Places are told along the direction of the line, however the page turns it.
pub(super) struct Run {
    /// Where the pen starts.
    x: f64,
    /// Text units to page units.
    along: f64,
    /// Thousandths of the font size to page units.
    pub unit: f64,
    /// The font size on the page.
    pub size: f64,
    font_size: f32,
    char_space: f32,
    word_space: f32,
    scale: f32,
}

impl Run {
    /// Where the pen is, `pen` text units after the start.
    #[inline]
    pub fn at(&self, pen: f64) -> f64 {
        self.x + self.along * pen
    }

    /// How far a glyph moves the pen, in text units.
    #[inline]
    pub fn step(&self, advance: f32, word_space: bool) -> f32 {
        let mut by = advance / 1000.0 * self.font_size + self.char_space;
        if word_space {
            by += self.word_space;
        }
        by * self.scale
    }
}

impl<'a> Walk<'a, '_, '_> {
    fn page(&mut self, page: &Page<'a>) {
        self.states.clear();
        self.states.push(State::new());
        self.uncounted = 0;
        self.layers.hidden_by.clear();
        self.open = None;
        self.pictures = 0.0;
        let resources = page.resources();
        stream::with_buffer(|buffer| {
            if let Some(content) = page_content(page, buffer) {
                self.content(&content, resources);
            }
        });
        let Some(annotations) = page.raw().get::<Array<'_>>(ANNOTS) else {
            return;
        };
        for a in annotations.iter::<Dict<'_>>() {
            if self.lines.full() {
                return;
            }
            self.annotation(&a, resources);
        }
    }

    fn annotation(&mut self, a: &Dict<'a>, resources: &Resources<'a>) {
        const HIDDEN: u32 = 1 << 1;
        const NO_VIEW: u32 = 1 << 5;
        if a.get::<u32>(F).unwrap_or(0) & (HIDDEN | NO_VIEW) != 0 {
            return;
        }
        let normal = a.get::<Dict<'_>>(AP).and_then(|ap| ap.get::<Object<'_>>(N));
        let look = match normal {
            Some(Object::Stream(s)) => Some(s),
            Some(Object::Dict(states)) => a
                .get::<Name<'_>>(AS)
                .and_then(|state| states.get::<Stream<'_>>(state))
                .or_else(|| states.get::<Stream<'_>>(b"Off")),
            _ => None,
        };
        if let (Some(look), Some(on)) = (look, a.get::<Rect>(RECT)) {
            self.save();
            self.state().page = placed(look.dict(), on);
            self.form(&look, resources);
            self.restore();
        }
    }

    fn form(&mut self, form: &Stream<'a>, parent: &Resources<'a>) {
        if !self.layers.visible() || self.depth >= DEEPEST_FORM {
            return;
        }
        let dict = form.dict();
        if dict.get::<[f32; 4]>(BBOX).is_none() {
            return;
        }
        let layered = self.layers.begin_of(dict);
        if self.layers.visible() {
            stream::with_buffer(|buffer| {
                let Some(content) = stream::data(form, buffer) else {
                    return;
                };
                let own = dict.get::<Dict<'_>>(RESOURCES).map(Resources::new);
                self.depth += 1;
                self.save();
                if let Some(m) = dict.get::<Matrix>(MATRIX) {
                    self.state().page = then(m, self.state().page);
                }
                self.content(&content, own.as_ref().unwrap_or(parent));
                self.restore();
                self.depth -= 1;
            });
        }
        if layered {
            self.layers.end();
        }
    }

    fn save(&mut self) {
        if self.states.len() >= MOST_STATES {
            self.uncounted += 1;
        } else {
            let state = self.state().clone();
            self.states.push(state);
        }
    }

    fn restore(&mut self) {
        if self.uncounted > 0 {
            self.uncounted -= 1;
        } else if self.states.len() > 1 {
            self.states.pop();
        }
    }

    fn state(&mut self) -> &mut State<'a> {
        self.states.last_mut().expect("the first is never popped")
    }

    fn content(&mut self, content: &[u8], resources: &Resources<'a>) {
        let before = self.states.len() + self.uncounted;
        self.save();
        // The fonts by the names the content calls them.
        let mut fonts: Vec<(Name<'_>, Rc<Font<'a>>)> = Vec::new();
        let mut ops = Ops::new(content);
        while let Some(op) = ops.next() {
            match op {
                Op::Save => self.save(),
                Op::Restore => self.restore(),
                Op::BeginText => {
                    let s = self.state();
                    (s.matrix, s.line) = (UPRIGHT, UPRIGHT);
                }
                Op::Matrix(m) => {
                    let s = self.state();
                    (s.matrix, s.line) = (m, m);
                }
                Op::Transform(m) => {
                    let s = self.state();
                    s.page = then(m, s.page);
                }
                Op::Font(name, size) => {
                    let font = match fonts.iter().find(|(n, _)| *n == name) {
                        Some((_, f)) => f.clone(),
                        None => {
                            let f = self.fonts.named(&name, &resources.fonts);
                            // No page needs more, but a hostile one could name thousands.
                            if fonts.len() < 64 {
                                fonts.push((name, f.clone()));
                            }
                            f
                        }
                    };
                    let s = self.state();
                    s.size = size;
                    s.font = Some(font);
                }
                Op::Show(text) => {
                    self.want_font();
                    self.show([Piece::Text(text)]);
                }
                Op::ShowAll(items) => {
                    self.want_font();
                    self.show(items.iter());
                }
                Op::NextLineShow(text) => {
                    self.next_line_by_leading();
                    self.show([Piece::Text(text)]);
                }
                Op::SpacedShow(word_space, char_space, text) => {
                    let s = self.state();
                    (s.word_space, s.char_space) = (word_space, char_space);
                    self.next_line_by_leading();
                    self.show([Piece::Text(text)]);
                }
                Op::NextLine(x, y) => self.state().next_line(x, y),
                Op::NextLineLeading(x, y) => {
                    let s = self.state();
                    s.leading = -y as f32;
                    s.next_line(x, y);
                }
                Op::NextLineByLeading => self.next_line_by_leading(),
                Op::Scale(n) => self.state().scale = n,
                Op::Leading(n) => self.state().leading = n,
                Op::CharSpace(n) => self.state().char_space = n,
                Op::WordSpace(n) => self.state().word_space = n,
                Op::Rise(n) => self.state().rise = n,
                Op::GraphicsState(name) => {
                    let font = resources
                        .get_ext_g_state(&name)
                        .and_then(|gs| gs.get::<Array<'_>>(FONT));
                    if let Some(font) = font {
                        self.state_font(&font);
                    }
                }
                Op::XObject(name) => {
                    let Some(stream) = resources.get_x_object(&name) else {
                        continue;
                    };
                    match stream.dict().get::<Name<'_>>(SUBTYPE).as_deref() {
                        Some(FORM) => self.form(&stream, resources),
                        // It is drawn on the unit square.
                        Some(IMAGE) if self.layers.visible() => {
                            let m = self.state().page;
                            self.pictures += (m[0] * m[3] - m[1] * m[2]).abs();
                        }
                        _ => {}
                    }
                }
                Op::BeginMarked => self.layers.begin(true),
                Op::BeginMarkedWith(properties) => {
                    self.layers.begin_marked(&properties, &resources.properties)
                }
                Op::EndMarked => self.layers.end(),
                Op::Other => {}
            }
            if self.lines.full() {
                return;
            }
        }
        while self.states.len() + self.uncounted > before {
            self.restore();
        }
    }

    fn next_line_by_leading(&mut self) {
        let s = self.state();
        s.next_line(0.0, -s.leading as f64);
    }

    /// The font and size that a graphics state (`gs`) sets.
    fn state_font(&mut self, font: &Array<'a>) -> Option<()> {
        let mut items = font.iter::<Object<'_>>();
        let dict = items.next()?.into_dict()?;
        let size = items.next()?.into_number()?.as_f32();
        let font = self.fonts.get(&dict);
        let s = self.state();
        s.size = size;
        s.font = Some(font);
        Some(())
    }

    /// Text shown before any font is chosen is taken for Helvetica, as Acrobat does.
    fn want_font(&mut self) {
        if self.state().font.is_none() {
            self.state().font = Some(self.fonts.missing());
        }
    }

    /// Shows strings, stepping back between them by the numbers of a `TJ`.
    fn show<'t>(&mut self, pieces: impl IntoIterator<Item = Piece<'t>>) {
        let s = self.states.last_mut().expect("the first is never popped");
        let Some(font) = s.font.clone() else {
            return;
        };
        let shows = self.layers.visible();
        let scale = if font.vertical { 1.0 } else { s.scale / 100.0 };
        // A text unit in the direction of writing, on the page; a positive one goes up where
        // text is written down, and the advances are negative.
        let step = |m: Matrix| match font.vertical {
            true => (m[2], m[3]),
            false => (m[0], m[1]),
        };
        let on_page = then(s.matrix, s.page);
        let (dx, dy) = step(on_page);
        // The font size along the direction of writing.
        let em = s.size as f64 * scale as f64 * if font.vertical { -1.0 } else { 1.0 };
        let size = (dx * dx + dy * dy).sqrt() * em.abs();
        let (own, size) = match size > 0.0 && size.is_finite() {
            true => ((dx * em / size, dy * em / size), size),
            false => ((1.0, 0.0), 1.0),
        };
        let rise = s.rise as f64;
        let start = (
            on_page[4] + on_page[2] * rise,
            on_page[5] + on_page[3] * rise,
        );
        let along = |line: (f64, f64)| {
            let along = dx * line.0 + dy * line.1;
            Run {
                x: start.0 * line.0 + start.1 * line.1,
                along,
                unit: along * s.size as f64 * scale as f64 / 1000.0,
                size,
                font_size: s.size,
                char_space: s.char_space,
                word_space: s.word_space,
                scale,
            }
        };
        let mut run = along(own);
        // The line follows only text that shows: an empty string does not end one.
        let mut begun = false;
        // In text units from where the strings start.
        let mut pen = 0.0;
        let mut known = font.known();
        for piece in pieces {
            let bytes = match piece {
                Piece::Text(bytes) => bytes,
                Piece::Move(by) => {
                    pen += (-by / 1000.0 * run.font_size * run.scale) as f64;
                    continue;
                }
            };
            let visible = shows && (!font.ascii_only || bytes.is_ascii());
            if visible && !begun && !bytes.is_empty() {
                begun = true;
                let open = self.open.take();
                if !self.lines.goes_on(own, start) {
                    self.lines.start(own, start, size);
                } else if let Some(open) = open {
                    open.close(self.lines);
                }
                run = along(self.lines.direction);
            }
            let mut at = 0;
            while at < bytes.len() {
                if visible && !font.vertical && self.open.is_none() {
                    at += self.lines.run(&bytes[at..], &font, &known, &run, &mut pen);
                    if at == bytes.len() {
                        break;
                    }
                }
                let (code, len) = font.read(bytes, at);
                at += len;
                let glyph = font.code(code, &mut known);
                if visible {
                    let x = run.at(pen);
                    if let Some(open) = self.open.take() {
                        open.close(self.lines);
                    }
                    let width = run.unit * glyph.advance as f64;
                    let end = if width > 0.0 {
                        x + width
                    } else if font.drawn || font.vertical {
                        x + size * 0.5
                    } else {
                        self.open = Some(Open {
                            font: font.clone(),
                            code,
                            x,
                            unit: run.unit,
                            size,
                            before: self.lines.end,
                        });
                        x
                    };
                    self.lines.glyph(x, size, end, known.text(glyph));
                }
                pen += run.step(glyph.advance, code == 32 && len == 1) as f64;
            }
        }
        let (dx, dy) = step(s.matrix);
        s.matrix[4] += dx * pen;
        s.matrix[5] += dy * pen;
    }
}

/// Where an annotation's look goes on the page: its box, turned by its own matrix, onto the
/// annotation's rectangle.
fn placed(look: &Dict<'_>, on: Rect) -> Matrix {
    let Some([x0, y0, x1, y1]) = look.get::<[f64; 4]>(BBOX) else {
        return UPRIGHT;
    };
    let own = look.get::<Matrix>(MATRIX).unwrap_or(UPRIGHT);
    let corners = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)].map(|(x, y)| {
        let at = then([1.0, 0.0, 0.0, 1.0, x, y], own);
        (at[4], at[5])
    });
    let least = |of: fn(&(f64, f64)) -> f64| corners.iter().map(of).fold(f64::INFINITY, f64::min);
    let most = |of: fn(&(f64, f64)) -> f64| corners.iter().map(of).fold(-f64::INFINITY, f64::max);
    // By how much, and from where to where.
    let fit = |from: f64, to: f64, start: f64, end: f64| {
        let by = (end - start) / (to - from);
        let by = if by.is_finite() && by != 0.0 { by } else { 1.0 };
        (by, start - from * by)
    };
    let (across, x) = fit(least(|c| c.0), most(|c| c.0), on.x0, on.x1);
    let (up, y) = fit(least(|c| c.1), most(|c| c.1), on.y0, on.y1);
    [across, 0.0, 0.0, up, x, y]
}

/// The page's content, its streams joined. Not `Page::page_stream`, which keeps every page's
/// until the document is closed.
fn page_content<'b>(page: &Page<'b>, buffer: &'b mut Vec<u8>) -> Option<Cow<'b, [u8]>> {
    let dict = page.raw();
    if let Some(one) = dict.get::<Stream<'_>>(CONTENTS) {
        return stream::data(&one, buffer);
    }
    for item in dict.get::<Array<'_>>(CONTENTS)?.raw_iter() {
        let item = match item {
            MaybeRef::Ref(r) => page.xref().get::<Object<'_>>(r.into()),
            MaybeRef::NotRef(o) => Some(o),
        };
        if let Some(part) = item.and_then(|o| o.into_stream()) {
            if stream::append(&part, buffer) {
                buffer.push(b' ');
            }
        }
    }
    Some(Cow::Borrowed(buffer))
}

/// The layers ("optional content") a PDF may have hidden, and the marked content the walk is
/// inside of.
struct Layers {
    off: HashSet<ObjectIdentifier>,
    /// For each marked content begun, whether what it holds shows.
    hidden_by: Vec<bool>,
}

impl Layers {
    /// As the document's default configuration has them.
    fn read(xref: &XRef) -> Self {
        let mut off = HashSet::new();
        let properties = xref
            .get::<Dict<'_>>(xref.root_id())
            .and_then(|catalog| catalog.get::<Dict<'_>>(OCPROPERTIES));
        if let Some((all, config)) =
            properties.and_then(|p| Some((p.get::<Array<'_>>(OCGS), p.get::<Dict<'_>>(D)?)))
        {
            if config.get::<Name<'_>>(BASE_STATE).as_deref() == Some(OFF) {
                off.extend(all.iter().flat_map(ids));
            }
            for id in config.get::<Array<'_>>(ON).iter().flat_map(ids) {
                off.remove(&id);
            }
            off.extend(config.get::<Array<'_>>(OFF).iter().flat_map(ids));
        }
        Layers {
            off,
            hidden_by: Vec::new(),
        }
    }

    fn visible(&self) -> bool {
        self.hidden_by.last().copied().unwrap_or(true)
    }

    fn begin(&mut self, shows: bool) {
        self.hidden_by.push(self.visible() && shows);
    }

    fn end(&mut self) {
        self.hidden_by.pop();
    }

    /// Marked content with properties: a name for an entry of the resources, or a dictionary.
    fn begin_marked(&mut self, properties: &Object<'_>, named: &Dict<'_>) {
        let by_name = properties.clone().into_name().and_then(|name| {
            let id = named.get_ref(&*name)?;
            Some((named.get::<Dict<'_>>(&*name).unwrap_or_default(), id))
        });
        if let Some((dict, id)) = by_name {
            return self.begin_layer(&dict, id.into());
        }
        let inline = dict_or_stream(properties)
            .and_then(|(p, _)| Some((p.get::<Dict<'_>>(OC).unwrap_or_default(), p.get_ref(OC)?)));
        match inline {
            Some((dict, id)) => self.begin_layer(&dict, id.into()),
            None => self.begin(true),
        }
    }

    /// The layer a form or annotation is on, if it has one.
    fn begin_of(&mut self, form: &Dict<'_>) -> bool {
        let Some(layer) = form.get::<Dict<'_>>(OC) else {
            return false;
        };
        match form.get_ref(OC) {
            Some(id) => self.begin_layer(&layer, id.into()),
            None => self.begin_group(&layer),
        }
        true
    }

    fn begin_layer(&mut self, layer: &Dict<'_>, id: ObjectIdentifier) {
        if layer.get::<Name<'_>>(TYPE).as_deref() == Some(OCMD) {
            self.begin_group(layer);
        } else {
            self.begin(!self.off.contains(&id));
        }
    }

    /// Content that shows by the state of several layers together.
    fn begin_group(&mut self, group: &Dict<'_>) {
        let layers: Vec<ObjectIdentifier> = match group.get::<Array<'_>>(OCGS) {
            Some(a) => ids(&a).collect(),
            None => group.get_ref(OCGS).map(Into::into).into_iter().collect(),
        };
        let off = |id: &ObjectIdentifier| self.off.contains(id);
        let shows = layers.is_empty()
            || match group.get::<Name<'_>>(P).as_deref() {
                Some(b"AllOn") => !layers.iter().any(off),
                Some(b"AnyOff") => layers.iter().any(off),
                Some(b"AllOff") => layers.iter().all(off),
                _ => !layers.iter().all(off),
            };
        self.begin(shows);
    }
}

fn ids<'d>(array: &Array<'d>) -> impl Iterator<Item = ObjectIdentifier> + use<'d> {
    array
        .raw_iter()
        .filter_map(|item| Some(item.as_obj_ref()?.into()))
}
