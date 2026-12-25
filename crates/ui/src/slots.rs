//! A widget that places each child at a point of its own: the result list's rows, each in a
//! slot it keeps while it stays on screen. Unlike a column, a child's place does not follow
//! its index, so a row keeps its index (and with it its laid-out text) as the list scrolls.
//! Unlike a stack, it draws every child in one layer, its own, bounded by the widget.

use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer;
use iced::advanced::widget::{tree, Operation, Tree, Widget};
use iced::advanced::{overlay, Clipboard, Shell};
use iced::{mouse, Element, Event, Length, Point, Rectangle, Size, Vector};

pub struct Slots<'a, Message, Theme, Renderer> {
    /// Each child with where its top left goes, and its width.
    children: Vec<Element<'a, Message, Theme, Renderer>>,
    places: Vec<(Point, f32)>,
}

impl<'a, Message, Theme, Renderer> Slots<'a, Message, Theme, Renderer>
where
    Renderer: iced::advanced::Renderer,
{
    pub fn new() -> Self {
        Slots {
            children: Vec::new(),
            places: Vec::new(),
        }
    }

    /// Add a child `width` wide with its top left at `at`.
    pub fn push(
        mut self,
        child: impl Into<Element<'a, Message, Theme, Renderer>>,
        at: Point,
        width: f32,
    ) -> Self {
        self.children.push(child.into());
        self.places.push((at, width));
        self
    }
}

impl<Message, Theme, Renderer> Widget<Message, Theme, Renderer>
    for Slots<'_, Message, Theme, Renderer>
where
    Renderer: iced::advanced::Renderer,
{
    fn children(&self) -> Vec<Tree> {
        self.children.iter().map(Tree::new).collect()
    }

    fn diff(&self, tree: &mut Tree) {
        tree.diff_children(&self.children);
    }

    fn tag(&self) -> tree::Tag {
        tree::Tag::stateless()
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let size = limits.max();
        let nodes = self
            .children
            .iter_mut()
            .zip(&mut tree.children)
            .zip(&self.places)
            .map(|((child, tree), &(at, width))| {
                let child_limits = layout::Limits::new(Size::ZERO, Size::new(width, f32::INFINITY));
                child
                    .as_widget_mut()
                    .layout(tree, renderer, &child_limits)
                    .move_to(at)
            })
            .collect();
        layout::Node::with_children(size, nodes)
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &Renderer,
        operation: &mut dyn Operation,
    ) {
        operation.container(None, layout.bounds());
        operation.traverse(&mut |operation| {
            for ((child, state), layout) in self
                .children
                .iter_mut()
                .zip(&mut tree.children)
                .zip(layout.children())
            {
                child
                    .as_widget_mut()
                    .operate(state, layout, renderer, operation);
            }
        });
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        // A row partly scrolled out lies outside the list: the pointer there is over
        // something else.
        let cursor = within(cursor, layout);
        for ((child, state), layout) in self
            .children
            .iter_mut()
            .zip(&mut tree.children)
            .zip(layout.children())
        {
            child.as_widget_mut().update(
                state, event, layout, cursor, renderer, clipboard, shell, viewport,
            );
        }
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        let cursor = within(cursor, layout);
        self.children
            .iter()
            .zip(&tree.children)
            .zip(layout.children())
            .map(|((child, state), layout)| {
                child
                    .as_widget()
                    .mouse_interaction(state, layout, cursor, viewport, renderer)
            })
            .max()
            .unwrap_or_default()
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        let Some(clip) = layout.bounds().intersection(viewport) else {
            return;
        };
        let cursor = within(cursor, layout);
        // Text is cut to the viewport it is given, but quads and pictures are cut only to
        // their layer: a row partly scrolled out drew its match highlight, its hover or
        // selection box and its icon over what lies above or below the list. One layer for
        // all the rows, bounded by the list, cuts everything at its edge.
        renderer.with_layer(clip, |renderer| {
            for ((child, state), layout) in self
                .children
                .iter()
                .zip(&tree.children)
                .zip(layout.children())
                .filter(|(_, layout)| layout.bounds().intersects(&clip))
            {
                child
                    .as_widget()
                    .draw(state, renderer, theme, style, layout, cursor, &clip);
            }
        });
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        overlay::from_children(
            &mut self.children,
            tree,
            layout,
            renderer,
            viewport,
            translation,
        )
    }
}

fn within(cursor: mouse::Cursor, layout: Layout<'_>) -> mouse::Cursor {
    if cursor.is_over(layout.bounds()) {
        cursor
    } else {
        mouse::Cursor::Unavailable
    }
}

impl<'a, Message, Theme, Renderer> From<Slots<'a, Message, Theme, Renderer>>
    for Element<'a, Message, Theme, Renderer>
where
    Message: 'a,
    Theme: 'a,
    Renderer: iced::advanced::Renderer + 'a,
{
    fn from(s: Slots<'a, Message, Theme, Renderer>) -> Self {
        Element::new(s)
    }
}
