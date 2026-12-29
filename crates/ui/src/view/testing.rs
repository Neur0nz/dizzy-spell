//! What the tests of several files are built with.

use super::*;
use appcore::columns::Table;
use engine::AttrSet;
use iced::advanced::layout::{Limits, Node};
use iced::advanced::renderer::Headless;
use iced::advanced::widget::Tree;
use iced::{Pixels, Point, Size};
use std::future::Future;
use std::path::PathBuf;
use std::task::{Context, Poll, Waker};

/// A software renderer that measures text with the window's own fonts.
pub(crate) fn renderer() -> iced::Renderer {
    crate::fonts::install();
    let made = <iced::Renderer as Headless>::new(sans(), Pixels(tk::BODY), Some("tiny-skia"));
    match std::pin::pin!(made).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(Some(r)) => r,
        _ => panic!("no tiny-skia renderer"),
    }
}

pub(crate) fn lay(mut el: El<'_>, width: f32) -> Node {
    let mut tree = Tree::new(el.as_widget());
    el.as_widget_mut().layout(
        &mut tree,
        &renderer(),
        &Limits::new(Size::ZERO, Size::new(width, 1000.0)),
    )
}

/// The first node down the tree with more than one child: a row's cells. A selected row
/// lies under its accent bar (`row_button`); the row is the first of the two.
pub(crate) fn cells(mut node: &Node) -> &[Node] {
    loop {
        match node.children() {
            [one] => node = one,
            [row, mark] if mark.size().width <= SELECTED_MARK + 0.5 => node = row,
            _ => return node.children(),
        }
    }
}

/// The nodes of the list's row slots, in a window no higher than most: they come after the one of
/// what stands over the rows.
pub(crate) fn slots(node: &Node) -> Option<&[Node]> {
    if node.children().len() == 1 + list::List::default().slots() {
        return Some(&node.children()[1..]);
    }
    node.children().iter().find_map(slots)
}

pub(crate) fn item(name: &str, folder: &str, query: &str) -> Item {
    let row = engine::Row {
        name: name.into(),
        folder: PathBuf::from(folder),
        path: PathBuf::from(folder).join(name),
        is_dir: false,
        size: 123_456,
        folder_total: false,
        modified: 1_700_000_000,
        ext: name.rsplit('.').next().unwrap_or("").to_ascii_lowercase(),
        created: None,
        accessed: None,
        owner: None,
        flags: None,
    };
    Item::new(row, &data::words(query))
}

pub(crate) fn inner_for(window: f32) -> f32 {
    row_width(window, tk::content_max()).1
}

pub(crate) fn every_attribute() -> AttrSet {
    [
        AttrSet::CREATED,
        AttrSet::ACCESSED,
        AttrSet::OWNER,
        AttrSet::FLAGS,
    ]
    .into_iter()
    .fold(AttrSet::EMPTY, AttrSet::union)
}

/// `item` with a value in every column.
pub(crate) fn full_item(name: &str, folder: &str, query: &str) -> Item {
    let mut row = item(name, folder, "").row;
    (row.created, row.accessed) = (Some(1_700_000_000), Some(1_650_000_000));
    (row.owner, row.flags) = (Some("ada".into()), Some(1));
    Item::new(row, &data::words(query))
}

/// A window `width` wide on five results in `table`, whose index keeps every attribute.
pub(crate) fn table_window(table: Table, width: f32) -> App {
    let engine = engine::Engine::new(Vec::new());
    // No attribute is on its way by the settings: a test says what the index keeps.
    let mut rules = engine.settings();
    rules.attributes = engine::Attributes::NONE;
    engine.set_settings(rules).unwrap();
    let mut app = App::blank(engine);
    (app.width, app.height) = (width, 600.0);
    app.preview = Some(false);
    app.line.text = "notes".into();
    app.kept = every_attribute();
    let rows = (0..5).map(|i| full_item(&format!("notes-{i}.txt"), "/home", "notes"));
    app.list.put(0, rows.collect(), 5);
    app.list.height = 400.0;
    app.set_table(table);
    app
}

/// `table_window` on a touch screen `size` large, which the test's thread is from here on, with text
/// `text` times as large as a mouse's.
pub(crate) fn touch_window(table: Table, size: Size, text: f32) -> App {
    crate::system::set_touch_for_test(true);
    crate::system::set_text_scale_for_test(text);
    let mut app = table_window(table, size.width);
    app.list.touch = true;
    app.list.height = size.height;
    let _ = app.update(Message::Resized(size));
    app
}

/// `app`'s places, counted as `each` in turn: the panel's, of the index as it is.
pub(crate) fn count(app: &mut App, each: &[u64]) {
    let overview = app.status_panel.clone().unwrap_or_default().overview;
    let places = crate::status::listed_places(&app.engine.roots(), &overview);
    let (at, now) = (app.engine.generation(), std::time::Instant::now());
    let mut counted = crate::status::Counted::default();
    assert!(counted.begin(&places, at, &app.status, now));
    let counts = engine::PlaceCounts {
        total: each.iter().sum(),
        places: places.into_iter().zip(each.iter().copied()).collect(),
    };
    counted.came(Ok(Some(counts)), now);
    app.counted = counted;
}

/// The query read on the other keyboard layout, which found `items`.
pub(crate) fn other_reading(items: Vec<Item>) -> crate::Other {
    crate::Other {
        reading: engine::layout::Reading {
            query: Default::default(),
            layout: 0,
            words: vec!["/".into()],
        },
        typed_tag: "EN".into(),
        tag: "HE".into(),
        name: "Hebrew".into(),
        text: "/".into(),
        count: Some(items.len() as u64),
        items,
        came: true,
        swapped: false,
    }
}

/// A two-sheet workbook whose cell and sheet name hold `s`.
pub(crate) fn sheet_body(s: &str) -> Body {
    use dizzy_preview::sheet;
    let g = sheet::Grid {
        sheets: vec![s.into(), "Two".into()],
        rows: 1,
        cols: 1,
        total_rows: 5000,
        total_cols: 90,
        widths: vec![sheet::DEFAULT_WIDTH],
        cells: vec![sheet::Cell {
            row: 0,
            col: 0,
            text: s.into(),
            look: 0,
            align: sheet::HAlign::Left,
            color: None,
        }],
        looks: vec![sheet::Look::default()],
        font_size: 11.0,
        ..sheet::Grid::default()
    };
    Body::Sheet(std::sync::Arc::new(crate::sheets::Sheet {
        drawn: crate::sheets::lay_out(&g),
        tabs: g.sheets.clone(),
        tab: 0,
        total_rows: Some(g.total_rows),
        total_cols: g.total_cols,
        rows: g.rows,
        cols: g.cols,
    }))
}

/// The address of every widget state in the tree, which a widget keeps for as long as the
/// tree keeps it.
pub(crate) fn states(tree: &Tree) -> Vec<usize> {
    fn walk(tree: &Tree, out: &mut Vec<usize>) {
        if let iced::advanced::widget::tree::State::Some(b) = &tree.state {
            out.push(&**b as *const dyn std::any::Any as *const u8 as usize);
        }
        for c in &tree.children {
            walk(c, out);
        }
    }
    let mut out = Vec::new();
    walk(tree, &mut out);
    out
}

/// How many of the states `before` are gone from `tree`.
pub(crate) fn lost(before: &[usize], tree: &Tree) -> usize {
    let now: std::collections::HashSet<usize> = states(tree).into_iter().collect();
    before.iter().filter(|s| !now.contains(s)).count()
}

/// Open and close `app`'s menus, one after another: everything under them must keep its
/// state, the text laid out and the places scrolled to.
pub(crate) fn menus_keep_the_state(app: &mut App, what: &str) {
    let mut tree = Tree::new(view(app).as_widget());
    let before = states(&tree);
    assert!(before.len() > 10, "{what}: {} states", before.len());
    for kind in [
        MenuKind::Item,
        MenuKind::Actions,
        MenuKind::Order,
        MenuKind::Filter,
        MenuKind::Columns,
        MenuKind::Title(Column::Size),
    ] {
        let _ = app.update(Message::OpenMenu(kind));
        tree.diff(view(app).as_widget());
        assert!(states(&tree).len() > before.len(), "{what}: {kind:?} shows");
        assert_eq!(lost(&before, &tree), 0, "{what}: {kind:?} opened");
        let _ = app.update(Message::CloseMenu);
        tree.diff(view(app).as_widget());
        assert_eq!(lost(&before, &tree), 0, "{what}: {kind:?} closed");
    }
}

/// Draw `app`'s window past its menu's fade-in, `width` by `height`, to the PPM file
/// `SHOT` names, or `default`.
pub(crate) fn shot(app: &mut App, width: f32, height: f32, default: &str) {
    let rgba = painted(app, width, height);
    let mut ppm = format!("P6 {} {} 255\n", width as u32, height as u32).into_bytes();
    for px in rgba.as_chunks::<4>().0 {
        ppm.extend_from_slice(&px[..3]);
    }
    let out = std::env::var("SHOT").unwrap_or_else(|_| default.into());
    std::fs::write(out, ppm).unwrap();
}

/// What a screen reader is told of `app`'s window at `size`.
pub(crate) fn heard(app: &App, size: Size) -> accesskit::TreeUpdate {
    let r = renderer();
    let mut el = view(app);
    let mut tree = Tree::new(el.as_widget());
    let limits = Limits::new(Size::ZERO, size);
    let node = el.as_widget_mut().layout(&mut tree, &r, &limits);
    let layout = iced::advanced::Layout::new(&node);
    crate::a11y::Snapshot::read(size, 1.0, &mut |op| {
        el.as_widget_mut().operate(&mut tree, layout, &r, op)
    })
    .tree()
}

/// Every text `app`'s window lays out at `size`, in order.
pub(crate) fn texts(app: &App, size: Size) -> Vec<String> {
    placed(app, size).into_iter().map(|(s, _)| s).collect()
}

/// `texts`, each with where it is.
pub(crate) fn placed(app: &App, size: Size) -> Vec<(String, iced::Rectangle)> {
    placed_in(view(app), size)
}

pub(crate) fn placed_in(mut el: El<'_>, size: Size) -> Vec<(String, iced::Rectangle)> {
    let r = renderer();
    let mut tree = Tree::new(el.as_widget());
    let node = el
        .as_widget_mut()
        .layout(&mut tree, &r, &Limits::new(Size::ZERO, size));
    texts_at(&mut el, &mut tree, &node, &r)
}

/// The texts of `el`, laid out as `node`, each with where it is.
pub(crate) fn texts_at(
    el: &mut El<'_>,
    tree: &mut Tree,
    node: &Node,
    r: &iced::Renderer,
) -> Vec<(String, iced::Rectangle)> {
    use iced::advanced::widget::{Id, Operation};
    use iced::advanced::Layout;
    struct Texts(Vec<(String, iced::Rectangle)>);
    impl Operation for Texts {
        fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
            operate(self);
        }
        fn text(&mut self, _: Option<&Id>, at: iced::Rectangle, text: &str) {
            self.0.push((text.into(), at));
        }
    }
    let mut texts = Texts(Vec::new());
    el.as_widget_mut()
        .operate(tree, Layout::new(node), r, &mut texts);
    texts.0
}

/// `app`'s window past its menu's fade-in, `width` by `height`, as RGBA pixels.
pub(crate) fn painted(app: &mut App, width: f32, height: f32) -> Vec<u8> {
    let _ = app.frame(std::time::Instant::now() + std::time::Duration::from_secs(2));
    painted_now(app, width, height)
}

/// `painted` as the window is at this moment of its animations.
pub(crate) fn painted_now(app: &App, width: f32, height: f32) -> Vec<u8> {
    use iced::advanced::renderer::Style;
    use iced::advanced::Layout;
    use iced::{mouse, Rectangle};
    let mut r = renderer();
    let limits = Limits::new(Size::ZERO, Size::new(width, height));
    let mut el = view(app);
    let mut tr = Tree::new(el.as_widget());
    tr.diff(el.as_widget());
    let node = el.as_widget_mut().layout(&mut tr, &r, &limits);
    el.as_widget().draw(
        &tr,
        &mut r,
        &if app.tokens.dark {
            iced::Theme::Dark
        } else {
            iced::Theme::Light
        },
        &Style::default(),
        Layout::new(&node),
        mouse::Cursor::Unavailable,
        &Rectangle::new(iced::Point::ORIGIN, Size::new(width, height)),
    );
    iced::advanced::renderer::Headless::screenshot(
        &mut r,
        Size::new(width as u32, height as u32),
        1.0,
        Color::WHITE,
    )
    .to_vec()
}

/// What the pointer's `events`, each at its place over `el` in a window of `size`, send.
pub(crate) fn pointed(
    el: El<'_>,
    size: Size,
    events: &[(iced::mouse::Event, Point)],
) -> Vec<Message> {
    let events = events.iter().map(|(e, at)| (iced::Event::Mouse(*e), *at));
    told(el, size, events)
}

/// What `events`, each with the pointer at its place over `el` in a window of `size`, send.
fn told(
    mut el: El<'_>,
    size: Size,
    events: impl Iterator<Item = (iced::Event, Point)>,
) -> Vec<Message> {
    let r = renderer();
    let mut tree = Tree::new(el.as_widget());
    let limits = Limits::new(Size::ZERO, size);
    let node = el.as_widget_mut().layout(&mut tree, &r, &limits);
    let mut sent = Vec::new();
    for (event, at) in events {
        el.as_widget_mut().update(
            &mut tree,
            &event,
            iced::advanced::Layout::new(&node),
            iced::mouse::Cursor::Available(at),
            &r,
            &mut iced::advanced::clipboard::Null,
            &mut iced::advanced::Shell::new(&mut sent),
            &iced::Rectangle::new(Point::ORIGIN, size),
        );
    }
    sent
}

/// `app`'s window under a mouse, as it is from one frame to the next: the widgets keep their
/// state, and what they send changes the app before the next event.
pub(crate) struct Live {
    pub app: App,
    tree: Tree,
    renderer: iced::Renderer,
    at: Point,
}

impl Live {
    pub fn new(app: App) -> Self {
        Live {
            tree: Tree::empty(),
            renderer: renderer(),
            at: Point::ORIGIN,
            app,
        }
    }

    /// Do `what` with the window's widgets, their layout and the window's place.
    fn with<T>(
        &mut self,
        what: impl FnOnce(&mut El<'_>, &mut Tree, &Node, &mut iced::Renderer, iced::Rectangle) -> T,
    ) -> T {
        let size = Size::new(self.app.width, self.app.height);
        let mut el = view(&self.app);
        self.tree.diff(&el);
        let limits = Limits::new(Size::ZERO, size);
        let node = el
            .as_widget_mut()
            .layout(&mut self.tree, &self.renderer, &limits);
        let window = iced::Rectangle::with_size(size);
        what(&mut el, &mut self.tree, &node, &mut self.renderer, window)
    }

    /// One event of the window, and what the widgets make of it: the messages the app then got.
    pub fn event(&mut self, event: iced::Event) -> Vec<Message> {
        // Outside the window the pointer is nowhere.
        let size = Size::new(self.app.width, self.app.height);
        let cursor = if iced::Rectangle::with_size(size).contains(self.at) {
            iced::mouse::Cursor::Available(self.at)
        } else {
            iced::mouse::Cursor::Unavailable
        };
        let mut sent = Vec::new();
        self.with(|el, tree, node, renderer, window| {
            el.as_widget_mut().update(
                tree,
                &event,
                iced::advanced::Layout::new(node),
                cursor,
                renderer,
                &mut iced::advanced::clipboard::Null,
                &mut iced::advanced::Shell::new(&mut sent),
                &window,
            )
        });
        for message in &sent {
            let _ = self.app.update(message.clone());
        }
        sent
    }

    /// A finger on the window: down at a place, moved to one, lifted, or taken by the system.
    pub fn press_finger(&mut self, x: f32, y: f32) -> Vec<Message> {
        self.at = Point::new(x, y);
        self.finger(|id, position| iced::touch::Event::FingerPressed { id, position })
    }

    pub fn finger_to(&mut self, x: f32, y: f32) -> Vec<Message> {
        self.at = Point::new(x, y);
        self.finger(|id, position| iced::touch::Event::FingerMoved { id, position })
    }

    pub fn lift(&mut self) -> Vec<Message> {
        self.finger(|id, position| iced::touch::Event::FingerLifted { id, position })
    }

    pub fn lose_finger(&mut self) -> Vec<Message> {
        self.finger(|id, position| iced::touch::Event::FingerLost { id, position })
    }

    fn finger(
        &mut self,
        event: fn(iced::touch::Finger, Point) -> iced::touch::Event,
    ) -> Vec<Message> {
        self.event(iced::Event::Touch(event(iced::touch::Finger(1), self.at)))
    }

    /// A second finger's tap.
    pub fn tap_beside(&mut self, x: f32, y: f32) -> Vec<Message> {
        self.at = Point::new(x, y);
        let (id, position) = (iced::touch::Finger(2), self.at);
        let down = iced::touch::Event::FingerPressed { id, position };
        let up = iced::touch::Event::FingerLifted { id, position };
        let sent = [down, up].map(|e| self.event(iced::Event::Touch(e)));
        sent.concat()
    }

    pub fn tap(&mut self, x: f32, y: f32) -> Vec<Message> {
        let mut sent = self.press_finger(x, y);
        sent.extend(self.lift());
        sent
    }

    /// Down at the first of these heights, and on through the others.
    pub fn drag(&mut self, x: f32, ys: &[f32]) -> Vec<Message> {
        let mut sent = self.press_finger(x, ys[0]);
        sent.extend(self.further(&ys[1..]));
        sent
    }

    pub fn further(&mut self, ys: &[f32]) -> Vec<Message> {
        let x = self.at.x;
        ys.iter().flat_map(|&y| self.finger_to(x, y)).collect()
    }

    /// Draw a frame.
    pub fn frame(&mut self) -> Vec<Message> {
        self.frame_at(iced::time::Instant::now())
    }

    fn frame_at(&mut self, now: iced::time::Instant) -> Vec<Message> {
        self.event(iced::Event::Window(iced::window::Event::RedrawRequested(
            now,
        )))
    }

    /// Draw a second's frames, for all that moves to come to rest.
    pub fn settle(&mut self) {
        self.frames(60);
    }

    /// Draw so many frames of a 60 Hz screen.
    pub fn frames(&mut self, n: u32) -> Vec<Message> {
        let now = iced::time::Instant::now();
        let at = |i| now + i * std::time::Duration::from_micros(16_667);
        (0..n).flat_map(|i| self.frame_at(at(i))).collect()
    }

    /// The texts of the window, each with where it is (as laid out, not as scrolled).
    pub fn texts(&mut self) -> Vec<(String, iced::Rectangle)> {
        self.with(|el, tree, node, renderer, _| texts_at(el, tree, node, renderer))
    }

    /// The texts of the preview that can be selected, the same way.
    pub fn selectable(&mut self) -> Vec<(String, iced::Rectangle)> {
        let mut texts = crate::select::Texts::default();
        self.with(|el, tree, node, renderer, _| {
            let layout = iced::advanced::Layout::new(node);
            let el = el.as_widget_mut();
            el.operate(tree, layout, renderer, &mut texts);
        });
        texts.0
    }

    /// Turn the wheel over a place, by so many pixels.
    pub fn wheel(&mut self, x: f32, y: f32, dy: f32) -> Vec<Message> {
        self.at = Point::new(x, y);
        let delta = iced::mouse::ScrollDelta::Pixels { x: 0.0, y: dy };
        self.event(iced::Event::Mouse(iced::mouse::Event::WheelScrolled {
            delta,
        }))
    }

    /// Lay the window out.
    pub fn lay(&mut self) {
        self.with(|_, _, _, _, _| ());
    }

    /// Where the bottom sheet is drawn, if there is one (`bottom_sheet::place`).
    pub fn sheet(&self) -> Option<(f32, f32)> {
        crate::bottom_sheet::place(&self.tree)
    }

    fn button(&mut self, down: bool) -> Vec<Message> {
        let left = iced::mouse::Button::Left;
        self.event(iced::Event::Mouse(if down {
            iced::mouse::Event::ButtonPressed(left)
        } else {
            iced::mouse::Event::ButtonReleased(left)
        }))
    }

    pub fn press(&mut self, x: f32, y: f32) -> Vec<Message> {
        self.at = Point::new(x, y);
        self.button(true)
    }

    pub fn release(&mut self) -> Vec<Message> {
        self.button(false)
    }

    /// Move the pointer, and draw a frame.
    pub fn go(&mut self, x: f32, y: f32) -> Vec<Message> {
        self.at = Point::new(x, y);
        let position = self.at;
        let mut sent = self.event(iced::Event::Mouse(iced::mouse::Event::CursorMoved {
            position,
        }));
        let now = iced::time::Instant::now();
        let frame = iced::window::Event::RedrawRequested(now);
        sent.extend(self.event(iced::Event::Window(frame)));
        sent
    }

    /// What the open tooltip of a cut text says, if there is one.
    pub fn whole(&mut self) -> Option<String> {
        let open = |el: &mut El<'_>, tree: &mut Tree, node: &Node, r: &mut _, window: _| {
            let layout = iced::advanced::Layout::new(node);
            let over = el.as_widget_mut();
            let over = over.overlay(tree, layout, r, &window, Vector::ZERO);
            over.is_some()
        };
        let open = self.with(open);
        crate::tip::said(&self.tree).filter(|_| open)
    }

    /// The shape of the pointer over a place.
    pub fn shape(&mut self, x: f32, y: f32) -> iced::mouse::Interaction {
        let cursor = iced::mouse::Cursor::Available(Point::new(x, y));
        self.with(|el, tree, node, renderer, window| {
            let layout = iced::advanced::Layout::new(node);
            el.as_widget()
                .mouse_interaction(tree, layout, cursor, &window, renderer)
        })
    }

    /// Every widget state there is now (`states`).
    pub fn states(&mut self) -> Vec<usize> {
        self.tree.diff(view(&self.app));
        states(&self.tree)
    }

    /// How many of the states `before` are gone.
    pub fn lost(&mut self, before: &[usize]) -> usize {
        self.tree.diff(view(&self.app));
        lost(before, &self.tree)
    }
}
