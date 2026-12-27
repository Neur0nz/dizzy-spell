//! Selecting the text of a preview with the mouse, over any number of its lines and paragraphs, to
//! copy it.
//!
//! iced's texts cannot be selected. Here a place in a preview's text (`Pos`) is its row (a line, a
//! block, a row of Markdown), which text of the row, and the byte of that, so a selection goes on
//! where the rows in view are the only ones made (`tall`) and what is copied is put together from
//! the preview, not from what is on screen (`app::copying`).
//!
//! - [`Selecting`] is the selection as the mouse makes it: by letters, after a double click by
//!   words, after a third by whole lines.
//! - [`text`] is one paragraph whose letters can be told by their place. It lays its text out a
//!   second time, as the one iced's own widget has is private to that, but only once it is asked.
//! - [`area`] stands around the scrollable with the paragraphs, a PDF's pages (`view::paper`) or a
//!   sheet (`sheetgrid`). It asks them with widget operations ([`Told`]): what is at the pointer, and
//!   to show what of them is selected.
//!
//! The view of long text files (`lines`) draws its lines itself, and so does all of this itself
//! with the same pieces.

use std::rc::Rc;
use std::time::Instant;

use iced::advanced::graphics::text::{current_version, Version};
use iced::advanced::mouse::{click::Kind, Click};
use iced::advanced::text::{self, Paragraph as _, Span};
use iced::advanced::widget::operation::scrollable::AbsoluteOffset;
use iced::advanced::widget::operation::{Operation, Scrollable};
use iced::advanced::widget::{tree, Id, Tree, Widget};
use iced::advanced::{layout, renderer, Clipboard, Layout, Renderer as _, Shell};
use iced::mouse;
use iced::{keyboard, window, Element, Event, Font, Pixels, Point, Rectangle, Size, Vector};
use unicode_segmentation::UnicodeSegmentation;

use crate::tokens::Tokens;
use crate::wrap::forward;

pub type Para = <iced::Renderer as text::Renderer>::Paragraph;

/// A place in the text of a preview: the row, which text of the row, and the byte of that.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub row: usize,
    pub nth: usize,
    pub at: usize,
}

/// A selected part of the text.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Selected {
    pub from: Pos,
    pub to: Pos,
    /// The least and the greatest `nth` of its ends: in a sheet, the columns between which it is.
    pub nths: (usize, usize),
}

impl Selected {
    #[cfg(test)]
    pub fn new(from: Pos, to: Pos) -> Selected {
        Selecting {
            ends: Some([(from, from), (to, to)]),
            ..Selecting::default()
        }
        .selected()
        .unwrap()
    }

    /// Whether it goes over text `nth` of row `row`, or into it.
    pub fn touches(&self, row: usize, nth: usize) -> bool {
        let (from, to) = (self.from, self.to);
        ((from.row, from.nth)..=(to.row, to.nth)).contains(&(row, nth))
    }

    /// The part of that text, `len` bytes long, that is in it.
    pub fn within(&self, row: usize, nth: usize, len: usize) -> Option<(usize, usize)> {
        if !self.touches(row, nth) {
            return None;
        }
        let is = |pos: Pos| (pos.row, pos.nth) == (row, nth);
        let from = if is(self.from) { self.from.at } else { 0 };
        let to = if is(self.to) { self.to.at } else { len };
        Some((from.min(len), to.min(len)))
    }

    /// `texts`, each with its row and which it is there, as far as they are in it: a line each.
    pub fn of(&self, texts: impl Iterator<Item = (usize, usize, String)>) -> String {
        let mut all: Option<String> = None;
        for (row, nth, text) in texts {
            let Some((from, to)) = self.within(row, nth, text.len()) else {
                continue;
            };
            let part = &text[text.floor_char_boundary(from)..text.floor_char_boundary(to)];
            match &mut all {
                Some(all) => {
                    all.push('\n');
                    all.push_str(part);
                }
                None => all = Some(part.to_string()),
            }
        }
        all.unwrap_or_default()
    }
}

/// What a click takes at once, and what a drag from it goes by.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum Unit {
    #[default]
    Letter,
    Word,
    Line,
}

impl Unit {
    /// The one of `text` at byte `at`, or right after the last.
    fn around(self, text: &str, at: usize) -> (usize, usize) {
        match self {
            Unit::Letter => (at, at),
            Unit::Word => {
                // Between a word and a space it is the word's.
                let space = |word: &str| word.chars().all(char::is_whitespace);
                let words = text.split_word_bound_indices();
                let words = words.take_while(|(from, _)| *from <= at);
                let near = |(from, word): &(usize, &str)| at <= from + word.len();
                let near: Vec<_> = words.filter(near).collect();
                let last = near.last().filter(|(_, word)| !space(word));
                let word = last.or(near.first()).copied();
                word.map_or((at, at), |(from, word)| (from, from + word.len()))
            }
            Unit::Line => (0, text.len()),
        }
    }

    /// The same as places in text `nth` of row `row`.
    pub fn at(self, row: usize, nth: usize, text: &str, at: usize) -> (Pos, Pos) {
        let (from, to) = self.around(text, at);
        let pos = |at| Pos { row, nth, at };
        (pos(from), pos(to))
    }
}

/// The selection as the mouse makes it.
#[derive(Debug, Default)]
pub struct Selecting {
    /// What the first click took, and what the pointer was at last.
    ends: Option<[(Pos, Pos); 2]>,
    unit: Unit,
    /// Where the pointer is, while the button is down.
    held: Option<Point>,
    /// When it last scrolled for a pointer past the edge.
    scrolled: Option<Instant>,
    click: Option<Click>,
}

impl Selecting {
    pub fn selected(&self) -> Option<Selected> {
        let [a, b] = self.ends?;
        let (from, to) = (a.0.min(b.0), a.1.max(b.1));
        let nths = [a.0.nth, a.1.nth, b.0.nth, b.1.nth];
        let nths = (nths.iter().min().copied()?, nths.iter().max().copied()?);
        (from < to).then_some(Selected { from, to, nths })
    }

    /// The last row it took anything of.
    fn last_row(&self) -> Option<usize> {
        let [a, b] = self.ends?;
        Some(a.1.row.max(b.1.row))
    }

    /// Where the pointer is with the button down, and what it takes there.
    pub fn held(&self) -> Option<(Point, Unit)> {
        Some((self.held?, self.unit))
    }

    /// The button went down at `p`: what it takes there is for `take`.
    pub fn press(&mut self, p: Point) -> Unit {
        let click = Click::new(p, mouse::Button::Left, self.click);
        self.unit = match click.kind() {
            Kind::Single => Unit::Letter,
            Kind::Double => Unit::Word,
            Kind::Triple => Unit::Line,
        };
        self.click = Some(click);
        (self.held, self.scrolled) = (Some(p), None);
        self.unit
    }

    /// The click took `what`; with `extend`, what is selected goes on to there.
    pub fn take(&mut self, what: (Pos, Pos), extend: bool) {
        let from = self.ends.filter(|_| extend).map_or(what, |[from, _]| from);
        self.ends = Some([from, what]);
    }

    /// The pointer moved to `p`. Whether the button is down.
    pub fn drag(&mut self, p: Point) -> bool {
        let held = self.held.is_some();
        self.held = self.held.map(|_| p);
        held
    }

    /// The pointer is at `what`, or at nothing that is known.
    pub fn to(&mut self, what: Option<(Pos, Pos)>) {
        if let Some((ends, what)) = self.ends.as_mut().zip(what) {
            ends[1] = what;
        }
    }

    /// The button came up: where, and what it takes there, if it went down here.
    pub fn release(&mut self) -> Option<(Point, Unit)> {
        let held = self.held();
        self.held = None;
        held
    }

    /// Nothing is selected. Whether anything was.
    pub fn clear(&mut self) -> bool {
        let was = self.selected().is_some();
        (self.ends, self.held) = (None, None);
        was
    }

    /// How far a view at `b` scrolls in the frame at `now` for a pointer past its edges with the
    /// button down: the further out the faster. None while it is within them.
    pub fn scroll(&mut self, now: Instant, b: Rectangle) -> Option<Vector> {
        /// Pixels a second for each it is out by, and at the most.
        const PER_PIXEL: f32 = 15.0;
        const MOST: f32 = 3600.0;
        let out = self.held? - into(self.held?, b);
        if out == Vector::ZERO {
            self.scrolled = None;
            return None;
        }
        let last = self.scrolled.replace(now).unwrap_or(now);
        let time = now.saturating_duration_since(last).as_secs_f32().min(0.1);
        let speed = |out: f32| (out * PER_PIXEL).clamp(-MOST, MOST) * time;
        Some(Vector::new(speed(out.x), speed(out.y)))
    }
}

/// Whether `event` asks to copy what is selected. A field in focus that took it copies its own.
pub fn copies<Message>(event: &Event, shell: &Shell<'_, Message>) -> bool {
    let Event::Keyboard(keyboard::Event::KeyPressed {
        key,
        physical_key,
        modifiers,
        ..
    }) = event
    else {
        return false;
    };
    let ctrl = modifiers.control() && !modifiers.shift() && !modifiers.alt();
    ctrl && !shell.is_event_captured() && crate::keymap::latin(key, *physical_key) == Some('c')
}

/// `p`, or the nearest to it in `b`.
pub fn into(p: Point, b: Rectangle) -> Point {
    let within = |v: f32, from: f32, len: f32| v.clamp(from, (from + len - 1.0).max(from));
    Point::new(within(p.x, b.x, b.width), within(p.y, b.y, b.height))
}

/// Where each line of `para`'s text starts in it.
fn starts(para: &Para) -> Vec<usize> {
    let mut at = 0;
    let lines = para.buffer().lines.iter();
    let start = lines.map(|line| {
        let start = at;
        at += line.text().len() + line.ending().as_str().len();
        start
    });
    start.collect()
}

/// The byte of `para`'s text nearest to `p`, a place in it.
pub fn hit(para: &Para, p: Point) -> usize {
    let high = para.min_bounds().height;
    let y = p.y.clamp(0.0, (high - 1.0).max(0.0));
    let Some(at) = para.buffer().hit(p.x, y) else {
        return 0;
    };
    starts(para).get(at.line).map_or(0, |from| from + at.index)
}

/// Where bytes `from..to` of `para`'s text are in it: one box or more for each line, as text in
/// two directions may have a gap.
pub fn boxes(para: &Para, (from, to): (usize, usize)) -> Vec<Rectangle> {
    let starts = starts(para);
    let mut boxes: Vec<Rectangle> = Vec::new();
    for run in para.buffer().layout_runs() {
        let start = starts.get(run.line_i).copied().unwrap_or_default();
        let first = boxes.len();
        let chosen = |g: &&_| {
            let g: &iced::advanced::graphics::text::cosmic_text::LayoutGlyph = g;
            start + g.start < to && start + g.end > from
        };
        for g in run.glyphs.iter().filter(chosen) {
            match boxes[first..].last_mut() {
                Some(last) if (last.x + last.width - g.x).abs() < 0.5 => last.width += g.w,
                _ => boxes.push(Rectangle::new(
                    Point::new(g.x, run.line_top),
                    Size::new(g.w, run.line_height),
                )),
            }
        }
    }
    boxes
}

/// Show `boxes`, places right of and under `at`, as selected.
pub fn show(renderer: &mut iced::Renderer, t: Tokens, at: Point, boxes: &[Rectangle]) {
    for b in boxes {
        let quad = renderer::Quad {
            bounds: *b + (at - Point::ORIGIN),
            ..renderer::Quad::default()
        };
        renderer.fill_quad(quad, crate::styles::selected(t));
    }
}

/// How a paragraph is laid out.
#[derive(Clone, Copy, PartialEq)]
pub struct Look {
    pub size: Pixels,
    pub line_height: text::LineHeight,
    pub wrapping: text::Wrapping,
}

/// `spans` as a paragraph that can be selected: text `nth` of row `row`. A click on a link in it
/// sends what `on_link` makes of that.
pub fn text<'a, Message: 'a, L: Clone + 'static>(
    spans: Vec<Span<'a, L, Font>>,
    look: Look,
    (row, nth): (usize, usize),
    t: Tokens,
    on_link: Option<fn(L) -> Message>,
) -> Element<'a, Message> {
    let spans: Rc<[_]> = spans.into();
    let rich = iced::widget::rich_text(spans.clone())
        .size(look.size)
        .line_height(look.line_height)
        .wrapping(look.wrapping);
    let content = match on_link {
        Some(on_link) => rich.on_link_click(on_link),
        None => rich,
    };
    Element::new(Text {
        content: content.into(),
        spans,
        look,
        row,
        nth,
        t,
    })
}

struct Text<'a, Message, L: Clone> {
    content: Element<'a, Message>,
    spans: Rc<[Span<'a, L, Font>]>,
    look: Look,
    row: usize,
    nth: usize,
    t: Tokens,
}

/// What a widget with text to select, in its state, and the operations of the area around it tell
/// each other.
#[derive(Default)]
pub struct Told {
    /// Which text it is: its row, and which of that.
    pub id: (usize, usize),
    /// What is taken where, right of and under its top left, is asked for; then the answer.
    at: Option<(Point, Unit)>,
    found: Option<(Pos, Pos)>,
    /// What is selected of the preview, where this is in view.
    pub selected: Option<Selected>,
    #[cfg(test)]
    pub text: String,
}

impl Told {
    /// Let `operation` at a widget at `bounds`: `hit` says what a unit takes at a place in it.
    pub fn operate(
        &mut self,
        operation: &mut dyn Operation,
        bounds: Rectangle,
        hit: impl FnOnce(Point, Unit) -> Option<(Pos, Pos)>,
    ) {
        operation.custom(None, bounds, self);
        if let Some((p, unit)) = self.at.take() {
            self.found = hit(p, unit);
            operation.custom(None, bounds, self);
        }
    }

    /// The part of its text, `len` bytes long, that is selected, if any is.
    pub fn part(&self, len: usize) -> Option<(usize, usize)> {
        let (row, nth) = self.id;
        let part = self.selected?.within(row, nth, len)?;
        Some(part).filter(|(from, to)| from < to)
    }
}

#[derive(Default)]
struct Shown {
    told: Told,
    /// How long its text is, and how wide it may be.
    len: usize,
    room: f32,
    /// Its own layout, once that was needed.
    laid: Option<Laid>,
}

struct Laid {
    para: Para,
    text: String,
    /// What else it was laid out with.
    of: (f32, Look, Version),
}

impl<Message, L: Clone> Text<'_, Message, L> {
    /// Whether `laid` is what `lay` would make now.
    fn is(&self, laid: &Laid, room: f32) -> bool {
        let mut rest = laid.text.as_str();
        let mut has = |s: &Span<'_, L, Font>| match rest.strip_prefix(&*s.text) {
            Some(after) => {
                rest = after;
                true
            }
            None => false,
        };
        let same = self.spans.iter().all(&mut has);
        same && rest.is_empty() && laid.of == (room, self.look, current_version())
    }

    fn lay(&self, room: f32, renderer: &iced::Renderer) -> Laid {
        use text::Renderer as _;
        let para = Para::with_spans(text::Text {
            content: &*self.spans,
            bounds: Size::new(room, f32::INFINITY),
            size: self.look.size,
            line_height: self.look.line_height,
            font: renderer.default_font(),
            align_x: text::Alignment::Default,
            align_y: iced::alignment::Vertical::Top,
            shaping: text::Shaping::Advanced,
            wrapping: self.look.wrapping,
        });
        Laid {
            para,
            text: self.spans.iter().map(|s| &*s.text).collect(),
            of: (room, self.look, current_version()),
        }
    }
}

impl<Message, L: Clone + 'static> Widget<Message, iced::Theme, iced::Renderer>
    for Text<'_, Message, L>
{
    crate::wrap::passes!(children, size, overlay);

    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Shown>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Shown::default())
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let s = tree.state.downcast_mut::<Shown>();
        s.room = limits.max().width;
        s.len = self.spans.iter().map(|s| s.text.len()).sum();
        s.told.id = (self.row, self.nth);
        #[cfg(test)]
        {
            s.told.text = self.spans.iter().map(|s| &*s.text).collect();
        }
        let kept = s.laid.take().filter(|laid| self.is(laid, s.room));
        let part = s.told.part(s.len);
        s.laid = part.map(|_| kept.unwrap_or_else(|| self.lay(s.room, renderer)));
        let inner = &mut tree.children[0];
        self.content.as_widget_mut().layout(inner, renderer, limits)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        let inner = &mut tree.children[0];
        let content = self.content.as_widget_mut();
        content.operate(inner, layout, renderer, operation);
        let s = tree.state.downcast_mut::<Shown>();
        let Shown {
            told,
            len,
            room,
            laid,
        } = s;
        told.operate(operation, layout.bounds(), |p, unit| {
            let Laid { para, text, .. } = laid.get_or_insert_with(|| self.lay(*room, renderer));
            Some(unit.at(self.row, self.nth, text, hit(para, p)))
        });
        if told.part(*len).is_some() {
            laid.get_or_insert_with(|| self.lay(*room, renderer));
        }
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        forward!(self, tree, event, layout, cursor, renderer, clipboard, shell, viewport);
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let inner = &tree.children[0];
        let content = self.content.as_widget();
        match content.mouse_interaction(inner, layout, cursor, viewport, renderer) {
            mouse::Interaction::None if cursor.is_over(layout.bounds()) => mouse::Interaction::Text,
            own => own,
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let inner = &tree.children[0];
        let content = self.content.as_widget();
        content.draw(inner, renderer, theme, style, layout, cursor, viewport);
        // Boxes go under the text of their layer whatever comes first.
        let s = tree.state.downcast_ref::<Shown>();
        if let (Some(selected), Some(laid)) = (s.told.part(s.len), &s.laid) {
            let boxes = boxes(&laid.para, selected);
            show(renderer, self.t, layout.position(), &boxes);
        }
    }
}

/// `content`, a scrollable with text to select under `head`, what of its left and its top it covers
/// itself; `copy` says to copy what is selected. Another `file` has nothing selected, and nor has one whose text up to there is told
/// apart in other rows since: `lists` are the rows that are a list whole.
pub fn area<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    (file, lists): (u64, Vec<usize>),
    head: Size,
    copy: fn(Selected) -> Message,
) -> Element<'a, Message> {
    Element::new(Area {
        content: content.into(),
        file,
        lists,
        head,
        copy,
    })
}

struct Area<'a, Message> {
    content: Element<'a, Message>,
    file: u64,
    lists: Vec<usize>,
    head: Size,
    copy: fn(Selected) -> Message,
}

#[derive(Default)]
struct Held {
    file: u64,
    lists: Vec<usize>,
    selecting: Selecting,
    shift: bool,
    /// The texts show something as selected.
    shown: bool,
}

/// How far the scrollables around what an operation is at are scrolled.
#[derive(Default)]
struct Scrolled {
    by: Vector,
    next: Option<Vector>,
}

impl Scrolled {
    /// The operation goes on in what it met last.
    fn enter(&mut self) -> Vector {
        let was = self.by;
        self.by = was + self.next.take().unwrap_or(Vector::ZERO);
        was
    }
}

/// Finds the text nearest to a point and, asked again, what of it is there: only that one is laid
/// out for it.
struct Probe {
    p: Point,
    unit: Unit,
    scrolled: Scrolled,
    nearest: Option<((f32, f32), (usize, usize))>,
    again: bool,
    asked: bool,
    found: Option<(Pos, Pos)>,
}

impl Operation for Probe {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        let was = self.scrolled.enter();
        operate(self);
        self.scrolled.by = was;
    }

    fn scrollable(
        &mut self,
        _: Option<&Id>,
        _: Rectangle,
        _: Rectangle,
        by: Vector,
        _: &mut dyn Scrollable,
    ) {
        self.scrolled.next = Some(by);
    }

    fn custom(&mut self, _: Option<&Id>, b: Rectangle, state: &mut dyn std::any::Any) {
        let Some(s) = state.downcast_mut::<Told>() else {
            return;
        };
        let p = self.p + self.scrolled.by;
        if !self.again {
            let off = |v: f32, from: f32, len: f32| (from - v).max(v - from - len).max(0.0);
            let far = (off(p.y, b.y, b.height), off(p.x, b.x, b.width));
            if self.nearest.is_none_or(|(least, _)| far < least) {
                self.nearest = Some((far, s.id));
            }
        } else if self.nearest.is_some_and(|(_, id)| id == s.id) {
            match std::mem::replace(&mut self.asked, true) {
                false => s.at = Some((Point::ORIGIN + (p - b.position()), self.unit)),
                true => self.found = s.found.take(),
            }
        }
    }
}

/// Has the texts in view, or nearly so, show what is selected. The others are not laid out for
/// it: all lines of a block of code are made at once.
struct Paint {
    selected: Option<Selected>,
    /// From where to where the view goes.
    view: (f32, f32),
    scrolled: Scrolled,
}

impl Operation for Paint {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        let was = self.scrolled.enter();
        operate(self);
        self.scrolled.by = was;
    }

    fn scrollable(
        &mut self,
        _: Option<&Id>,
        _: Rectangle,
        _: Rectangle,
        by: Vector,
        _: &mut dyn Scrollable,
    ) {
        self.scrolled.next = Some(by);
    }

    fn custom(&mut self, _: Option<&Id>, b: Rectangle, state: &mut dyn std::any::Any) {
        let Some(s) = state.downcast_mut::<Told>() else {
            return;
        };
        const NEAR: f32 = 240.0;
        let top = b.y - self.scrolled.by.y;
        let seen = top < self.view.1 + NEAR && top + b.height > self.view.0 - NEAR;
        s.selected = self.selected.filter(|_| seen);
    }
}

/// Scrolls the outer scrollable.
struct Scroll(Option<Vector>);

impl Operation for Scroll {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn scrollable(
        &mut self,
        _: Option<&Id>,
        bounds: Rectangle,
        content: Rectangle,
        _: Vector,
        state: &mut dyn Scrollable,
    ) {
        if let Some(Vector { x, y }) = self.0.take() {
            state.scroll_by(AbsoluteOffset { x, y }, bounds, content);
        }
    }
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for Area<'_, Message> {
    crate::wrap::passes!(size, layout, operate, mouse_interaction, draw, overlay);

    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Held>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Held {
            file: self.file,
            lists: self.lists.clone(),
            ..Held::default()
        })
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        let held = tree.state.downcast_mut::<Held>();
        let last = held.selecting.last_row();
        let to_there = |lists: &[usize]| lists.partition_point(|&row| Some(row) <= last);
        let had = &held.lists[..to_there(&held.lists)];
        if held.file != self.file || had != &self.lists[..to_there(&self.lists)] {
            held.selecting = Selecting::default();
        }
        if (held.file, &held.lists) != (self.file, &self.lists) {
            (held.file, held.lists) = (self.file, self.lists.clone());
        }
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        forward!(self, tree, event, layout, cursor, renderer, clipboard, shell, viewport);
        let Size { width, height } = self.head;
        let b = layout
            .bounds()
            .shrink(iced::Padding::ZERO.left(width).top(height));
        let held = tree.state.downcast_mut::<Held>();
        let inner = &mut tree.children[0];
        let content = self.content.as_widget_mut();
        let selecting = &mut held.selecting;
        let mut at = |p: Point, unit: Unit| {
            let mut probe = Probe {
                p: into(p, b),
                unit,
                scrolled: Scrolled::default(),
                nearest: None,
                again: false,
                asked: false,
                found: None,
            };
            content.operate(inner, layout, renderer, &mut probe);
            probe.again = true;
            content.operate(inner, layout, renderer, &mut probe);
            probe.found
        };
        match event {
            Event::Keyboard(keyboard::Event::ModifiersChanged(m)) => held.shift = m.shift(),
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                // A press that is the scrollbar's, or a link's, leaves what is selected.
                if shell.is_event_captured() && cursor.is_over(layout.bounds()) {
                    return;
                }
                let over = cursor.position_over(b);
                let what = over.and_then(|p| at(p, selecting.press(p)));
                match what {
                    Some(what) => selecting.take(what, held.shift),
                    None if !selecting.clear() => return,
                    None => {}
                }
                shell.request_redraw();
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                if selecting.drag(*position) {
                    shell.request_redraw();
                }
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left)) => {
                if let Some((p, unit)) = selecting.release() {
                    selecting.to(at(p, unit));
                    shell.request_redraw();
                }
            }
            Event::Window(window::Event::RedrawRequested(now)) => {
                if let Some((p, unit)) = selecting.held() {
                    selecting.to(at(p, unit));
                    if let Some(by) = selecting.scroll(*now, b) {
                        let mut scroll = Scroll(Some(by));
                        content.operate(inner, layout, renderer, &mut scroll);
                        shell.request_redraw();
                    }
                }
                // The rows that came into view since show it too.
                let selected = selecting.selected();
                if selected.is_some() || held.shown {
                    held.shown = selected.is_some();
                    let mut paint = Paint {
                        selected,
                        view: (b.y, b.y + b.height),
                        scrolled: Scrolled::default(),
                    };
                    content.operate(inner, layout, renderer, &mut paint);
                }
            }
            _ if copies(event, shell) => {
                if let Some(selected) = selecting.selected() {
                    shell.publish((self.copy)(selected));
                    shell.capture_event();
                }
            }
            _ => {}
        }
    }
}

/// Every text that can be selected, with where it is laid out.
#[cfg(test)]
#[derive(Default)]
pub struct Texts(pub Vec<(String, Rectangle)>);

#[cfg(test)]
impl Operation for Texts {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn custom(&mut self, _: Option<&Id>, b: Rectangle, state: &mut dyn std::any::Any) {
        if let Some(s) = state.downcast_mut::<Told>() {
            self.0.push((s.text.clone(), b));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pos(row: usize, nth: usize, at: usize) -> Pos {
        Pos { row, nth, at }
    }

    #[test]
    fn a_word_or_a_line_is_taken_whole_however_far_the_pointer_goes() {
        let text = "caf\u{e9} \u{5e9}\u{5dc}\u{5d5}\u{5dd}!";
        let word = |at| Unit::Word.around(text, at);
        assert_eq!((word(0), word(4), word(5)), ((0, 5), (0, 5), (0, 5)));
        assert_eq!((word(6), word(14), word(15)), ((6, 14), (14, 15), (14, 15)));
        assert_eq!(Unit::Word.around("", 0), (0, 0));

        let mut s = Selecting::default();
        s.take(Unit::Word.at(1, 0, "one two three", 5), false);
        assert_eq!(
            s.selected(),
            Some(Selected::new(pos(1, 0, 4), pos(1, 0, 7)))
        );
        // Back over it, the word stays.
        s.to(Some(Unit::Word.at(1, 0, "one two three", 1)));
        assert_eq!(
            s.selected(),
            Some(Selected::new(pos(1, 0, 0), pos(1, 0, 7)))
        );
        s.to(Some(Unit::Word.at(0, 2, "above", 2)));
        assert_eq!(
            s.selected(),
            Some(Selected::new(pos(0, 2, 0), pos(1, 0, 7)))
        );
        assert!(s.clear() && !s.clear());
    }

    /// The far corner of a merged cell is in a later row, and maybe in an earlier column than the
    /// other end.
    #[test]
    fn a_block_from_a_merged_cell_has_the_columns_of_both_ends() {
        let pos = |row, nth, at| Pos { row, nth, at };
        let tall = (pos(0, 0, 0), pos(1, 0, 1));
        let one = (pos(0, 2, 0), pos(0, 2, 1));
        for ends in [[tall, one], [one, tall]] {
            let selecting = Selecting {
                ends: Some(ends),
                ..Selecting::default()
            };
            assert_eq!(selecting.selected().unwrap().nths, (0, 2));
        }
    }

    #[test]
    fn what_is_selected_of_each_text_is_a_line() {
        let texts = [
            (0, 0, "one"),
            (1, 0, "two"),
            (1, 1, ""),
            (3, 0, "\u{5d0}\u{5d1}"),
        ];
        let of = |from, to| {
            let texts = texts.iter().map(|&(row, nth, s)| (row, nth, s.to_string()));
            Selected::new(from, to).of(texts)
        };
        assert_eq!(of(pos(0, 0, 1), pos(1, 0, 2)), "ne\ntw");
        assert_eq!(of(pos(1, 0, 0), pos(3, 0, 2)), "two\n\n\u{5d0}");
        assert_eq!(of(pos(1, 0, 3), pos(1, 1, 0)), "\n");
        assert_eq!(of(pos(3, 0, 0), pos(9, 0, 9)), "\u{5d0}\u{5d1}");
        // The file is another by now: places in no text, or in the middle of a letter.
        assert_eq!(of(pos(3, 0, 1), pos(3, 0, 99)), "\u{5d0}\u{5d1}");
        assert_eq!(of(pos(5, 0, 0), pos(6, 0, 1)), "");
    }

    /// Each letter is hit at either half of where it shows, over lines and in both directions.
    #[test]
    fn letters_are_hit_where_they_show() {
        crate::view::testing::renderer();
        let text = "one \u{5e9}\u{5dc}\u{5d5}\u{5dd} two, and words\nthat wrap in it\n\nend";
        let para = Para::with_text(text::Text {
            content: text,
            bounds: Size::new(110.0, f32::INFINITY),
            size: Pixels(16.0),
            line_height: text::LineHeight::default(),
            font: crate::sans(),
            align_x: text::Alignment::Default,
            align_y: iced::alignment::Vertical::Top,
            shaping: text::Shaping::Advanced,
            wrapping: text::Wrapping::Word,
        });
        let mut lines = std::collections::BTreeSet::new();
        for (from, c) in text.char_indices().filter(|(_, c)| !c.is_whitespace()) {
            let to = from + c.len_utf8();
            let [b] = boxes(&para, (from, to))[..] else {
                panic!("{c}");
            };
            lines.insert(b.y as i32);
            let half = |x: f32| hit(&para, Point::new(b.x + b.width * x, b.center_y()));
            let ends = if matches!(c, '\u{5d0}'..='\u{5ea}') {
                (to, from)
            } else {
                (from, to)
            };
            assert_eq!((half(0.2), half(0.8)), ends, "{c} at {from}");
        }
        assert!(lines.len() >= 4, "{lines:?}");
        // One box for what is together, and none for nothing.
        assert_eq!(boxes(&para, (0, 3)).len(), 1);
        assert_eq!(boxes(&para, (3, 3)), []);
        // Past the end is the end.
        assert_eq!(hit(&para, Point::new(900.0, 900.0)), text.len());
        assert_eq!(hit(&para, Point::new(-9.0, -9.0)), 0);
    }
}
