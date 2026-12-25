//! A wrapper around the whole window that says where the right mouse button went down, so
//! that the menu a right-click opens can open at the pointer, as the system's menus do.
//!
//! iced's `mouse_area` tells a row it was right-clicked but not where, and inside a
//! scrollable the cursor a row sees is moved by the scroll. This sits outside everything: it
//! publishes the point in window coordinates first, then passes the press on, so the
//! message arrives just before the row's own (`Message::RightPress`, then `RowMenu`).
//!
//! On a touch screen a finger held still (`appcore::touch::LongPress`) is the right-click:
//! it publishes the point the same way, then hands what is under the finger a right press
//! there, so every row, top hit and first-view line that has a right-click menu opens it on
//! a long press too. Until that finger lifts, it is the menu's: its moves do not reach what
//! it was over, and its lift reaches it as a lost finger (`FingerLost`), which resets a
//! pressed row or a touch scroll without tapping it. Held over something with no menu, the
//! finger stays an ordinary touch, and nothing buzzes.
//!
//! A finger leaves no pointer behind, but iced keeps the cursor where the last finger lifted,
//! so the control there would stay hovered (and its tooltip open) until the next touch. After
//! a touch, until the mouse moves again, this hands everything inside no cursor while no
//! finger is down: a control shows hovered or pressed only while a finger is on it.

use iced::advanced::renderer;
use iced::advanced::widget::{tree, Tree, Widget};
use iced::advanced::{Clipboard, Layout, Shell};
use iced::{mouse, touch, window, Element, Event, Point, Rectangle};

use crate::wrap::forward;

use appcore::menu::Anchor;
use appcore::touch::LongPress;

/// `content`, with each right press over it published as `on_right(point)` first.
pub fn pointed<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    on_right: fn(Point) -> Message,
) -> Pointed<'a, Message> {
    Pointed {
        content: content.into(),
        on_right,
        dragged: false,
    }
}

pub struct Pointed<'a, Message> {
    content: Element<'a, Message>,
    on_right: fn(Point) -> Message,
    dragged: bool,
}

impl<Message> Pointed<'_, Message> {
    /// While the mouse has hold of a part of the window (`pressed_at`, which follows it by its
    /// events), nothing it passes over lights up or opens a tooltip.
    pub fn dragged(mut self, dragged: bool) -> Self {
        self.dragged = dragged;
        self
    }

    /// The cursor to hand the window.
    fn seen(&self, state: &State, cursor: mouse::Cursor) -> mouse::Cursor {
        if self.dragged {
            mouse::Cursor::Unavailable
        } else {
            state.seen(cursor)
        }
    }
}

impl<'a, Message: 'a> From<Pointed<'a, Message>> for Element<'a, Message> {
    fn from(widget: Pointed<'a, Message>) -> Self {
        Element::new(widget)
    }
}

fn anchor(p: Point) -> Anchor {
    Anchor { x: p.x, y: p.y }
}

/// The long press being timed, how many fingers are on the screen, and whether a finger
/// rather than the mouse moved the cursor last.
#[derive(Default)]
struct State {
    press: LongPress,
    fingers: u32,
    touched: bool,
}

impl State {
    /// The cursor to hand the window: none after a touch while no finger is down, so that
    /// nothing shows hovered after a tap (see the module's notes).
    fn seen(&self, cursor: mouse::Cursor) -> mouse::Cursor {
        if self.touched && self.fingers == 0 {
            mouse::Cursor::Unavailable
        } else {
            cursor
        }
    }
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for Pointed<'_, Message> {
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
        let state = tree.state.downcast_mut::<State>();
        // A finger's own events always carry where it is: a tap's lift must find its button.
        let touching = matches!(event, Event::Touch(_));
        match event {
            Event::Touch(touch::Event::FingerPressed { .. }) => {
                state.fingers += 1;
                state.touched = true;
            }
            Event::Touch(touch::Event::FingerLifted { .. } | touch::Event::FingerLost { .. }) => {
                state.fingers = state.fingers.saturating_sub(1);
            }
            Event::Mouse(
                mouse::Event::CursorMoved { .. }
                | mouse::Event::ButtonPressed(_)
                | mouse::Event::WheelScrolled { .. },
            ) => {
                state.touched = false;
            }
            _ => {}
        }
        let cursor = if touching {
            cursor
        } else {
            self.seen(state, cursor)
        };
        let press = &mut state.press;
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right)) => {
                if let Some(p) = cursor.position_over(layout.bounds()) {
                    shell.publish((self.on_right)(p));
                }
            }
            Event::Touch(touch::Event::FingerPressed { id, position }) => {
                press.down(id.0, anchor(*position), iced::time::Instant::now());
            }
            Event::Touch(touch::Event::FingerMoved { id, position }) => {
                if press.moved(id.0, anchor(*position)) {
                    return;
                }
            }
            Event::Touch(
                touch::Event::FingerLifted { id, position }
                | touch::Event::FingerLost { id, position },
            ) => {
                if press.up(id.0) {
                    let lost = Event::Touch(touch::Event::FingerLost {
                        id: *id,
                        position: *position,
                    });
                    forward!(
                        self, tree, &lost, layout, cursor, renderer, clipboard, shell, viewport
                    );
                    return;
                }
            }
            Event::Window(window::Event::RedrawRequested(now)) => {
                if let Some(at) = press.due(*now) {
                    let p = Point::new(at.x, at.y);
                    shell.publish((self.on_right)(p));
                    let before = shell.event_status();
                    // What is under the finger gets the right-click it stands for.
                    let under = mouse::Cursor::Available(p);
                    for button in [
                        mouse::Event::ButtonPressed(mouse::Button::Right),
                        mouse::Event::ButtonReleased(mouse::Button::Right),
                    ] {
                        forward!(
                            self,
                            tree,
                            &Event::Mouse(button),
                            layout,
                            under,
                            renderer,
                            clipboard,
                            shell,
                            viewport
                        );
                    }
                    // A right-click that something took (a row's `on_right_press`) opened a
                    // menu; else the finger was over nothing with one.
                    let took = before == iced::event::Status::Ignored
                        && shell.event_status() == iced::event::Status::Captured;
                    let press = &mut tree.state.downcast_mut::<State>().press;
                    if took {
                        crate::system::haptic();
                    } else {
                        press.nothing_under();
                    }
                }
            }
            _ => {}
        }
        // A frame when the finger will have been held long enough. Asked on every event while
        // it is down, not once: a pressed row asks for the next frame in the same pass, which
        // replaces a later request, and that frame comes too soon.
        if let Some(due) = tree.state.downcast_ref::<State>().press.pending() {
            shell.request_redraw_at(due);
        }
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
        let seen = self.seen(tree.state.downcast_ref::<State>(), cursor);
        self.content.as_widget().mouse_interaction(
            &tree.children[0],
            layout,
            seen,
            viewport,
            renderer,
        )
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
        let seen = self.seen(tree.state.downcast_ref::<State>(), cursor);
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            seen,
            viewport,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::advanced::layout::Limits;
    use iced::touch::Finger;
    use iced::{Length, Size};

    #[derive(Debug, Clone, PartialEq)]
    enum Got {
        At(Point),
        Right,
        Tap,
    }

    /// Run `events` through a window-sized `pointed` over a row that takes a right-click
    /// and a tap, and say what came out.
    fn run(events: &[Event]) -> Vec<Got> {
        run_over(events, true)
    }

    /// `run`, over a row with a right-click menu or (`menu` false) one with none.
    fn run_over(events: &[Event], menu: bool) -> Vec<Got> {
        let r = crate::view::testing::renderer();
        let row = iced::widget::mouse_area(
            iced::widget::Space::new()
                .width(Length::Fill)
                .height(Length::Fill),
        )
        .on_release(Got::Tap);
        let row = if menu {
            row.on_right_press(Got::Right)
        } else {
            row
        };
        let mut el: Element<'_, Got> = pointed(row, Got::At).into();
        let mut tree = Tree::new(el.as_widget());
        let node = el.as_widget_mut().layout(
            &mut tree,
            &r,
            &Limits::new(Size::ZERO, Size::new(400.0, 300.0)),
        );
        let view = Rectangle::new(Point::ORIGIN, Size::new(400.0, 300.0));
        let mut got = Vec::new();
        for e in events {
            let mut shell = Shell::new(&mut got);
            let cursor = match e {
                Event::Touch(
                    touch::Event::FingerPressed { position, .. }
                    | touch::Event::FingerLifted { position, .. },
                ) => mouse::Cursor::Available(*position),
                _ => mouse::Cursor::Unavailable,
            };
            el.as_widget_mut().update(
                &mut tree,
                e,
                Layout::new(&node),
                cursor,
                &r,
                &mut iced::advanced::clipboard::Null,
                &mut shell,
                &view,
            );
        }
        got
    }

    #[test]
    fn after_a_lift_nothing_is_under_the_cursor_until_the_mouse_is_back() {
        let at = mouse::Cursor::Available(Point::new(120.0, 80.0));
        let mut s = State::default();
        assert_eq!(s.seen(at), at, "a mouse's cursor is left alone");
        s.touched = true;
        s.fingers = 1;
        assert_eq!(s.seen(at), at, "a finger down is where it is");
        s.fingers = 0;
        assert_eq!(
            s.seen(at),
            mouse::Cursor::Unavailable,
            "lifted, it hovers nothing"
        );
        s.touched = false;
        assert_eq!(s.seen(at), at, "the mouse moved: its cursor again");
    }

    fn finger(e: fn(Finger, Point) -> touch::Event) -> Event {
        Event::Touch(e(Finger(7), Point::new(120.0, 80.0)))
    }

    fn redraw(after: std::time::Duration) -> Event {
        Event::Window(window::Event::RedrawRequested(
            iced::time::Instant::now() + after,
        ))
    }

    #[test]
    fn a_long_press_is_a_right_click_where_the_finger_is_and_its_lift_no_tap() {
        let got = run(&[
            finger(|id, position| touch::Event::FingerPressed { id, position }),
            redraw(appcore::touch::HOLD * 20),
            finger(|id, position| touch::Event::FingerLifted { id, position }),
        ]);
        assert_eq!(got, vec![Got::At(Point::new(120.0, 80.0)), Got::Right]);
    }

    #[test]
    fn a_quick_tap_stays_a_tap() {
        let got = run(&[
            finger(|id, position| touch::Event::FingerPressed { id, position }),
            finger(|id, position| touch::Event::FingerLifted { id, position }),
            redraw(appcore::touch::HOLD * 2),
        ]);
        assert_eq!(got, vec![Got::Tap]);
    }

    #[test]
    fn held_over_nothing_with_a_menu_the_finger_stays_a_touch() {
        let got = run_over(
            &[
                finger(|id, position| touch::Event::FingerPressed { id, position }),
                redraw(appcore::touch::HOLD * 20),
                finger(|id, position| touch::Event::FingerLifted { id, position }),
            ],
            false,
        );
        assert_eq!(got, vec![Got::At(Point::new(120.0, 80.0)), Got::Tap]);
    }
}
