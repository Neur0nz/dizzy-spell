//! What a screen reader is told a window shows, and what it may do: Narrator or NVDA on
//! Windows, Orca on Linux, TalkBack on Android.
//!
//! iced 0.14 has no accessibility of its own, so the window is read the way iced's own
//! widget operations read it: after each frame, [`Snapshot::read`] walks the widgets
//! (vendor/iced_winit `a11y.rs` runs it) and keeps what a person could see: each text, each
//! text field with what is typed in it, each scrolling area, and what the window says
//! itself through [`named`] and [`list`]. [`Snapshot::tree`] turns that into an AccessKit
//! tree. [`feed`] keeps the last one of each window for the system's side: `desktop` hands it
//! to UI Automation or AT-SPI (accesskit_winit), `crates/android` to TalkBack
//! (accesskit_android). None of it runs until a screen reader first asks.
//!
//! What the screen reader asks back comes in as an AccessKit action on one of those nodes and goes to
//! the window as an [`Input`]: a tap in the middle of the node, or a wheel turned over it.
//! So every button answers a double-tap without knowing a screen reader is there.
//!
//! Most of the window reads well as its texts. What does not, says so with [`named`] and the
//! others: a result row is one stop ("report.pdf, PDF, in Documents, modified 09:14"), not
//! four; a button that shows only an icon has a name; a Settings switch says whether it is
//! on; and while a menu is open ([`modal`]) only the menu is read.
//!
//! On a desktop the keyboard stays in the query field while the arrows move through the
//! results, so the selected row ([`selectable`]) is given as the field's active descendant:
//! the reader says each row as it is reached, and the top one as typing changes it.

#[cfg(not(target_os = "android"))]
pub mod desktop;
pub mod feed;

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use accesskit::{
    Action, ActionRequest, Affine, Node, NodeId, Rect, Role, Toggled, TreeId, TreeUpdate,
};
use iced::advanced::layout::Layout;
use iced::advanced::widget::operation::{Focusable, Scrollable, TextInput};
use iced::advanced::widget::{Id, Operation, Tree, Widget};
use iced::{Element, Point, Rectangle, Size, Vector};
use iced_winit::a11y::Input;

/// Lines one scroll of a screen reader moves: about a screenful of rows on a phone would skip rows
/// unread, so a few at a time.
const SCROLL_LINES: f32 = 5.0;

/// `content` read as one thing: `label`, with `role` (a button, a list item), its own texts
/// left unread. A text field inside it gives its value.
pub fn named<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    role: Role,
    label: impl Into<String>,
) -> Element<'a, Message> {
    wrap(content, Meaning::new(role, label, true))
}

/// A row of a list the keyboard moves through, read as one: `selected` is the one it is on.
/// Its label is made only when something reads the window: a result row's words cost a few
/// strings each, and most windows have no screen reader.
pub fn selectable<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    selected: bool,
    label: impl Fn() -> String + 'a,
) -> Element<'a, Message> {
    Element::new(Named {
        content: content.into(),
        meaning: Meaning {
            selected: Some(selected),
            ..Meaning::new(Role::ListItem, String::new(), true)
        },
        later: Some(Box::new(label)),
    })
}

/// A line of a menu or of the first view, read as one by the words in it, and then `also`
/// (what only its look tells): `selected` is the one the keyboard is on.
pub fn line<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    role: Role,
    selected: bool,
    also: &str,
) -> Element<'a, Message> {
    wrap(
        content,
        Meaning {
            selected: Some(selected),
            also_inside: true,
            ..Meaning::new(role, also, true)
        },
    )
}

/// As [`line`], for a line of a menu: `tick` says whether one that can be ticked is, `open`
/// whether one that unfolds the next has, and `off` that choosing it does nothing now.
pub fn menu_line<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    tick: Option<bool>,
    open: Option<bool>,
    off: bool,
    selected: bool,
    also: &str,
) -> Element<'a, Message> {
    let role = match tick {
        Some(_) => Role::MenuItemCheckBox,
        None => Role::MenuItem,
    };
    wrap(
        content,
        Meaning {
            toggled: tick,
            expanded: open,
            disabled: off,
            selected: Some(selected),
            also_inside: true,
            ..Meaning::new(role, also, true)
        },
    )
}

/// `content` that is not read where it is: what it says is read with the control it is about.
pub fn unread<'a, Message: 'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    Element::new(Unread {
        content: content.into(),
    })
}

/// `content`, which shows `tip` as its tooltip, read as one button: by its own words with
/// the tip's after them, or by the tip's alone where it shows only an icon. Only for a
/// single control: what is inside is not read on its own.
pub fn tipped<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    tip: impl Into<String>,
) -> Element<'a, Message> {
    wrap(
        content,
        Meaning {
            also_inside: true,
            ..Meaning::new(Role::Button, tip, true)
        },
    )
}

/// A switch (`content`, the switch alone) read as one, called `label`, on or off.
pub fn switch<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    label: impl Into<String>,
    on: bool,
) -> Element<'a, Message> {
    wrap(
        content,
        Meaning {
            toggled: Some(on),
            ..Meaning::new(Role::Switch, label, true)
        },
    )
}

/// One of a few to choose from (`content`), called `label`: `on` is the chosen one.
pub fn choice<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    label: impl Into<String>,
    on: bool,
) -> Element<'a, Message> {
    wrap(
        content,
        Meaning {
            toggled: Some(on),
            ..Meaning::new(Role::RadioButton, label, true)
        },
    )
}

/// `content` read as a list called `label`, its rows read one by one, scrolled by the wheel
/// (the results list scrolls by its own model, not iced's scrollable).
pub fn list<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    label: impl Into<String>,
) -> Element<'a, Message> {
    wrap(
        content,
        Meaning {
            scrolls: true,
            ..Meaning::new(Role::List, label, false)
        },
    )
}

/// A menu open over the window (`content`, its layer): while it shows, only what is in it
/// is read, since a tap anywhere else only closes it.
pub fn modal<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    label: impl Into<String>,
) -> Element<'a, Message> {
    wrap(
        content,
        Meaning {
            modal: true,
            ..Meaning::new(Role::Menu, label, false)
        },
    )
}

fn wrap<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    meaning: Meaning,
) -> Element<'a, Message> {
    Element::new(Named {
        content: content.into(),
        meaning,
        later: None,
    })
}

/// What [`named`] and the others tell an operation, through `Operation::custom`.
#[derive(Debug, Clone, PartialEq)]
pub struct Meaning {
    role: Role,
    label: String,
    /// Read as one: what is inside is not read on its own.
    leaf: bool,
    /// The wheel scrolls it.
    scrolls: bool,
    /// Read as one, by the texts inside it before `label`.
    also_inside: bool,
    /// A switch, or a line that can be ticked: whether it is on.
    toggled: Option<bool>,
    /// What it unfolds: whether that shows.
    expanded: Option<bool>,
    /// It is there, and a press on it does nothing now.
    disabled: bool,
    /// A row the keyboard can be on: whether it is.
    selected: Option<bool>,
    /// While it shows, nothing outside it is read.
    modal: bool,
}

impl Meaning {
    fn new(role: Role, label: impl Into<String>, leaf: bool) -> Self {
        Meaning {
            role,
            label: label.into(),
            leaf,
            scrolls: false,
            also_inside: false,
            toggled: None,
            expanded: None,
            disabled: false,
            selected: None,
            modal: false,
        }
    }
}

struct Named<'a, Message> {
    content: Element<'a, Message>,
    meaning: Meaning,
    /// Makes `meaning`'s label the first time an operation asks (`selectable`).
    later: Option<Box<dyn Fn() -> String + 'a>>,
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for Named<'_, Message> {
    crate::wrap::passes!(
        same: tag, children, size, layout, update, mouse_interaction, draw, overlay
    );

    fn operate(
        &mut self,
        tree: &mut Tree,
        layout: Layout<'_>,
        renderer: &iced::Renderer,
        operation: &mut dyn Operation,
    ) {
        if let Some(label) = self.later.take() {
            self.meaning.label = label();
        }
        operation.custom(None, layout.bounds(), &mut self.meaning);
        operation.traverse(&mut |operation| {
            self.content
                .as_widget_mut()
                .operate(tree, layout, renderer, operation);
        });
    }
}

struct Unread<'a, Message> {
    content: Element<'a, Message>,
}

impl<Message> Widget<Message, iced::Theme, iced::Renderer> for Unread<'_, Message> {
    crate::wrap::passes!(
        same: tag, children, size, layout, update, mouse_interaction, draw, overlay
    );
}

/// One thing the window shows, as an operation found it.
#[derive(Debug, Clone, PartialEq)]
struct Seen {
    what: What,
    /// Where it is on screen, cut to what shows.
    bounds: Rectangle,
    /// The nearest thing it sits in that is read (`None`: the window).
    parent: Option<usize>,
    /// It has the keyboard's focus (a text field).
    focused: bool,
}

impl Seen {
    /// Text is typed in it.
    fn is_field(&self) -> bool {
        matches!(
            self.what,
            What::Field { .. } | What::Meant { value: Some(_), .. }
        )
    }
}

#[derive(Debug, Clone, PartialEq)]
enum What {
    Text(String),
    Field {
        value: String,
    },
    /// A scrollable: whether it can go further up, and down.
    Scroll {
        up: bool,
        down: bool,
    },
    /// Said by the window itself; `value` is what is typed in a field inside it, `heard`
    /// the texts inside it (kept only where its label goes after them).
    Meant {
        meaning: Meaning,
        value: Option<String>,
        heard: Vec<String>,
    },
}

/// What the window showed in one frame, as a screen reader reads it.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Snapshot {
    seen: Vec<Seen>,
    size: Size,
    scale: f32,
}

impl Snapshot {
    /// Read a window of `size` logical pixels, `scale` physical pixels to one, by running an
    /// operation over its widgets with `operate`.
    pub fn read(size: Size, scale: f32, operate: &mut dyn FnMut(&mut dyn Operation)) -> Self {
        let mut collect = Collect {
            seen: Vec::new(),
            parent: None,
            open: None,
            shift: Vector::ZERO,
            clip: Rectangle::with_size(size),
            leaf: None,
            field: None,
            controls: Vec::new(),
        };
        operate(&mut collect);
        // A control reached with Tab that is no field (`focus::ringed`) is the first thing
        // read in it: a button, where that is only its words.
        for (at, bounds, focused) in collect.controls {
            let Some(s) = collect.seen.get_mut(at) else {
                continue;
            };
            if bounds.contains(s.bounds.center()) {
                s.focused |= focused;
                if let What::Text(words) = &mut s.what {
                    let button = Meaning::new(Role::Button, std::mem::take(words), true);
                    s.what = What::Meant {
                        meaning: button,
                        value: None,
                        heard: Vec::new(),
                    };
                }
            }
        }
        Snapshot {
            seen: only_modal(collect.seen),
            size,
            scale,
        }
    }

    /// The node of each thing read, in reading order; `None` for one read as part of its
    /// parent.
    fn ids(&self) -> Vec<NodeId> {
        let mut ids: Vec<NodeId> = Vec::with_capacity(self.seen.len());
        // Siblings with the same words are told apart by how many came before them.
        let mut count = std::collections::HashMap::<u64, u32>::new();
        for s in &self.seen {
            let parent = s.parent.map_or(ROOT, |p| ids[p]);
            let mut h = DefaultHasher::new();
            parent.0.hash(&mut h);
            match &s.what {
                What::Text(t) => ("text", t).hash(&mut h),
                What::Field { .. } => "field".hash(&mut h),
                What::Scroll { .. } => "scroll".hash(&mut h),
                What::Meant { meaning: m, .. } => ("meant", &m.label, m.role as u32).hash(&mut h),
            }
            let key = h.finish();
            let n = count.entry(key).or_default();
            *n += 1;
            let mut h = DefaultHasher::new();
            (key, *n).hash(&mut h);
            // Never the root's.
            ids.push(NodeId(h.finish().max(1)));
        }
        ids
    }

    /// The whole tree, for AccessKit.
    pub fn tree(&self) -> TreeUpdate {
        let ids = self.ids();
        let mut nodes: Vec<(NodeId, Node)> = Vec::with_capacity(self.seen.len() + 1);
        let mut children: Vec<Vec<NodeId>> = vec![Vec::new(); self.seen.len()];
        let mut top = Vec::new();
        let mut focus = ROOT;
        for (i, s) in self.seen.iter().enumerate() {
            match s.parent {
                Some(p) => children[p].push(ids[i]),
                None => top.push(ids[i]),
            }
            if s.focused {
                focus = ids[i];
            }
        }
        // Where the keyboard is in the results; not on a phone, where nothing is.
        let selected = self
            .seen
            .iter()
            .position(|s| {
                matches!(&s.what, What::Meant { meaning, .. } if meaning.selected == Some(true))
            })
            .filter(|_| cfg!(not(target_os = "android")));
        // With no field focused (after a click on a row), the arrows still move the row.
        if let Some(row) = selected.filter(|_| focus == ROOT) {
            focus = ids[row];
        }
        for (i, s) in self.seen.iter().enumerate() {
            let mut node = match &s.what {
                What::Text(t) => {
                    let mut n = Node::new(Role::Label);
                    n.set_value(t.as_str());
                    n.add_action(Action::Click);
                    n
                }
                What::Field { value } => {
                    let mut n = Node::new(Role::TextInput);
                    n.set_value(value.as_str());
                    n.add_action(Action::Click);
                    n.add_action(Action::Focus);
                    n
                }
                What::Scroll { up, down } => {
                    let mut n = Node::new(Role::ScrollView);
                    if *up {
                        n.add_action(Action::ScrollUp);
                    }
                    if *down {
                        n.add_action(Action::ScrollDown);
                    }
                    n
                }
                What::Meant {
                    meaning: m,
                    value,
                    heard,
                } => {
                    let mut n = Node::new(m.role);
                    let label = spoken_label(&m.label, heard);
                    if !label.is_empty() {
                        n.set_label(label);
                    }
                    if let Some(v) = value {
                        n.set_value(v.as_str());
                        n.add_action(Action::Focus);
                    }
                    if m.disabled {
                        n.set_disabled();
                    } else if m.leaf {
                        n.add_action(Action::Click);
                    }
                    if m.scrolls {
                        n.add_action(Action::ScrollUp);
                        n.add_action(Action::ScrollDown);
                    }
                    if let Some(on) = m.toggled {
                        n.set_toggled(if on { Toggled::True } else { Toggled::False });
                    }
                    if let Some(open) = m.expanded {
                        n.set_expanded(open);
                    }
                    if let Some(on) = m.selected {
                        n.set_selected(on);
                    }
                    if m.modal {
                        n.set_modal();
                    }
                    n
                }
            };
            if let Some(row) = selected.filter(|_| s.focused && s.is_field()) {
                node.set_active_descendant(ids[row]);
            }
            node.set_bounds(rect(s.bounds));
            if !children[i].is_empty() {
                node.set_children(std::mem::take(&mut children[i]));
            }
            nodes.push((ids[i], node));
        }
        let mut root = Node::new(Role::Window);
        root.set_label("Dizzy Spell");
        root.set_bounds(rect(Rectangle::with_size(self.size)));
        root.set_transform(Affine::scale(f64::from(self.scale)));
        root.set_children(top);
        nodes.insert(0, (ROOT, root));
        TreeUpdate {
            nodes,
            tree: Some(accesskit::TreeInfo::new(ROOT)),
            tree_id: TreeId::ROOT,
            focus,
        }
    }

    /// What the window should do for `request`, if it can.
    pub fn input(&self, request: &ActionRequest) -> Option<Input> {
        let ids = self.ids();
        let i = ids.iter().position(|id| *id == request.target_node)?;
        let at = self.seen[i].bounds.center();
        let height = self.seen[i].bounds.height;
        match request.action {
            Action::Click | Action::Focus => Some(Input::Tap(at)),
            Action::ScrollDown | Action::ScrollUp => {
                let rows = (height / crate::tokens::ROW_TALL)
                    .floor()
                    .clamp(1.0, SCROLL_LINES);
                let lines = if request.action == Action::ScrollDown {
                    rows
                } else {
                    -rows
                };
                Some(Input::Scroll { at, lines })
            }
            _ => None,
        }
    }
}

const ROOT: NodeId = NodeId(0);

/// With a [`modal`] showing, only it and what is in it (the last, if more than one).
fn only_modal(seen: Vec<Seen>) -> Vec<Seen> {
    let modal = seen
        .iter()
        .rposition(|s| matches!(&s.what, What::Meant { meaning, .. } if meaning.modal));
    let Some(modal) = modal else {
        return seen;
    };
    // Parents come before their children, so one pass finds every one inside it.
    let mut new_index: Vec<Option<usize>> = vec![None; seen.len()];
    let mut kept = Vec::new();
    for (i, mut s) in seen.into_iter().enumerate() {
        let inside = i == modal || s.parent.is_some_and(|p| new_index[p].is_some());
        if !inside {
            continue;
        }
        s.parent = if i == modal {
            None
        } else {
            s.parent.and_then(|p| new_index[p])
        };
        new_index[i] = Some(kept.len());
        kept.push(s);
    }
    kept
}

/// A label after the words `heard` inside: "Open, Open in its app"; the label alone where
/// nothing inside is read, or the words alone where the label only repeats them.
fn spoken_label(label: &str, heard: &[String]) -> String {
    let inside = heard.join(" ");
    if inside.is_empty() {
        label.to_string()
    } else if label.is_empty() || label == inside {
        inside
    } else {
        format!("{inside}, {label}")
    }
}

fn rect(r: Rectangle) -> Rect {
    Rect::new(
        f64::from(r.x),
        f64::from(r.y),
        f64::from(r.x + r.width),
        f64::from(r.y + r.height),
    )
}

/// The words of a text as read aloud: icon glyphs (the private use area, where icon fonts
/// put them) left out, and runs of spaces as one.
fn words(text: &str) -> String {
    let private = |c: char| matches!(c, '\u{E000}'..='\u{F8FF}' | '\u{F0000}'..='\u{FFFFD}' | '\u{100000}'..='\u{10FFFD}');
    text.split(|c: char| c.is_whitespace() || private(c))
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// The operation behind [`Snapshot::read`].
struct Collect {
    seen: Vec<Seen>,
    /// Where what is found now goes.
    parent: Option<usize>,
    /// What the next `traverse` walks into, if it is more than a plain container.
    open: Option<Opened>,
    /// How far scrolling has moved what is found now: subtracted from its layout.
    shift: Vector,
    /// What of the window shows here.
    clip: Rectangle,
    /// Inside something read as one: its index.
    leaf: Option<usize>,
    /// The field the last `text_input` pushed, which its `focusable` is about.
    field: Option<usize>,
    /// The controls that can have the focus and are no fields: the index of `seen` that comes
    /// next, their bounds, and whether they have it.
    controls: Vec<(usize, Rectangle, bool)>,
}

#[derive(Clone, Copy)]
enum Opened {
    /// A scrollable or a list: what is inside is its children (`None`: a scrollable that
    /// does not show, whose insides do not either), cut to `clip` and moved by `shift`.
    Read {
        at: Option<usize>,
        clip: Rectangle,
        shift: Vector,
    },
    /// Read as one: nothing inside is read on its own.
    Leaf(usize),
}

impl Collect {
    /// Where `bounds` shows, if it does.
    fn shown(&self, bounds: Rectangle) -> Option<Rectangle> {
        let b = bounds - self.shift;
        let cut = b.intersection(&self.clip)?;
        (cut.width >= 1.0 && cut.height >= 1.0).then_some(cut)
    }

    fn push(&mut self, what: What, bounds: Rectangle) -> Option<usize> {
        self.open = None;
        let bounds = self.shown(bounds)?;
        self.seen.push(Seen {
            what,
            bounds,
            parent: self.parent,
            focused: false,
        });
        Some(self.seen.len() - 1)
    }
}

impl Operation for Collect {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        let saved = (self.parent, self.shift, self.clip, self.leaf);
        match self.open.take() {
            Some(Opened::Read { at, clip, shift }) => {
                if at.is_some() {
                    self.parent = at;
                }
                self.clip = clip;
                self.shift += shift;
            }
            Some(Opened::Leaf(at)) => self.leaf = Some(at),
            None => {}
        }
        operate(self);
        (self.parent, self.shift, self.clip, self.leaf) = saved;
        self.open = None;
    }

    fn container(&mut self, _id: Option<&Id>, _bounds: Rectangle) {
        self.open = None;
    }

    fn scrollable(
        &mut self,
        _id: Option<&Id>,
        bounds: Rectangle,
        content_bounds: Rectangle,
        translation: Vector,
        _state: &mut dyn Scrollable,
    ) {
        if self.leaf.is_some() {
            self.open = None;
            return;
        }
        let up = translation.y > 0.5;
        let down = translation.y + bounds.height < content_bounds.height - 0.5;
        let clip = self
            .shown(bounds)
            .unwrap_or_else(|| Rectangle::new(Point::ORIGIN, Size::ZERO));
        let at = self.push(What::Scroll { up, down }, bounds);
        self.open = Some(Opened::Read {
            at,
            clip,
            shift: translation,
        });
    }

    fn text_input(&mut self, _id: Option<&Id>, bounds: Rectangle, state: &mut dyn TextInput) {
        let typed = state.text().to_string();
        if let Some(leaf) = self.leaf {
            if let What::Meant { value, .. } = &mut self.seen[leaf].what {
                *value = Some(typed);
            }
            self.field = Some(leaf);
            return;
        }
        // None where it does not show: its focus is then no node's.
        self.field = self.push(What::Field { value: typed }, bounds);
    }

    fn focusable(&mut self, _id: Option<&Id>, bounds: Rectangle, state: &mut dyn Focusable) {
        // A field tells whether it has focus right after what it holds.
        let focused = state.is_focused();
        if let Some(at) = self.field.take().or(self.leaf) {
            self.seen[at].focused |= focused;
        } else {
            let at = self.seen.len();
            self.controls.push((at, bounds - self.shift, focused));
        }
    }

    fn text(&mut self, _id: Option<&Id>, bounds: Rectangle, text: &str) {
        let words = words(text);
        if let Some(leaf) = self.leaf {
            if let What::Meant {
                meaning: Meaning {
                    also_inside: true, ..
                },
                heard,
                ..
            } = &mut self.seen[leaf].what
            {
                if !words.is_empty() {
                    heard.push(words);
                }
            }
            return;
        }
        if !words.is_empty() {
            let _ = self.push(What::Text(words), bounds);
        }
    }

    fn custom(&mut self, _id: Option<&Id>, bounds: Rectangle, state: &mut dyn std::any::Any) {
        if self.leaf.is_some() {
            return;
        }
        let Some(meaning) = state.downcast_ref::<Meaning>() else {
            return;
        };
        let meaning = meaning.clone();
        let leaf = meaning.leaf;
        let clip = self.shown(bounds);
        let at = self.push(
            What::Meant {
                meaning,
                value: None,
                heard: Vec::new(),
            },
            bounds,
        );
        self.open = match (at, clip) {
            (Some(at), _) if leaf => Some(Opened::Leaf(at)),
            (Some(at), Some(clip)) => Some(Opened::Read {
                at: Some(at),
                clip,
                shift: Vector::ZERO,
            }),
            // Out of sight: so is everything inside it.
            _ => Some(Opened::Read {
                at: None,
                clip: Rectangle::new(Point::ORIGIN, Size::ZERO),
                shift: Vector::ZERO,
            }),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(x: f32, y: f32, w: f32, h: f32) -> Rectangle {
        Rectangle::new(Point::new(x, y), Size::new(w, h))
    }

    struct Typed(String, bool);

    impl TextInput for Typed {
        fn text(&self) -> &str {
            &self.0
        }
        fn move_cursor_to_front(&mut self) {}
        fn move_cursor_to_end(&mut self) {}
        fn move_cursor_to(&mut self, _: usize) {}
        fn select_all(&mut self) {}
        fn select_range(&mut self, _: usize, _: usize) {}
    }

    impl Focusable for Typed {
        fn is_focused(&self) -> bool {
            self.1
        }
        fn focus(&mut self) {}
        fn unfocus(&mut self) {}
    }

    struct Scrolled;

    impl Scrollable for Scrolled {
        fn snap_to(
            &mut self,
            _: iced::advanced::widget::operation::scrollable::RelativeOffset<Option<f32>>,
        ) {
        }
        fn scroll_to(
            &mut self,
            _: iced::advanced::widget::operation::scrollable::AbsoluteOffset<Option<f32>>,
        ) {
        }
        fn scroll_by(
            &mut self,
            _: iced::advanced::widget::operation::scrollable::AbsoluteOffset,
            _: Rectangle,
            _: Rectangle,
        ) {
        }
    }

    fn meaning(role: Role, label: &str, leaf: bool, also_inside: bool) -> Meaning {
        Meaning {
            scrolls: !leaf,
            also_inside,
            ..Meaning::new(role, label, leaf)
        }
    }

    /// A phone-sized window: a query field, a row read as one, an icon button with a tip,
    /// a text button with a tip, and a scrollable whose second line is scrolled out of view.
    fn window(query: &str, scrolled: f32) -> Snapshot {
        Snapshot::read(Size::new(400.0, 800.0), 2.625, &mut |op| {
            op.container(None, r(0.0, 0.0, 400.0, 800.0));
            op.traverse(&mut |op| {
                op.custom(
                    None,
                    r(0.0, 0.0, 300.0, 40.0),
                    &mut meaning(Role::TextInput, "Search files", true, false),
                );
                op.traverse(&mut |op| {
                    let mut typed = Typed(query.into(), true);
                    op.text_input(None, r(0.0, 0.0, 300.0, 40.0), &mut typed);
                    op.focusable(None, r(0.0, 0.0, 300.0, 40.0), &mut typed);
                });
                op.custom(
                    None,
                    r(300.0, 0.0, 40.0, 40.0),
                    &mut meaning(Role::Button, "Settings", true, true),
                );
                op.traverse(&mut |op| {
                    op.container(None, r(300.0, 0.0, 40.0, 40.0));
                    op.traverse(&mut |op| op.text(None, r(300.0, 0.0, 40.0, 40.0), "\u{e8b8}"));
                });
                op.custom(
                    None,
                    r(340.0, 0.0, 60.0, 40.0),
                    &mut meaning(Role::Button, "Open in its app", true, true),
                );
                op.traverse(&mut |op| op.text(None, r(340.0, 0.0, 60.0, 40.0), "Open"));
                op.custom(
                    None,
                    r(0.0, 40.0, 400.0, 400.0),
                    &mut meaning(Role::List, "Results", false, false),
                );
                op.traverse(&mut |op| {
                    op.custom(
                        None,
                        r(0.0, 40.0, 400.0, 48.0),
                        &mut meaning(Role::ListItem, "a.pdf, PDF", true, false),
                    );
                    op.traverse(&mut |op| {
                        op.text(None, r(10.0, 40.0, 100.0, 20.0), "a.pdf");
                        op.text(None, r(10.0, 60.0, 100.0, 20.0), "Documents");
                    });
                    // A row past the list's foot does not show.
                    op.custom(
                        None,
                        r(0.0, 500.0, 400.0, 48.0),
                        &mut meaning(Role::ListItem, "b.pdf, PDF", true, false),
                    );
                    op.traverse(&mut |_| {});
                });
                op.scrollable(
                    None,
                    r(0.0, 600.0, 400.0, 100.0),
                    r(0.0, 600.0, 400.0, 300.0),
                    Vector::new(0.0, scrolled),
                    &mut Scrolled,
                );
                op.traverse(&mut |op| {
                    op.text(None, r(0.0, 600.0, 400.0, 50.0), "First   line");
                    op.text(None, r(0.0, 700.0, 400.0, 50.0), "Second line");
                });
            });
        })
    }

    fn node(tree: &TreeUpdate, label_or_value: &str) -> (NodeId, Node) {
        tree.nodes
            .iter()
            .find(|(_, n)| n.label() == Some(label_or_value) || n.value() == Some(label_or_value))
            .cloned()
            .unwrap_or_else(|| panic!("no node reads {label_or_value:?}"))
    }

    fn reads(tree: &TreeUpdate, label_or_value: &str) -> bool {
        tree.nodes
            .iter()
            .any(|(_, n)| n.label() == Some(label_or_value) || n.value() == Some(label_or_value))
    }

    #[test]
    fn reads_what_shows_and_what_the_window_says() {
        let tree = window("pdf", 0.0).tree();
        let (root, root_node) = &tree.nodes[0];
        assert_eq!(*root, ROOT);
        assert_eq!(root_node.role(), Role::Window);
        assert_eq!(root_node.transform(), Some(&Affine::scale(2.625)));

        // The field: its name, what is typed, and the focus.
        let (field, f) = node(&tree, "Search files");
        assert_eq!(f.role(), Role::TextInput);
        assert_eq!(f.value(), Some("pdf"));
        assert_eq!(tree.focus, field);

        // An icon button by its tip; a text button by its words, then the tip's.
        assert!(reads(&tree, "Settings"));
        assert!(reads(&tree, "Open, Open in its app"));
        assert!(!tree
            .nodes
            .iter()
            .any(|(_, n)| n.value().is_some_and(|v| v.contains('\u{e8b8}'))));

        // The row is one stop: its own texts are not read again.
        let (row, row_node) = node(&tree, "a.pdf, PDF");
        assert_eq!(row_node.role(), Role::ListItem);
        assert!(row_node.supports_action(Action::Click));
        assert!(!reads(&tree, "a.pdf"));
        assert!(!reads(&tree, "Documents"));
        let (_, list) = node(&tree, "Results");
        assert_eq!(list.children(), &[row]);
        assert!(list.supports_action(Action::ScrollDown));
        // Below the list's foot.
        assert!(!reads(&tree, "b.pdf, PDF"));

        // The scrollable shows its first line (spaces folded), not the one past its foot.
        assert!(reads(&tree, "First line"));
        assert!(!reads(&tree, "Second line"));
        let scroll = tree
            .nodes
            .iter()
            .find(|(_, n)| n.role() == Role::ScrollView)
            .unwrap();
        assert!(scroll.1.supports_action(Action::ScrollDown));
        assert!(!scroll.1.supports_action(Action::ScrollUp));
    }

    #[test]
    fn a_scrolled_area_shows_what_moved_into_view() {
        let tree = window("pdf", 100.0).tree();
        assert!(!reads(&tree, "First line"));
        let (_, second) = node(&tree, "Second line");
        // Laid out at 700, moved up by the 100 scrolled.
        assert_eq!(second.bounds(), Some(rect(r(0.0, 600.0, 400.0, 50.0))));
        let scroll = tree
            .nodes
            .iter()
            .find(|(_, n)| n.role() == Role::ScrollView)
            .unwrap();
        assert!(scroll.1.supports_action(Action::ScrollUp));
        assert!(scroll.1.supports_action(Action::ScrollDown));
    }

    #[test]
    fn nodes_keep_their_ids_from_frame_to_frame() {
        // Typing changes the field's value, not which node is which, so TalkBack's place
        // in the window stays.
        let a = window("p", 0.0).tree();
        let b = window("pdf", 0.0).tree();
        let ids = |t: &TreeUpdate| t.nodes.iter().map(|(id, _)| *id).collect::<Vec<_>>();
        assert_eq!(ids(&a), ids(&b));
        let mut unique = ids(&a);
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), a.nodes.len());
    }

    #[test]
    fn actions_become_taps_and_wheel_turns() {
        let snap = window("pdf", 0.0);
        let tree = snap.tree();
        let ask = |label: &str, action| ActionRequest {
            action,
            target_tree: TreeId::ROOT,
            target_node: node(&tree, label).0,
            data: None,
        };
        assert_eq!(
            snap.input(&ask("a.pdf, PDF", Action::Click)),
            Some(Input::Tap(Point::new(200.0, 64.0)))
        );
        assert_eq!(
            snap.input(&ask("Search files", Action::Focus)),
            Some(Input::Tap(Point::new(150.0, 20.0)))
        );
        let Some(Input::Scroll { at, lines }) = snap.input(&ask("Results", Action::ScrollDown))
        else {
            panic!("the list scrolls");
        };
        assert_eq!(at, Point::new(200.0, 240.0));
        assert!((1.0..=SCROLL_LINES).contains(&lines));
        let Some(Input::Scroll { lines: up, .. }) = snap.input(&ask("Results", Action::ScrollUp))
        else {
            panic!("the list scrolls");
        };
        assert_eq!(up, -lines);
        assert_eq!(snap.input(&ask("Settings", Action::Expand)), None);
    }

    #[test]
    fn words_leave_out_icon_glyphs() {
        assert_eq!(words("\u{e8b8}  Settings\n"), "Settings");
        assert_eq!(words("\u{e8b8}"), "");
        assert_eq!(words("שלום  world"), "שלום world");
    }

    #[test]
    fn a_menu_open_hides_the_window_behind_it() {
        let snap = Snapshot::read(Size::new(400.0, 800.0), 1.0, &mut |op| {
            op.text(None, r(0.0, 0.0, 100.0, 20.0), "Behind");
            let mut menu = Meaning {
                modal: true,
                ..Meaning::new(Role::Menu, "Menu", false)
            };
            op.custom(None, r(0.0, 400.0, 400.0, 200.0), &mut menu);
            op.traverse(&mut |op| {
                op.text(None, r(0.0, 400.0, 100.0, 20.0), "Open");
                op.text(None, r(0.0, 420.0, 100.0, 20.0), "Copy path");
            });
        });
        let tree = snap.tree();
        assert!(!reads(&tree, "Behind"));
        let (menu, m) = node(&tree, "Menu");
        assert!(m.is_modal());
        assert_eq!(m.children().len(), 2);
        assert_eq!(tree.nodes[0].1.children(), &[menu]);
        // Actions still find the menu's entries.
        let open = node(&tree, "Open").0;
        let ask = ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: open,
            data: None,
        };
        assert_eq!(snap.input(&ask), Some(Input::Tap(Point::new(50.0, 410.0))));
    }

    #[test]
    fn a_switch_says_whether_it_is_on() {
        for on in [false, true] {
            let tree = Snapshot::read(Size::new(400.0, 800.0), 1.0, &mut |op| {
                let mut m = Meaning {
                    toggled: Some(on),
                    ..Meaning::new(Role::Switch, "Start with the computer", true)
                };
                op.custom(None, r(340.0, 0.0, 40.0, 24.0), &mut m);
                op.traverse(&mut |_| {});
            })
            .tree();
            let (_, n) = node(&tree, "Start with the computer");
            assert_eq!(n.role(), Role::Switch);
            assert_eq!(
                n.toggled(),
                Some(if on { Toggled::True } else { Toggled::False })
            );
        }
    }

    #[test]
    fn a_later_label_is_made_only_when_the_window_is_read() {
        use iced::advanced::layout::Limits;
        let made = std::cell::Cell::new(0);
        let mut el: Element<'_, ()> = selectable(
            iced::widget::Space::new().width(100.0).height(20.0),
            true,
            || {
                made.set(made.get() + 1);
                "a.pdf, PDF".to_string()
            },
        );
        let r = crate::view::testing::renderer();
        let mut tree = Tree::new(el.as_widget());
        let node = el.as_widget_mut().layout(
            &mut tree,
            &r,
            &Limits::new(Size::ZERO, Size::new(400.0, 800.0)),
        );
        assert_eq!(made.get(), 0, "laid out, not read");
        let snap = Snapshot::read(Size::new(400.0, 800.0), 1.0, &mut |op| {
            el.as_widget_mut()
                .operate(&mut tree, Layout::new(&node), &r, op);
        });
        assert!(reads(&snap.tree(), "a.pdf, PDF"));
        assert_eq!(made.get(), 1);
    }

    /// The keyboard stays in the query field, so the reader is told of the selected row as the
    /// field's active descendant; and of a focused button (Settings) as the focus itself.
    #[test]
    fn the_selected_row_and_a_focused_button_are_where_the_reader_is() {
        let read = |typing: bool, at: usize| {
            Snapshot::read(Size::new(400.0, 800.0), 1.0, &mut |op| {
                let mut field = Typed("a".into(), typing);
                op.text_input(None, r(0.0, 0.0, 300.0, 40.0), &mut field);
                op.focusable(None, r(0.0, 0.0, 300.0, 40.0), &mut field);
                for (i, name) in ["a.pdf", "b.pdf"].into_iter().enumerate() {
                    let mut row = Meaning {
                        selected: Some(i == at),
                        ..Meaning::new(Role::ListItem, name, true)
                    };
                    op.custom(None, r(0.0, 40.0 + 48.0 * i as f32, 400.0, 48.0), &mut row);
                    op.traverse(&mut |_| {});
                }
                let button = r(0.0, 200.0, 100.0, 40.0);
                op.focusable(None, button, &mut crate::focus::Focus(!typing));
                op.text(None, button, "Rebuild index");
            })
            .tree()
        };
        for (at, name) in [(0, "a.pdf"), (1, "b.pdf")] {
            let tree = read(true, at);
            let (field, f) = node(&tree, "a");
            assert_eq!(tree.focus, field);
            let (row, n) = node(&tree, name);
            assert_eq!(f.active_descendant(), Some(row));
            assert_eq!(n.is_selected(), Some(true));
        }
        let tree = read(false, 0);
        assert_eq!(tree.focus, node(&tree, "Rebuild index").0);
        assert_eq!(node(&tree, "Rebuild index").1.role(), Role::Button);
        assert_eq!(node(&tree, "a").1.active_descendant(), None);
    }

    /// With no field in it, an open menu has the reader on the entry the arrows are on.
    #[test]
    fn a_menus_highlighted_entry_is_where_the_reader_is() {
        let tree = Snapshot::read(Size::new(400.0, 800.0), 1.0, &mut |op| {
            let mut menu = Meaning {
                modal: true,
                ..Meaning::new(Role::Menu, "Menu", false)
            };
            op.custom(None, r(0.0, 0.0, 400.0, 800.0), &mut menu);
            op.traverse(&mut |op| {
                for (i, name) in ["Delete for good", "Cancel"].into_iter().enumerate() {
                    let at = r(0.0, 40.0 * i as f32, 200.0, 40.0);
                    let mut entry = Meaning {
                        selected: Some(i == 1),
                        also_inside: true,
                        ..Meaning::new(Role::MenuItem, "", true)
                    };
                    op.custom(None, at, &mut entry);
                    op.traverse(&mut |op| op.text(None, at, name));
                }
            });
        })
        .tree();
        assert_eq!(tree.focus, node(&tree, "Cancel").0);
    }

    #[test]
    fn a_focused_field_out_of_sight_focuses_nothing() {
        let tree = Snapshot::read(Size::new(400.0, 800.0), 1.0, &mut |op| {
            let mut shown = Typed("a".into(), false);
            op.text_input(None, r(0.0, 0.0, 300.0, 40.0), &mut shown);
            op.focusable(None, r(0.0, 0.0, 300.0, 40.0), &mut shown);
            let mut below = Typed("b".into(), true);
            op.text_input(None, r(0.0, 900.0, 300.0, 40.0), &mut below);
            op.focusable(None, r(0.0, 900.0, 300.0, 40.0), &mut below);
        })
        .tree();
        assert!(reads(&tree, "a"));
        assert!(!reads(&tree, "b"));
        assert_eq!(tree.focus, ROOT);
    }
}
