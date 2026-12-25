//! A touch screen's menus are sheets that slide up from the window's bottom edge, over the
//! window, which dims under them. [`BottomSheet`] is that layer: it draws the sheet's box
//! where its spring has it (`appcore::sheet`), its content in it, and the dimming, darker the more
//! of the sheet shows.
//!
//! A finger moves it from anywhere in it: from its top ([`crate::touch::pull`]) always, and from
//! its list once that is at its own top ([`crate::touch::pan_sheet`]). Let go far enough down, or
//! flung, the sheet goes.
//!
//! The layer keeps the sheet's place in its own state and asks for its own frames, so nothing of
//! the window is made anew while it moves. The same layer stays while the sheet is put away
//! (`open` false) and as one menu gives way to another, so it goes on from where it is. It lays
//! the content out in its place, where a test or a screen reader finds it, and moves only what is
//! drawn and where a press lands.

use iced::advanced::widget::{tree, Operation, Tree, Widget};
use iced::advanced::{layout, overlay, renderer, Clipboard, Layout, Renderer as _, Shell};
use iced::time::Instant;
use iced::{
    border, mouse, touch, window, Border, Color, Element, Event, Length, Point, Rectangle, Size,
    Vector,
};

use appcore::sheet::Slide;
use appcore::touch::{Drag, Moved};

use crate::tokens::Tokens;
use crate::wrap::forward;

/// How much the window dims under a sheet that is all in: as much as under Material's.
const SCRIM: f32 = 0.32;
/// The sheet's upper corners, as round as Material's.
const RADIUS: f32 = 28.0;

pub struct BottomSheet<'a, Message> {
    content: Element<'a, Message>,
    tokens: Tokens,
    /// Whether it is to be in its place, or to go.
    open: bool,
    /// How far the system's back gesture has it, from 0 to 1.
    back: Option<f32>,
    /// Physical pixels to a logical one: the sheet is drawn at whole ones, where its text is as
    /// sharp as at rest, and is not drawn anew for each fraction.
    scale: f32,
    /// To put it away: a press beside it, or a finger that let go of it far enough down.
    close: Message,
    /// It has left the window.
    gone: Message,
}

impl<'a, Message: Clone + 'a> BottomSheet<'a, Message> {
    /// `content` on a sheet as wide as it is.
    pub fn new(
        content: impl Into<Element<'a, Message>>,
        tokens: Tokens,
        close: Message,
        gone: Message,
    ) -> BottomSheet<'a, Message> {
        BottomSheet {
            content: content.into(),
            tokens,
            open: true,
            back: None,
            scale: 1.0,
            close,
            gone,
        }
    }

    pub fn open(self, open: bool) -> Self {
        BottomSheet { open, ..self }
    }

    pub fn back(self, back: Option<f32>) -> Self {
        BottomSheet { back, ..self }
    }

    pub fn scale(self, scale: f32) -> Self {
        BottomSheet { scale, ..self }
    }

    /// How far down the sheet is drawn.
    fn down(&self, state: &State) -> Vector {
        Vector::new(0.0, (state.slide.at() * self.scale).round() / self.scale)
    }

    /// What shows behind the system's bars, around the window: dimmed as the window is, and
    /// under a sheet as wide as the window, more and more the sheet.
    fn around(&self, state: &mut State, window: Rectangle, sheet: Rectangle) {
        let shown = state.slide.shown();
        let part = if sheet.width >= window.width {
            shown
        } else {
            0.0
        };
        state.around.set(SCRIM * shown, self.tokens.overlay, part);
    }
}

#[derive(Default)]
struct State {
    slide: Slide,
    /// The finger that went down on the sheet, where, and whether it has the sheet.
    finger: Drag,
    from: Point,
    pulls: bool,
    /// It went more to a side than down: it is not the sheet's any more.
    aside: bool,
    /// How far down the sheet was drawn as the finger, or the mouse's button, went down. Until it
    /// lifts, it is over what it was over then: a sheet still on its way in would else slide its
    /// lines from under it, and a quick tap would be a drag, or land on two of them.
    pressed: Option<Vector>,
    /// Whether the back gesture has the sheet.
    backing: bool,
    /// The window's size, to tell a sheet with other lines from one in another window.
    window: Size,
    around: Around,
}

/// What was last said to the system of the strips behind its bars; as at first once this goes.
#[derive(Default)]
struct Around(Option<(u8, Color, u8)>);

impl Around {
    fn set(&mut self, dim: f32, sheet: Color, part: f32) {
        let byte = |x: f32| (x * 255.0).round() as u8;
        let new = (dim > 0.0).then_some((byte(dim), sheet, byte(part)));
        if self.0 != new {
            self.0 = new;
            crate::system::shade(dim, sheet, part);
        }
    }
}

impl Drop for Around {
    fn drop(&mut self) {
        self.set(0.0, Color::TRANSPARENT, 0.0);
    }
}

/// `event` as what is drawn `down` from its place in the layout takes it.
fn up_by(down: Vector, event: &Event) -> Event {
    let mut event = event.clone();
    match &mut event {
        Event::Mouse(mouse::Event::CursorMoved { position })
        | Event::Touch(
            touch::Event::FingerPressed { position, .. }
            | touch::Event::FingerMoved { position, .. }
            | touch::Event::FingerLifted { position, .. }
            | touch::Event::FingerLost { position, .. },
        ) => *position -= down,
        _ => {}
    }
    event
}

impl<Message: Clone> Widget<Message, iced::Theme, iced::Renderer> for BottomSheet<'_, Message> {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        let mut state = State::default();
        state.slide.head(self.open);
        tree::State::new(state)
    }

    fn children(&self) -> Vec<Tree> {
        vec![Tree::new(&self.content)]
    }

    fn diff(&self, tree: &mut Tree) {
        let s = tree.state.downcast_mut::<State>();
        s.slide.head(self.open);
        match self.back.filter(|_| self.open) {
            Some(progress) => {
                s.backing = true;
                s.slide.back(progress);
            }
            // The gesture was taken back; told to go, it goes from where it is.
            None if std::mem::take(&mut s.backing) && self.open => {
                s.slide.drop(0.0);
            }
            None => {}
        }
        if !self.open {
            (s.finger, s.pulls, s.pressed) = (Drag::default(), false, None);
        }
        tree.diff_children(std::slice::from_ref(&self.content));
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let window = limits.max();
        let sheet = self.content.as_widget_mut().layout(
            &mut tree.children[0],
            renderer,
            &layout::Limits::new(Size::ZERO, window),
        );
        let size = sheet.size();
        let s = tree.state.downcast_mut::<State>();
        if s.window == window || s.window == Size::ZERO {
            s.slide.resize(size.height);
        } else {
            s.slide.refit(size.height);
        }
        s.window = window;
        if !crate::motion::on() {
            s.slide.arrive();
        }
        let place = Point::new(
            ((window.width - size.width) / 2.0).max(0.0),
            window.height - size.height,
        );
        layout::Node::with_children(window, vec![sheet.move_to(place)])
    }

    /// One on its way out is not there any more for a screen reader, or to take the focus.
    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        if let Some(sheet) = layout.children().next().filter(|_| self.open) {
            self.content
                .as_widget_mut()
                .operate(&mut tree.children[0], sheet, renderer, operation);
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
        let Some(sheet) = layout.children().next() else {
            return;
        };
        let s = tree.state.downcast_mut::<State>();
        if let Event::Window(window::Event::RedrawRequested(now)) = event {
            if crate::motion::on() {
                s.slide.frame(*now);
            } else {
                s.slide.arrive();
            }
            self.around(s, layout.bounds(), sheet.bounds());
            if s.slide.moving() {
                shell.request_redraw();
            } else if s.slide.gone() {
                shell.publish(self.gone.clone());
            }
        } else if !self.open {
            // What it goes from is the person's again at once.
            return;
        }

        let now = Instant::now();
        let drawn = self.down(s);
        // Another finger than the first is over what is drawn under it.
        let first = match event {
            Event::Touch(
                touch::Event::FingerPressed { id, .. }
                | touch::Event::FingerMoved { id, .. }
                | touch::Event::FingerLifted { id, .. }
                | touch::Event::FingerLost { id, .. },
            ) => s.finger.follows(id.0),
            _ => true,
        };
        let mut down = s.pressed.filter(|_| first).unwrap_or(drawn);
        let moved = match event {
            Event::Touch(touch::Event::FingerPressed { id, position }) if !s.finger.held() => {
                s.finger.down(id.0, position.y, now);
                (s.from, s.aside) = (*position, false);
                down = drawn;
                s.pressed = Some(down);
                Moved::Pass
            }
            Event::Mouse(mouse::Event::ButtonPressed(_)) if s.pressed.is_none() => {
                s.pressed = Some(down);
                Moved::Pass
            }
            Event::Mouse(mouse::Event::ButtonReleased(_)) if !s.finger.held() => {
                s.pressed = None;
                Moved::Pass
            }
            Event::Touch(touch::Event::FingerMoved { id, position }) => {
                let moved = s.finger.moved(id.0, position.y, now);
                if let Moved::Began(_) = moved {
                    let way = *position - s.from;
                    s.aside = way.x.abs() > way.y.abs();
                }
                moved
            }
            Event::Touch(
                touch::Event::FingerLifted { id, .. } | touch::Event::FingerLost { id, .. },
            ) if s.finger.follows(id.0) => {
                let speed = s.finger.speed(now);
                (s.finger, s.pressed) = (Drag::default(), None);
                if std::mem::take(&mut s.pulls) {
                    // (One the system took, for a gesture of its own, let go of nothing.)
                    let lifted = matches!(event, Event::Touch(touch::Event::FingerLifted { .. }));
                    if s.slide.drop(speed) && lifted {
                        shell.publish(self.close.clone());
                    }
                    shell.request_redraw();
                    shell.capture_event();
                    return;
                }
                Moved::Pass
            }
            _ => Moved::Pass,
        };
        if s.pulls {
            if let Moved::Began(by) | Moved::By(by) = moved {
                s.slide.drag(by);
                shell.request_redraw();
            }
            // Nor is anything in it for another finger until this one lets go.
            if matches!(event, Event::Touch(_)) {
                shell.capture_event();
                return;
            }
        }

        let place = sheet.bounds();
        let (inner, inside) = (up_by(down, event), cursor - down);
        let seen = *viewport - down;
        forward!(self, tree, &inner, sheet, inside, renderer, clipboard, shell, &seen);
        if shell.is_event_captured() {
            return;
        }
        let s = tree.state.downcast_mut::<State>();
        match event {
            // The finger goes down, and nothing in the sheet goes with it: the sheet does, from
            // here, and what the finger pressed in it is not tapped.
            Event::Touch(touch::Event::FingerMoved { id, position }) => {
                let by = match moved {
                    Moved::Began(by) | Moved::By(by) if !s.aside => by,
                    _ => return,
                };
                if by > 0.0 {
                    (s.pulls, s.pressed) = (true, None);
                    s.slide.hold();
                    let lost = Event::Touch(touch::Event::FingerLost {
                        id: *id,
                        position: *position - down,
                    });
                    forward!(self, tree, &lost, sheet, inside, renderer, clipboard, shell, &seen);
                    shell.capture_event();
                }
            }
            Event::Touch(touch::Event::FingerPressed { .. })
            | Event::Mouse(mouse::Event::ButtonPressed(
                mouse::Button::Left | mouse::Button::Right,
            )) => {
                // Beside the sheet, and not where it will be in a moment.
                let beside = !cursor.is_over(place) && !inside.is_over(place);
                if beside {
                    shell.publish(self.close.clone());
                }
                // A finger held still is a right press too (`pointed`), which nothing in the
                // sheet has a menu for: said to be taken, the finger could not move the sheet
                // any more.
                let held = Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Right));
                if beside || *event != held {
                    shell.capture_event();
                }
            }
            _ => {}
        }
    }

    /// While it is in, the window under it knows nothing of the pointer.
    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &iced::Renderer,
    ) -> mouse::Interaction {
        let Some(sheet) = layout.children().next().filter(|_| self.open) else {
            return mouse::Interaction::None;
        };
        let down = self.down(tree.state.downcast_ref());
        let own = self.content.as_widget().mouse_interaction(
            &tree.children[0],
            sheet,
            cursor - down,
            &(*viewport - down),
            renderer,
        );
        match own {
            mouse::Interaction::None if cursor.is_over(layout.bounds()) => mouse::Interaction::Idle,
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
        let s = tree.state.downcast_ref::<State>();
        let (window, shown) = (layout.bounds(), s.slide.shown());
        let Some(sheet) = layout.children().next().filter(|_| shown > 0.0) else {
            return;
        };
        let dim = Color {
            a: SCRIM * shown,
            ..Color::BLACK
        };
        renderer.fill_quad(
            renderer::Quad {
                bounds: window,
                ..Default::default()
            },
            dim,
        );
        // The box goes on under the window's edge, so one with fewer lines than a moment ago,
        // still above its place, has no gap under it. On a phone its sides are off the screen
        // too, and only the hairline along its top shows.
        let down = self.down(s);
        let place = sheet.bounds();
        let off = if place.width >= window.width {
            2.0
        } else {
            0.0
        };
        let top = place.y + down.y;
        let under = window.y + window.height + 1.0;
        renderer.fill_quad(
            renderer::Quad {
                bounds: Rectangle {
                    x: place.x - off,
                    y: top,
                    width: place.width + 2.0 * off,
                    height: (under - top).max(0.0),
                },
                border: Border {
                    color: self.tokens.overlay_edge,
                    width: 1.0,
                    radius: border::top(RADIUS),
                },
                ..Default::default()
            },
            self.tokens.overlay,
        );
        renderer.with_translation(down, |renderer| {
            self.content.as_widget().draw(
                &tree.children[0],
                renderer,
                theme,
                style,
                sheet,
                // (What the finger pressed keeps its tint, `pressed`.)
                cursor - s.pressed.unwrap_or(down),
                &(*viewport - down),
            );
        });
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &iced::Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
        let down = self.down(tree.state.downcast_ref());
        let sheet = layout.children().next().filter(|_| self.open)?;
        self.content.as_widget_mut().overlay(
            &mut tree.children[0],
            sheet,
            renderer,
            viewport,
            translation + down,
        )
    }
}

impl<'a, Message: Clone + 'a> From<BottomSheet<'a, Message>> for Element<'a, Message> {
    fn from(sheet: BottomSheet<'a, Message>) -> Self {
        Element::new(sheet)
    }
}

/// How far down the sheet in a window's `tree` is drawn, and how much of it shows; none where
/// there is no sheet.
#[cfg(test)]
pub(crate) fn place(tree: &Tree) -> Option<(f32, f32)> {
    if tree.tag == tree::Tag::of::<State>() {
        let s = tree.state.downcast_ref::<State>();
        return Some((s.slide.at(), s.slide.shown()));
    }
    tree.children.iter().find_map(place)
}
