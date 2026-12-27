//! Around a text field: tells the window as what is typed goes to it, or no longer does. Keys
//! such as Enter and Tab reach the window whichever field has the focus (`keymap::on_event`), and
//! iced keeps the focus to itself.

use iced::advanced::widget::operation::{Focusable, Operation};
use iced::advanced::widget::{tree, Id, Tree, Widget};
use iced::advanced::{Clipboard, Layout, Shell};
use iced::keyboard::{self, key::Named, Key};
use iced::{mouse, Element, Event, Rectangle};

use crate::wrap::forward;

/// `field`, which says so (`say`) after an event that finds the focus come to it, or gone.
///
/// Not of the Esc that takes the focus from it: that key comes to the window as well, maybe some
/// events later, and the window is to know then whose it was.
pub fn focus_told<'a, Message: 'a>(
    field: impl Into<Element<'a, Message>>,
    say: fn(bool) -> Message,
) -> Element<'a, Message> {
    Element::new(Told {
        content: field.into(),
        say,
    })
}

struct Told<'a, Message> {
    content: Element<'a, Message>,
    say: fn(bool) -> Message,
}

/// What was last said, or need not be. A field that was away says it anew: the window may take it
/// to have the focus still.
#[derive(Default)]
struct Said(Option<bool>);

/// Whether the field has the focus.
struct Focused(bool);

impl Operation for Focused {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn focusable(&mut self, _id: Option<&Id>, _bounds: Rectangle, state: &mut dyn Focusable) {
        self.0 |= state.is_focused();
    }
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for Told<'_, Message> {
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
        tree::Tag::of::<Said>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Said::default())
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
        forward!(self, tree, event, layout, cursor, renderer, clipboard, shell, viewport);
        let esc = Key::Named(Named::Escape);
        let esc = matches!(event, Event::Keyboard(keyboard::Event::KeyPressed { key, .. }) if *key == esc);
        let mut now = Focused(false);
        let inner = &mut tree.children[0];
        let content = self.content.as_widget_mut();
        content.operate(inner, layout, renderer, &mut now);
        let said = tree.state.downcast_mut::<Said>();
        if said.0 != Some(now.0) {
            said.0 = Some(now.0);
            if !esc {
                shell.publish((self.say)(now.0));
            }
        }
    }
}
