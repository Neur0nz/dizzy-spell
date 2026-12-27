//! What a finger does that a mouse does differently, for the widgets that need it.
//!
//! - [`drag_scroll`]: a finger dragged over the results list scrolls it, and let go while
//!   moving, the list glides on and slows to a stop. The list scrolls by its own model
//!   (`appcore::results`), which only a wheel moved, so a phone could not scroll it at all.
//! - [`pan`]: the same for anything else that a wheel scrolls (a menu's lines, the first view, a
//!   preview): the finger's moves come to it as the wheel's.
//! - [`pull`] and [`pan_sheet`]: the top of a bottom sheet and its list, which leave a finger
//!   that goes down to the sheet (`bottom_sheet`).
//! - [`text_field`]: a tap on a text field brings up the soft keyboard. The window no longer
//!   raises it whenever a field takes focus (vendor/README.md, winit), so each field a person
//!   types in asks for it when tapped.

use iced::advanced::widget::{tree, Tree, Widget};
use iced::advanced::{Clipboard, Layout, Shell};
use iced::time::Instant;
use iced::{keyboard, mouse, touch, window, Element, Event, Point, Rectangle};
use std::sync::LazyLock;

use crate::wrap::forward;

use appcore::touch::{Drag, Moved, SLOP};

/// `content` (the results list), scrolled by a dragged finger: `on_scroll(dy)` for each move
/// of `dy` logical pixels, down positive, as a touchpad's pixels come. `more` says whether there
/// is more of it over the top and under the bottom: a glide ends where there is not, or the next
/// tap, taken for the one that stops it, would do nothing.
pub fn drag_scroll<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    on_scroll: fn(f32) -> Message,
    more: [bool; 2],
) -> Element<'a, Message> {
    Element::new(Wrap {
        content: content.into(),
        kind: Kind::Drag(on_scroll, more),
    })
}

/// `content` (the top of a sheet), whose finger is the sheet's once it goes down and is no tap: a
/// text field in it would take its moves for a selection.
pub fn pull<'a, Message: 'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    Element::new(Pull {
        content: content.into(),
    })
}

struct Pull<'a, Message> {
    content: Element<'a, Message>,
}

/// The finger on a sheet's top, and where it went down.
#[derive(Default)]
struct Pulling(Option<(u64, Point)>);

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for Pull<'_, Message> {
    crate::wrap::passes!(
        children,
        size,
        layout,
        operate,
        mouse_interaction,
        draw,
        overlay
    );

    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Pulling>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Pulling::default())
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
        let held = &mut tree.state.downcast_mut::<Pulling>().0;
        match event {
            Event::Touch(touch::Event::FingerPressed { id, position })
                if cursor.is_over(layout.bounds()) =>
            {
                *held = Some((id.0, *position));
            }
            Event::Touch(touch::Event::FingerMoved { id, position }) => {
                if held.is_some_and(|(at, from)| {
                    let way = *position - from;
                    at == id.0 && way.y > SLOP && way.y >= way.x.abs()
                }) {
                    return;
                }
            }
            Event::Touch(
                touch::Event::FingerLifted { id, .. } | touch::Event::FingerLost { id, .. },
            ) if held.is_some_and(|(at, _)| at == id.0) => *held = None,
            _ => {}
        }
        forward!(self, tree, event, layout, cursor, renderer, clipboard, shell, viewport);
    }
}

/// `content` (Iced's text field), which brings up the soft keyboard when a finger taps it,
/// and does not type a shortcut's character: Iced's types the comma of Ctrl+comma. Its caret
/// stands still: Iced's blinks, and each blink draws the whole window again.
pub fn text_field<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    // Before the field is, so before it is given the focus.
    LazyLock::force(&BEFORE);
    Element::new(Wrap {
        content: content.into(),
        kind: Kind::Field,
    })
}

/// A moment before any text field got the focus or a key. Iced's caret shows for the first half
/// second after the last of these, and by this clock that is always.
static BEFORE: LazyLock<Instant> = LazyLock::new(Instant::now);

struct Wrap<'a, Message> {
    content: Element<'a, Message>,
    kind: Kind<Message>,
}

enum Kind<Message> {
    Drag(fn(f32) -> Message, [bool; 2]),
    Field,
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for Wrap<'_, Message> {
    crate::wrap::passes!(
        children,
        size,
        layout,
        operate,
        mouse_interaction,
        draw,
        overlay
    );

    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Drag>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Drag::default())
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
        let (on_scroll, [above, below]) = match self.kind {
            Kind::Field => {
                // The cursor, not the event's position: inside a scrollable (Settings) the
                // layout is in the content's coordinates, and only the cursor is moved by
                // the scroll offset.
                if let Event::Touch(touch::Event::FingerPressed { .. }) = event {
                    if cursor.is_over(layout.bounds()) {
                        crate::system::show_keyboard();
                    }
                }
                if let Event::Window(window::Event::RedrawRequested(_)) = event {
                    let asked = shell.redraw_request();
                    let still = Event::Window(window::Event::RedrawRequested(*BEFORE));
                    forward!(
                        self, tree, &still, layout, cursor, renderer, clipboard, shell, viewport
                    );
                    // The one frame Iced's field asks for in a frame is its next blink.
                    return Shell::replace_redraw_request(shell, asked);
                }
                let mut pressed = event.clone();
                if let Event::Keyboard(keyboard::Event::KeyPressed {
                    text, modifiers, ..
                }) = &mut pressed
                {
                    if !crate::types(*modifiers) {
                        *text = None;
                    }
                }
                return forward!(
                    self, tree, &pressed, layout, cursor, renderer, clipboard, shell, viewport
                );
            }
            Kind::Drag(on_scroll, more) => (on_scroll, more),
        };
        let now = Instant::now();
        let drag = tree.state.downcast_mut::<Drag>();
        match event {
            Event::Touch(touch::Event::FingerPressed { id, position })
                // Not where a menu lies over it: there the cursor is off it.
                if cursor.is_over(layout.bounds()) =>
            {
                if drag.down(id.0, position.y, now) {
                    // It stopped a glide: the row under the finger is not pressed.
                    shell.capture_event();
                    return;
                }
            }
            Event::Touch(touch::Event::FingerMoved { id, position }) => {
                match drag.moved(id.0, position.y, now) {
                    Moved::Pass => {}
                    Moved::Began(dy) => {
                        // The finger is the list's now: a row it pressed is not tapped.
                        let lost = Event::Touch(touch::Event::FingerLost {
                            id: *id,
                            position: *position,
                        });
                        forward!(
                            self, tree, &lost, layout, cursor, renderer, clipboard, shell, viewport
                        );
                        shell.publish(on_scroll(dy));
                        shell.capture_event();
                        return;
                    }
                    Moved::By(dy) => {
                        if dy != 0.0 {
                            shell.publish(on_scroll(dy));
                        }
                        shell.capture_event();
                        return;
                    }
                }
            }
            Event::Touch(
                touch::Event::FingerLifted { id, .. } | touch::Event::FingerLost { id, .. },
            ) => {
                if drag.up(id.0, now) {
                    if drag.gliding() {
                        shell.request_redraw();
                    }
                    shell.capture_event();
                    return;
                }
            }
            Event::Window(window::Event::RedrawRequested(at)) => {
                if let Some(dy) = drag.frame(*at) {
                    if dy > 0.0 && !above || dy < 0.0 && !below {
                        drag.stop();
                    } else if dy != 0.0 {
                        shell.publish(on_scroll(dy));
                    }
                    if drag.gliding() {
                        shell.request_redraw();
                    }
                }
            }
            _ => {}
        }
        forward!(self, tree, event, layout, cursor, renderer, clipboard, shell, viewport);
    }
}

/// `content`, a scrollable or anything else that takes the wheel, moved by a dragged finger, up
/// and down or sideways, whichever way the finger first goes. Let go while moving, it glides on.
///
/// Iced's scrollable follows a finger only where nothing in it took the press, so a menu, all
/// buttons, stood still under one; and what draws its own lines (`lines`) knew no finger at all.
pub fn pan<'a, Message: 'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    Element::new(Pan {
        content: content.into(),
        in_sheet: false,
    })
}

/// [`pan`] for a list in a bottom sheet: where it is at its top, a finger going down is left to
/// the sheet, whether it began there or has just brought the list back to it.
pub fn pan_sheet<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    Element::new(Pan {
        content: content.into(),
        in_sheet: true,
    })
}

struct Pan<'a, Message> {
    content: Element<'a, Message>,
    in_sheet: bool,
}

/// The finger's way down and its way across, each followed until one of them is a drag.
#[derive(Default)]
struct Panning {
    down: Drag,
    across: Drag,
    /// Whether the drag, or the glide it left, goes across; none before the first.
    sideways: Option<bool>,
    /// Where the finger went down: the wheel's moves are for what is there.
    at: Point,
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for Pan<'_, Message> {
    crate::wrap::passes!(
        children,
        size,
        layout,
        operate,
        mouse_interaction,
        draw,
        overlay
    );

    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Panning>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Panning::default())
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
        let now = Instant::now();
        let s = tree.state.downcast_mut::<Panning>();
        // How far the content goes now, and whether the finger has just become a drag.
        let (by, began) = match event {
            Event::Touch(touch::Event::FingerPressed { id, position })
                // Not where a menu lies over it: there the cursor is off it. (Nor a second
                // finger, which is not followed.)
                if cursor.is_over(layout.bounds()) && !s.down.held() =>
            {
                (s.sideways, s.at) = (None, *position);
                let stopped = s.down.down(id.0, position.y, now);
                if s.across.down(id.0, position.x, now) || stopped {
                    // It stopped a glide: what is under the finger is not pressed.
                    shell.capture_event();
                    return;
                }
                (None, false)
            }
            Event::Touch(touch::Event::FingerMoved { id, position }) if s.down.follows(id.0) => {
                let down = s.down.moved(id.0, position.y, now);
                let across = s.across.moved(id.0, position.x, now);
                let began = s.sideways.is_none();
                if began {
                    s.sideways = match (down, across) {
                        // Within the slop: held back, as a scrollable would follow it.
                        (Moved::Pass, Moved::Pass) => return,
                        (Moved::Began(y), Moved::Began(x)) => Some(x.abs() > y.abs()),
                        (down, _) => Some(down == Moved::Pass),
                    };
                }
                (s.way(down, across), began)
            }
            Event::Touch(
                touch::Event::FingerLifted { id, .. } | touch::Event::FingerLost { id, .. },
            ) => {
                let (down, across) = (s.down.up(id.0, now), s.across.up(id.0, now));
                if down || across {
                    // It glides the way it was dragged, not also to the side it strayed to.
                    match s.sideways {
                        Some(true) => s.down.stop(),
                        _ => s.across.stop(),
                    }
                    if s.gliding() {
                        shell.request_redraw();
                    }
                    shell.capture_event();
                    return;
                }
                (None, false)
            }
            Event::Window(window::Event::RedrawRequested(at)) => {
                let across = s.across.frame(*at).map(|x| (x, 0.0));
                let by = s.down.frame(*at).map(|y| (0.0, y)).or(across);
                if s.gliding() {
                    shell.request_redraw();
                }
                (by, false)
            }
            _ => (None, false),
        };
        let at = s.at;
        let ours = matches!(event, Event::Touch(touch::Event::FingerMoved { id, .. }) if s.down.follows(id.0));
        if let (true, Event::Touch(touch::Event::FingerMoved { id, position })) = (began, event) {
            // The finger is the content's now: a button it pressed is not tapped.
            let lost = Event::Touch(touch::Event::FingerLost {
                id: *id,
                position: *position,
            });
            forward!(self, tree, &lost, layout, cursor, renderer, clipboard, shell, viewport);
        }
        if let Some((x, y)) = by.filter(|by| *by != (0.0, 0.0)) {
            // A page that the soft keyboard has made shorter since goes on under the finger.
            let b = layout.bounds();
            let at = Point::new(
                at.x.min(b.x + b.width - 1.0).max(b.x),
                at.y.min(b.y + b.height - 1.0).max(b.y),
            );
            let over = mouse::Cursor::Available(at);
            // Iced's scrollable keeps the wheel to itself for a while after it moved, at its end
            // too, and lets nothing in it have any: with the mouse gone it starts afresh, so that
            // a line of code in a page can go sideways right after the page went down.
            let gone = Event::Mouse(mouse::Event::CursorLeft);
            let away = mouse::Cursor::Unavailable;
            forward!(self, tree, &gone, layout, away, renderer, clipboard, shell, viewport);
            let wheel = Event::Mouse(mouse::Event::WheelScrolled {
                delta: mouse::ScrollDelta::Pixels { x, y },
            });
            // A shell of its own tells whether anything took the wheel.
            let mut sent = Vec::new();
            let mut own = Shell::new(&mut sent);
            forward!(self, tree, &wheel, layout, over, renderer, clipboard, &mut own, viewport);
            let moved = own.is_event_captured();
            if own.is_layout_invalid() {
                shell.invalidate_layout();
            }
            if own.are_widgets_invalid() {
                shell.invalidate_widgets();
            }
            shell.request_redraw_at(own.redraw_request());
            for message in sent {
                shell.publish(message);
            }
            if !moved {
                if self.in_sheet && ours && y > 0.0 {
                    return;
                }
                let s = tree.state.downcast_mut::<Panning>();
                // At its end the glide is over: the next tap is a tap, not one that stops it.
                s.down.stop();
                s.across.stop();
                // Nothing here goes sideways: the finger strayed, and may still go down.
                if began && s.sideways == Some(true) {
                    s.sideways = Some(false);
                }
            }
            shell.request_redraw();
        }
        if ours {
            shell.capture_event();
            return;
        }
        forward!(self, tree, event, layout, cursor, renderer, clipboard, shell, viewport);
    }
}

impl Panning {
    /// How far a drag's move goes: along the way it began, whatever it strays to the side.
    fn way(&self, down: Moved, across: Moved) -> Option<(f32, f32)> {
        let by = |m: Moved| match m {
            Moved::Pass => None,
            Moved::Began(d) | Moved::By(d) => Some(d),
        };
        match self.sideways? {
            true => by(across).map(|x| (x, 0.0)),
            false => by(down).map(|y| (0.0, y)),
        }
    }

    fn gliding(&self) -> bool {
        self.down.gliding() || self.across.gliding()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::advanced::{layout, InputMethod};
    use iced::touch::Finger;
    use iced::widget::Space;
    use iced::Size;

    #[derive(Debug, Clone, PartialEq)]
    enum M {
        Scroll(f32),
    }

    /// Feed `events` to a drag-scrolled 400×600 area and collect what it published, and
    /// whether each event was captured.
    fn run(events: &[Event]) -> (Vec<M>, Vec<bool>) {
        let renderer = crate::view::testing::renderer();
        let mut el: Element<'_, M> =
            drag_scroll(Space::new().width(400).height(600), M::Scroll, [true; 2]);
        let mut tree = Tree::new(el.as_widget());
        let limits = layout::Limits::new(Size::ZERO, Size::new(400.0, 600.0));
        let node = el.as_widget_mut().layout(&mut tree, &renderer, &limits);
        let mut out = Vec::new();
        let mut captured = Vec::new();
        for e in events {
            let mut messages = Vec::new();
            let mut shell = Shell::new(&mut messages);
            el.as_widget_mut().update(
                &mut tree,
                e,
                Layout::new(&node),
                cursor_of(e),
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut shell,
                &Rectangle::new(Point::ORIGIN, Size::new(400.0, 600.0)),
            );
            captured.push(shell.is_event_captured());
            out.extend(messages);
        }
        (out, captured)
    }

    fn finger(e: fn(Finger, Point) -> touch::Event, y: f32) -> Event {
        Event::Touch(e(Finger(1), Point::new(200.0, y)))
    }

    #[test]
    fn a_drag_scrolls_by_the_fingers_moves_and_a_tap_passes() {
        let down = |id, position| touch::Event::FingerPressed { id, position };
        let moved = |id, position| touch::Event::FingerMoved { id, position };
        let up = |id, position| touch::Event::FingerLifted { id, position };
        let (msgs, captured) = run(&[
            finger(down, 500.0),
            finger(moved, 495.0),
            finger(moved, 470.0),
            finger(moved, 440.0),
            finger(up, 440.0),
        ]);
        assert_eq!(msgs, vec![M::Scroll(-30.0), M::Scroll(-30.0)]);
        assert_eq!(captured, vec![false, false, true, true, true]);
        // A tap: nothing scrolls, nothing is taken from the row under it.
        let (msgs, captured) = run(&[finger(down, 300.0), finger(up, 300.0)]);
        assert!(msgs.is_empty());
        assert_eq!(captured, vec![false, false]);
    }

    /// Where the window has the cursor as `e` comes: at its finger.
    fn cursor_of(e: &Event) -> mouse::Cursor {
        match e {
            Event::Touch(
                touch::Event::FingerPressed { position, .. }
                | touch::Event::FingerMoved { position, .. }
                | touch::Event::FingerLifted { position, .. }
                | touch::Event::FingerLost { position, .. },
            ) => mouse::Cursor::Available(*position),
            _ => mouse::Cursor::Unavailable,
        }
    }

    /// What a finger does: goes down at a place, goes to one, lifts there, or a frame is drawn
    /// after so many milliseconds.
    enum Do {
        Down(f32, f32),
        To(f32, f32),
        Up(f32, f32),
        Frame(u64),
    }
    use Do::{Down, Frame, To, Up};

    #[derive(Debug, Clone, PartialEq)]
    enum Sent {
        Tap(usize),
        /// How far across and down a scrollable is.
        At(f32, f32),
    }

    fn placed(v: iced::widget::scrollable::Viewport) -> Sent {
        Sent::At(v.absolute_offset().x, v.absolute_offset().y)
    }

    /// What `el`, 200 by 300, sends as a finger does `all`.
    fn fingered(mut el: Element<'_, Sent>, all: &[Do]) -> Vec<Sent> {
        let r = crate::view::testing::renderer();
        let mut tree = Tree::new(el.as_widget());
        let size = Size::new(200.0, 300.0);
        let limits = layout::Limits::new(Size::ZERO, size);
        let node = el.as_widget_mut().layout(&mut tree, &r, &limits);
        let id = Finger(1);
        let mut sent = Vec::new();
        // A window draws a frame before anyone touches it, at which a scrollable says where it is.
        for one in [Frame(0)].iter().chain(all) {
            let e = match *one {
                Down(x, y) => Event::Touch(touch::Event::FingerPressed {
                    id,
                    position: Point::new(x, y),
                }),
                To(x, y) => Event::Touch(touch::Event::FingerMoved {
                    id,
                    position: Point::new(x, y),
                }),
                Up(x, y) => Event::Touch(touch::Event::FingerLifted {
                    id,
                    position: Point::new(x, y),
                }),
                Frame(after) => {
                    std::thread::sleep(std::time::Duration::from_millis(after));
                    Event::Window(window::Event::RedrawRequested(Instant::now()))
                }
            };
            el.as_widget_mut().update(
                &mut tree,
                &e,
                Layout::new(&node),
                cursor_of(&e),
                &r,
                &mut iced::advanced::clipboard::Null,
                &mut Shell::new(&mut sent),
                &Rectangle::with_size(size),
            );
        }
        sent
    }

    /// `fingered`, a run of the places it scrolled to told by the last alone.
    fn ended(el: Element<'_, Sent>, all: &[Do]) -> Vec<Sent> {
        let mut sent = fingered(el, all);
        sent.dedup_by(|b, a| match (a, b) {
            (a @ Sent::At(..), b @ Sent::At(..)) => {
                *a = b.clone();
                true
            }
            _ => false,
        });
        sent
    }

    /// `n` buttons, 48 high each, in a scrollable that fills its 300.
    fn buttons(n: usize) -> Element<'static, Sent> {
        use iced::widget::{button, column, scrollable};
        let line = |i| {
            button(Space::new().width(200).height(48))
                .padding(0)
                .on_press(Sent::Tap(i))
        };
        let lines = column((0..n).map(|i| line(i).into()));
        pan(scrollable(lines).height(300).on_scroll(placed))
    }

    #[test]
    fn a_finger_moves_a_scrollable_full_of_buttons_and_a_tap_still_presses_one() {
        // Up the screen, ending on the button it began on: moved as far as the finger, no tap.
        let dragged = [
            Down(100.0, 250.0),
            To(100.0, 245.0),
            To(104.0, 150.0),
            To(130.0, 100.0),
            To(130.0, 240.0),
            To(130.0, 150.0),
            Up(130.0, 150.0),
        ];
        assert_eq!(ended(buttons(20), &dragged), [Sent::At(0.0, 100.0)]);
        // One that strays to the side first, over a list that goes only down, still moves it.
        let strayed = [
            Down(40.0, 150.0),
            To(90.0, 152.0),
            To(95.0, 90.0),
            Up(95.0, 90.0),
        ];
        assert_eq!(ended(buttons(20), &strayed), [Sent::At(0.0, 60.0)]);
        let tap = [Down(100.0, 100.0), To(103.0, 98.0), Up(103.0, 98.0)];
        assert_eq!(ended(buttons(20), &tap), [Sent::At(0.0, 0.0), Sent::Tap(2)]);
    }

    /// A flick glides on, and the tap that stops it presses nothing. One that has come to the end,
    /// or has nowhere to go, is over at once: the next tap is a tap.
    #[test]
    fn a_flick_glides_on_and_leaves_the_next_tap_alone_once_nothing_moves() {
        let flick = |then: Vec<Do>| {
            let mut all = vec![Down(100.0, 250.0)];
            for y in [220.0, 190.0, 160.0] {
                all.extend([Frame(12), To(100.0, y)]);
            }
            all.extend([Up(100.0, 160.0), Frame(30)]);
            all.extend(then);
            all
        };
        let tap = || vec![Down(100.0, 10.0), Up(100.0, 10.0)];
        // (A machine too busy to run the moves in time makes no flick of them: it tries again.)
        let glides = (0..10).any(|_| {
            let sent = ended(buttons(200), &flick(tap()));
            matches!(sent[..], [Sent::At(_, y)] if y > 95.0)
        });
        assert!(glides, "on after the finger, until a tap that is no tap");
        let rest = || [60, 60, 16].map(Frame).into_iter().chain(tap()).collect();
        // Its end is 42 px on from where the finger let go.
        let sent = ended(buttons(9), &flick(rest()));
        assert_eq!(sent, [Sent::At(0.0, 132.0), Sent::Tap(2)]);
        // All of it shows.
        let sent = ended(buttons(3), &flick(rest()));
        assert_eq!(sent, [Sent::Tap(0)]);
    }

    /// A long line of code in a page goes across right after the page went down, and the page
    /// down from on top of it right after that.
    #[test]
    fn a_line_in_a_page_goes_across_right_after_the_page_went_down() {
        use iced::widget::{column, scrollable};
        let code = scrollable(Space::new().width(900).height(200))
            .direction(scrollable::Direction::Horizontal(Default::default()))
            .width(200)
            .on_scroll(placed);
        let page = column![code, Space::new().width(200).height(900)];
        let page = pan(scrollable(page).height(300).on_scroll(placed));
        let sent = fingered(
            page,
            &[
                Down(100.0, 150.0),
                To(100.0, 130.0),
                To(100.0, 120.0),
                Up(100.0, 120.0),
                Down(150.0, 60.0),
                To(110.0, 60.0),
                Up(110.0, 60.0),
                Down(100.0, 100.0),
                To(100.0, 80.0),
                Up(100.0, 80.0),
            ],
        );
        assert_eq!(
            sent.last(),
            Some(&Sent::At(0.0, 50.0)),
            "30 down, then 20 more"
        );
        assert!(
            sent.contains(&Sent::At(40.0, 0.0)),
            "the line across: {sent:?}"
        );
    }

    /// What `field`, focused, says was typed for a press of `c` with `modifiers`.
    fn typed(
        mut field: Element<'_, String>,
        c: &str,
        modifiers: keyboard::Modifiers,
    ) -> Vec<String> {
        use iced::advanced::widget::operation::focusable;
        let renderer = crate::view::testing::renderer();
        let mut tree = Tree::new(&field);
        let limits = layout::Limits::new(Size::ZERO, Size::new(400.0, 40.0));
        let node = field.as_widget_mut().layout(&mut tree, &renderer, &limits);
        let layout = Layout::new(&node);
        let mut focus = focusable::focus::<()>("f".into());
        field
            .as_widget_mut()
            .operate(&mut tree, layout, &renderer, &mut focus);
        let key = keyboard::Key::Character(c.into());
        let press = Event::Keyboard(keyboard::Event::KeyPressed {
            key: key.clone(),
            modified_key: key,
            physical_key: keyboard::key::Physical::Unidentified(
                keyboard::key::NativeCode::Unidentified,
            ),
            location: keyboard::Location::Standard,
            modifiers,
            text: Some(c.into()),
            repeat: false,
        });
        let mut said = Vec::new();
        field.as_widget_mut().update(
            &mut tree,
            &press,
            layout,
            mouse::Cursor::Unavailable,
            &renderer,
            &mut iced::advanced::clipboard::Null,
            &mut Shell::new(&mut said),
            &Rectangle::new(Point::ORIGIN, Size::new(400.0, 40.0)),
        );
        said
    }

    /// A blink draws the whole window, twice a second for as long as the field has the focus.
    #[test]
    fn the_caret_of_a_text_field_asks_for_no_frames() {
        use iced::advanced::widget::operation::focusable;
        let field = iced::widget::text_input("", "a").id("f").on_input(|s| s);
        let mut field: Element<'static, String> = text_field(field);
        let renderer = crate::view::testing::renderer();
        let mut tree = Tree::new(&field);
        let limits = layout::Limits::new(Size::ZERO, Size::new(400.0, 40.0));
        let node = field.as_widget_mut().layout(&mut tree, &renderer, &limits);
        let layout = Layout::new(&node);
        let mut focus = focusable::focus::<()>("f".into());
        field
            .as_widget_mut()
            .operate(&mut tree, layout, &renderer, &mut focus);
        let mut frame = |asked: window::RedrawRequest| {
            let mut said = Vec::new();
            let mut shell = Shell::new(&mut said);
            shell.request_redraw_at(asked);
            field.as_widget_mut().update(
                &mut tree,
                &Event::Window(window::Event::RedrawRequested(Instant::now())),
                layout,
                mouse::Cursor::Unavailable,
                &renderer,
                &mut iced::advanced::clipboard::Null,
                &mut shell,
                &Rectangle::new(Point::ORIGIN, Size::new(400.0, 40.0)),
            );
            let ime = matches!(shell.input_method(), InputMethod::Enabled { .. });
            (shell.redraw_request(), ime)
        };
        use window::RedrawRequest::{NextFrame, Wait};
        assert_eq!(
            frame(Wait),
            (Wait, true),
            "and an input method still finds it"
        );
        assert_eq!(
            frame(NextFrame),
            (NextFrame, true),
            "another widget's frame stays"
        );
    }

    #[test]
    fn a_shortcut_pressed_in_a_text_field_types_nothing() {
        use keyboard::Modifiers as M;
        let ours = || -> Element<'static, String> {
            crate::field::Field::new("", "a")
                .id("f")
                .on_input(|s| s)
                .into()
        };
        let iced = || {
            let field = iced::widget::text_input("", "a").id("f").on_input(|s| s);
            text_field(field)
        };
        for field in [&ours as &dyn Fn() -> Element<'static, String>, &iced] {
            assert_eq!(typed(field(), ",", M::empty()), ["a,"]);
            assert_eq!(typed(field(), "@", M::CTRL | M::ALT), ["a@"], "AltGr");
            assert!(typed(field(), ",", M::CTRL).is_empty());
            assert!(typed(field(), "x", M::LOGO).is_empty());
            if !cfg!(target_os = "macos") {
                assert!(typed(field(), "x", M::ALT).is_empty());
            }
        }
    }
}
