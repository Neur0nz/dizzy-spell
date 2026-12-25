//! The window resized a few pixels at a time, frame by frame, as a person drags its edge.

use super::testing::renderer;
use super::*;
use crate::preview::{Block, BlockKind, Preview};
use iced::advanced::layout::Limits;
use iced::advanced::widget::operation::scrollable::{AbsoluteOffset, Scrollable};
use iced::advanced::widget::{Id, Operation, Tree};
use iced::advanced::{clipboard, Layout as Placed, Shell};
use iced::{Rectangle, Size};

/// `app`'s window, whose widgets keep their state from one frame to the next.
struct Window {
    app: App,
    tree: Tree,
    renderer: iced::Renderer,
}

/// The texts of a frame where they are on screen, and how far down each scrollable is.
#[derive(Default)]
struct Drawn {
    texts: Vec<(String, Rectangle)>,
    scrolled: Vec<f32>,
    /// The largest one's view.
    view: Rectangle,
    /// How far what is told now is scrolled: a scrollable tells what it holds as if it were not.
    inside: f32,
    /// The same for what the scrollable just told of holds.
    next: f32,
    /// Scroll all of them there.
    to: Option<f32>,
}

impl Operation for Drawn {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation)) {
        let was = self.inside;
        self.inside += std::mem::take(&mut self.next);
        operate(self);
        self.inside = was;
    }

    fn text(&mut self, _: Option<&Id>, at: Rectangle, text: &str) {
        let at = at - Vector::new(0.0, self.inside);
        self.texts.push((text.into(), at));
    }

    /// The rows of a document, whose words are not told.
    fn custom(&mut self, _: Option<&Id>, at: Rectangle, state: &mut dyn std::any::Any) {
        if let Some(known) = state.downcast_ref::<crate::tall::Known>() {
            self.texts
                .extend(known.rows().enumerate().map(|(i, (top, height))| {
                    let row = Rectangle {
                        y: at.y + top - self.inside,
                        height,
                        ..at
                    };
                    (format!("row {i}"), row)
                }));
        }
    }

    fn scrollable(
        &mut self,
        _: Option<&Id>,
        view: Rectangle,
        _: Rectangle,
        by: Vector,
        state: &mut dyn Scrollable,
    ) {
        self.next = by.y;
        if view.height * view.width >= self.view.height * self.view.width {
            self.view = view;
        }
        self.scrolled.push(by.y);
        if self.to.is_some() {
            state.scroll_to(AbsoluteOffset {
                x: None,
                y: self.to,
            });
        }
    }
}

impl Window {
    fn new(app: App) -> Self {
        Window {
            app,
            tree: Tree::empty(),
            renderer: renderer(),
        }
    }

    /// One frame at `size`, as `iced_winit` draws it: what the widgets say before it changes the
    /// app and has the window built again, twice at most.
    fn frame(&mut self, size: Size) -> Drawn {
        for built in 0.. {
            let known = self.app.window_size();
            let mut el = crate::quiet::size_check(view(&self.app), known, Message::Resized);
            self.tree.diff(&el);
            let limits = Limits::new(Size::ZERO, size);
            let mut node = el
                .as_widget_mut()
                .layout(&mut self.tree, &self.renderer, &limits);
            let mut sent = Vec::new();
            loop {
                let now = std::time::Instant::now();
                let mut shell = Shell::new(&mut sent);
                el.as_widget_mut().update(
                    &mut self.tree,
                    &iced::Event::Window(iced::window::Event::RedrawRequested(now)),
                    Placed::new(&node),
                    iced::mouse::Cursor::Unavailable,
                    &self.renderer,
                    &mut clipboard::Null,
                    &mut shell,
                    &Rectangle::with_size(size),
                );
                if !shell.is_layout_invalid() {
                    break;
                }
                node = el
                    .as_widget_mut()
                    .layout(&mut self.tree, &self.renderer, &limits);
            }
            if sent.is_empty() {
                let mut drawn = Drawn::default();
                let at = Placed::new(&node);
                el.as_widget_mut()
                    .operate(&mut self.tree, at, &self.renderer, &mut drawn);
                return drawn;
            }
            assert!(built < 2, "{size:?}: drawn before it heard {sent:?}");
            drop(el);
            for message in sent {
                let _ = self.app.update(message);
            }
        }
        unreachable!()
    }

    fn scroll(&mut self, size: Size, to: f32) {
        self.frame(size);
        let mut el = crate::quiet::size_check(view(&self.app), size, Message::Resized);
        let limits = Limits::new(Size::ZERO, size);
        let node = el
            .as_widget_mut()
            .layout(&mut self.tree, &self.renderer, &limits);
        let mut drawn = Drawn {
            to: Some(to),
            ..Drawn::default()
        };
        el.as_widget_mut().operate(
            &mut self.tree,
            Placed::new(&node),
            &self.renderer,
            &mut drawn,
        );
        drop(el);
        self.frame(size);
    }
}

/// A search that found 60 files, with five top hits over them.
fn found() -> App {
    let mut app = crate::testing::app();
    app.line.text = "r".into();
    let _ = app.update(Message::Resized(Size::new(1400.0, 800.0)));
    let rows = (0..60).map(|i| crate::testing::row(&format!("/home/ada/work/r{i}.txt")));
    let page = crate::testing::page(&app, 0, rows.collect(), false);
    let _ = app.update(page);
    let tops = ["/r/top0", "/r/top1", "/r/top2", "/r/top3", "/r/top4"];
    let tops = crate::testing::top_hits(&app, &tops);
    let _ = app.update(tops);
    app
}

/// Narrower or lower and back, a few pixels at a time.
fn there_and_back(from: Size, to: Size) -> impl Iterator<Item = Size> {
    const STEPS: i32 = 60;
    (0..=2 * STEPS).map(move |i| {
        let part = (STEPS - (i - STEPS).abs()) as f32 / STEPS as f32;
        let between = |a: f32, b: f32| (a + (b - a) * part).round();
        Size::new(
            between(from.width, to.width),
            between(from.height, to.height),
        )
    })
}

/// The first frame at each size is as the window stays at it: nothing comes right a frame later.
fn never_corrected(app: App, from: Size, to: Size) {
    let mut window = Window::new(app);
    for size in there_and_back(from, to) {
        let first = window.frame(size);
        assert_eq!(first.texts, window.frame(size).texts, "{size:?}");
    }
}

#[test]
fn a_frame_at_a_new_width_is_right_at_once() {
    never_corrected(found(), Size::new(1500.0, 700.0), Size::new(420.0, 700.0));
}

#[test]
fn a_frame_at_a_new_height_is_right_at_once() {
    let mut app = found();
    app.list.scroll_by(1e9);
    never_corrected(app, Size::new(1400.0, 900.0), Size::new(1400.0, 300.0));
}

#[test]
fn a_frame_of_settings_at_a_new_width_is_right_at_once() {
    let mut app = crate::testing::app();
    let _ = app.update(Message::OpenSettings);
    never_corrected(app, Size::new(1000.0, 700.0), Size::new(420.0, 700.0));
}

#[test]
fn the_results_stay_where_they_are_as_the_window_is_made_lower() {
    let mut window = Window::new(found());
    let (high, low) = (Size::new(1400.0, 800.0), Size::new(1400.0, 300.0));
    let place = |drawn: &Drawn| {
        let heading = drawn.texts.iter().find(|(s, _)| s == "All matches");
        heading.expect("the heading over the rows shows").1.y
    };
    let was = place(&window.frame(high));
    for size in there_and_back(high, low) {
        assert_eq!(place(&window.frame(size)), was, "{size:?}");
    }
    // The next search has as many as leave its rows room in the window as it is now.
    let _ = window.app.update(Message::Resized(low));
    assert_eq!(window.app.top_hits().len(), 5);
    let _ = window.app.update(Message::QueryChanged("to".into()));
    let tops = crate::testing::top_hits(&window.app, &["/r/top0", "/r/top1", "/r/top2"]);
    let _ = window.app.update(tops);
    assert_eq!(window.app.top_hits().len(), 1);
}

/// Apps are in no list below, so those a low window had no room for come as it is made higher.
#[test]
fn a_higher_window_has_the_apps_a_lower_one_cut_off() {
    let mut app = crate::testing::app();
    app.line.text = "r".into();
    let _ = app.update(Message::Resized(Size::new(1400.0, 300.0)));
    let mut tops = crate::testing::top_hits(&app, &["/a", "/b", "/c", "/d", "/e", "/f", "/g"]);
    if let Message::TopHits { hits, .. } = &mut tops {
        hits.iter_mut().for_each(|hit| hit.app = true);
    }
    let _ = app.update(tops);
    let low = app.top_hits().len();
    assert!((1..7).contains(&low), "precondition: {low} of 7 have room");
    let _ = app.update(Message::Resized(Size::new(1400.0, 800.0)));
    assert_eq!(app.top_hits().len(), 7);
    let _ = app.update(Message::Resized(Size::new(1400.0, 300.0)));
    assert_eq!(app.top_hits().len(), low);
}

/// The first text the scrolled part of `window` shows stays where it is in that part from `from`
/// to `to` and back.
fn keeps_its_place(mut window: Window, from: Size, to: Size) {
    window.scroll(from, 700.0);
    let first = window.frame(from);
    let (text, was) = (first.texts.iter())
        .filter(|(_, at)| first.view.contains(at.position()))
        .min_by(|(_, a), (_, b)| a.y.total_cmp(&b.y))
        .unwrap_or_else(|| panic!("no text in {:?} of {:?}", first.view, first.texts));
    let mut moved = std::collections::BTreeSet::new();
    for size in there_and_back(from, to) {
        let drawn = window.frame(size);
        let (_, at) = (drawn.texts.iter())
            .find(|(s, _)| s == text)
            .unwrap_or_else(|| panic!("{size:?}: {text} is gone"));
        // What is over the scrolled part may take another height: Settings' title in a window as
        // narrow as a phone.
        let (at, was) = (at.y - drawn.view.y, was.y - first.view.y);
        assert!(
            (at - was).abs() <= 1.0,
            "{size:?}: {text} went to {at} from {was}"
        );
        moved.insert(drawn.scrolled.iter().map(|y| *y as i32).max());
    }
    assert!(moved.len() > 2, "precondition: the text above wraps again");
    assert_eq!(window.frame(from).scrolled, first.scrolled);
}

#[test]
fn settings_stay_scrolled_to_what_they_show() {
    let mut app = crate::testing::app();
    let _ = app.update(Message::OpenSettings);
    // Past the width where the list of sections goes, too.
    let (from, to) = (Size::new(1000.0, 700.0), Size::new(430.0, 700.0));
    keeps_its_place(Window::new(app), from, to);
}

#[test]
fn a_preview_stays_scrolled_to_what_it_shows() {
    let mut app = found();
    app.set_top_at(None);
    app.preview = Some(true);
    let text = |i: usize| {
        format!(
            "Paragraph {i} {}",
            "says a few more words ".repeat(6 + i % 7)
        )
    };
    let block = |i| Block {
        kind: BlockKind::Paragraph,
        runs: vec![crate::preview::DocRun {
            text: text(i),
            bold: false,
            italic: false,
            underline: false,
        }],
    };
    let path = app
        .selected_item()
        .expect("a row is selected")
        .row
        .path
        .clone();
    let ask = crate::preview::Ask::new(path, 1, 0, false);
    app.shown = Some(std::sync::Arc::new(Preview {
        ask,
        body: Body::Doc((0..200).map(block).collect()),
        more: false,
    }));
    app.pane_width = Some(900.0);
    let (from, to) = (Size::new(1500.0, 700.0), Size::new(950.0, 700.0));
    keeps_its_place(Window::new(app), from, to);
}
