//! A wrapper that says where in it the left button went down, how far the pointer has gone from
//! there while it is down, and that it came up: every drag in the window but those inside a
//! preview starts here.
//!
//! iced's `mouse_area` says that it was pressed but not where, so the results' scrollbar
//! used to follow every pointer move over its lane (one message, one view and one frame
//! each) only to know where a press would land. This publishes the point, in its own
//! coordinates, with the press itself, and leaves every other event to what it wraps.
//!
//! Where the pointer goes from there (`on_drag`) is said once a frame, as the frame is about to
//! be drawn, wherever in the window or outside it the pointer is: a mouse that says where it is
//! a thousand times a second still costs one view a frame, and the frame shows the last place.
//!
//! A drag it starts it also ends: the button's release, wherever it comes up, is published
//! as `on_release`. The shell's drag subscriptions cannot be relied on for that alone. iced
//! runs a whole batch of events through the widgets and the subscriptions before `update`
//! sees the first message, so when a press and its release come in one batch (a touchpad's
//! tap, a click while the app is busy, a synthetic click) the subscription that the press
//! turns on does not exist yet when the release goes by, and the drag would never end. A
//! widget sees every event of its window, inside its bounds or not, in the same batch.
//!
//! A window that loses the focus loses the press with it, unsaid: its release may never come
//! (`App::let_drags_go`, which gives up what the press moved).
//!
//! What it wraps may take presses of its own, as a column's title does, which a click sorts by:
//! then the press is a drag only once the pointer has gone some way (`after`).

use iced::advanced::renderer::{Quad, Renderer as _};
use iced::advanced::widget::{tree, Tree, Widget};
use iced::advanced::{renderer, Clipboard, Layout, Shell};
use iced::{mouse, touch, window, Color, Element, Event, Point, Rectangle, Size, Vector};

use crate::wrap::forward;

/// `content`, with each left press (or finger) over it published as `on_press(point)`, the
/// point measured from its top left corner.
pub fn pressed_at<'a, Message, F: Fn(Point) -> Message>(
    content: impl Into<Element<'a, Message>>,
    on_press: F,
) -> PressedAt<'a, Message, F> {
    PressedAt {
        content: content.into(),
        on_press,
        on_drag: None,
        on_release: None,
        slack: None,
        edge: None,
        held: None,
    }
}

/// What a press moves, for the pointer's shape and the line that shows it.
#[derive(Debug, Clone, Copy)]
enum Edge {
    /// The content's bottom edge, on so much of it from its left end.
    Bottom(Size),
    /// An upright line down the middle of the content.
    Upright,
}

pub struct PressedAt<'a, Message, F> {
    content: Element<'a, Message>,
    on_press: F,
    on_drag: Option<fn(Vector) -> Message>,
    on_release: Option<Message>,
    slack: Option<Vector>,
    edge: Option<(Edge, Color)>,
    held: Option<mouse::Interaction>,
}

impl<Message, F> PressedAt<'_, Message, F> {
    /// Publish `message` when the button (or finger) that pressed here comes up, anywhere.
    pub fn on_release(mut self, message: Message) -> Self {
        self.on_release = Some(message);
        self
    }

    /// Publish how far the pointer is from where it was pressed, once for each frame it moved
    /// in, and once more before the release where it moved since.
    pub fn on_drag(mut self, message: fn(Vector) -> Message) -> Self {
        self.on_drag = Some(message);
        self
    }

    /// A press is the content's own until the pointer has gone this far from it, to a side or up
    /// or down: only then is it published, and the content loses it. By the mouse alone: a
    /// finger here taps, or scrolls what is under it.
    pub fn after(mut self, slack: Vector) -> Self {
        self.slack = Some(slack);
        self
    }

    /// Only a press on this much of the content's bottom edge, from its left end, counts. The
    /// pointer over it says that the edge moves up and down, and a line of `color` shows there.
    pub fn bottom_edge(mut self, size: Size, color: Color) -> Self {
        self.edge = Some((Edge::Bottom(size), color));
        self
    }

    /// The pointer over the content says that it moves to the sides, and a line of `color` shows
    /// down its middle.
    pub fn upright(mut self, color: Color) -> Self {
        self.edge = Some((Edge::Upright, color));
        self
    }

    /// The window has hold of this: the pointer has this shape wherever it goes.
    pub fn held(mut self, shape: Option<mouse::Interaction>) -> Self {
        self.held = shape;
        self
    }

    /// Where in `bounds` a press counts.
    fn catches(&self, bounds: Rectangle) -> Rectangle {
        match self.edge {
            Some((Edge::Bottom(size), _)) => Rectangle {
                x: bounds.x,
                y: bounds.y + bounds.height - size.height,
                ..Rectangle::with_size(size)
            },
            _ => bounds,
        }
    }

    fn over_edge(&self, bounds: Rectangle, cursor: mouse::Cursor) -> bool {
        self.edge.is_some() && cursor.is_over(self.catches(bounds))
    }
}

/// A press here that is still down.
#[derive(Debug, Clone, Copy)]
struct Press {
    /// Where it was, in the window and in the widget.
    from: Point,
    at: Point,
    /// Whether it was published.
    begun: bool,
    /// Where the pointer went since that was last said.
    to: Option<Point>,
}

#[derive(Default)]
struct State {
    press: Option<Press>,
    /// Whether the pointer was over the edge as the last frame was drawn.
    over_edge: bool,
}

impl<Message: Clone, F: Fn(Point) -> Message> Widget<Message, iced::Theme, iced::Renderer>
    for PressedAt<'_, Message, F>
{
    crate::wrap::passes!(children, size, layout, operate, overlay);

    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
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
        // The content sees every event first, the press too. What this wraps (a
        // `mouse_area` with only `on_enter` and `on_exit`, or only an `interaction`) takes no
        // press, so it neither captures it nor publishes a second message for it; seeing it
        // lets its hover catch up, so a first click with no move before it still says the
        // pointer came over (`BarOver`). Content that does take the press keeps it: no drag
        // starts under a button, or only where the press goes far enough (`after`). A button
        // let go with no pointer over it was not clicked.
        let press = tree.state.downcast_ref::<State>().press;
        let lost = self.slack.is_some() && press.is_some_and(|p| p.begun);
        let inner = if lost {
            mouse::Cursor::Unavailable
        } else {
            cursor
        };
        forward!(self, tree, event, layout, inner, renderer, clipboard, shell, viewport);
        if let Event::Window(window::Event::Unfocused) = event {
            if lost {
                // The content gets no click either, should the button come up after all.
                let gone = Event::Touch(touch::Event::FingerLost {
                    id: touch::Finger(0),
                    position: Point::ORIGIN,
                });
                forward!(self, tree, &gone, layout, inner, renderer, clipboard, shell, viewport);
            }
            tree.state.downcast_mut::<State>().press = None;
            return;
        }
        let state = tree.state.downcast_mut::<State>();
        let over_edge = self.over_edge(layout.bounds(), cursor);
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
            | Event::Touch(touch::Event::FingerPressed { .. }) => {
                let finger = matches!(event, Event::Touch(_));
                let taken = match self.slack {
                    Some(_) => finger,
                    None => shell.is_event_captured(),
                };
                let from = cursor.position_over(self.catches(layout.bounds()));
                state.press = from.filter(|_| !taken).map(|from| Press {
                    from,
                    at: from - (layout.position() - Point::ORIGIN),
                    begun: self.slack.is_none(),
                    to: None,
                });
                if let Some(p) = state.press.filter(|p| p.begun) {
                    shell.publish((self.on_press)(p.at));
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { position }) => {
                if let (Some(p), Some(_)) = (&mut state.press, self.on_drag) {
                    let by = *position - p.from;
                    let far = |s: Vector| by.x.abs() >= s.x || by.y.abs() >= s.y;
                    if !p.begun && self.slack.is_some_and(far) {
                        p.begun = true;
                        shell.publish((self.on_press)(p.at));
                    }
                    if p.begun {
                        p.to = Some(*position);
                        shell.request_redraw();
                    }
                }
            }
            Event::Window(window::Event::RedrawRequested(_)) => {
                state.over_edge = over_edge;
                self.say_moved(state, shell);
            }
            // Wherever it comes up, and left for everything else to see too.
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
            | Event::Touch(touch::Event::FingerLifted { .. } | touch::Event::FingerLost { .. }) => {
                self.say_moved(state, shell);
                if let Some(message) = &self.on_release {
                    if state.press.is_some_and(|p| p.begun) {
                        shell.publish(message.clone());
                    }
                }
                state.press = None;
            }
            _ => {}
        }
        if over_edge != state.over_edge {
            shell.request_redraw();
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
        if let Some(shape) = self.held {
            return shape;
        }
        if self.over_edge(layout.bounds(), cursor) {
            return match self.edge {
                Some((Edge::Upright, _)) => mouse::Interaction::ResizingHorizontally,
                _ => mouse::Interaction::ResizingVertically,
            };
        }
        let content = self.content.as_widget();
        content.mouse_interaction(&tree.children[0], layout, cursor, viewport, renderer)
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
        let content = self.content.as_widget();
        let within = &tree.children[0];
        content.draw(within, renderer, theme, style, layout, cursor, viewport);
        let Some((edge, color)) = self.edge else {
            return;
        };
        if self.held.is_none() && !self.over_edge(layout.bounds(), cursor) {
            return;
        }
        let zone = self.catches(layout.bounds());
        let (bounds, round) = match edge {
            Edge::Bottom(_) => {
                let line = Rectangle {
                    x: zone.x + LINE_IN,
                    y: zone.y + zone.height - LINE,
                    width: zone.width - LINE_IN,
                    height: LINE,
                };
                (line, LINE / 2.0)
            }
            Edge::Upright => {
                let line = Rectangle {
                    x: zone.x + (zone.width / 2.0).floor(),
                    width: LINE,
                    ..zone
                };
                (line, 0.0)
            }
        };
        let quad = Quad {
            bounds,
            border: iced::border::rounded(round),
            ..Quad::default()
        };
        // A layer of its own: what lies under it may have some. A row may end past the list.
        if let Some(clip) = bounds.intersection(viewport) {
            renderer.with_layer(clip, |renderer| renderer.fill_quad(quad, color));
        }
    }
}

/// How thick the line is that shows an edge which can be dragged.
pub const LINE: f32 = 2.0;
/// How far in it starts along a bottom edge, clear of a row's round corner.
const LINE_IN: f32 = 8.0;

impl<Message, F> PressedAt<'_, Message, F> {
    /// Publish where the pointer went since it was last said, if it did.
    fn say_moved(&self, state: &mut State, shell: &mut Shell<'_, Message>) {
        let Some(p) = &mut state.press else {
            return;
        };
        if let (Some(to), Some(on_drag)) = (p.to.take(), self.on_drag) {
            shell.publish(on_drag(to - p.from));
        }
    }
}

impl<'a, Message: Clone + 'a, F: Fn(Point) -> Message + 'a> From<PressedAt<'a, Message, F>>
    for Element<'a, Message>
{
    fn from(widget: PressedAt<'a, Message, F>) -> Self {
        Element::new(widget)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::advanced::layout::Limits;
    use iced::widget::{button, Space};

    #[derive(Debug, Clone, PartialEq)]
    enum Got {
        Press(Point),
        Drag(Vector),
        Release,
        Over(bool),
        Click,
        RightClick,
    }

    /// Run each event, with the cursor at its point, through a 100x200 `pressed_at` placed at
    /// the window's top left, over a `mouse_area` that says when the pointer comes over it,
    /// and say what came out.
    fn run(events: &[(Event, Point)]) -> Vec<Got> {
        let area = iced::widget::mouse_area(Space::new().width(100).height(200))
            .on_enter(Got::Over(true))
            .on_exit(Got::Over(false));
        run_in(
            pressed_at(area, Got::Press).on_release(Got::Release).into(),
            events,
        )
    }

    /// The same through `el`.
    fn run_in(mut el: Element<'_, Got>, events: &[(Event, Point)]) -> Vec<Got> {
        let r = crate::view::testing::renderer();
        let mut tree = Tree::new(el.as_widget());
        let node = el.as_widget_mut().layout(
            &mut tree,
            &r,
            &Limits::new(Size::ZERO, Size::new(400.0, 300.0)),
        );
        let view = Rectangle::new(Point::ORIGIN, Size::new(400.0, 300.0));
        let mut got = Vec::new();
        for (e, at) in events {
            let mut shell = Shell::new(&mut got);
            el.as_widget_mut().update(
                &mut tree,
                e,
                Layout::new(&node),
                mouse::Cursor::Available(*at),
                &r,
                &mut iced::advanced::clipboard::Null,
                &mut shell,
                &view,
            );
        }
        got
    }

    fn press() -> Event {
        Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
    }

    fn release() -> Event {
        Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
    }

    #[test]
    fn a_press_inside_is_published_where_it_landed() {
        let at = Point::new(30.0, 120.0);
        let got = run(&[(press(), at)]);
        // The content saw the press first: with no move before it, the pointer came over.
        assert_eq!(got, vec![Got::Over(true), Got::Press(at)]);
    }

    #[test]
    fn a_release_outside_ends_the_press_and_only_once() {
        let inside = Point::new(30.0, 120.0);
        let outside = Point::new(350.0, 280.0);
        let got = run(&[
            (press(), inside),
            (release(), outside),
            (release(), outside),
        ]);
        assert_eq!(
            got,
            vec![
                Got::Over(true),
                Got::Press(inside),
                Got::Over(false),
                Got::Release
            ]
        );
    }

    #[test]
    fn a_release_with_no_press_here_says_nothing() {
        let got = run(&[
            (press(), Point::new(350.0, 280.0)),
            (release(), Point::new(30.0, 120.0)),
        ]);
        assert_eq!(got, vec![Got::Over(true)], "only the pointer coming over");
    }

    /// A button 100 wide and 28 high whose press is a drag once it has gone 6 px to a side.
    fn title() -> PressedAt<'static, Got, fn(Point) -> Got> {
        let content = button(Space::new().width(100).height(28)).padding(0);
        pressed_at(content.on_press(Got::Click), Got::Press as fn(Point) -> Got)
            .on_drag(Got::Drag)
            .on_release(Got::Release)
            .after(Vector::new(6.0, f32::INFINITY))
    }

    fn moved(x: f32, y: f32) -> (Event, Point) {
        let position = Point::new(x, y);
        (
            Event::Mouse(mouse::Event::CursorMoved { position }),
            position,
        )
    }

    fn frame(at: Point) -> (Event, Point) {
        let now = iced::time::Instant::now();
        (Event::Window(window::Event::RedrawRequested(now)), at)
    }

    #[test]
    fn a_press_that_goes_far_enough_is_a_drag_and_no_click() {
        let at = Point::new(30.0, 9.0);
        // Up and down does not count, nor a little to the side.
        for (x, y) in [(35.0, 9.0), (25.0, 27.0), (30.0, 1.0)] {
            let up = Point::new(x, y);
            let got = run_in(
                title().into(),
                &[(press(), at), moved(x, y), frame(up), (release(), up)],
            );
            assert_eq!(got, [Got::Click], "to {up:?}");
        }
        for x in [37.0, 23.0] {
            let up = Point::new(x, 9.0);
            let by = Vector::new(x - 30.0, 0.0);
            let got = run_in(
                title().into(),
                &[(press(), at), moved(x, 9.0), (release(), up)],
            );
            assert_eq!(got, [Got::Press(at), Got::Drag(by), Got::Release]);
        }
        // Back where it began it is a drag still, and the next click a click.
        let got = run_in(
            title().into(),
            &[
                (press(), at),
                moved(60.0, 9.0),
                frame(at),
                moved(30.0, 9.0),
                (release(), at),
                (press(), at),
                (release(), at),
            ],
        );
        let drag = |x| Got::Drag(Vector::new(x, 0.0));
        assert_eq!(
            got,
            [
                Got::Press(at),
                drag(30.0),
                drag(0.0),
                Got::Release,
                Got::Click
            ]
        );
    }

    #[test]
    fn a_drag_says_where_it_is_once_a_frame_wherever_that_is() {
        let at = Point::new(30.0, 9.0);
        let mut events = vec![(press(), at)];
        for i in 0..50 {
            events.push(moved(30.0 + i as f32 * 20.0, -400.0));
        }
        // The pointer has left the window: iced knows no place for it any more.
        events.push(frame(Point::new(-1.0, -1.0)));
        // One where it did not move.
        events.push(frame(at));
        events.push((release(), Point::new(-1.0, -1.0)));
        let got = run_in(title().into(), &events);
        assert_eq!(
            got,
            [
                Got::Press(at),
                Got::Drag(Vector::new(980.0, -409.0)),
                Got::Release
            ]
        );
    }

    /// The system took the mouse with the focus, and never says that the button came up; or it
    /// left it, and does.
    #[test]
    fn a_window_that_loses_the_focus_loses_the_press() {
        let at = Point::new(30.0, 9.0);
        let unfocused = (Event::Window(window::Event::Unfocused), at);
        let begun = [(press(), at), moved(60.0, 9.0), frame(at)];
        let drag = [Got::Press(at), Got::Drag(Vector::new(30.0, 0.0))];
        let after = |rest: &[(Event, Point)]| {
            let events = begun.iter().chain([&unfocused]).chain(rest).cloned();
            run_in(title().into(), &events.collect::<Vec<_>>())
        };
        assert_eq!(after(&[moved(90.0, 9.0), frame(at)]), drag);
        assert_eq!(
            after(&[moved(30.0, 9.0), (release(), at)]),
            drag,
            "no click"
        );
        let click = after(&[(press(), at), (release(), at)]);
        assert_eq!(click, [&drag[..], &[Got::Click]].concat());
    }

    /// A finger's tap on a title is a click however far it strays: it scrolls, and drags nothing.
    #[test]
    fn a_finger_starts_no_drag_that_waits_for_a_move() {
        let at = Point::new(30.0, 9.0);
        let id = touch::Finger(1);
        let position = at;
        let down = Event::Touch(touch::Event::FingerPressed { id, position });
        let up = Event::Touch(touch::Event::FingerLifted { id, position });
        let got = run_in(title().into(), &[(down, at), moved(60.0, 9.0), (up, at)]);
        assert_eq!(got, [Got::Click]);
    }

    /// Only the bottom edge drags, and only by the left button; all else is the row's.
    #[test]
    fn an_edge_leaves_the_rest_to_what_it_belongs_to() {
        let row = || {
            let edge = title()
                .after(Vector::new(f32::INFINITY, 3.0))
                .bottom_edge(Size::new(30.0, 5.0), Color::BLACK);
            Element::from(iced::widget::mouse_area(edge).on_right_press(Got::RightClick))
        };
        let go = |x: f32, y: f32, dy: f32| {
            let (at, up) = (Point::new(x, y), Point::new(x, y + dy));
            run_in(row(), &[(press(), at), moved(up.x, up.y), (release(), up)])
        };
        for (x, y) in [(0.0, 23.5), (29.5, 27.5)] {
            let dragged = [
                Got::Press(Point::new(x, y)),
                Got::Drag(Vector::new(0.0, 40.0)),
                Got::Release,
            ];
            assert_eq!(go(x, y, 40.0), dragged);
            assert_eq!(go(x, y, -2.0), [Got::Click]);
        }
        for (x, y) in [(10.0, 22.5), (30.5, 26.0)] {
            assert_eq!(go(x, y, -4.0), [Got::Click]);
            assert_eq!(go(x, y, 40.0), []);
        }
        let right = Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right));
        let at = Point::new(10.0, 26.0);
        assert_eq!(run_in(row(), &[(right, at)]), [Got::RightClick]);
    }
}
