//! A column of many rows inside a scrollable that makes only the rows in view.
//!
//! iced builds, compares with the last tree and lays out every child of a column in every view
//! of the window, seen or not: with an archive of 5,000 entries in the preview, each letter
//! typed waited for all of them. The widget here takes the room of all its rows, so the
//! scrollable around it scrolls as over a column, but it makes only the rows on screen and a few
//! around them.
//!
//! - [`rows`] is told how high each row is.
//! - [`blocks`] is for rows whose height nobody knows before they are laid out, as wrapped text.
//!   It lays out every row down to the end of the view once, and remembers how high each came
//!   out, so where a row starts is never a guess and what is in view does not move as more is
//!   known. Only the room of the rows further down is, by how high the others are: the
//!   scrollbar's thumb is a little too long or short until they were in view.
//!
//! What is in view is known only as an event comes in (a scrollable tells its content), so the
//! rows are brought up to date in the event every frame starts with. The window is laid out again
//! only where the room guessed runs out or turns out too much. A row keeps its state, its
//! laid-out text, for as long as it is made. One made in an event is handed that event too, and
//! those made before a new layout are kept through it: a button knows how it looks only from the
//! event before a frame.

use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer;
use iced::advanced::widget::{tree, Operation, Tree, Widget};
use iced::advanced::{overlay, Clipboard, Shell};
use iced::{mouse, window, Element, Event, Length, Rectangle, Size, Vector};

use crate::fileicons::{self, Viewed};

/// How far above and below the view rows are made too: the scrollable moves on by itself in
/// the same event (the middle button), after the rows were made.
const AROUND: f32 = 240.0;
/// How much is taken to be in view before the first event.
const FIRST: f32 = 800.0;

/// `n` rows, one under another with `spacing` between them: `make(i)` makes row `i`, which
/// must come out `height(i)` tall. That is asked once for each row, for as long as `what`, which
/// says what the rows are of and how they look, and the width stay the same; `n` may grow
/// meanwhile, as more is read.
pub fn rows<'a, Message: 'a>(
    what: u64,
    n: usize,
    spacing: f32,
    height: impl Fn(usize) -> f32 + 'a,
    make: impl Fn(usize) -> Element<'a, Message> + 'a,
) -> Element<'a, Message> {
    Element::new(Rows::with_heights(what, n, spacing, height, make))
}

/// [`rows`] that say which they are, the first and the last made: `on_made` is asked for what to
/// publish as other ones are, or as `have`, what those not in view are waiting for, changes.
pub fn rows_loaded<'a, Message: 'a>(
    what: u64,
    n: usize,
    spacing: f32,
    height: impl Fn(usize) -> f32 + 'a,
    make: impl Fn(usize) -> Element<'a, Message> + 'a,
    have: u64,
    on_made: impl Fn(usize, usize) -> Option<Message> + 'a,
) -> Element<'a, Message> {
    let rows = Rows::with_heights(what, n, spacing, height, make);
    Element::new(Rows {
        on_made: Some((have, Box::new(on_made))),
        ..rows
    })
}

/// The same for rows as high as they come out at that width, one right under another.
pub fn blocks<'a, Message: 'a>(
    what: u64,
    n: usize,
    make: impl Fn(usize) -> Element<'a, Message> + 'a,
) -> Element<'a, Message> {
    Element::new(Rows {
        viewed: fileicons::viewed(),
        what,
        n,
        spacing: 0.0,
        height: None,
        make: Box::new(make),
        made: Vec::new(),
        room: 0.0,
        on_made: None,
    })
}

struct Rows<'a, Message> {
    /// The view they are of.
    viewed: Viewed,
    what: u64,
    n: usize,
    spacing: f32,
    /// None: a row is laid out to know it.
    height: Option<Box<dyn Fn(usize) -> f32 + 'a>>,
    make: Box<dyn Fn(usize) -> Element<'a, Message> + 'a>,
    /// The rows made, from `State::from` on, each laid out at the origin.
    made: Vec<(Element<'a, Message>, layout::Node)>,
    /// How high it was last laid out.
    room: f32,
    on_made: Option<(u64, OnMade<'a, Message>)>,
}

type OnMade<'a, Message> = Box<dyn Fn(usize, usize) -> Option<Message> + 'a>;

struct State {
    /// The first row made, whose widget state is the tree's first child.
    from: usize,
    /// What was in view.
    top: f32,
    height: f32,
    known: Known,
    /// A row whose place is asked for (`Reach`).
    reach: Option<usize>,
    /// What `on_made` was last asked with.
    told: Option<(usize, usize, u64)>,
}

/// Asks, as a widget operation's `custom`, where a row is, in view or not: the rows above it are
/// laid out for that where their heights are not known.
#[derive(Default)]
pub struct Reach {
    row: Option<usize>,
    found: Option<(Rectangle, f32, f32)>,
}

impl Reach {
    pub fn to(row: Option<usize>) -> Reach {
        Reach { row, found: None }
    }

    /// The bounds of all the rows, and in them the row's top and its height.
    pub fn found(&self) -> Option<(Rectangle, f32, f32)> {
        self.found
    }

    pub fn meet(&mut self, bounds: Rectangle, state: &mut dyn std::any::Any) {
        let Some((row, s)) = self.row.zip(state.downcast_mut::<State>()) else {
            return;
        };
        let known = s.known.tops.get(row).zip(s.known.heights.get(row));
        match known {
            Some((&top, &height)) => self.found = Some((bounds, top, height)),
            None => s.reach = Some(row),
        }
    }
}

/// The rows of `state` are scrolled to have `top` at the view's top, once laid out again.
pub fn scrolled_to(state: &mut dyn std::any::Any, top: f32) {
    if let Some(s) = state.downcast_mut::<State>() {
        s.top = top;
    }
}

impl State {
    /// From where to where rows are made: the first are, wherever the view is.
    fn around(&self) -> (f32, f32) {
        let end = (self.top + self.height).max(0.0);
        (self.top - AROUND, end + AROUND)
    }
}

/// The top and the height of each row known of those a widget operation is told of as `custom`.
pub fn rows_known(state: &dyn std::any::Any) -> Option<impl Iterator<Item = (f32, f32)> + '_> {
    let Known { tops, heights, .. } = &state.downcast_ref::<State>()?.known;
    Some(tops.iter().copied().zip(heights.iter().copied()))
}

/// What is known of the first rows: where each starts, and its height.
#[derive(Default)]
struct Known {
    /// Of what, and at what width.
    of: (u64, f32),
    /// How many rows there were.
    n: usize,
    tops: Vec<f32>,
    heights: Vec<f32>,
}

impl Known {
    /// Keep what still holds for `n` rows of `of`.
    fn renew(&mut self, of: (u64, f32), n: usize) {
        if self.of != of {
            *self = Known {
                of,
                ..Known::default()
            };
        }
        if self.n != n {
            // Where the file was read further, the last row may have been cut short.
            let same = self.n.min(n).saturating_sub(1);
            self.tops.truncate(same);
            self.heights.truncate(same);
            self.n = n;
        }
    }

    /// Where the row after the known ones starts. Added up in the order iced's column does, so
    /// that every row is where it would put it.
    fn next(&self, spacing: f32) -> f32 {
        match (self.tops.last(), self.heights.last()) {
            (Some(top), Some(height)) => top + height + spacing,
            _ => 0.0,
        }
    }

    /// Row `i`, known or the next, is this high.
    fn set(&mut self, i: usize, height: f32, spacing: f32) {
        if self.heights.get(i) == Some(&height) {
            return;
        }
        let rest = self.heights.split_off(i);
        self.tops.truncate(i);
        for height in std::iter::once(height).chain(rest.into_iter().skip(1)) {
            self.tops.push(self.next(spacing));
            self.heights.push(height);
        }
    }

    /// The room all the rows take, as far as is known: the others are taken to be as high as
    /// these.
    fn room(&self, spacing: f32) -> f32 {
        let known = self.tops.len();
        let (Some(top), Some(height)) = (self.tops.last(), self.heights.last()) else {
            return 0.0;
        };
        let each = self.next(spacing) / known as f32;
        top + height + each * (self.n - known) as f32
    }
}

/// How a row is laid out: as the scrollable has it, where what fills the height takes no more
/// than there is beside it.
fn wide(width: f32) -> layout::Limits {
    let most = Size::new(width, f32::INFINITY);
    layout::Limits::with_compression(Size::ZERO, most, Size::new(false, true))
}

impl<'a, Message> Rows<'a, Message> {
    fn with_heights(
        what: u64,
        n: usize,
        spacing: f32,
        height: impl Fn(usize) -> f32 + 'a,
        make: impl Fn(usize) -> Element<'a, Message> + 'a,
    ) -> Self {
        Rows {
            viewed: fileicons::viewed(),
            what,
            n,
            spacing,
            height: Some(Box::new(height)),
            make: Box::new(make),
            made: Vec::new(),
            room: 0.0,
            on_made: None,
        }
    }

    /// Make the rows in view, `width` wide, and those above them whose height is not known yet.
    /// Rows already made stay as they are.
    fn fill(&mut self, tree: &mut Tree, renderer: &iced::Renderer, width: f32) {
        let s = tree.state.downcast_mut::<State>();
        let (top, end) = s.around();
        let known = &mut s.known;
        if let Some(height) = &self.height {
            for i in known.tops.len()..self.n {
                known.set(i, height(i), self.spacing);
            }
        }
        let from = known.tops.partition_point(|&y| y <= top).saturating_sub(1);
        let had = std::mem::replace(&mut s.from, from);
        let mut trees: Vec<_> = tree.children.drain(..).map(Some).collect();
        let mut made: Vec<_> = self.made.drain(..).map(Some).collect();
        for i in from..self.n {
            let starts = known.tops.get(i).copied();
            if starts.unwrap_or_else(|| known.next(self.spacing)) >= end {
                break;
            }
            let at = i.checked_sub(had);
            let kept = at.and_then(|k| trees.get_mut(k)?.take());
            let row = at.and_then(|k| made.get_mut(k)?.take());
            let (row, kept) = match (row, kept) {
                (Some(row), Some(kept)) => (row, kept),
                (_, kept) => {
                    let mut row = self.viewed.part(|| (self.make)(i));
                    let mut kept = match kept {
                        Some(mut kept) => {
                            kept.diff(row.as_widget());
                            kept
                        }
                        None => Tree::new(row.as_widget()),
                    };
                    let node = row
                        .as_widget_mut()
                        .layout(&mut kept, renderer, &wide(width));
                    ((row, node), kept)
                }
            };
            known.set(i, row.1.size().height, self.spacing);
            // Only made to know where the next ones are.
            if known.tops[i] + known.heights[i] + self.spacing <= top && i + 1 < self.n {
                s.from = i + 1;
                continue;
            }
            self.made.push(row);
            tree.children.push(kept);
        }
    }

    /// Lay out the rows whose heights are not known, down to row `to`, only to know them.
    fn measure(&self, known: &mut Known, renderer: &iced::Renderer, width: f32, to: usize) {
        for i in known.tops.len()..self.n.min(to + 1) {
            let height = match &self.height {
                Some(height) => height(i),
                None => {
                    let mut row = self.viewed.part(|| (self.make)(i));
                    let mut tree = Tree::new(row.as_widget());
                    let row = row.as_widget_mut();
                    row.layout(&mut tree, renderer, &wide(width)).size().height
                }
            };
            known.set(i, height, self.spacing);
        }
    }

    /// Whether the rows made are not those in view.
    fn moved(&self, s: &State) -> bool {
        let (top, end) = s.around();
        let tops = &s.known.tops;
        let from = tops.partition_point(|&y| y <= top).saturating_sub(1);
        let to = tops.partition_point(|&y| y < end).max(from);
        let more = tops.len() < self.n && s.known.next(self.spacing) < end;
        more || (from..to) != (s.from..s.from + self.made.len())
    }

    /// Whether it needs other room than it was laid out with: it is known now to be more, or how
    /// much it is.
    fn outgrown(&self, known: &Known) -> bool {
        if known.tops.len() == self.n {
            known.room(self.spacing) != self.room
        } else {
            known.next(self.spacing) > self.room
        }
    }

    /// The rows made, each with its tree and where it is in the `bounds` of them all.
    fn placed<'n>(
        &'n mut self,
        tree: &'n mut Tree,
        bounds: Rectangle,
    ) -> impl Iterator<Item = (&'n mut Element<'a, Message>, &'n mut Tree, Layout<'n>)> {
        let State { from, known, .. } = tree.state.downcast_ref::<State>();
        let made = self.made.iter_mut().zip(&mut tree.children).enumerate();
        made.map(move |(k, ((row, node), tree))| (row, tree, place(known, from + k, node, bounds)))
    }
}

/// Where row `i` is drawn, laid out as `node`.
fn place<'n>(known: &Known, i: usize, node: &'n layout::Node, bounds: Rectangle) -> Layout<'n> {
    Layout::with_offset(Vector::new(bounds.x, bounds.y + known.tops[i]), node)
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for Rows<'_, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State {
            from: 0,
            top: 0.0,
            height: FIRST,
            known: Known::default(),
            reach: None,
            told: None,
        })
    }

    /// The rows are compared with their last trees as they are made (`fill`).
    fn diff(&self, _tree: &mut Tree) {}

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Shrink)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let width = limits.max().width;
        let s = tree.state.downcast_mut::<State>();
        // At another width, the first row that starts in view stays where it was in it
        // (`steady` scrolls there).
        let (what, was) = s.known.of;
        let held = (what == self.what && was != width && s.top > 0.0)
            .then(|| s.known.tops.partition_point(|&y| y < s.top))
            .and_then(|i| Some((i, s.known.tops.get(i)? - s.top)));
        s.known.renew((self.what, width), self.n);
        // Those made before may have been laid out for another width.
        for ((row, node), tree) in self.made.iter_mut().zip(&mut tree.children) {
            *node = row.as_widget_mut().layout(tree, renderer, &wide(width));
        }
        if let Some((row, y)) = held.filter(|&(row, _)| row < self.n) {
            let s = tree.state.downcast_mut::<State>();
            self.measure(&mut s.known, renderer, width, row);
            s.top = s.known.tops[row] - y;
        }
        self.fill(tree, renderer, width);
        let s = tree.state.downcast_mut::<State>();
        self.room = s.known.room(self.spacing);
        // Shorter than where it was scrolled to: its end shows.
        let last = (self.room - s.height).max(0.0);
        if s.top > last {
            s.top = last;
            self.fill(tree, renderer, width);
        }
        layout::Node::new(Size::new(width, self.room))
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
        let bounds = layout.bounds();
        if matches!(event, Event::Window(window::Event::RedrawRequested(_))) {
            let s = tree.state.downcast_mut::<State>();
            (s.top, s.height) = (viewport.y - bounds.y, viewport.height);
            if self.moved(s) {
                self.fill(tree, renderer, bounds.width);
                if self.outgrown(&tree.state.downcast_ref::<State>().known) {
                    shell.invalidate_layout();
                }
            }
            if let Some((have, on_made)) = &self.on_made {
                let s = tree.state.downcast_mut::<State>();
                let last = (s.from + self.made.len()).saturating_sub(1);
                let now = Some((s.from, last, *have));
                if s.told != now && !self.made.is_empty() {
                    s.told = now;
                    if let Some(message) = on_made(s.from, last) {
                        shell.publish(message);
                    }
                }
            }
        }
        for (row, tree, at) in self.placed(tree, bounds) {
            row.as_widget_mut().update(
                tree, event, at, cursor, renderer, clipboard, shell, viewport,
            );
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let bounds = layout.bounds();
        let State { from, known, .. } = tree.state.downcast_ref::<State>();
        let made = self.made.iter().zip(&tree.children).enumerate();
        let interactions = made.map(|(k, ((row, node), tree))| {
            let at = place(known, from + k, node, bounds);
            row.as_widget()
                .mouse_interaction(tree, at, cursor, viewport, renderer)
        });
        interactions.max().unwrap_or_default()
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        let bounds = layout.bounds();
        operation.container(None, bounds);
        let s = tree.state.downcast_mut::<State>();
        operation.custom(None, bounds, s);
        if let Some(row) = s.reach.take() {
            self.measure(&mut s.known, renderer, bounds.width, row);
            operation.custom(None, bounds, s);
            s.reach = None;
        }
        operation.traverse(&mut |operation| {
            for (row, tree, at) in self.placed(tree, bounds) {
                row.as_widget_mut().operate(tree, at, renderer, operation);
            }
        });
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
        let bounds = layout.bounds();
        let State { from, known, .. } = tree.state.downcast_ref::<State>();
        for (k, ((row, node), tree)) in self.made.iter().zip(&tree.children).enumerate() {
            let at = place(known, from + k, node, bounds);
            if at.bounds().intersects(viewport) {
                row.as_widget()
                    .draw(tree, renderer, theme, style, at, cursor, viewport);
            }
        }
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        let rows = self.placed(tree, layout.bounds());
        let each = rows.filter_map(|(row, tree, at)| {
            row.as_widget_mut()
                .overlay(tree, at, renderer, viewport, translation)
        });
        let each: Vec<_> = each.collect();
        (!each.is_empty()).then(|| overlay::Group::with_children(each).overlay())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::widget::{button, column, container, scrollable, text, tooltip};
    use iced::{Color, Point, Theme};

    const N: usize = 3_000;
    const VIEW: Size = Size::new(200.0, 300.0);

    /// Rows of two heights.
    fn height(i: usize) -> f32 {
        if i.is_multiple_of(7) {
            31.0
        } else {
            15.6
        }
    }

    fn row<'a>(i: usize) -> Element<'a, ()> {
        container(text(format!("row {i}")).size(12))
            .height(height(i))
            .into()
    }

    /// The texts of `el` that show in `VIEW`, each with where it is, after the wheel turned
    /// by each of `wheel` with a frame between.
    fn seen(mut el: Element<'_, ()>, tree: &mut Tree, wheel: &[f32]) -> Vec<(String, Rectangle)> {
        struct Texts(Vec<(String, Rectangle)>, Vector);
        impl Operation for Texts {
            fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
                operate(self);
            }
            fn scrollable(
                &mut self,
                _: Option<&iced::advanced::widget::Id>,
                _: Rectangle,
                _: Rectangle,
                by: Vector,
                _: &mut dyn iced::advanced::widget::operation::Scrollable,
            ) {
                self.1 = by;
            }
            fn text(&mut self, _: Option<&iced::advanced::widget::Id>, at: Rectangle, s: &str) {
                let at = at - self.1;
                if at.intersects(&Rectangle::with_size(VIEW)) {
                    self.0.push((s.into(), at));
                }
            }
        }
        let r = crate::view::testing::renderer();
        let lay_out = |el: &mut Element<'_, ()>, tree: &mut Tree| {
            let limits = layout::Limits::new(Size::ZERO, VIEW);
            el.as_widget_mut().layout(tree, &r, &limits)
        };
        let mut node = lay_out(&mut el, tree);
        let frame = Event::Window(window::Event::RedrawRequested(iced::time::Instant::now()));
        let turned = wheel.iter().flat_map(|&y| {
            let delta = mouse::ScrollDelta::Pixels { x: 0.0, y };
            [
                Event::Mouse(mouse::Event::WheelScrolled { delta }),
                frame.clone(),
            ]
        });
        for event in [frame.clone()].into_iter().chain(turned) {
            let mut messages = Vec::new();
            let mut shell = Shell::new(&mut messages);
            let r = &r;
            el.as_widget_mut().update(
                tree,
                &event,
                Layout::new(&node),
                mouse::Cursor::Available(Point::new(50.0, 50.0)),
                r,
                &mut iced::advanced::clipboard::Null,
                &mut shell,
                &Rectangle::with_size(VIEW),
            );
            // As iced does, before it draws the frame.
            shell.revalidate_layout(|| node = lay_out(&mut el, tree));
        }
        let mut texts = Texts(Vec::new(), Vector::ZERO);
        el.as_widget_mut()
            .operate(tree, Layout::new(&node), &r, &mut texts);
        texts.0
    }

    fn in_scrollable<'a, M: 'a>(rows: Element<'a, M>) -> Element<'a, M> {
        scrollable(rows)
            .width(VIEW.width)
            .height(VIEW.height)
            .into()
    }

    /// However it is scrolled, what shows is what a column of all the rows shows, to the
    /// pixel, and only what is around the view is made.
    #[test]
    fn what_shows_is_what_a_column_shows() {
        let made = std::cell::Cell::new(0);
        let tall = || {
            in_scrollable(rows(0, N, 4.0, height, |i| {
                made.set(made.get() + 1);
                row(i)
            }))
        };
        let all = || in_scrollable(column((0..N).map(row)).spacing(4).into());
        let mut trees = [&tall(), &all()].map(|el| Tree::new(el.as_widget()));
        for wheel in [
            &[][..],
            &[-40.0, -3.0, -500.0],
            &[-20_000.0],
            // The end, and past it.
            &[-1e6, -50.0],
            &[333.0, 40_000.0],
            &[1e6],
        ] {
            made.set(0);
            // Each time a new view of the window over the last one's trees.
            for (tree, el) in trees.iter_mut().zip([&tall(), &all()]) {
                tree.diff(el.as_widget());
            }
            let shown = seen(tall(), &mut trees[0], wheel);
            assert_eq!(shown, seen(all(), &mut trees[1], wheel), "{wheel:?}");
            assert!(shown.len() > 9, "{wheel:?}: {}", shown.len());
            let most = (wheel.len() + 2) * 90;
            assert!(made.get() < most, "{wheel:?}: {} made", made.get());
        }
    }

    /// A row in view keeps its state from one view of the window to the next, and as it
    /// scrolls.
    #[test]
    fn a_row_in_view_keeps_its_state() {
        use crate::view::testing::{lost, states};
        let tall = || in_scrollable(rows(0, N, 4.0, height, row));
        let mut tree = Tree::new(tall().as_widget());
        let _ = seen(tall(), &mut tree, &[-5_000.0]);
        let before = states(&tree);
        assert!(before.len() > 20, "{}", before.len());
        tree.diff(tall().as_widget());
        let _ = seen(tall(), &mut tree, &[]);
        assert_eq!(lost(&before, &tree), 0);
        // Two rows on: at the most three go out at the top.
        let _ = seen(tall(), &mut tree, &[-40.0]);
        assert!(lost(&before, &tree) <= 3);
    }

    /// A row that scrolled into view, with no new view of the window, is as good as one in a
    /// column: it takes presses, shapes the pointer and shows its tooltip.
    #[test]
    fn a_row_answers_the_mouse_as_in_a_column() {
        fn line<'a>(i: usize) -> Element<'a, usize> {
            // Some take no press.
            let on = (!i.is_multiple_of(3)).then_some(i);
            let press = button(text(format!("row {i}")).size(9)).padding(0);
            let press = press.width(150).height(height(i)).on_press_maybe(on);
            tooltip(press, "more", tooltip::Position::Bottom).into()
        }
        let answers = |mut el: Element<'_, usize>| {
            let r = crate::view::testing::renderer();
            let window = Rectangle::with_size(VIEW);
            let mut tree = Tree::new(el.as_widget());
            let limits = layout::Limits::new(Size::ZERO, VIEW);
            let node = el.as_widget_mut().layout(&mut tree, &r, &limits);
            let left = mouse::Button::Left;
            let mut said = Vec::new();
            for y in [-10.0, -20_000.0, -1e6, 5_000.0] {
                let delta = mouse::ScrollDelta::Pixels { x: 0.0, y };
                for step in 0..16 {
                    let position = Point::new(60.0, step as f32 * 19.0);
                    let cursor = mouse::Cursor::Available(position);
                    let wheel = Event::Mouse(mouse::Event::WheelScrolled { delta });
                    let events = [
                        Event::Mouse(mouse::Event::CursorMoved { position }),
                        Event::Window(window::Event::RedrawRequested(iced::time::Instant::now())),
                        Event::Mouse(mouse::Event::ButtonPressed(left)),
                        Event::Mouse(mouse::Event::ButtonReleased(left)),
                    ];
                    let mut messages = Vec::new();
                    for event in (step == 0).then_some(wheel).iter().chain(&events) {
                        el.as_widget_mut().update(
                            &mut tree,
                            event,
                            Layout::new(&node),
                            cursor,
                            &r,
                            &mut iced::advanced::clipboard::Null,
                            &mut Shell::new(&mut messages),
                            &window,
                        );
                    }
                    let at = Layout::new(&node);
                    let shape = el
                        .as_widget()
                        .mouse_interaction(&tree, at, cursor, &window, &r);
                    let tip = el
                        .as_widget_mut()
                        .overlay(&mut tree, at, &r, &window, Vector::ZERO);
                    said.push((messages, shape, tip.is_some()));
                }
            }
            said
        };
        let tall = answers(in_scrollable(rows(0, N, 4.0, height, line)));
        let all = column((0..N).map(line)).spacing(4);
        assert_eq!(tall, answers(in_scrollable(all.into())));
        let pressed: Vec<usize> = tall.iter().flat_map(|(m, ..)| m).copied().collect();
        assert!(pressed.iter().any(|&i| i < 20) && pressed.contains(&(N - 2)));
        assert!(tall.iter().any(|s| s.1 == mouse::Interaction::Pointer));
        assert!(tall.iter().any(|s| s.2) && tall.iter().any(|s| !s.2));
    }

    /// Rows that come in view after another window's view was built ask for their icons as the
    /// view they are in: its window is drawn once they are read, and at its scale.
    #[test]
    fn rows_made_later_are_of_their_own_view() {
        let [own, other] = [(); 2].map(|()| window::Id::unique());
        let of = std::cell::RefCell::new(Vec::new());
        fileicons::view_at(own, Some(2.0));
        let el = in_scrollable(rows(0, N, 4.0, height, |i| {
            of.borrow_mut().push(fileicons::viewed());
            fileicons::wait();
            row(i)
        }));
        fileicons::view_at(other, Some(1.0));
        let mut tree = Tree::new(el.as_widget());
        let _ = seen(el, &mut tree, &[-5_000.0]);
        let of = of.into_inner();
        assert!(of.len() > 20 && of.iter().all(|v| *v == Viewed(Some(own), Some(2.0))));
        assert_eq!(fileicons::waited(), [own]);
        assert_eq!(fileicons::viewed(), Viewed(Some(other), Some(1.0)));
    }

    /// A list that got shorter than where it was scrolled to, and an empty one.
    #[test]
    fn fewer_rows_than_were_in_view() {
        let mut tree = Tree::new(in_scrollable(rows(0, N, 4.0, height, row)).as_widget());
        let _ = seen(
            in_scrollable(rows(0, N, 4.0, height, row)),
            &mut tree,
            &[-1e6],
        );
        // Of the same file, and of one that was saved with nothing to show.
        for (what, n) in [(0, 3), (0, 0), (0, 40), (1, 0), (2, 40)] {
            let shown = seen(
                in_scrollable(rows(what, n, 4.0, height, row)),
                &mut tree,
                &[],
            );
            assert_eq!(shown.is_empty(), n == 0, "{n}: {shown:?}");
        }
    }

    /// Text that wraps, a word to three lines of them.
    fn wrapped<'a>(i: usize) -> Element<'a, ()> {
        let words = format!("block {i}") + &" and more".repeat(i * 7 % 11);
        container(text(words).size(12)).padding([3, 0]).into()
    }

    /// Blocks whose height is not known beforehand are where a column has them too, as far as
    /// they were scrolled to, and are laid out once.
    #[test]
    fn blocks_are_where_a_column_has_them() {
        let made = std::cell::Cell::new(0);
        let tall = || {
            in_scrollable(blocks(0, N, |i| {
                made.set(made.get() + 1);
                wrapped(i)
            }))
        };
        let all = || in_scrollable(column((0..N).map(wrapped)).into());
        let mut trees = [&tall(), &all()].map(|el| Tree::new(el.as_widget()));
        for (wheel, most) in [
            (&[][..], 90),
            (&[-40.0, -3.0, -500.0], 160),
            // A jump lays out all on the way there, and what is in view does not move then, nor
            // on the way back.
            (&[-20_000.0], 1_200),
            (&[333.0, 900.0, 7.0], 200),
            (&[40_000.0, -20_000.0], 200),
        ] {
            made.set(0);
            for (tree, el) in trees.iter_mut().zip([&tall(), &all()]) {
                tree.diff(el.as_widget());
            }
            let shown = seen(tall(), &mut trees[0], wheel);
            assert_eq!(shown, seen(all(), &mut trees[1], wheel), "{wheel:?}");
            assert!(shown.len() > 5, "{wheel:?}: {}", shown.len());
            assert!(made.get() < most, "{wheel:?}: {} made", made.get());
        }
    }

    /// How far down the last blocks are is a guess until they were in view, and then it is not.
    #[test]
    fn the_end_of_blocks_is_found() {
        let tall = || in_scrollable(blocks(0, N, wrapped));
        let all = || in_scrollable(column((0..N).map(wrapped)).into());
        let mut trees = [&tall(), &all()].map(|el| Tree::new(el.as_widget()));
        let last = seen(all(), &mut trees[1], &[-1e6]);
        assert_eq!(seen(tall(), &mut trees[0], &[-1e6, -1e6]), last);
        // And stays, whatever the next view of the window is made for.
        assert_eq!(seen(tall(), &mut trees[0], &[]), last);
        assert_eq!(seen(tall(), &mut trees[0], &[5e6, -1e6]), last);
    }

    /// As a file is read further, what was in view stays there, and only the new blocks and the
    /// last of the old are laid out, as they come into view.
    #[test]
    fn more_blocks_move_nothing() {
        let made = std::cell::RefCell::new(Vec::new());
        let read = |n: usize| {
            let made = &made;
            in_scrollable(blocks(0, n, move |i| {
                made.borrow_mut().push(i);
                wrapped(i)
            }))
        };
        let mut tree = Tree::new(read(400).as_widget());
        let before = seen(read(400), &mut tree, &[-1e6, -1e6]);
        assert!(before.last().unwrap().0.starts_with("block 399"));
        made.borrow_mut().clear();
        let after = seen(read(N), &mut tree, &[]);
        assert_eq!(after[..before.len()], before);
        assert!(made.borrow().iter().all(|i| *i > 360), "{made:?}");
        // Another file, or the same one changed: all it takes is laid out again.
        let other = in_scrollable(blocks(1, 40, |i| {
            made.borrow_mut().push(i);
            wrapped(i)
        }));
        let _ = seen(other, &mut tree, &[1e6]);
        assert!(made.borrow().contains(&0));
    }

    /// A row in view hears what the window does.
    #[test]
    fn a_block_can_be_pressed() {
        let press = |i| {
            let press = iced::widget::mouse_area(text(format!("press {i}")).size(12));
            press.on_press(i).into()
        };
        let mut el: Element<'_, usize> = blocks(0, N, press);
        let mut tree = Tree::new(el.as_widget());
        let r = crate::view::testing::renderer();
        let limits = layout::Limits::new(Size::ZERO, VIEW);
        let node = el.as_widget_mut().layout(&mut tree, &r, &limits);
        let mut messages = Vec::new();
        el.as_widget_mut().update(
            &mut tree,
            &Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)),
            Layout::new(&node),
            mouse::Cursor::Available(Point::new(5.0, 40.0)),
            &r,
            &mut iced::advanced::clipboard::Null,
            &mut Shell::new(&mut messages),
            &Rectangle::with_size(VIEW),
        );
        assert_eq!(messages, [2]);
    }

    /// It draws the rows it made where they are, and nothing else.
    #[test]
    fn it_draws_as_a_column_does() {
        let paint = |mut el: Element<'_, ()>| {
            use iced::advanced::renderer::Headless;
            let mut r = crate::view::testing::renderer();
            let mut tree = Tree::new(el.as_widget());
            let node =
                el.as_widget_mut()
                    .layout(&mut tree, &r, &layout::Limits::new(Size::ZERO, VIEW));
            el.as_widget().draw(
                &tree,
                &mut r,
                &Theme::Light,
                &renderer::Style::default(),
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &Rectangle::with_size(VIEW),
            );
            r.screenshot(Size::new(200, 300), 1.0, Color::WHITE)
        };
        let tall = paint(in_scrollable(rows(0, 50, 4.0, height, row)));
        let all = paint(in_scrollable(column((0..50).map(row)).spacing(4).into()));
        assert!(tall.iter().any(|&b| b < 128));
        assert_eq!(tall, all);
    }
}
