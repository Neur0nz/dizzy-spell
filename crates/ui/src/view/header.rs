//! The header over the results: a title for each column, right over its cells. A press on one
//! orders the results by it, and on the one they are ordered by turns the order round. Over the
//! rows' icons is the button of the Columns menu, which a right-click on the header opens too;
//! on a title it opens the menu of that column.
//!
//! The mouse drags two parts of it: the lines between the titles, which change the widths beside
//! them, and a title itself, which takes its column to another place (`App::grab`). On a tablet it
//! is as high as a finger needs, and nothing in it is dragged: a tap on a title is a press, and a
//! finger held on it a right-click (`pointed`).

use super::*;
use crate::app::drags::Drag;
use crate::pressed_at::{pressed_at, LINE};
use crate::slots::Slots;
use iced::widget::{column, hover};
use iced::Point;

/// The arrow beside the title the results are ordered by, and the gap between the two, in the
/// table's pixels (`tokens::table_unit`).
const ARROW: f32 = 12.0;
const ARROW_GAP: f32 = 3.0;

/// How far the lines between the titles stay clear of the header's edges.
const LINE_CLEAR: f32 = tk::SPACE_SM;

/// Where the rows' first cell starts, after their icon. The space over the icons is the
/// Columns button's, all of it, so that it is as easy to hit as it can be there.
fn left(app: &App) -> f32 {
    tk::LIST_PAD + tk::ROW_PAD + app.lead() + COL_GAP
}

/// How wide the Columns button's tint is, the button itself being wider.
fn columns_tint() -> f32 {
    tk::sizes().control
}

/// How far that tint stays clear of the header's edges.
const COLUMNS_CLEAR: f32 = 2.0;

/// Where the Columns menu starts from the window's left: its box right under the button's tint.
pub(crate) fn columns_menu(app: &App) -> f32 {
    icons_at(app) - columns_tint() / 2.0 - styles::RING
}

/// The middle of the rows' icons.
fn icons_at(app: &App) -> f32 {
    tk::LIST_PAD + tk::ROW_PAD + app.lead() / 2.0
}

/// How wide the place is that catches the pointer over the line between two titles: the gap
/// there, or nearly.
const LINE_GRAB: f32 = 11.0;

/// How far to a side a press on a title goes before it is a drag, and no click.
const TITLE_SLACK: f32 = 6.0;

/// The titles over `cells`, the rows', in a list `width` wide.
pub(crate) fn header(app: &App, cells: &[Cell], width: f32) -> El<'static> {
    let t = app.tokens;
    let high = tk::sizes().header - 1.0;
    let left = left(app);
    // First, as the one part that always shows: each part keeps its state by its place.
    let mut titles = Slots::new().push(columns_button(app, high), Point::ORIGIN, left);
    for c in cells {
        titles = titles.push(title(app, c, high), Point::new(left + c.x, 0.0), c.w);
    }
    let at = |pair: &[Cell]| left + ((pair[0].x + pair[0].w + pair[1].x) / 2.0).floor();
    let lines = |ink: Color| {
        let mut lines = Slots::new();
        for pair in cells.windows(2) {
            let line = fill(Space::new().width(1).height(high - 2.0 * LINE_CLEAR), ink);
            lines = lines.push(line, Point::new(at(pair), LINE_CLEAR), 1.0);
        }
        lines
    };
    // Faint until the pointer is over the header, which draws the darker ones over them.
    let titles = stack![titles, lines(t.hairline)];
    let titles = hover(titles, lines(t.border_strong));
    let titles = fill(titles, t.surface_raised)
        .width(Length::Fill)
        .height(high);
    // What drags the lines is a layer of its own over them all, beside the titles and not on
    // them. (Not in a stack: the header would no longer be under the pointer over a line.)
    let mut header = Slots::new().push(titles, Point::ORIGIN, width);
    let dragged = if crate::system::touch() { &[] } else { cells };
    for (i, pair) in dragged.windows(2).enumerate() {
        let x = at(pair) - (LINE_GRAB / 2.0).floor();
        header = header.push(divider(app, i, high), Point::new(x, 0.0), LINE_GRAB);
    }
    let header = column![container(header).height(high), hline(t.divider, 1.0)];
    mouse_area(header)
        .on_right_press(Message::HeaderMenu(None))
        .into()
}

/// What drags the line after the column at place `i`.
fn divider(app: &App, i: usize, high: f32) -> El<'static> {
    let held = matches!(&app.drag, Some(Drag::Divider { after, .. }) if *after == i);
    let place = Space::new().width(LINE_GRAB).height(high);
    let grab = pressed_at(place, move |p| Message::TableGrab(Grip::Divider(i), p))
        .on_drag(Message::TableDrag)
        .on_release(Message::BarRelease)
        .held(held.then_some(Interaction::ResizingHorizontally));
    // Not while another part of the table is dragged over it.
    if held || app.drag.is_none() {
        grab.upright(app.tokens.spell).into()
    } else {
        grab.into()
    }
}

/// While a title is dragged, the line over the header and the rows where its column lands, for
/// the whole window.
pub(crate) fn landing_line(app: &App) -> Option<El<'static>> {
    let Some(Drag::Title { lands, .. }) = &app.drag else {
        return None;
    };
    let edge = if app.summon { SUMMON_EDGE } else { 0.0 };
    let line = Space::new().width(LINE).height(Length::Fill);
    let place = Padding {
        top: results_top(app) - tk::sizes().header,
        left: edge + left(app) + (lands.line * tk::table_unit()).floor(),
        bottom: edge + crate::bar::height(app),
        ..Padding::ZERO
    };
    Some(
        container(fill(line, app.tokens.spell))
            .padding(place)
            .into(),
    )
}

/// The button of the Columns menu, over the rows' icons.
fn columns_button(app: &App, high: f32) -> El<'static> {
    let (t, tinted) = (app.tokens, columns_tint());
    let glyph = |ink: Color| icons::glyph(crate::Glyph::Columns, ink);
    let kind = app.menu.as_ref().map(|m| m.kind);
    let open = kind == Some(MenuKind::Columns);
    let face = |ink: Color, tint: Color| {
        let face = container(icon(glyph(ink), tk::sizes().icon))
            .center_x(tinted)
            .center_y(high - 2.0 * COLUMNS_CLEAR)
            .style(styles::bar(tint, tk::RADIUS_SM));
        container(face).padding(
            Padding::ZERO
                .left(icons_at(app) - tinted / 2.0)
                .top(COLUMNS_CLEAR),
        )
    };
    let lit = || face(t.ink, t.surface_sunken);
    let rest = if open {
        lit()
    } else {
        face(t.ink_muted, Color::TRANSPARENT)
    };
    let button = button(iced::widget::hover(rest, lit()))
        .width(Length::Fill)
        .height(high)
        .padding(0)
        .on_press(Message::OpenMenu(MenuKind::Columns))
        .style(styles::bare);
    let button = crate::a11y::named(button, Role::Button, "Columns");
    tip(t, button, "Columns", tooltip::Position::Bottom)
}

/// The title of the column at `c`, a button as wide as its cells and aligned as they are. Its ink
/// fades while it is dragged. The name's is not: it stays the first.
fn title(app: &App, c: &Cell, high: f32) -> El<'static> {
    let (t, order) = (app.tokens, app.order);
    let lifted = matches!(&app.drag, Some(Drag::Title { column, .. }) if *column == c.column);
    let f = c.column.facts();
    let sorted = order.column == c.column;
    let size = tk::sizes().caption;
    let [arrow_w, arrow_gap] = [ARROW, ARROW_GAP].map(|w| w * tk::table_unit());
    // The arrow is never cut: the words give it its room.
    let room = if sorted {
        c.w - arrow_w - arrow_gap
    } else {
        c.w
    };
    let words = cut_text(f.title, room, Cut::End, |s| sans_width(s, size));
    let whole = (words != f.title).then_some(f.title.into());
    // In the button's ink, which darkens under the pointer.
    let words = text(words).size(size).font(sans()).wrapping(Wrapping::None);
    let arrow = sorted.then(|| {
        let arrow = if order.descending {
            icons::down
        } else {
            icons::up
        };
        let gap = if f.figures {
            Padding::ZERO.right(arrow_gap)
        } else {
            Padding::ZERO.left(arrow_gap)
        };
        let ink = if lifted { styles::faded(t) } else { t.ink };
        container(icon(arrow(ink), arrow_w)).padding(gap).into()
    });
    // On the side the words do not start or end at, so that they stay in line with the cells.
    let content = if f.figures {
        row![or_empty(arrow), words]
    } else {
        row![words, or_empty(arrow)]
    };
    let content = container(content.align_y(Alignment::Center))
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(edge(f.figures))
        .align_y(Alignment::Center);
    let title = button(content)
        .width(Length::Fill)
        .height(high)
        .padding(0)
        .on_press(Message::SortBy(c.column))
        .style(styles::title(t, sorted, lifted));
    let spoken = if sorted {
        format!("{}, sorted, {}", f.title, order.says())
    } else {
        f.title.to_string()
    };
    let title = crate::a11y::named(title, Role::Button, spoken);
    let column = c.column;
    let title = if column == Column::Name || crate::system::touch() {
        title
    } else {
        pressed_at(title, move |p| Message::TableGrab(Grip::Title(column), p))
            .after(Vector::new(TITLE_SLACK, f32::INFINITY))
            .on_drag(Message::TableDrag)
            .on_release(Message::BarRelease)
            .held(lifted.then_some(Interaction::Grabbing))
            .into()
    };
    // A title that is cut is whole in its tooltip.
    mouse_area(whole_over(t, title, whole))
        .on_right_press(Message::HeaderMenu(Some(column)))
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::set_touch_for_test;
    use crate::view::testing::*;
    use crate::Order;
    use appcore::columns::Table;
    use appcore::store;
    use engine::Progress;
    use iced::advanced::{layout::Limits, widget::Tree, Layout, Shell};
    use iced::{mouse, touch, window, Event, Rectangle, Size};
    use std::time::{Duration, Instant};

    /// A new window's table, one of every column, and one as a hand may have changed it.
    fn tables() -> [Table; 3] {
        let said = |columns: &'static str, widths: &'static str| {
            Table::parse(move |key| match key {
                store::PREF_TABLE_COLUMNS => Some(columns),
                store::PREF_TABLE_WIDTHS => Some(widths),
                _ => None,
            })
        };
        [
            Table::default(),
            said(
                "name,folder,size,modified,type,ext,created,opened,owner,marks",
                "",
            ),
            said(
                "marks,created,folder,type,size",
                "name:180,type:56,created:90,size:96,folder:300",
            ),
        ]
    }

    #[test]
    fn the_titles_stand_over_their_cells() {
        let near = |a: f32, b: f32| (a - b).abs() < 0.6;
        let mut seen = 0;
        // Rows of 44 px and up have a wider place for their icon, and so has the header.
        let places = [
            (28.0, 500.0),
            (28.0, 720.0),
            (28.0, 1000.0),
            (28.0, 1900.0),
            (44.0, 720.0),
            (72.0, 500.0),
            (72.0, 1900.0),
        ];
        for (mut table, (high, width)) in tables()
            .into_iter()
            .flat_map(|t| places.map(|at| (t.clone(), at)))
        {
            table.row = high;
            for sorted in table.columns.clone() {
                let mut app = table_window(table.clone(), width);
                app.order = Order::by(sorted);
                app.fit_list();
                let made = format!("{high}, {width}, by {sorted:?}, {:?}", app.table.columns);
                let (_, inner) = row_width(width, app.content_max());
                let layout = app.table_layout(inner);
                let texts = placed_in(results(&app, width), Size::new(width, 500.0));
                let (titles, rest) = texts.split_at(layout.cells.len());
                // The second row, which is never tall. Its name says nothing of where it is.
                let row_at = tk::HEADER + app.list.top(1) as f32;
                let within = |r: &Rectangle| r.y >= row_at && r.y < row_at + high;
                let mut row: Vec<_> = rest.iter().filter(|(_, r)| within(r)).collect();
                if high >= tk::ROW_TALL && !layout.shows(Column::Folder) {
                    let (_, under) = row.remove(0);
                    assert!(near(under.x, left(&app)), "{made}: {under:?}");
                }
                assert_eq!(row.len(), layout.cells.len() - 1, "{made}: {rest:?}");
                assert!(titles.iter().all(|(_, r)| r.y < tk::HEADER), "{made}");
                for (k, c) in layout.cells.iter().enumerate() {
                    let f = c.column.facts();
                    let (start, end) = (left(&app) + c.x, left(&app) + c.x + c.w);
                    let (words, title) = &titles[k];
                    let made = format!("{made}: {:?} is {title:?}", c.column);
                    assert_eq!(words, f.title, "{made}");
                    // The arrow stands on the side the words do not start or end at.
                    let arrow = if c.column == sorted {
                        ARROW + ARROW_GAP
                    } else {
                        0.0
                    };
                    let right = title.x + title.width;
                    if f.figures {
                        assert!(near(right, end), "{made}, not at {end}");
                        assert!(title.x >= start + arrow - 0.5, "{made}, from {start}");
                    } else {
                        assert!(near(title.x, start), "{made}, not at {start}");
                        assert!(right <= end - arrow + 0.5, "{made}, to {end}");
                    }
                    let Some((_, at)) = k.checked_sub(1).map(|k| row[k]) else {
                        continue;
                    };
                    let right = at.x + at.width;
                    let made = format!("{made} over {at:?}");
                    if f.figures {
                        assert!(near(right, end), "{made}");
                    } else {
                        assert!(near(at.x, start), "{made}");
                    }
                    assert!(at.x >= start - 0.5 && right <= end + 0.5, "{made}");
                    seen += 1;
                }
            }
        }
        assert!(seen > 200, "{seen}");
    }

    /// What `events` at places over the results of `app` send.
    fn pointer(app: &App, events: &[(mouse::Event, Point)]) -> Vec<Message> {
        let size = Size::new(app.width, 500.0);
        pointed(results(app, app.width), size, events)
    }

    #[test]
    fn a_press_and_release_on_a_title_orders_by_it_and_again_turns_it_round() {
        let down = mouse::Event::ButtonPressed(mouse::Button::Left);
        let up = mouse::Event::ButtonReleased(mouse::Button::Left);
        let mut app = table_window(Table::default(), 1000.0);
        let texts = placed_in(results(&app, 1000.0), Size::new(1000.0, 500.0));
        let title = texts.iter().find(|(s, _)| s == "Size").unwrap().1;
        // Anywhere over the column's cells, not on the word alone.
        let at = Point::new(title.x - 10.0, 3.0);
        assert!(pointer(&app, &[(down, at)]).is_empty(), "a press alone");
        let sent = pointer(&app, &[(down, at), (up, Point::new(at.x, 200.0))]);
        assert!(sent.is_empty(), "let go elsewhere: {sent:?}");
        for says in ["largest first", "smallest first", "largest first"] {
            let mut sent = pointer(&app, &[(down, at), (up, at)]);
            assert!(
                matches!(sent[..], [Message::SortBy(Column::Size)]),
                "{sent:?}"
            );
            let _ = app.update(sent.remove(0));
            assert_eq!(app.order.says(), says);
            // What is on screen stays until the rows in the new order come.
            assert!(matches!(app.list.slot(4), list::Slot::Item(_)));
        }
    }

    /// All the space over the icons is the button's, from the window's edge to the first title.
    #[test]
    fn the_space_over_the_icons_opens_the_columns_menu() {
        let down = mouse::Event::ButtonPressed(mouse::Button::Left);
        let up = mouse::Event::ButtonReleased(mouse::Button::Left);
        for row in [tk::ROW, tk::ROW_TALL, 72.0] {
            let table = Table {
                row,
                ..Table::default()
            };
            let app = table_window(table, 1000.0);
            for x in [0.0, icons_at(&app), left(&app) - 0.5] {
                for y in [0.0, tk::HEADER - 1.5] {
                    let at = Point::new(x, y);
                    let sent = pointer(&app, &[(down, at), (up, at)]);
                    assert!(
                        matches!(sent[..], [Message::OpenMenu(MenuKind::Columns)]),
                        "{row}, {at:?}: {sent:?}"
                    );
                }
            }
            let at = Point::new(left(&app) + 0.5, 9.0);
            let name = pointer(&app, &[(down, at), (up, at)]);
            assert!(
                matches!(name[..], [Message::SortBy(Column::Name)]),
                "{row}: {name:?}"
            );
        }
    }

    #[test]
    fn a_right_click_on_a_title_is_about_its_column_and_elsewhere_about_the_table() {
        let right = mouse::Event::ButtonPressed(mouse::Button::Right);
        let app = table_window(Table::default(), 1000.0);
        let layout = app.table_layout(row_width(1000.0, app.content_max()).1);
        let asked = |x: f32| match pointer(&app, &[(right, Point::new(x, 9.0))])[..] {
            [Message::HeaderMenu(column)] => column,
            ref other => panic!("at {x}: {other:?}"),
        };
        for c in &layout.cells {
            for x in [c.x + 0.5, c.x + c.w - 0.5] {
                assert_eq!(asked(left(&app) + x), Some(c.column));
            }
        }
        let first = layout.cells[0];
        let past = layout.cells.last().map_or(0.0, |c| c.x + c.w);
        for x in [
            icons_at(&app),
            left(&app) + first.w + 4.0,
            left(&app) + past + 5.0,
        ] {
            assert_eq!(asked(x), None);
        }
    }

    /// `results_top`, where the table's menus open, is where the header ends.
    #[test]
    fn the_results_start_where_the_menus_think_they_do() {
        let size = Size::new(1000.0, 600.0);
        for (summon, header, indexing) in [
            (false, true, false),
            (false, false, false),
            (true, true, false),
            (true, false, true),
            (false, true, true),
        ] {
            let mut app = table_window(Table::default(), size.width);
            app.summon = summon;
            (app.table.full.header, app.table.summon.header) = (header, header);
            if indexing {
                app.status = Status::Indexing(Progress::listing(7, None));
            }
            let row = |texts: Vec<(String, Rectangle)>| {
                let folder = texts.into_iter().find(|(s, _)| s == "/home");
                folder.expect("the first row").1.y
            };
            let alone = row(placed_in(results(&app, size.width), size));
            let head = if header { tk::HEADER } else { 0.0 };
            let top = row(placed(&app, size)) - (alone - head);
            let made = format!("summon {summon}, header {header}, indexing {indexing}");
            assert!((results_top(&app) - top).abs() < 0.6, "{made}: {top}");
        }
    }

    #[test]
    fn the_header_shows_over_a_list_of_columns_where_the_window_has_it_on() {
        let first = |app: &App| {
            let node = lay(results(app, app.width), app.width);
            (app.header_shows(), node.children()[0].size().height)
        };
        let (on, off) = ((true, tk::HEADER), (false, 0.0));
        let mut app = table_window(Table::default(), 1000.0);
        assert_eq!(first(&app), on);
        // Each window has a switch of its own.
        app.table.summon.header = false;
        assert_eq!(first(&app), on);
        app.summon = true;
        assert_eq!(first(&app), off);
        app.table.summon.header = true;
        assert_eq!(first(&app), on);
        // A tablet's is as high as a finger needs. A phone's rows have no columns, and in a short
        // window it would take the place of a row.
        let touch = |app: &mut App, width, height| {
            set_touch_for_test(true);
            let _ = app.update(Message::Resized(Size::new(width, height)));
            let first = first(app);
            set_touch_for_test(false);
            first
        };
        assert_eq!(touch(&mut app, 1000.0, 600.0), (true, 49.0));
        assert_eq!(touch(&mut app, 899.0, 600.0), off);
        assert_eq!(touch(&mut app, 1000.0, 200.0), off);
        assert_eq!(first(&app), on);
        // Not over a search that found nothing, nor over the first view.
        app.list.set_total(0);
        assert_eq!(first(&app), off);
        let mut app = table_window(Table::default(), 1000.0);
        app.line.text.clear();
        assert!(app.home());
        assert_eq!(first(&app), off);
    }

    /// On a tablet the titles stand over their cells as with a mouse, whatever the text's size, and
    /// the rows below, one line each, have the touch rows' height.
    #[test]
    fn a_tablet_s_titles_stand_over_their_cells() {
        let near = |a: f32, b: f32| (a - b).abs() < 0.6;
        for (text, large) in [(1.0, false), (1.0, true), (1.3, false), (2.0, false)] {
            for (mut table, width) in tables()
                .into_iter()
                .flat_map(|t| [900.0, 1280.0, 1900.0].map(|w| (t.clone(), w)))
            {
                table.large = large;
                let size = Size::new(width, 800.0);
                let mut app = touch_window(table, size, text);
                app.order = Order::by(Column::Size);
                let made = format!("{width}, {text}, {:?}", app.table.columns);
                let layout = app.table_layout(row_width(width, app.content_max()).1);
                let texts = placed_in(results(&app, width), size);
                let (titles, rest) = texts.split_at(layout.cells.len());
                let head = tk::sizes().header;
                assert!(head >= 48.0, "{made}");
                let row_at = head + app.list.top(1) as f32;
                let high = app.list.row_height(1);
                assert_eq!(high, app.touch_row());
                let within = |r: &Rectangle| r.y >= row_at && r.y < row_at + high;
                let mut row: Vec<_> = rest.iter().filter(|(_, r)| within(r)).collect();
                if !layout.shows(Column::Folder) {
                    row.remove(0);
                }
                for (k, c) in layout.cells.iter().enumerate() {
                    let (start, end) = (left(&app) + c.x, left(&app) + c.x + c.w);
                    let cell = k.checked_sub(1).map(|k| &row[k].1);
                    for at in [Some(&titles[k].1), cell].into_iter().flatten() {
                        let made = format!("{made}: {:?} at {at:?}", c.column);
                        let right = at.x + at.width;
                        assert!(at.x >= start - 0.6 && right <= end + 0.6, "{made}");
                        if c.column.facts().figures {
                            assert!(near(right, end), "{made}, not at {end}");
                        } else {
                            assert!(near(at.x, start), "{made}, not at {start}");
                        }
                    }
                }
            }
        }
    }

    /// What a finger's `events` over the results of `app`, `held` long before the last, send.
    fn finger(app: &App, events: &[touch::Event], held: Duration) -> Vec<Message> {
        let r = renderer();
        let size = Size::new(app.width, 500.0);
        let mut el: El =
            crate::pointed::pointed(results(app, app.width), Message::RightPress).into();
        let mut tree = Tree::new(&el);
        let node = el
            .as_widget_mut()
            .layout(&mut tree, &r, &Limits::new(Size::ZERO, size));
        let mut sent = Vec::new();
        let (last, first) = events.split_last().unwrap();
        let frame = window::Event::RedrawRequested(Instant::now() + held);
        let events = first.iter().map(|e| Event::Touch(*e));
        let events = events.chain([Event::Window(frame), Event::Touch(*last)]);
        for event in events {
            let at = match event {
                Event::Touch(
                    touch::Event::FingerPressed { position, .. }
                    | touch::Event::FingerLifted { position, .. },
                ) => mouse::Cursor::Available(position),
                _ => mouse::Cursor::Unavailable,
            };
            el.as_widget_mut().update(
                &mut tree,
                &event,
                Layout::new(&node),
                at,
                &r,
                &mut iced::advanced::clipboard::Null,
                &mut Shell::new(&mut sent),
                &Rectangle::with_size(size),
            );
        }
        sent.retain(|m| !matches!(m, Message::ListSize(_)));
        sent
    }

    #[test]
    fn a_tap_on_a_tablet_s_title_orders_by_it_and_a_finger_held_there_opens_its_menu() {
        let mut app = touch_window(Table::default(), Size::new(1280.0, 800.0), 1.0);
        let layout = app.table_layout(row_width(1280.0, app.content_max()).1);
        let at = |x: f32| Point::new(left(&app) + x, 40.0);
        let places: Vec<(Point, Column)> = layout
            .cells
            .iter()
            .flat_map(|c| [(at(c.x + 1.0), c.column), (at(c.x + c.w - 1.0), c.column)])
            .collect();
        let columns = Point::new(4.0, 4.0);
        let press = |app: &App, position: Point, held: u64| {
            let id = touch::Finger(1);
            let down = touch::Event::FingerPressed { id, position };
            let up = touch::Event::FingerLifted { id, position };
            finger(app, &[down, up], Duration::from_millis(held))
        };
        for (at, column) in places {
            let sent = press(&app, at, 50);
            assert!(
                matches!(sent[..], [Message::SortBy(c)] if c == column),
                "a tap at {at:?}: {sent:?}"
            );
            let sent = press(&app, at, 2000);
            assert!(
                matches!(sent[..], [Message::RightPress(p), Message::HeaderMenu(Some(c))]
                    if p == at && c == column),
                "held at {at:?}: {sent:?}"
            );
        }
        let sent = press(&app, columns, 50);
        assert!(
            matches!(sent[..], [Message::OpenMenu(MenuKind::Columns)]),
            "{sent:?}"
        );
        // Ordered by it, the next tap turns it round.
        for says in ["largest first", "smallest first"] {
            let _ = app.update(Message::SortBy(Column::Size));
            assert_eq!(app.order.says(), says);
        }
        // The menu opens under the title, the finger's place along it.
        let _ = app.update(Message::RightPress(Point::new(700.0, 90.0)));
        let _ = app.update(Message::HeaderMenu(Some(Column::Size)));
        let menu = app.menu.as_ref().unwrap();
        assert_eq!(menu.kind, MenuKind::Title(Column::Size));
        let anchor = menu.anchor.unwrap();
        assert_eq!((anchor.x, anchor.y), (700.0, results_top(&app)));
    }

    #[test]
    fn every_title_fits_beside_the_arrow_in_its_narrowest_column() {
        for c in Column::ALL {
            let f = c.facts();
            let title = sans_width(f.title, tk::sizes().caption) / tk::table_unit();
            let wide = title + ARROW + ARROW_GAP;
            assert!(wide <= f.min, "{c:?}: {wide} in {}", f.min);
        }
    }
}
