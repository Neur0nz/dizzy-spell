//! An on/off switch whose knob slides and whose track blends between off and on.
//!
//! iced's toggler jumps from one end to the other in one frame. This draws the same switch
//! (`styles::switch`'s colours, a track twice as wide as high, the knob inset by a fifth of
//! the height) and moves the knob over `SLIDE` when the setting changes, wherever the
//! change came from. With reduced motion it jumps.

use std::time::{Duration, Instant};

use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Quad, Renderer as _};
use iced::advanced::widget::{tree, Tree, Widget};
use iced::advanced::{Clipboard, Shell};
use iced::widget::toggler;
use iced::{mouse, window, Background, Border, Color, Element, Event, Length, Rectangle, Size};

use crate::tokens::Tokens;
use crate::tween::{ease_in_out, Tween};
use crate::Message;

/// The knob's slide from one end to the other.
pub const SLIDE: Duration = Duration::from_millis(140);

/// A switch `height` high showing `on`; a click sends `msg(!on)`.
pub fn switch<'a>(
    t: Tokens,
    on: bool,
    height: f32,
    msg: impl Fn(bool) -> Message + 'a,
) -> Element<'a, Message> {
    Element::new(Switch {
        t,
        on,
        height,
        msg: Box::new(msg),
    })
}

struct Switch<'a> {
    t: Tokens,
    on: bool,
    height: f32,
    msg: Box<dyn Fn(bool) -> Message + 'a>,
}

/// Where the knob is between off (0) and on (1), and whether the pointer is over the switch.
struct State {
    knob: Tween<f32>,
    hovered: bool,
}

impl Switch<'_> {
    /// Where the knob rests.
    fn end(&self) -> f32 {
        if self.on {
            1.0
        } else {
            0.0
        }
    }
}

impl Widget<Message, iced::Theme, iced::Renderer> for Switch<'_> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State {
            knob: Tween::new(self.end(), ease_in_out),
            hovered: false,
        })
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fixed(2.0 * self.height), Length::Fixed(self.height))
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &iced::Renderer,
        _limits: &layout::Limits,
    ) -> layout::Node {
        layout::Node::new(Size::new(2.0 * self.height, self.height))
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &iced::Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_mut::<State>();
        // The setting may change from elsewhere too (Reset settings): the knob follows.
        if state.knob.head(self.end(), SLIDE, Instant::now()) {
            shell.request_redraw();
        }
        let over = cursor.is_over(layout.bounds());
        if over != state.hovered {
            state.hovered = over;
            shell.request_redraw();
        }
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
            | Event::Touch(iced::touch::Event::FingerPressed { .. })
                if over =>
            {
                shell.publish((self.msg)(!self.on));
                shell.capture_event();
            }
            Event::Window(window::Event::RedrawRequested(at)) if state.knob.moving(*at) => {
                shell.request_redraw();
            }
            _ => {}
        }
    }

    fn mouse_interaction(
        &self,
        _tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        if cursor.is_over(layout.bounds()) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        _cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        let state = tree.state.downcast_ref::<State>();
        let p = state.knob.at(Instant::now());
        let status = if state.hovered {
            toggler::Status::Hovered {
                is_toggled: self.on,
            }
        } else {
            toggler::Status::Active {
                is_toggled: self.on,
            }
        };
        let off = crate::styles::switch(self.t, false, status);
        let on = crate::styles::switch(self.t, true, status);
        let colour = |b: Background| match b {
            Background::Color(c) => c,
            _ => Color::TRANSPARENT,
        };
        let track = crate::motion::mix(colour(off.background), colour(on.background), p);
        let knob = crate::motion::mix(colour(off.foreground), colour(on.foreground), p);
        let b = layout.bounds();
        renderer.fill_quad(
            Quad {
                bounds: b,
                border: Border {
                    radius: (b.height / 2.0).into(),
                    ..Border::default()
                },
                ..Quad::default()
            },
            track,
        );
        let inset = b.height * on.padding_ratio;
        let d = b.height - 2.0 * inset;
        let x = b.x + inset + (b.width - 2.0 * inset - d) * p;
        renderer.fill_quad(
            Quad {
                bounds: Rectangle {
                    x,
                    y: b.y + inset,
                    width: d,
                    height: d,
                },
                border: Border {
                    radius: (d / 2.0).into(),
                    ..Border::default()
                },
                ..Quad::default()
            },
            knob,
        );
    }
}
