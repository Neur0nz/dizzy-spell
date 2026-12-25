//! Around a widget whose messages are mostly "nothing to do": it drops those before they reach
//! the window. A scrollable's `on_scroll` must answer every step of a scroll with a message, and
//! a message takes every interface apart and builds that of each window it changes; the
//! scrollable already redraws its own window as it moves, so a step that changes nothing else
//! needs no message at all.
//!
//! [`height_check`] and [`size_check`] are the same for sizes. A window resized a step at a
//! time draws at the new size before its `Resized` event comes in; the list's `sensor` said
//! its new height from that frame and the event the window's size after it, two rebuilds a
//! step. Now the window's view says both from that frame, as one batch the window takes in
//! one update, and the event that follows says what the window already knows
//! (`shell::Shell::subscription` drops it).

use iced::advanced::widget::{Tree, Widget};
use iced::advanced::{Clipboard, Layout, Shell};
use iced::{event, mouse, window, Element, Event, Rectangle, Size};

use crate::wrap::forward;

/// `content`, with the messages it publishes that `keep` refuses dropped. Everything else the
/// content asks of the window (a frame, a new layout, the event taken) still goes through.
pub fn quiet<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    keep: fn(&Message) -> bool,
) -> Element<'a, Message> {
    Element::new(Quiet {
        content: content.into(),
        keep,
        say: None,
    })
}

/// `content`, which says its laid-out size (`say`) only where its height is not `known`, the
/// height the window last took it to be: once for each frame drawn while they differ, from
/// the first frame on, whether or not it changed since the last one.
pub fn height_check<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    known: f32,
    say: fn(Size) -> Message,
) -> Element<'a, Message> {
    let say = move |bounds: Rectangle, _| (bounds.height != known).then(|| say(bounds.size()));
    Element::new(Quiet {
        content: content.into(),
        keep: |_| true,
        say: Some(Box::new(say)),
    })
}

/// `content`, the whole of a window's view, which says the window's size (`say`) before a
/// frame where it is not `known`, the size the window last took itself to be. The size is
/// the window's (the viewport iced gives the view), not the view's, which may not fill it.
pub fn size_check<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    known: Size,
    say: fn(Size) -> Message,
) -> Element<'a, Message> {
    let say = move |_, window: Rectangle| (window.size() != known).then(|| say(window.size()));
    Element::new(Quiet {
        content: content.into(),
        keep: |_| true,
        say: Some(Box::new(say)),
    })
}

/// What to say of the laid-out size before a frame, if anything ([`height_check`],
/// [`size_check`]). Given its bounds and the viewport.
type Say<'a, Message> = Box<dyn Fn(Rectangle, Rectangle) -> Option<Message> + 'a>;

struct Quiet<'a, Message> {
    content: Element<'a, Message>,
    keep: fn(&Message) -> bool,
    say: Option<Say<'a, Message>>,
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for Quiet<'_, Message> {
    crate::wrap::passes!(
        children,
        size,
        layout,
        operate,
        mouse_interaction,
        draw,
        overlay
    );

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
        if let (Event::Window(window::Event::RedrawRequested(_)), Some(say)) = (event, &self.say) {
            if let Some(message) = say(layout.bounds(), *viewport) {
                shell.publish(message);
            }
        }
        let mut published = Vec::new();
        let mut inner = Shell::new(&mut published);
        forward!(self, tree, event, layout, cursor, renderer, clipboard, &mut inner, viewport);
        // `Shell::merge` would take every message, so the rest is copied over by hand.
        let redraw = inner.redraw_request();
        let captured = inner.event_status() == event::Status::Captured;
        let relayout = inner.is_layout_invalid();
        let rebuild = inner.are_widgets_invalid();
        let ime = inner.input_method().clone();
        drop(inner);
        for message in published {
            if (self.keep)(&message) {
                shell.publish(message);
            }
        }
        shell.request_redraw_at(redraw);
        if captured {
            shell.capture_event();
        }
        if relayout {
            shell.invalidate_layout();
        }
        if rebuild {
            shell.invalidate_widgets();
        }
        shell.request_input_method(&ime);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::advanced::layout;
    use iced::widget::{column, scrollable, Space};
    use iced::{Point, Size};

    #[derive(Debug, Clone, PartialEq)]
    enum Got {
        Nothing,
        Far(f32),
    }

    /// Wheel steps of 10 px over a 100 px scrollable 1000 px tall, which says Far only past
    /// 25 px down.
    fn scroll(steps: usize) -> (Vec<Got>, bool) {
        let r = crate::view::testing::renderer();
        let page = scrollable(column![Space::new().height(1000.0).width(100.0)])
            .height(100.0)
            .width(100.0)
            .on_scroll(|v| {
                let y = v.absolute_offset().y;
                if y > 25.0 {
                    Got::Far(y)
                } else {
                    Got::Nothing
                }
            });
        let mut el = quiet(page, |m| *m != Got::Nothing);
        let mut tree = Tree::new(el.as_widget());
        let node = el.as_widget_mut().layout(
            &mut tree,
            &r,
            &layout::Limits::new(Size::ZERO, Size::new(100.0, 100.0)),
        );
        let view = Rectangle::new(Point::ORIGIN, Size::new(100.0, 100.0));
        let mut got = Vec::new();
        let mut redraw = true;
        for _ in 0..steps {
            let mut shell = Shell::new(&mut got);
            el.as_widget_mut().update(
                &mut tree,
                &Event::Mouse(mouse::Event::WheelScrolled {
                    delta: mouse::ScrollDelta::Pixels { x: 0.0, y: -10.0 },
                }),
                Layout::new(&node),
                mouse::Cursor::Available(Point::new(50.0, 50.0)),
                &r,
                &mut iced::advanced::clipboard::Null,
                &mut shell,
                &view,
            );
            redraw &= shell.redraw_request() == iced::window::RedrawRequest::NextFrame
                && shell.is_event_captured();
        }
        (got, redraw)
    }

    /// The messages a 100 x 40 `height_check` says before a frame, where the window takes it
    /// to be `known` high.
    fn checked(known: f32) -> Vec<Size> {
        let r = crate::view::testing::renderer();
        let mut el = height_check(Space::new().width(100.0).height(40.0), known, |s| s);
        let mut tree = Tree::new(el.as_widget());
        let node = el.as_widget_mut().layout(
            &mut tree,
            &r,
            &layout::Limits::new(Size::ZERO, Size::new(100.0, 100.0)),
        );
        let view = Rectangle::new(Point::ORIGIN, Size::new(100.0, 100.0));
        let mut got = Vec::new();
        for event in [
            Event::Mouse(mouse::Event::CursorLeft),
            Event::Window(iced::window::Event::RedrawRequested(
                std::time::Instant::now(),
            )),
        ] {
            let mut shell = Shell::new(&mut got);
            el.as_widget_mut().update(
                &mut tree,
                &event,
                Layout::new(&node),
                mouse::Cursor::Unavailable,
                &r,
                &mut iced::advanced::clipboard::Null,
                &mut shell,
                &view,
            );
        }
        got
    }

    #[test]
    fn a_height_the_window_knows_says_nothing() {
        assert_eq!(checked(40.0), vec![]);
    }

    #[test]
    fn a_height_the_window_does_not_know_is_said_before_the_frame() {
        assert_eq!(checked(600.0), vec![Size::new(100.0, 40.0)]);
    }

    #[test]
    fn drops_the_refused_messages_and_keeps_the_rest() {
        let (got, _) = scroll(4);
        assert_eq!(got, vec![Got::Far(30.0), Got::Far(40.0)]);
    }

    #[test]
    fn a_step_with_no_message_still_redraws_and_takes_the_wheel() {
        let (got, redraw) = scroll(2);
        assert!(got.is_empty(), "{got:?}");
        assert!(redraw, "each step asks a frame and takes the event");
    }
}
