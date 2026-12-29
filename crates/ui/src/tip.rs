//! Tooltips that fade in.
//!
//! iced's tooltip shows its box in one frame once the pointer has rested. `fading` wraps a
//! tooltip and draws its box itself: the fill, rim and shadow, and the words, all at an
//! opacity that goes from nothing to full over `FADE` from the moment it opens. The tooltip
//! inside draws no fill and no colour of its own (`view::tip` builds it so). Leaving hides it
//! at once, as a tooltip that lingers would cover what the pointer moved to.
//!
//! `whole` is the tooltip of a text that is drawn cut, which says all of it. There is one around
//! every name and value of the results, cut or not, so that its place in the widget tree is the
//! same whatever a row holds; it makes its words and box only as it opens. It opens for a pointer
//! that moved: results that come under one lying still, as the person types, open nothing. A press,
//! a key and the wheel close it (`watched`).

use std::borrow::Cow;
use std::time::{Duration, Instant};

use iced::advanced::layout::{self, Layout};
use iced::advanced::overlay;
use iced::advanced::renderer::{self, Quad, Renderer as _};
use iced::advanced::widget::{tree, Tree, Widget};
use iced::advanced::{Clipboard, Shell};
use iced::widget::{container, text};
use iced::{keyboard, mouse, window, Color, Element, Event, Point, Rectangle, Size, Vector};

use crate::tokens::{self as tk, Tokens};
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

/// A tooltip's box over `bounds`, its fill, rim and shadow at the opacity `p`.
fn draw_box(renderer: &mut iced::Renderer, t: Tokens, shadow: bool, bounds: Rectangle, p: f32) {
    renderer.fill_quad(
        Quad {
            bounds,
            border: crate::styles::border(alpha(t.overlay_edge, p), 1.0, crate::tokens::RADIUS_MD),
            shadow: if shadow {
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
        draw_box(renderer, t, self.shadow, bounds, p);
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

/// What the person did in the window last, which closes a cut text's tooltip.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Done {
    /// How many presses, keys and turns of the wheel there were.
    times: u64,
    /// Whether the left button is down: something may be dragged.
    down: bool,
}

thread_local! {
    static DONE: std::cell::Cell<Done> = const { std::cell::Cell::new(Done { times: 0, down: false }) };
}

/// `content`, the whole of a window's view, in which every press, key and turn of the wheel closes
/// the tooltip of a cut text. The text under it cannot see them all: iced's stacks keep from their
/// other layers what one widget took, as the search field takes the keys.
pub fn watched<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    Element::new(Watched {
        content: content.into(),
    })
}

struct Watched<'a> {
    content: Element<'a, Message>,
}

impl Widget<Message, iced::Theme, iced::Renderer> for Watched<'_> {
    crate::wrap::passes!(
        same: tag, children, size, layout, operate, mouse_interaction, draw, overlay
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
        let was = DONE.get();
        let left = mouse::Button::Left;
        let down = match event {
            Event::Mouse(mouse::Event::ButtonPressed(b)) => Some(was.down || *b == left),
            Event::Mouse(mouse::Event::ButtonReleased(b)) => Some(was.down && *b != left),
            Event::Window(window::Event::Unfocused) => Some(false),
            Event::Mouse(mouse::Event::WheelScrolled { .. })
            | Event::Keyboard(keyboard::Event::KeyPressed { .. }) => Some(was.down),
            _ => None,
        };
        if let Some(down) = down {
            DONE.set(Done {
                times: was.times + 1,
                down,
            });
        }
        self.content.as_widget_mut().update(
            tree, event, layout, cursor, renderer, clipboard, shell, viewport,
        );
    }
}

/// `cell`, a text drawn cut where there is a `whole`: that shows over it, once the pointer has
/// come to rest there for `after`.
pub fn whole<'a>(
    t: Tokens,
    shadow: bool,
    after: Duration,
    cell: impl Into<Element<'a, Message>>,
    whole: Option<Cow<'a, str>>,
) -> Element<'a, Message> {
    Element::new(Whole {
        t,
        shadow,
        after,
        content: cell.into(),
        whole,
    })
}

struct Whole<'a> {
    t: Tokens,
    shadow: bool,
    after: Duration,
    content: Element<'a, Message>,
    whole: Option<Cow<'a, str>>,
}

/// The pointer at rest on a cut text.
struct Rest {
    since: Instant,
    /// What was done last before.
    done: Done,
    /// The text whole, as it was then: another one there now is not what the pointer came to.
    of: String,
    open: bool,
}

#[derive(Default)]
struct Over {
    rest: Option<Rest>,
    /// The words of the open tooltip, laid out.
    words: Option<Tree>,
}

impl Over {
    fn open(&self) -> bool {
        self.rest.as_ref().is_some_and(|r| r.open)
    }
}

impl Widget<Message, iced::Theme, iced::Renderer> for Whole<'_> {
    crate::wrap::passes!(children, size, layout, operate, mouse_interaction, draw);

    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Over>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Over::default())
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
        let state = tree.state.downcast_mut::<Over>();
        let was_open = state.open();
        let whole = self.whole.as_deref();
        let whole = whole.filter(|_| cursor.is_over(layout.bounds()));
        let done = DONE.get();
        let stale = |r: &Rest| r.done != done || whole != Some(&r.of);
        if state.rest.as_ref().is_some_and(stale) {
            state.rest = None;
        }
        match event {
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                if let (Some(whole), None, false) = (whole, &state.rest, done.down) {
                    let since = Instant::now();
                    state.rest = Some(Rest {
                        since,
                        done,
                        of: whole.to_string(),
                        open: false,
                    });
                    shell.request_redraw_at(since + self.after);
                }
            }
            Event::Window(window::Event::RedrawRequested(now)) => {
                if let Some(rest) = &mut state.rest {
                    let opens = rest.since + self.after;
                    if *now < opens {
                        shell.request_redraw_at(opens);
                    } else {
                        rest.open = true;
                        if crate::motion::on() && *now < opens + FADE {
                            shell.request_redraw();
                        }
                    }
                }
            }
            _ => {}
        }
        if state.open() != was_open {
            // iced looks for overlays anew when it lays the window out.
            shell.invalidate_layout();
            if was_open {
                state.words = None;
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
        let state = tree.state.downcast_mut::<Over>();
        let rest = state.rest.as_ref();
        let rest =
            rest.filter(|r| r.open && r.done == DONE.get() && self.whole.as_deref() == Some(&r.of));
        let Some(rest) = rest else {
            let content = self.content.as_widget_mut();
            let within = &mut tree.children[0];
            return content.overlay(within, layout, renderer, viewport, translation);
        };
        let words = text(rest.of.as_str())
            .size(tk::CAPTION)
            .font(crate::sans())
            .wrapping(text::Wrapping::WordOrGlyph);
        let words = container(words).max_width(WHOLE_W).padding(PAD);
        let words: Element<'b, Message> = words.into();
        let tree = state.words.get_or_insert_with(Tree::empty);
        tree.diff(&words);
        Some(overlay::Element::new(Box::new(Opened {
            words,
            tree,
            over: layout.bounds() + translation,
            t: self.t,
            shadow: self.shadow,
            since: rest.since,
            after: self.after,
        })))
    }
}

/// What the open tooltip of a cut text somewhere in `tree` says.
#[cfg(test)]
pub fn said(tree: &Tree) -> Option<String> {
    let own = (tree.tag == tree::Tag::of::<Over>()).then(|| tree.state.downcast_ref::<Over>());
    let rest = own.and_then(|o| o.rest.as_ref()).filter(|r| r.open);
    let within = || tree.children.iter().find_map(said);
    rest.map(|r| r.of.clone()).or_else(within)
}

/// How wide the tooltip of a cut text may grow before its words wrap: a path is read more
/// easily on one line than on three.
const WHOLE_W: f32 = 560.0;
/// The room around the words in a tooltip.
pub const PAD: [f32; 2] = [tk::SPACE_XS, tk::SPACE_MD];

/// Where a tooltip as large as `tip` goes for the text at `over`, in a window of size `window`:
/// over it, or under it where there is no room, its words starting where the text does, and
/// inside the window.
fn beside(over: Rectangle, tip: Size, window: Size) -> Point {
    let above = over.y - tk::SPACE_XS - tip.height;
    let below = over.y + over.height + tk::SPACE_XS;
    let y = if above >= 0.0 { above } else { below };
    let within = |at: f32, long: f32, room: f32| at.min(room - long).max(0.0);
    Point::new(
        within(over.x - PAD[1], tip.width, window.width).round(),
        within(y, tip.height, window.height).round(),
    )
}

/// The open tooltip of a cut text.
struct Opened<'b> {
    words: Element<'b, Message>,
    tree: &'b mut Tree,
    over: Rectangle,
    t: Tokens,
    shadow: bool,
    since: Instant,
    after: Duration,
}

impl overlay::Overlay<Message, iced::Theme, iced::Renderer> for Opened<'_> {
    fn layout(&mut self, renderer: &iced::Renderer, window: Size) -> layout::Node {
        let limits = layout::Limits::new(Size::ZERO, window);
        let words = self.words.as_widget_mut();
        let node = words.layout(self.tree, renderer, &limits);
        let at = beside(self.over, node.size(), window);
        node.move_to(at)
    }

    fn draw(
        &self,
        renderer: &mut iced::Renderer,
        theme: &iced::Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
    ) {
        let p = shown(Some(self.since), self.after, Instant::now());
        let bounds = layout.bounds();
        draw_box(renderer, self.t, self.shadow, bounds, p);
        let style = renderer::Style {
            text_color: alpha(self.t.ink, p),
        };
        let words = self.words.as_widget();
        words.draw(self.tree, renderer, theme, &style, layout, cursor, &bounds);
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

    #[test]
    fn a_cut_text_s_tooltip_is_over_it_and_inside_the_window() {
        let window = Size::new(800.0, 600.0);
        let cell = |x, y| Rectangle::new(Point::new(x, y), Size::new(120.0, 18.0));
        let tip = Size::new(300.0, 26.0);
        let at = beside(cell(200.0, 100.0), tip, window);
        assert_eq!(at, Point::new(200.0 - PAD[1], 100.0 - tk::SPACE_XS - 26.0));
        // No room over it, or to its right.
        assert_eq!(
            beside(cell(200.0, 10.0), tip, window).y,
            28.0 + tk::SPACE_XS
        );
        assert_eq!(beside(cell(700.0, 100.0), tip, window).x, 500.0);
        // A window smaller than the tooltip has its start.
        let small = beside(cell(5.0, 5.0), tip, Size::new(200.0, 20.0));
        assert_eq!(small, Point::ORIGIN);
    }
}
