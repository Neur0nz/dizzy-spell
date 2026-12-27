//! Moving through Settings with the keyboard: Tab and Shift+Tab step from control to
//! control, Space or Enter acts on the one in focus, and a ring shows where focus is.
//!
//! iced's buttons cannot take focus, so `ringed` wraps a control that is clicked (a button,
//! a switch) in one that can: a `Focusable` that draws a ring round the control while
//! focused, and clicks the middle of it on Space or Enter. A pointer press anywhere takes
//! the ring away, as in a browser, where focus shown by the pointer is not drawn. iced's
//! `focus_next` walks every window, and the hidden summon window's query field would take
//! part, so the steps here run only inside one container (`scope`). After a step the page
//! scrolls the control into view.

use std::sync::Arc;

use iced::advanced::renderer;
use iced::advanced::widget::operation::{self, Focusable, Outcome, Scrollable};
use iced::advanced::widget::{tree, Id, Operation, Tree, Widget};
use iced::advanced::{Clipboard, Layout, Shell};
use iced::keyboard::{self, key::Named, Key};
use iced::{mouse, Border, Color, Element, Event, Rectangle, Task, Vector};

use crate::wrap::forward;

/// How far the ring sits outside the control, and how thick it is.
pub const RING_GAP: f32 = 2.0;
pub const RING_W: f32 = 2.0;

/// The ring round a focused control of `bounds` with corners of `radius`.
pub fn ring(renderer: &mut iced::Renderer, bounds: Rectangle, radius: f32, colour: Color) {
    use iced::advanced::renderer::{Quad, Renderer as _};
    let out = RING_GAP + RING_W;
    renderer.fill_quad(
        Quad {
            bounds: Rectangle {
                x: bounds.x - out,
                y: bounds.y - out,
                width: bounds.width + 2.0 * out,
                height: bounds.height + 2.0 * out,
            },
            border: Border {
                color: colour,
                width: RING_W,
                radius: (radius + out).into(),
            },
            ..Quad::default()
        },
        Color::TRANSPARENT,
    );
}

/// Whether a control is focused; the state each focusable control keeps.
#[derive(Debug, Clone, Copy, Default)]
pub struct Focus(pub bool);

impl Focusable for Focus {
    fn is_focused(&self) -> bool {
        self.0
    }

    fn focus(&mut self) {
        self.0 = true;
    }

    fn unfocus(&mut self) {
        self.0 = false;
    }
}

/// Makes the operation to run over the whole window once a scoped one is done.
type Next = Arc<dyn Fn() -> Box<dyn Operation> + Send + Sync>;

/// `inner`, seeing only what is inside the container `scope`, and then `next`.
struct Scoped {
    inner: Box<dyn Operation>,
    scope: Id,
    next: Next,
    /// The container just met is the scope: its traversal is inside.
    entering: bool,
    inside: bool,
}

impl Scoped {
    fn new(inner: Box<dyn Operation>, scope: Id, next: Next) -> Scoped {
        Scoped {
            inner,
            scope,
            next,
            entering: false,
            inside: false,
        }
    }
}

impl Operation for Scoped {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        let was = self.inside;
        self.inside |= std::mem::take(&mut self.entering);
        operate(self);
        self.inside = was;
    }

    fn container(&mut self, id: Option<&Id>, bounds: Rectangle) {
        self.entering = id == Some(&self.scope);
        if self.inside {
            self.inner.container(id, bounds);
        }
    }

    fn focusable(&mut self, id: Option<&Id>, bounds: Rectangle, state: &mut dyn Focusable) {
        if self.inside {
            self.inner.focusable(id, bounds, state);
        }
    }

    fn scrollable(
        &mut self,
        id: Option<&Id>,
        bounds: Rectangle,
        content_bounds: Rectangle,
        translation: Vector,
        state: &mut dyn Scrollable,
    ) {
        if self.inside {
            self.inner
                .scrollable(id, bounds, content_bounds, translation, state);
        }
    }

    fn finish(&self) -> Outcome<()> {
        match self.inner.finish() {
            Outcome::Chain(inner) => Outcome::Chain(Box::new(Scoped::new(
                inner,
                self.scope.clone(),
                self.next.clone(),
            ))),
            Outcome::None | Outcome::Some(()) => Outcome::Chain((self.next)()),
        }
    }
}

/// Where the page must scroll to show the focused control whole, if it must: the focused
/// control's bounds and the page's. Only a control inside the page, inside `scope`, counts;
/// one beside the page (the section list, the header) always shows. (It tracks both
/// itself: `Scoped` keeps its inner operation's own `traverse` from running.)
struct Reveal {
    scope: Id,
    page: Id,
    view: Option<(Rectangle, f32)>,
    focused: Option<Rectangle>,
    /// The container or scrollable just met is the scope or the page: its traversal is
    /// inside it.
    entering: Option<Region>,
    in_scope: bool,
    in_page: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Region {
    Scope,
    Page,
}

impl Reveal {
    fn new(scope: Id, page: Id) -> Reveal {
        Reveal {
            scope,
            page,
            view: None,
            focused: None,
            entering: None,
            in_scope: false,
            in_page: false,
        }
    }
}

/// Room kept above and below a control scrolled into view.
const REVEAL_PAD: f32 = 24.0;

impl Operation<f32> for Reveal {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<f32>)) {
        let was = (self.in_scope, self.in_page);
        match self.entering.take() {
            Some(Region::Scope) => self.in_scope = true,
            Some(Region::Page) => self.in_page = true,
            None => {}
        }
        operate(self);
        (self.in_scope, self.in_page) = was;
    }

    fn container(&mut self, id: Option<&Id>, _bounds: Rectangle) {
        self.entering = (id == Some(&self.scope)).then_some(Region::Scope);
    }

    fn scrollable(
        &mut self,
        id: Option<&Id>,
        bounds: Rectangle,
        _content_bounds: Rectangle,
        translation: Vector,
        _state: &mut dyn Scrollable,
    ) {
        self.entering = None;
        if self.in_scope && id == Some(&self.page) {
            self.entering = Some(Region::Page);
            self.view = Some((bounds, translation.y));
        }
    }

    fn focusable(&mut self, _id: Option<&Id>, bounds: Rectangle, state: &mut dyn Focusable) {
        if state.is_focused() && self.in_page {
            self.focused = Some(bounds);
        }
    }

    fn finish(&self) -> Outcome<f32> {
        let (Some((view, offset)), Some(f)) = (self.view, self.focused) else {
            return Outcome::None;
        };
        // A control inside the page is laid out as if the page were not scrolled.
        let top = f.y - view.y;
        let bottom = top + f.height;
        if top < offset + REVEAL_PAD {
            Outcome::Some((top - REVEAL_PAD).max(0.0))
        } else if bottom > offset + view.height - REVEAL_PAD {
            Outcome::Some(bottom - view.height + REVEAL_PAD)
        } else {
            Outcome::None
        }
    }
}

/// A step of focus: the first pass counts the controls and finds the focused one, the
/// second focuses the next (the previous with `forward` false). Unlike iced's
/// `focus_next`, it goes round from the last control to the first, so Tab never lands
/// nowhere.
struct Walk {
    forward: bool,
    total: usize,
    focused: Option<usize>,
}

impl Operation for Walk {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn focusable(&mut self, _id: Option<&Id>, _bounds: Rectangle, state: &mut dyn Focusable) {
        if state.is_focused() {
            self.focused = Some(self.total);
        }
        self.total += 1;
    }

    fn finish(&self) -> Outcome<()> {
        let n = self.total;
        if n == 0 {
            return Outcome::None;
        }
        let target = match (self.focused, self.forward) {
            (None, true) => 0,
            (None, false) => n - 1,
            (Some(f), true) => (f + 1) % n,
            (Some(f), false) => (f + n - 1) % n,
        };
        Outcome::Chain(Box::new(Move { target, at: 0 }))
    }
}

/// The second pass of `Walk`: focus control `target`, and only it.
struct Move {
    target: usize,
    at: usize,
}

impl Operation for Move {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn focusable(&mut self, _id: Option<&Id>, _bounds: Rectangle, state: &mut dyn Focusable) {
        if self.at == self.target {
            state.focus();
        } else {
            state.unfocus();
        }
        self.at += 1;
    }
}

/// Move focus to the next control inside `scope` (the previous with `forward` false), then
/// scroll the scrollable `page` so that it shows, all in one frame. `scroll` makes the scroll.
pub fn step<M: Send + 'static>(
    scope: Id,
    page: Id,
    forward: bool,
    scroll: fn(f32) -> Box<dyn Operation>,
) -> Task<M> {
    iced::advanced::widget::operate(step_in(scope, page, forward, scroll)).discard()
}

fn step_in(
    scope: Id,
    page: Id,
    forward: bool,
    scroll: fn(f32) -> Box<dyn Operation>,
) -> Box<dyn Operation> {
    let walk = Walk {
        forward,
        total: 0,
        focused: None,
    };
    let shown = scope.clone();
    let next = move || shows(shown.clone(), page.clone(), scroll);
    Box::new(Scoped::new(Box::new(walk), scope, Arc::new(next)))
}

/// Scroll the scrollable `page` so that the control in focus inside `scope` shows whole, if
/// it does not: after the window shrank under it, as when a phone's keyboard comes up over
/// the field being typed in. `scroll` makes the scroll.
pub fn reveal<M: Send + 'static>(
    scope: Id,
    page: Id,
    scroll: fn(f32) -> Box<dyn Operation>,
) -> Task<M> {
    iced::advanced::widget::operate(shows(scope, page, scroll)).discard()
}

/// `Reveal`, and then the scroll it finds, if any.
fn shows(scope: Id, page: Id, scroll: fn(f32) -> Box<dyn Operation>) -> Box<dyn Operation> {
    Box::new(operation::then(Reveal::new(scope, page), scroll))
}

/// `content`, a control that acts on a click, taking part in Tab's steps: ringed in
/// `colour` with corners of `radius` while focused, and clicked by Space or Enter.
pub fn ringed<'a, Message: 'a>(
    radius: f32,
    colour: Color,
    content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    Element::new(Ringed {
        radius,
        colour,
        keys: true,
        content: content.into(),
    })
}

/// `ringed`, but Space and Enter pass it by: for a control that is busy with the keys
/// itself, such as the shortcut recorder while it records (the keys are the shortcut).
pub fn ringed_deaf<'a, Message: 'a>(
    radius: f32,
    colour: Color,
    content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    Element::new(Ringed {
        radius,
        colour,
        keys: false,
        content: content.into(),
    })
}

struct Ringed<'a, Message> {
    radius: f32,
    colour: Color,
    /// Space and Enter click it while it has focus.
    keys: bool,
    content: Element<'a, Message>,
}

/// Whether `event` is the press of a key that acts on the control in focus.
fn acts(event: &Event) -> bool {
    matches!(
        event,
        Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, repeat, .. })
            if !repeat
                && matches!(key, Key::Named(Named::Space | Named::Enter))
                && !modifiers.control()
                && !modifiers.alt()
                && !modifiers.logo()
    )
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for Ringed<'_, Message> {
    crate::wrap::passes!(children, size, layout, mouse_interaction, overlay);

    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Focus>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Focus::default())
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        operation.focusable(None, layout.bounds(), tree.state.downcast_mut::<Focus>());
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, operation);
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
        let focus = tree.state.downcast_mut::<Focus>();
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(_))
            | Event::Touch(iced::touch::Event::FingerPressed { .. })
                if focus.0 =>
            {
                focus.0 = false;
                shell.request_redraw();
            }
            _ if focus.0 && self.keys && acts(event) => {
                // A click in the middle of the control, as the pointer would make it. Each
                // half goes through a shell of its own: a button captures its press, and
                // would ignore a release that came in an already captured shell.
                let middle = mouse::Cursor::Available(layout.bounds().center());
                for click in [
                    mouse::Event::ButtonPressed(mouse::Button::Left),
                    mouse::Event::ButtonReleased(mouse::Button::Left),
                ] {
                    let mut published = Vec::new();
                    let mut half = Shell::new(&mut published);
                    forward!(
                        self,
                        tree,
                        &Event::Mouse(click),
                        layout,
                        middle,
                        renderer,
                        clipboard,
                        &mut half,
                        viewport
                    );
                    shell.merge(half, |m| m);
                }
                shell.capture_event();
                shell.request_redraw();
                return;
            }
            _ => {}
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
        self.content.as_widget().draw(
            &tree.children[0],
            renderer,
            theme,
            style,
            layout,
            cursor,
            viewport,
        );
        if tree.state.downcast_ref::<Focus>().0 {
            ring(renderer, layout.bounds(), self.radius, self.colour);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in for a widget tree: what each widget's `operate` would report.
    enum Node {
        Control(usize),
        Container(Option<Id>, Vec<Node>),
        Page(Id, Rectangle, f32, Vec<Node>),
    }

    fn at(y: f32, height: f32) -> Rectangle {
        Rectangle {
            x: 0.0,
            y,
            width: 100.0,
            height,
        }
    }

    /// Walk `nodes` as iced's widgets would, the controls' focus in `focus` and their
    /// bounds `at(100 * i, 30)`.
    fn walk<T>(op: &mut dyn Operation<T>, nodes: &[Node], focus: &mut [Focus]) {
        for n in nodes {
            match n {
                Node::Control(i) => op.focusable(None, at(100.0 * *i as f32, 30.0), &mut focus[*i]),
                Node::Container(id, kids) => {
                    op.container(id.as_ref(), at(0.0, 1000.0));
                    op.traverse(&mut |op| walk(op, kids, focus));
                }
                Node::Page(id, view, y, kids) => {
                    struct Still;
                    impl Scrollable for Still {
                        fn snap_to(
                            &mut self,
                            _: iced::widget::scrollable::RelativeOffset<Option<f32>>,
                        ) {
                        }
                        fn scroll_to(
                            &mut self,
                            _: iced::widget::scrollable::AbsoluteOffset<Option<f32>>,
                        ) {
                        }
                        fn scroll_by(
                            &mut self,
                            _: iced::widget::scrollable::AbsoluteOffset,
                            _: Rectangle,
                            _: Rectangle,
                        ) {
                        }
                    }
                    op.scrollable(
                        Some(id),
                        *view,
                        at(0.0, 2000.0),
                        Vector::new(0.0, *y),
                        &mut Still,
                    );
                    op.traverse(&mut |op| walk(op, kids, focus));
                }
            }
        }
    }

    /// Run `op` over `nodes` to its end, chained passes included.
    fn run<T>(op: Box<dyn Operation<T>>, nodes: &[Node], focus: &mut [Focus]) -> Option<T> {
        let mut op = op;
        loop {
            walk(op.as_mut(), nodes, focus);
            match op.finish() {
                Outcome::None => return None,
                Outcome::Some(v) => return Some(v),
                Outcome::Chain(next) => op = next,
            }
        }
    }

    fn screen() -> (Id, Vec<Node>) {
        let scope = Id::new("scope");
        let nodes = vec![
            // The query field of the window under the screen.
            Node::Control(0),
            Node::Container(
                Some(scope.clone()),
                vec![
                    Node::Control(1),
                    Node::Container(None, vec![Node::Control(2)]),
                    Node::Control(3),
                ],
            ),
            Node::Control(4),
        ];
        (scope, nodes)
    }

    fn step_once(scope: &Id, nodes: &[Node], focus: &mut [Focus], forward: bool) {
        run(
            step_in(scope.clone(), Id::new("page"), forward, scrolled),
            nodes,
            focus,
        );
    }

    thread_local! {
        static SCROLLED: std::cell::Cell<Option<f32>> = const { std::cell::Cell::new(None) };
    }

    fn scrolled(y: f32) -> Box<dyn Operation> {
        struct Done;
        impl Operation for Done {
            fn traverse(&mut self, _: &mut dyn FnMut(&mut dyn Operation)) {}
        }
        SCROLLED.set(Some(y));
        Box::new(Done)
    }

    /// The step and the scroll that shows it are one operation, and so one frame.
    #[test]
    fn a_step_out_of_view_scrolls_there_at_once() {
        let nodes = vec![Node::Container(
            Some(Id::new("scope")),
            vec![Node::Page(
                Id::new("page"),
                at(0.0, 300.0),
                0.0,
                (0..10).map(Node::Control).collect(),
            )],
        )];
        let mut focus = [Focus(false); 10];
        focus[1].0 = true;
        step_once(&Id::new("scope"), &nodes, &mut focus, true);
        assert_eq!((focused(&focus), SCROLLED.take()), (vec![2], None));
        step_once(&Id::new("scope"), &nodes, &mut focus, true);
        assert_eq!(focused(&focus), vec![3]);
        assert_eq!(SCROLLED.take(), Some(330.0 - 300.0 + REVEAL_PAD));
    }

    fn focused(focus: &[Focus]) -> Vec<usize> {
        (0..focus.len()).filter(|i| focus[*i].0).collect()
    }

    #[test]
    fn tab_steps_only_through_the_scope_and_wraps_round() {
        let (scope, nodes) = screen();
        let mut focus = [
            Focus(true),
            Focus(false),
            Focus(false),
            Focus(false),
            Focus(false),
        ];
        step_once(&scope, &nodes, &mut focus, false);
        assert_eq!(
            focused(&focus),
            vec![0, 3],
            "Shift+Tab first: the last control"
        );
        focus[3].0 = false;
        step_once(&scope, &nodes, &mut focus, true);
        // The field outside keeps its own focus; inside, the first control takes it.
        assert_eq!(focused(&focus), vec![0, 1]);
        step_once(&scope, &nodes, &mut focus, true);
        assert_eq!(focused(&focus), vec![0, 2], "into a nested container");
        step_once(&scope, &nodes, &mut focus, true);
        step_once(&scope, &nodes, &mut focus, true);
        assert_eq!(
            focused(&focus),
            vec![0, 1],
            "past the last back to the first"
        );
        step_once(&scope, &nodes, &mut focus, false);
        assert_eq!(focused(&focus), vec![0, 3], "Shift+Tab goes back round");
    }

    fn reveal(view: Rectangle, offset: f32, control: usize) -> Option<f32> {
        let page = Id::new("page");
        let scope = Id::new("scope");
        let nodes = vec![Node::Container(
            Some(scope.clone()),
            vec![
                Node::Page(
                    page.clone(),
                    view,
                    offset,
                    (0..10).map(Node::Control).collect(),
                ),
                // Beside the page, as the section list is: at y 1000, never scrolled to.
                Node::Container(None, vec![Node::Control(10)]),
            ],
        )];
        let mut focus = [Focus(false); 11];
        focus[control].0 = true;
        run(Box::new(Reveal::new(scope, page)), &nodes, &mut focus)
    }

    #[test]
    fn a_control_out_of_view_is_scrolled_in_with_room_round_it() {
        // The page shows content 0..300 from y 0; control i sits at 100 i, 30 high.
        let view = at(0.0, 300.0);
        assert_eq!(reveal(view, 0.0, 1), None, "in view: the page stays");
        assert_eq!(
            reveal(view, 0.0, 5),
            Some(530.0 - 300.0 + REVEAL_PAD),
            "below"
        );
        assert_eq!(reveal(view, 600.0, 2), Some(200.0 - REVEAL_PAD), "above");
        assert_eq!(reveal(view, 300.0, 0), Some(0.0), "never above the top");
        // A page placed lower in the window counts from its own top.
        assert_eq!(
            reveal(at(50.0, 300.0), 0.0, 3),
            Some(330.0 - 50.0 - 300.0 + REVEAL_PAD)
        );
        assert_eq!(reveal(view, 0.0, 10), None, "beside the page: it stays");
    }

    #[test]
    fn space_and_enter_act_but_not_as_shortcuts() {
        let press = |key: Key, modifiers: keyboard::Modifiers| {
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: key.clone(),
                modified_key: key,
                physical_key: keyboard::key::Physical::Code(keyboard::key::Code::Space),
                location: keyboard::Location::Standard,
                modifiers,
                text: None,
                repeat: false,
            })
        };
        let none = keyboard::Modifiers::empty();
        assert!(acts(&press(Key::Named(Named::Space), none)));
        assert!(acts(&press(Key::Named(Named::Enter), none)));
        assert!(acts(&press(
            Key::Named(Named::Enter),
            keyboard::Modifiers::SHIFT
        )));
        assert!(!acts(&press(
            Key::Named(Named::Enter),
            keyboard::Modifiers::CTRL
        )));
        assert!(!acts(&press(Key::Named(Named::Tab), none)));
        assert!(!acts(&press(Key::Character("a".into()), none)));
    }
}
