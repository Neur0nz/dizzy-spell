//! What a widget that wraps another does as the wrapped one does.
//!
//! The app has several widgets that change one thing about their content (an eased tint, a
//! focus ring, a press told with its place) and leave the rest to it. `passes!`, inside their
//! `impl Widget`, writes the methods that only hand the call on to `self.content`, the one
//! child. Each widget writes the others itself, so its file shows only what it changes.

/// The named methods of `Widget`, each handing its call on to `self.content`. `children` is
/// `diff` too, and `size` is `size_hint`. After `same:` the wrapper keeps no state of its own
/// and has its content's place in the tree, `tag` and `state` with it.
macro_rules! passes {
    (same: $($method:ident),* $(,)?) => { $($crate::wrap::pass! { same $method })* };
    ($($method:ident),* $(,)?) => { $($crate::wrap::pass! { child $method })* };
}

/// Inside a wrapper's own `update`: hand an event on to `self.content`, the one child.
macro_rules! forward {
    ($self:ident, $tree:expr, $($argument:expr),+ $(,)?) => {
        $self
            .content
            .as_widget_mut()
            .update(&mut $tree.children[0], $($argument),+)
    };
}

/// The content's tree within the wrapper's.
macro_rules! inner {
    (child $tree:ident) => {
        $tree.children[0]
    };
    (same $tree:ident) => {
        *$tree
    };
}

macro_rules! pass {
    (same tag) => {
        fn tag(&self) -> iced::advanced::widget::tree::Tag {
            self.content.as_widget().tag()
        }

        fn state(&self) -> iced::advanced::widget::tree::State {
            self.content.as_widget().state()
        }
    };
    (same children) => {
        fn children(&self) -> Vec<iced::advanced::widget::Tree> {
            self.content.as_widget().children()
        }

        fn diff(&self, tree: &mut iced::advanced::widget::Tree) {
            self.content.as_widget().diff(tree);
        }
    };
    (child children) => {
        fn children(&self) -> Vec<iced::advanced::widget::Tree> {
            vec![iced::advanced::widget::Tree::new(&self.content)]
        }

        fn diff(&self, tree: &mut iced::advanced::widget::Tree) {
            tree.diff_children(std::slice::from_ref(&self.content));
        }
    };
    ($at:ident size) => {
        fn size(&self) -> iced::Size<iced::Length> {
            self.content.as_widget().size()
        }

        fn size_hint(&self) -> iced::Size<iced::Length> {
            self.content.as_widget().size_hint()
        }
    };
    ($at:ident layout) => {
        fn layout(
            &mut self,
            tree: &mut iced::advanced::widget::Tree,
            renderer: &iced::Renderer,
            limits: &iced::advanced::layout::Limits,
        ) -> iced::advanced::layout::Node {
            self.content
                .as_widget_mut()
                .layout(&mut $crate::wrap::inner!($at tree), renderer, limits)
        }
    };
    ($at:ident operate) => {
        fn operate(
            &mut self,
            tree: &mut iced::advanced::widget::Tree,
            layout: iced::advanced::Layout<'_>,
            renderer: &iced::Renderer,
            operation: &mut dyn iced::advanced::widget::Operation,
        ) {
            self.content.as_widget_mut().operate(
                &mut $crate::wrap::inner!($at tree),
                layout,
                renderer,
                operation,
            );
        }
    };
    ($at:ident update) => {
        fn update(
            &mut self,
            tree: &mut iced::advanced::widget::Tree,
            event: &iced::Event,
            layout: iced::advanced::Layout<'_>,
            cursor: iced::mouse::Cursor,
            renderer: &iced::Renderer,
            clipboard: &mut dyn iced::advanced::Clipboard,
            shell: &mut iced::advanced::Shell<'_, Message>,
            viewport: &iced::Rectangle,
        ) {
            self.content.as_widget_mut().update(
                &mut $crate::wrap::inner!($at tree),
                event,
                layout,
                cursor,
                renderer,
                clipboard,
                shell,
                viewport,
            );
        }
    };
    ($at:ident mouse_interaction) => {
        fn mouse_interaction(
            &self,
            tree: &iced::advanced::widget::Tree,
            layout: iced::advanced::Layout<'_>,
            cursor: iced::mouse::Cursor,
            viewport: &iced::Rectangle,
            renderer: &iced::Renderer,
        ) -> iced::mouse::Interaction {
            self.content.as_widget().mouse_interaction(
                &$crate::wrap::inner!($at tree),
                layout,
                cursor,
                viewport,
                renderer,
            )
        }
    };
    ($at:ident draw) => {
        fn draw(
            &self,
            tree: &iced::advanced::widget::Tree,
            renderer: &mut iced::Renderer,
            theme: &iced::Theme,
            style: &iced::advanced::renderer::Style,
            layout: iced::advanced::Layout<'_>,
            cursor: iced::mouse::Cursor,
            viewport: &iced::Rectangle,
        ) {
            self.content.as_widget().draw(
                &$crate::wrap::inner!($at tree),
                renderer,
                theme,
                style,
                layout,
                cursor,
                viewport,
            );
        }
    };
    ($at:ident overlay) => {
        fn overlay<'b>(
            &'b mut self,
            tree: &'b mut iced::advanced::widget::Tree,
            layout: iced::advanced::Layout<'b>,
            renderer: &iced::Renderer,
            viewport: &iced::Rectangle,
            translation: iced::Vector,
        ) -> Option<iced::advanced::overlay::Element<'b, Message, iced::Theme, iced::Renderer>> {
            self.content.as_widget_mut().overlay(
                &mut $crate::wrap::inner!($at tree),
                layout,
                renderer,
                viewport,
                translation,
            )
        }
    };
}

pub(crate) use {forward, inner, pass, passes};
