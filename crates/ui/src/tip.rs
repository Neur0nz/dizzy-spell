//! Tooltips that fade in.
//!
//! iced's tooltip shows its box in one frame once the pointer has rested. `fading` wraps a
//! tooltip and draws its box itself: the fill, rim and shadow, and the words, all at an
//! opacity that goes from nothing to full over `FADE` from the moment it opens. The tooltip
//! inside draws no fill and no colour of its own (`view::tip` builds it so). Leaving hides it
//! at once, as a tooltip that lingers would cover what the pointer moved to.

use std::time::{Duration, Instant};

use iced::advanced::layout::{self, Layout};
use iced::advanced::overlay;
use iced::advanced::renderer::{self, Quad, Renderer as _};
use iced::advanced::widget::{tree, Tree, Widget};
use iced::advanced::{Clipboard, Shell};
use iced::{mouse, window, Color, Element, Event, Rectangle, Size, Vector};

use crate::tokens::Tokens;
use crate::wrap::forward;
use crate::Message;

/// The tooltip coming in.
pub const FADE: Duration = Duration::from_millis(110);

/// `tooltip` (an iced tooltip that opens `after` the pointer rests on it, drawing no box),
/// its box drawn in `t`'s colours and faded in as it opens.
pub fn fading<'a>(
    t: Tokens,
    shadow: bool,
    after: Duration,
    tooltip: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    Element::new(Fading {
        t,
        shadow,
        after,
        content: tooltip.into(),
    })
}

struct Fading<'a> {
    t: Tokens,
    shadow: bool,
    after: Duration,
    content: Element<'a, Message>,
}

/// Since when the pointer rests on the control, if it does.
#[derive(Debug, Clone, Copy, Default)]
struct State {
    since: Option<Instant>,
}

/// How far in a tooltip is `now`, when the pointer came to rest at `since` and it opens
/// `after` that.
fn shown(since: Option<Instant>, after: Duration, now: Instant) -> f32 {
    let Some(since) = since else {
        return 1.0;
    };
    if !crate::motion::on() {
        return 1.0;
    }
    let t = crate::tween::part(since + after, FADE, now);
    1.0 - (1.0 - t).powi(2)
}

impl Widget<Message, iced::Theme, iced::Renderer> for Fading<'_> {
    crate::wrap::passes!(children, size, layout, operate, mouse_interaction, draw);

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
        let over = cursor.is_over(layout.bounds());
        match (over, state.since) {
            (true, None) => state.since = Some(Instant::now()),
            (false, Some(_)) => state.since = None,
            _ => {}
        }
        if let (Event::Window(window::Event::RedrawRequested(now)), Some(since)) =
            (event, state.since)
        {
            let open = since + self.after;
            if crate::motion::on() && *now >= open && *now < open + FADE {
                shell.request_redraw();
            }
        }
        forward!(self, tree, event, layout, cursor, renderer, clipboard, shell, viewport);
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        let since = tree.state.downcast_ref::<State>().since;
        let inner = self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            layout,
            renderer,
            viewport,
            translation,
        )?;
        Some(overlay::Element::new(Box::new(Faded {
            inner,
            t: self.t,
            shadow: self.shadow,
            since,
            after: self.after,
        })))
    }
}

/// The open tooltip, its box and words drawn at the opacity it has reached.
struct Faded<'b> {
    inner: overlay::Element<'b, Message, iced::Theme, iced::Renderer>,
    t: Tokens,
    shadow: bool,
    since: Option<Instant>,
    after: Duration,
}

fn alpha(c: Color, a: f32) -> Color {
    Color { a: c.a * a, ..c }
}

impl overlay::Overlay<Message, iced::Theme, iced::Renderer> for Faded<'_> {
    fn layout(&mut self, renderer: &iced::Renderer, bounds: Size) -> layout::Node {
        self.inner.as_overlay_mut().layout(renderer, bounds)
    }

    fn draw(
        &self,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
    ) {
        let p = shown(self.since, self.after, Instant::now());
        let t = self.t;
        // iced's tooltip overlay is a group spanning the window; its last child is the
        // tooltip's box (any overlay of the control itself comes before it).
        let bounds = layout
            .children()
            .last()
            .map_or(layout.bounds(), |l| l.bounds());
        renderer.fill_quad(
            Quad {
                bounds,
                border: crate::styles::border(
                    alpha(t.overlay_edge, p),
                    1.0,
                    crate::tokens::RADIUS_MD,
                ),
                shadow: if self.shadow {
                    iced::Shadow {
                        color: Color {
                            a: if t.dark { 0.45 } else { 0.12 } * p,
                            ..Color::BLACK
                        },
                        offset: Vector::new(0.0, 3.0),
                        blur_radius: 10.0,
                    }
                } else {
                    iced::Shadow::default()
                },
                snap: true,
            },
            alpha(t.overlay, p),
        );
        self.inner.as_overlay().draw(
            renderer,
            theme,
            &renderer::Style {
                text_color: alpha(t.ink, p),
            },
            layout,
            cursor,
        );
    }

    fn operate(
        &mut self,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn iced::advanced::widget::Operation,
    ) {
        self.inner
            .as_overlay_mut()
            .operate(layout, renderer, operation);
    }

    fn update(
        &mut self,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
    ) {
        self.inner
            .as_overlay_mut()
            .update(event, layout, cursor, renderer, clipboard, shell);
    }

    fn mouse_interaction(
        &self,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        self.inner
            .as_overlay()
            .mouse_interaction(layout, cursor, renderer)
    }

    fn overlay<'c>(
        &'c mut self,
        layout: Layout<'c>,
        renderer: &iced::Renderer,
    ) -> Option<overlay::Element<'c, Message, iced::Theme, iced::Renderer>> {
        self.inner.as_overlay_mut().overlay(layout, renderer)
    }

    fn index(&self) -> f32 {
        self.inner.as_overlay().index()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tooltip_is_clear_until_it_opens_then_fades_in() {
        let t0 = Instant::now();
        let after = Duration::from_millis(350);
        assert_eq!(shown(None, after, t0), 1.0, "nothing to fade");
        if !crate::motion::on() {
            assert_eq!(shown(Some(t0), after, t0), 1.0);
            return;
        }
        assert_eq!(shown(Some(t0), after, t0 + after), 0.0);
        let half = shown(Some(t0), after, t0 + after + FADE / 2);
        assert!(half > 0.5 && half < 1.0, "eased out: {half}");
        assert_eq!(shown(Some(t0), after, t0 + after + FADE), 1.0);
    }
}
