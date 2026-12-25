//! Around a scrollable whose content wraps to its width: as the width changes, what was at the top
//! of the view stays there.
//!
//! Text above the view takes a line more or less as the window is resized, and a scrollable keeps
//! how far it is scrolled, so what the person was reading jumped up and down with each one. Here
//! the first thing in view (a text, a row) is noted at each frame, and once the content is laid out
//! at another width the scrollable is scrolled to have it where it was, before that is drawn.
//!
//! [`crate::tall`]'s rows are noted by their number, as only those near the view are made.

use std::any::Any;
use std::hash::{DefaultHasher, Hash, Hasher};

use iced::advanced::layout::{self, Layout};
use iced::advanced::widget::operation::scrollable::{AbsoluteOffset, Scrollable};
use iced::advanced::widget::{tree, Id, Operation, Tree, Widget};
use iced::advanced::{Clipboard, Shell};
use iced::{mouse, window, Element, Event, Rectangle, Vector};

use crate::tall;
use crate::wrap::forward;

/// `content`, a scrollable or what wraps one alone, with what it shows held as its width changes.
/// `width` is what the app made it for, which changes in a frame's second pass: the app hears of a
/// window's new width from the first.
pub fn steady<'a, Message: 'a>(
    width: f32,
    content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    Element::new(Steady {
        width,
        content: content.into(),
    })
}

fn near(a: f32, b: f32) -> bool {
    (a - b).abs() <= 1.0
}

struct Steady<'a, Message> {
    width: f32,
    content: Element<'a, Message>,
}

#[derive(Default)]
struct State {
    /// The width the content was last made for, and the one it was laid out at.
    width: (f32, f32),
    held: Option<Held>,
}

/// What stays in its place.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Held {
    what: What,
    /// How far down it, as a part of its height, the point that is held is.
    part: f32,
    /// Where that point is, down from the top of the view.
    y: f32,
    /// How far the content was scrolled then.
    offset: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum What {
    /// The text that hashes to `.0`, after `.1` others that read the same. Others may come and go
    /// with the width.
    Text(u64, usize),
    /// Container `.0` of `.1` in all, where there is no text in view.
    Container(usize, usize),
    /// Row `.0` of a `tall` column.
    Row(usize),
}

/// The scrollable.
#[derive(Clone, Copy)]
struct Seen {
    /// The height of the view.
    height: f32,
    /// Where the content starts, before it is scrolled, and its height.
    from: f32,
    high: f32,
    /// How far it is scrolled.
    offset: f32,
}

/// The scrollable, and where what is in it is.
#[derive(Default)]
struct Places {
    seen: Option<Seen>,
    /// The top and the height of each, down from the content's top.
    texts: Vec<(f32, f32)>,
    /// What each text hashes to.
    said: Vec<u64>,
    containers: Vec<(f32, f32)>,
    rows: Vec<(f32, f32)>,
    /// Scroll there.
    to: Option<f32>,
}

impl Places {
    /// `bounds` down from the content's top, if it is of the scrollable's content.
    fn within(&self, bounds: Rectangle) -> Option<(f32, f32)> {
        let seen = self.seen.filter(|_| self.to.is_none())?;
        Some((bounds.y - seen.from, bounds.height))
    }

    /// Where `held` is now.
    fn at(&self, held: &Held) -> Option<f32> {
        let (top, height) = match held.what {
            What::Text(said, others) => {
                let mut same = (self.said.iter().zip(&self.texts)).filter(|(s, _)| **s == said);
                *same.nth(others)?.1
            }
            What::Container(k, n) if n == self.containers.len() => *self.containers.get(k)?,
            What::Container(..) => return None,
            What::Row(i) => *self.rows.get(i)?,
        };
        Some(top + height * held.part)
    }

    /// Whether it is still scrolled to where `held` was noted, as far as its height now lets it.
    fn there(&self, held: &Held) -> bool {
        self.seen.is_some_and(|seen| {
            let most = (seen.high - seen.height).max(0.0);
            near(seen.offset, held.offset.min(most))
        })
    }

    /// What to hold: the first thing that starts in the upper half of the view, else the last that
    /// started above it and reaches into it. Nothing at the very top, which stays the top.
    fn hold(&self) -> Option<Held> {
        let Seen { height, offset, .. } = self.seen.filter(|seen| seen.offset > 0.0)?;
        let of = |all: &[(f32, f32)]| {
            let starts = |&(top, _): &(f32, f32)| top >= offset && top < offset + height / 2.0;
            let over = |&(top, height): &(f32, f32)| top < offset && top + height > offset;
            let first = all.iter().position(starts).map(|k| (k, 0.0));
            first.or_else(|| {
                let k = all.iter().rposition(over)?;
                Some((k, (offset - all[k].0) / all[k].1))
            })
        };
        let text = |k: usize| {
            let others = self.said[..k].iter().filter(|s| **s == self.said[k]);
            What::Text(self.said[k], others.count())
        };
        let containers = self.containers.len();
        let (what, part) = of(&self.rows)
            .map(|(i, part)| (What::Row(i), part))
            .or_else(|| of(&self.texts).map(|(k, part)| (text(k), part)))
            .or_else(|| {
                of(&self.containers).map(|(k, part)| (What::Container(k, containers), part))
            })?;
        let held = Held {
            what,
            part,
            y: 0.0,
            offset,
        };
        Some(Held {
            y: self.at(&held)? - offset,
            ..held
        })
    }
}

impl Operation for Places {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn container(&mut self, _: Option<&Id>, bounds: Rectangle) {
        self.containers.extend(self.within(bounds));
    }

    fn text(&mut self, _: Option<&Id>, bounds: Rectangle, text: &str) {
        if let Some(at) = self.within(bounds) {
            let mut said = DefaultHasher::new();
            text.hash(&mut said);
            self.said.push(said.finish());
            self.texts.push(at);
        }
    }

    fn scrollable(
        &mut self,
        _: Option<&Id>,
        bounds: Rectangle,
        content: Rectangle,
        translation: Vector,
        state: &mut dyn Scrollable,
    ) {
        // One inside it scrolls by itself.
        if self.seen.is_some() {
            return;
        }
        self.seen = Some(Seen {
            height: bounds.height,
            from: content.y,
            high: content.height,
            offset: translation.y,
        });
        if let Some(y) = self.to {
            state.scroll_to(AbsoluteOffset {
                x: None,
                y: Some(y),
            });
        }
    }

    fn custom(&mut self, _: Option<&Id>, bounds: Rectangle, state: &mut dyn Any) {
        let Some(known) = state.downcast_ref::<tall::Known>() else {
            return;
        };
        if let (Some(seen), true) = (self.seen, self.rows.is_empty()) {
            let from = bounds.y - seen.from;
            self.rows = known.rows().map(|(top, h)| (from + top, h)).collect();
        }
    }
}

impl<Message> Steady<'_, Message> {
    fn places(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        to: Option<f32>,
    ) -> Places {
        let mut places = Places {
            to,
            ..Places::default()
        };
        self.content
            .as_widget_mut()
            .operate(&mut tree.children[0], layout, renderer, &mut places);
        places
    }
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for Steady<'_, Message> {
    crate::wrap::passes!(children, size, operate, mouse_interaction, draw, overlay);

    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::default())
    }

    fn layout(
        &mut self,
        tree: &mut Tree,
        renderer: &iced::Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        let node = self
            .content
            .as_widget_mut()
            .layout(&mut tree.children[0], renderer, limits);
        let width = (self.width, node.size().width);
        let state = tree.state.downcast_mut::<State>();
        let was = std::mem::replace(&mut state.width, width);
        let Some(held) = state.held.filter(|_| was != width) else {
            return node;
        };
        let places = self.places(tree, Layout::new(&node), renderer, None);
        let at = places.at(&held).filter(|_| places.there(&held));
        let to = at.map(|at| (at - held.y).max(0.0));
        if let Some(to) = to {
            self.places(tree, Layout::new(&node), renderer, Some(to));
        }
        // The same thing is held at the same place until the person scrolls, whatever is rounded
        // or cut off at the ends on the way: narrower and back again, all is as it was.
        let state = tree.state.downcast_mut::<State>();
        state.held = to.map(|offset| Held { offset, ..held });
        node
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
        if let Event::Window(window::Event::RedrawRequested(_)) = event {
            let places = self.places(tree, layout, renderer, None);
            let held = &mut tree.state.downcast_mut::<State>().held;
            let still = held.is_some_and(|h| {
                places.there(&h) && places.at(&h).is_some_and(|at| near(at - h.y, h.offset))
            });
            if !still {
                *held = places.hold();
            }
        }
    }
}
