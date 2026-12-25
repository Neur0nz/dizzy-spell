//! Controls whose hover tint eases in and out instead of snapping.
//!
//! iced's buttons pick their colours from their status on every frame, so a hover tint
//! appears and vanishes in one frame. `eased` wraps a control whose own style paints no
//! hover fill: it draws the fill under it, `rest` at rest and `hover` under the pointer,
//! moving between them over `IN` or `OUT`. A press shows `press` at once, since a click
//! must answer at once. Each wrapper keeps its own time, so nothing in `App` changes and the
//! window asks for frames only while one moves. With reduced motion the tint snaps.

use std::time::{Duration, Instant};

use iced::advanced::renderer::{self, Quad, Renderer as _};
use iced::advanced::svg::{Renderer as _, Svg};
use iced::advanced::widget::{tree, Tree, Widget};
use iced::advanced::{layout, Clipboard, Layout, Shell};
use iced::widget::{svg, Button};
use iced::{mouse, window, Border, Color, Element, Event, Length, Rectangle, Size, Vector};

use crate::styles;
use crate::tokens::Tokens;
use crate::tween::{ease_out, Mix, Tween};
use crate::wrap::forward;
use crate::Message;

/// The tint coming in under the pointer: quick, so the control answers at once.
pub const IN: Duration = Duration::from_millis(70);
/// The tint leaving: slower, so a pointer passing over a list leaves a short trail.
pub const OUT: Duration = Duration::from_millis(160);

/// The fills of an eased control, and its corners.
#[derive(Debug, Clone, Copy)]
pub struct Look {
    pub rest: Color,
    pub hover: Color,
    pub press: Color,
    pub radius: f32,
}

/// `content`, its fill drawn under it as `look` says, easing between rest and hover.
pub fn eased<'a, Message: 'a>(
    look: Look,
    content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    Element::new(Eased {
        look,
        content: content.into(),
        snap: false,
    })
}

/// [`eased`] whose tint snaps instead of easing: for the rows of a list, where a pointer
/// sweeping down it would otherwise keep the window drawing a full frame every vsync.
pub fn snapped<'a, Message: 'a>(
    look: Look,
    content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    Element::new(Eased {
        look,
        content: content.into(),
        snap: true,
    })
}

struct Eased<'a, Message> {
    look: Look,
    content: Element<'a, Message>,
    /// The tint changes at once, one frame per change.
    snap: bool,
}

/// Where the tint is between rest (0) and hover (1), and whether the control is held down.
struct State {
    tint: Tween<f32>,
    pressed: bool,
}

/// The colour `t` of the way from `a` to `b`, where a clear end takes the other's hue (a
/// tint fading out does not pass through grey).
fn blend(a: Color, b: Color, t: f32) -> Color {
    let a = if a.a == 0.0 { Color { a: 0.0, ..b } } else { a };
    let b = if b.a == 0.0 { Color { a: 0.0, ..a } } else { b };
    crate::motion::mix(a, b, t)
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for Eased<'_, Message> {
    crate::wrap::passes!(children, size, layout, operate, mouse_interaction, overlay);

    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State {
            tint: Tween::new(0.0, ease_out),
            pressed: false,
        })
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
        let over = cursor.is_over(layout.bounds());
        let state = tree.state.downcast_mut::<State>();
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left))
            | Event::Touch(iced::touch::Event::FingerPressed { .. })
                if over =>
            {
                state.pressed = true;
                shell.request_redraw();
            }
            Event::Mouse(mouse::Event::ButtonReleased(mouse::Button::Left))
            | Event::Touch(
                iced::touch::Event::FingerLifted { .. } | iced::touch::Event::FingerLost { .. },
            ) if state.pressed => {
                state.pressed = false;
                shell.request_redraw();
            }
            Event::Window(window::Event::RedrawRequested(at)) if state.tint.moving(*at) => {
                shell.request_redraw();
            }
            _ => {}
        }
        // A finger has no hover: on a touch screen the tint stays at rest and only a press
        // shows (a finger dragging the list over rows must not light them one by one).
        let (to, span) = if over && !crate::system::touch() {
            (1.0, IN)
        } else {
            (0.0, OUT)
        };
        let span = if self.snap { Duration::ZERO } else { span };
        if state.tint.head(to, span, Instant::now()) {
            shell.request_redraw();
        }
        forward!(self, tree, event, layout, cursor, renderer, clipboard, shell, viewport);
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
        let state = tree.state.downcast_ref::<State>();
        // As iced's button: held but dragged off, it shows as not pressed.
        let fill = if state.pressed && cursor.is_over(layout.bounds()) {
            self.look.press
        } else {
            blend(
                self.look.rest,
                self.look.hover,
                state.tint.at(Instant::now()),
            )
        };
        if fill.a > 0.0 {
            renderer.fill_quad(
                Quad {
                    bounds: layout.bounds(),
                    border: Border {
                        radius: self.look.radius.into(),
                        ..Border::default()
                    },
                    ..Quad::default()
                },
                fill,
            );
        }
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }
}

/// A segmented choice's options, `options` side by side, with the picked one's pill drawn
/// under them: it slides from the option picked before to `picked` over `PILL`, so the
/// choice reads as one control with one thing moving in it.
pub fn pill<'a>(
    t: Tokens,
    picked: Option<usize>,
    options: Vec<Element<'a, Message>>,
) -> Element<'a, Message> {
    Element::new(Pill {
        t,
        picked,
        content: iced::widget::Row::with_children(options).into(),
    })
}

/// The pill's slide from one option to another.
pub const PILL: Duration = Duration::from_millis(160);

struct Pill<'a> {
    t: Tokens,
    picked: Option<usize>,
    /// The options in a row.
    content: Element<'a, Message>,
}

/// The pill's place, an offset and width inside the control; `None` while nothing is picked.
type Slide = Option<Tween<(f32, f32)>>;

impl Pill<'_> {
    /// The picked option's offset and width inside the control.
    fn target(&self, layout: Layout<'_>) -> Option<(f32, f32)> {
        let b = layout.bounds();
        let o = layout.children().nth(self.picked?)?.bounds();
        Some((o.x - b.x, o.width))
    }
}

impl Widget<Message, iced::Theme, iced::Renderer> for Pill<'_> {
    crate::wrap::passes!(children, size, layout, operate, mouse_interaction, overlay);

    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Slide>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Slide::default())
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
        let to = self.target(layout);
        let slide = tree.state.downcast_mut::<Slide>();
        let now = Instant::now();
        let changed = match (slide.as_mut(), to) {
            (Some(slide), Some(to)) => slide.head(to, PILL, now),
            (None, None) => false,
            // The first place is taken as it is.
            _ => {
                *slide = to.map(|to| Tween::new(to, ease_out));
                true
            }
        };
        let moving = matches!(event, Event::Window(window::Event::RedrawRequested(at))
            if slide.is_some_and(|slide| slide.moving(*at)));
        if changed || moving {
            shell.request_redraw();
        }
        forward!(self, tree, event, layout, cursor, renderer, clipboard, shell, viewport);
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
        let slide = tree.state.downcast_ref::<Slide>();
        // Before the first update the pill is where the picked option is.
        let at = slide
            .map(|slide| slide.at(Instant::now()))
            .or_else(|| self.target(layout));
        if let Some((x, w)) = at {
            let b = layout.bounds();
            let t = self.t;
            renderer.fill_quad(
                Quad {
                    bounds: Rectangle {
                        x: b.x + x,
                        y: b.y,
                        width: w,
                        height: b.height,
                    },
                    border: styles::border(t.overlay_edge, 1.0, crate::tokens::RADIUS_SM),
                    // The software renderer draws a shadow past the edge of a scrolled page,
                    // over the bars around it, and leaves it there.
                    shadow: if t.dark || !crate::view::gpu() {
                        iced::Shadow::default()
                    } else {
                        iced::Shadow {
                            color: Color {
                                a: 0.10,
                                ..Color::BLACK
                            },
                            offset: Vector::new(0.0, 1.0),
                            blur_radius: 2.0,
                        }
                    },
                    snap: true,
                },
                t.overlay,
            );
        }
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
    }
}

/// How a picture in one colour looks, as wide as it is high.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Glyph {
    pub size: f32,
    pub color: Color,
    /// How far it is turned, in radians, which only the GPU renderer draws.
    pub tilt: f32,
}

/// `picture` in the middle of a square `room` wide, which goes from `rest` to `lit` under the
/// pointer over `WAKE`, and back.
///
/// Each end fades over the other, turning with it, for a picture is drawn from its paths anew at
/// each size and in each colour, but not for how it is turned or how clear it is.
pub fn waking<'a, Message: 'a>(
    picture: svg::Handle,
    room: f32,
    rest: Glyph,
    lit: Glyph,
) -> Element<'a, Message> {
    Element::new(Waking {
        picture,
        room,
        ends: [rest, lit],
    })
}

/// A picture waking under the pointer.
pub const WAKE: Duration = Duration::from_millis(180);

struct Waking {
    picture: svg::Handle,
    room: f32,
    ends: [Glyph; 2],
}

impl Waking {
    /// What is drawn `p` of the way from rest to lit, and how clear each is: at an end that one
    /// alone, and between them enough of both to cover what is behind as well as one does.
    fn shown(&self, p: f32) -> impl Iterator<Item = (Glyph, f32)> {
        let [rest, lit] = self.ends;
        let tilt = f32::mix(rest.tilt, lit.tilt, p);
        let ends = [(rest, 1.0 - p * p), (lit, 1.0 - (1.0 - p) * (1.0 - p))];
        let ends = ends.map(|(glyph, shows)| (Glyph { tilt, ..glyph }, shows));
        ends.into_iter().filter(|(_, shows)| *shows > 0.0)
    }
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for Waking {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Tween<f32>>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Tween::new(0.0, ease_out))
    }

    fn size(&self) -> Size<Length> {
        Size::new(self.room.into(), self.room.into())
    }

    fn layout(
        &mut self,
        _: &mut Tree,
        _: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::atomic(limits, self.room, self.room)
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &iced::Renderer,
        _: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _: &Rectangle,
    ) {
        let part = tree.state.downcast_mut::<Tween<f32>>();
        let over = cursor.is_over(layout.bounds()) && !crate::system::touch();
        let changed = part.head(f32::from(u8::from(over)), WAKE, Instant::now());
        let moving = matches!(event, Event::Window(window::Event::RedrawRequested(at))
            if part.moving(*at));
        if changed || moving {
            shell.request_redraw();
        }
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut iced::Renderer,
        _: &iced::Theme,
        _: &renderer::Style,
        layout: Layout<'_>,
        _: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let p = tree.state.downcast_ref::<Tween<f32>>().at(Instant::now());
        let room = layout.bounds();
        for (glyph, shows) in self.shown(p) {
            let bounds = Rectangle {
                x: room.x + (room.width - glyph.size) / 2.0,
                y: room.y + (room.height - glyph.size) / 2.0,
                width: glyph.size,
                height: glyph.size,
            };
            let picture = Svg::new(self.picture.clone())
                .color(glyph.color)
                .rotation(glyph.tilt)
                .opacity(shows);
            renderer.draw_svg(picture, bounds, *viewport);
        }
    }
}

/// The app's buttons with their fills eased: each style's fills move to the wrapper, and the
/// button keeps only its words' colour and its outline.
pub trait Eases<'a> {
    /// A borderless control that shows only its tint (`styles::flat`): menu entries, short lists,
    /// quiet buttons. `on` (the selection) is a fill at rest, so it changes at once.
    fn flat_eased(self, t: Tokens, radius: f32, on: bool) -> Element<'a, Message>;
    /// [`Eases::flat_eased`] for the rows of a long list: the tint snaps (`snapped`).
    fn flat_row(self, t: Tokens, radius: f32, on: bool) -> Element<'a, Message>;
    /// `styles::secondary`: a soft fill with a hairline.
    fn secondary_eased(self, t: Tokens, radius: f32) -> Element<'a, Message>;
    /// The accent fill, for a place's one primary button (`view::primary`).
    fn primary_eased(self, t: Tokens, radius: f32) -> Element<'a, Message>;
    /// An option of a segmented choice (inside `pill`, in `styles::segments`' track).
    fn segment_eased(self, t: Tokens, on: bool) -> Element<'a, Message>;
}

/// The fills of a borderless control; selected (`on`), it is lit at rest too.
fn flat(t: Tokens, radius: f32, on: bool) -> Look {
    Look {
        rest: if on { t.spell_soft } else { Color::TRANSPARENT },
        hover: if on { t.spell_soft } else { t.hover },
        press: t.spell_soft,
        radius,
    }
}

impl<'a> Eases<'a> for Button<'a, Message> {
    fn flat_eased(self, t: Tokens, radius: f32, on: bool) -> Element<'a, Message> {
        eased(
            flat(t, radius, on),
            self.style(styles::words(t.ink, Border::default())),
        )
    }

    fn flat_row(self, t: Tokens, radius: f32, on: bool) -> Element<'a, Message> {
        snapped(
            flat(t, radius, on),
            self.style(styles::words(t.ink, Border::default())),
        )
    }

    fn secondary_eased(self, t: Tokens, radius: f32) -> Element<'a, Message> {
        eased(
            Look {
                rest: t.surface_raised,
                hover: t.surface_sunken,
                press: t.surface_sunken,
                radius,
            },
            self.style(styles::words(
                t.ink,
                styles::border(t.hairline, 1.0, radius),
            )),
        )
    }

    fn primary_eased(self, t: Tokens, radius: f32) -> Element<'a, Message> {
        let lit = crate::motion::mix(t.spell_fill, t.on_spell, 0.12);
        eased(
            Look {
                rest: t.spell_fill,
                hover: lit,
                press: lit,
                radius,
            },
            self.style(styles::words(t.on_spell, Border::default())),
        )
    }

    fn segment_eased(self, t: Tokens, on: bool) -> Element<'a, Message> {
        // The picked option's pill is drawn by `pill`, under the options.
        let lifted = crate::motion::mix(t.surface_sunken, t.overlay, 0.5);
        let hover = if on { Color::TRANSPARENT } else { lifted };
        eased(
            Look {
                rest: Color::TRANSPARENT,
                hover,
                press: hover,
                radius: crate::tokens::RADIUS_SM,
            },
            self.style(styles::words(t.ink, Border::default())),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clear_end_keeps_the_tints_hue() {
        let blue = Color::from_rgb(0.2, 0.4, 0.9);
        let c = blend(Color::TRANSPARENT, blue, 0.5);
        assert_eq!((c.r, c.g, c.b), (blue.r, blue.g, blue.b));
        assert!((c.a - 0.5).abs() < 1e-6);
    }

    #[test]
    fn a_waking_picture_is_drawn_at_two_sizes_and_in_two_colours() {
        let glyph = |size: f32, color: Color, tilt: f32| Glyph { size, color, tilt };
        let (rest, lit) = (
            glyph(18.0, Color::BLACK, 0.0),
            glyph(21.0, Color::WHITE, -0.2),
        );
        let w = Waking {
            picture: crate::icons::glass(),
            room: 32.0,
            ends: [rest, lit],
        };
        assert_eq!(w.shown(0.0).collect::<Vec<_>>(), [(rest, 1.0)]);
        assert_eq!(w.shown(1.0).collect::<Vec<_>>(), [(lit, 1.0)]);
        for i in 1..20 {
            let shown: Vec<_> = w.shown(i as f32 / 20.0).collect();
            let looks = |(g, _): &(Glyph, f32)| (g.size, g.color);
            let ends = [(18.0, Color::BLACK), (21.0, Color::WHITE)];
            assert_eq!(shown.iter().map(looks).collect::<Vec<_>>(), ends);
            assert_eq!(shown[0].0.tilt, shown[1].0.tilt);
            let clear: f32 = shown.iter().map(|(_, shows)| 1.0 - shows).product();
            assert!(clear < 0.07, "{i}: {clear}");
        }
    }
}
