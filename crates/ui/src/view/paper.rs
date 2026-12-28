//! What lies over the picture of a PDF's page: the marks of words found, and its text, which has no
//! ink of its own, to select (`select`).

use std::sync::Arc;

use dizzy_preview::pdf::PageText;
use iced::advanced::widget::{tree, Operation, Tree};
use iced::advanced::{layout, renderer, Layout, Renderer as _, Widget};
use iced::{mouse, Length, Point, Rectangle, Size};

use super::*;
use crate::select::{self, Pos, Told, Unit};

/// It fills the page's place. The marks are boxes in parts of the page's size, each with whether it
/// is of the current match.
pub(super) struct Paper {
    pub t: Tokens,
    pub page: usize,
    pub marks: Vec<(Rectangle, bool)>,
    pub text: Option<Arc<PageText>>,
}

/// `p`, in the page's place, in parts of its size.
fn parts(p: Point, size: Size) -> (f32, f32) {
    (p.x / size.width.max(1.0), p.y / size.height.max(1.0))
}

impl Paper {
    /// What `unit` takes at `p`: of the line there.
    fn at(&self, p: Point, size: Size, unit: Unit) -> Option<(Pos, Pos)> {
        let text = self.text.as_ref()?;
        let (x, y) = parts(p, size);
        let at = text.nearest(x, y)?;
        let line = text.line(at);
        let from = line.start;
        let (mut a, mut b) = unit.at(self.page, 0, &text.text[line], at - from);
        a.at += from;
        b.at += from;
        Some((a, b))
    }
}

impl Widget<Message, iced::Theme, iced::Renderer> for Paper {
    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<Told>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(Told::default())
    }

    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, Length::Fill)
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        _: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let told = tree.state.downcast_mut::<Told>();
        told.id = (self.page, 0);
        #[cfg(test)]
        {
            told.text = self.text.iter().map(|t| t.text.as_str()).collect();
        }
        layout::Node::new(limits.max())
    }

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        _: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        if self.text.is_some() {
            let b = layout.bounds();
            let told = tree.state.downcast_mut::<Told>();
            told.operate(operation, b, |p, unit| self.at(p, b.size(), unit));
        }
    }

    fn mouse_interaction(
        &self,
        _: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _: &Rectangle,
        _: &iced::Renderer,
    ) -> mouse::Interaction {
        let over = |p: Point| {
            let (x, y) = parts(p, layout.bounds().size());
            self.text.as_ref().is_some_and(|text| text.is_over(x, y))
        };
        match cursor.position_in(layout.bounds()) {
            Some(p) if over(p) => mouse::Interaction::Text,
            _ => mouse::Interaction::None,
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
        _: &Rectangle,
    ) {
        let page = layout.bounds();
        let scaled = |b: Rectangle| Rectangle {
            x: b.x * page.width,
            y: b.y * page.height,
            width: b.width * page.width,
            height: b.height * page.height,
        };
        for (m, on) in &self.marks {
            let mark = renderer::Quad {
                bounds: scaled(*m).expand(1.0) + (page.position() - Point::ORIGIN),
                border: styles::hit_edge(self.t, *on),
                ..renderer::Quad::default()
            };
            renderer.fill_quad(mark, styles::PAGE_MARK);
        }
        let Some(text) = &self.text else { return };
        let told = tree.state.downcast_ref::<Told>();
        let Some((from, to)) = told.part(text.end()) else {
            return;
        };
        let spots = text.spots(from, to).into_iter();
        let mut boxes: Vec<Rectangle> = Vec::new();
        for mut b in spots.map(crate::preview::on_paper).map(scaled) {
            // Lines close to each other reach into one another, which would show twice as dark.
            if let Some(over) = boxes.last().and_then(|last| last.intersection(&b)) {
                if over.y == b.y {
                    b.y += over.height;
                    b.height -= over.height;
                }
            }
            boxes.push(b);
        }
        select::show(renderer, self.t, page.position(), &boxes);
    }
}
