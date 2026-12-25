//! The words of a search inside files, marked in the preview of a file it found.
//!
//! `Find` is what to look for, and part of what is asked of the preview (`preview::Ask`): the
//! loader reads on to the first match (`preview::load`), says where it is (`At`), and the views
//! mark every match in what they draw. A match is what the search takes for one
//! (`engine::TextWords`), so it may go over a line's end or have other accents.
//!
//! The views of long previews know where a match is only once they have laid out what is above
//! it. [`reveal`] has them do that and scrolls there, in the event before a frame, so the first
//! frame of a file already shows its first match.

use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use iced::advanced::text::Span;
use iced::advanced::widget::operation::scrollable::AbsoluteOffset;
use iced::advanced::widget::operation::{Operation, Scrollable};
use iced::advanced::widget::{Id, Tree};
use iced::advanced::Layout;
use iced::{Element, Font, Rectangle, Vector};

use crate::styles;
use crate::tokens::Tokens;

/// The words to mark: none for a file that was found by its name.
#[derive(Clone, Default)]
pub struct Find(Option<Arc<(Vec<String>, engine::TextWords)>>);

impl Find {
    pub fn new(words: &[String]) -> Find {
        let found = engine::TextWords::new(words);
        let some = !found.is_empty();
        Find(some.then(|| Arc::new((words.to_vec(), found))))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_none()
    }

    fn words(&self) -> &[String] {
        self.0.as_ref().map_or(&[], |f| &f.0)
    }

    /// Where the first match in `text` starts, a text of any size.
    pub fn first(&self, text: &str) -> Option<usize> {
        self.0.as_ref()?.1.first(text)
    }

    /// Where the matches in `text`, a line or a paragraph, are, widened to whole characters as
    /// a person sees them.
    pub fn all(&self, text: &str) -> Vec<(usize, usize)> {
        match &self.0 {
            Some(f) => crate::data::widened(text, f.1.all(text)),
            None => Vec::new(),
        }
    }

    /// How many lines on a match may go.
    pub fn lines_on(&self) -> usize {
        self.0.as_ref().map_or(0, |f| f.1.spaces().min(8))
    }

    /// `spans` of one line or paragraph with the matches marked, and which of them are marked.
    /// They keep their font: another weight would part letters that join.
    pub fn mark<'a, L: Clone>(
        &self,
        t: Tokens,
        spans: Vec<Span<'a, L, Font>>,
    ) -> (Vec<Span<'a, L, Font>>, Vec<usize>) {
        if self.is_empty() {
            return (spans, Vec::new());
        }
        let text: String = spans.iter().map(|s| &*s.text).collect();
        mark_at(t, spans, &self.all(&text))
    }
}

/// `spans` with the parts at `hits`, bytes of their text together, marked, and which are.
pub fn mark_at<'a, L: Clone>(
    t: Tokens,
    spans: Vec<Span<'a, L, Font>>,
    hits: &[(usize, usize)],
) -> (Vec<Span<'a, L, Font>>, Vec<usize>) {
    if hits.is_empty() {
        return (spans, Vec::new());
    }
    let mut out = Vec::with_capacity(spans.len() + 2 * hits.len());
    let mut marked = Vec::new();
    let mut from = 0;
    for span in spans {
        let end = from + span.text.len();
        let mut at = from;
        let mut add = |a: usize, b: usize, hit: bool| {
            if a >= b {
                return;
            }
            let text = match &span.text {
                Cow::Borrowed(s) => Cow::Borrowed(&s[a - from..b - from]),
                Cow::Owned(s) => Cow::Owned(s[a - from..b - from].to_string()),
            };
            let part = Span {
                text,
                ..span.clone()
            };
            if hit {
                marked.push(out.len());
                let part = part.color(t.match_ink).background(t.match_bg);
                out.push(part.border(styles::hit_edge()));
            } else {
                out.push(part);
            }
        };
        let first = hits.partition_point(|h| h.1 <= from);
        for &(a, b) in hits[first..].iter().take_while(|h| h.0 < end) {
            let (a, b) = (a.max(from), b.min(end));
            add(at, a, false);
            add(a, b, true);
            at = b;
        }
        add(at, end, false);
        from = end;
    }
    (out, marked)
}

impl PartialEq for Find {
    fn eq(&self, o: &Find) -> bool {
        self.words() == o.words()
    }
}

impl Eq for Find {}

impl Hash for Find {
    fn hash<H: Hasher>(&self, h: &mut H) {
        self.words().hash(h);
    }
}

impl std::fmt::Debug for Find {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.words().fmt(f)
    }
}

/// Where the first match is: in which line, block, page or cell of what the preview shows, and
/// how far down it, in parts of its height.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct At {
    pub row: usize,
    pub part: f32,
}

/// Where a view is to scroll, once: `id` is another number for another file or other words.
#[derive(Debug, Clone, Copy)]
pub struct Goal {
    pub id: u64,
    pub to: To,
}

#[derive(Debug, Clone, Copy)]
pub enum To {
    /// A row of the `tall` column in the view.
    Row(At),
    /// A place in what scrolls.
    Spot(Rectangle),
}

/// How far a match may be from the view's edges to count as seen.
const EDGE: f32 = 24.0;

/// Where to scroll to have `from..to` in view, `len` long and scrolled to `now`: nowhere when it
/// is, else to have it a third of the way down, with what leads up to it above.
pub fn scrolled(now: f32, len: f32, from: f32, to: f32) -> Option<f32> {
    let edge = EDGE.min(len / 4.0);
    let seen = from >= now + edge.min(from) && to <= now + len - edge;
    (!seen).then(|| (from - len / 3.0).max(0.0))
}

/// Scroll the scrollable in `content` to `to`. Whether it moved: it is to be laid out again then.
pub fn reveal<Message>(
    content: &mut Element<'_, Message>,
    tree: &mut Tree,
    layout: Layout<'_>,
    renderer: &iced::Renderer,
    to: To,
) -> bool {
    let row = match to {
        To::Row(at) => Some(at.row),
        To::Spot(_) => None,
    };
    let mut look = Look {
        reach: crate::tall::Reach::to(row),
        ..Look::default()
    };
    let content = content.as_widget_mut();
    content.operate(tree, layout, renderer, &mut look);
    let Some((bounds, all, by)) = look.view else {
        return false;
    };
    let spot = match to {
        To::Spot(spot) => spot,
        To::Row(at) => {
            let Some((rows, y, height)) = look.reach.found() else {
                return false;
            };
            let line = crate::tokens::line(crate::tokens::sizes().body);
            let y = rows.y - all.y + y + at.part * height;
            Rectangle::new((0.0, y).into(), (0.0, line).into())
        }
    };
    let x = scrolled(by.x, bounds.width, spot.x, spot.x + spot.width);
    let y = scrolled(by.y, bounds.height, spot.y, spot.y + spot.height);
    if x.is_none() && y.is_none() {
        return false;
    }
    let top = look.reach.found().zip(y);
    let mut go = Go {
        offset: Some(AbsoluteOffset { x, y }),
        top: top.map(|((rows, ..), y)| y - (rows.y - all.y)),
    };
    content.operate(tree, layout, renderer, &mut go);
    true
}

/// Finds the scrollable, and the row to scroll to.
#[derive(Default)]
struct Look {
    reach: crate::tall::Reach,
    /// The scrollable's bounds, those of what is in it, and how far it is scrolled.
    view: Option<(Rectangle, Rectangle, Vector)>,
}

impl Operation for Look {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn scrollable(
        &mut self,
        _: Option<&Id>,
        bounds: Rectangle,
        content: Rectangle,
        by: Vector,
        _: &mut dyn Scrollable,
    ) {
        // The outer one: a block of code scrolls too.
        self.view.get_or_insert((bounds, content, by));
    }

    fn custom(&mut self, _: Option<&Id>, bounds: Rectangle, state: &mut dyn std::any::Any) {
        self.reach.meet(bounds, state);
    }
}

/// Scrolls the scrollable, and tells the `tall` column in it what is in view then: it is laid
/// out before the next event could.
struct Go {
    offset: Option<AbsoluteOffset<Option<f32>>>,
    top: Option<f32>,
}

impl Operation for Go {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        operate(self);
    }

    fn scrollable(
        &mut self,
        _: Option<&Id>,
        _: Rectangle,
        _: Rectangle,
        _: Vector,
        state: &mut dyn Scrollable,
    ) {
        if let Some(offset) = self.offset.take() {
            state.scroll_to(offset);
        }
    }

    fn custom(&mut self, _: Option<&Id>, _: Rectangle, state: &mut dyn std::any::Any) {
        if let Some(top) = self.top {
            crate::tall::scrolled_to(state, top);
        }
    }
}
