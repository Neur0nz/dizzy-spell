//! What the mouse drags in the results table: the line between two columns' titles, a title, and
//! the bottom edge of a row. The menus do the same (`table`), and a finger has only them.

use crate::*;
use appcore::columns::{dragged_height, Layout, Widths};
use iced::{Point, Vector};

/// A part of the table under the mouse's hold (`Grip`), and what the drag makes of the table so
/// far. The table itself (`App::table`) changes once, as the button comes up: until then nothing
/// is saved, no other window follows, and Esc has nothing to undo.
#[derive(Debug, Clone)]
pub(crate) enum Drag {
    /// The line after the column at place `after` of `from`, the layout at the press; `widths` are
    /// the window's now.
    Divider {
        after: usize,
        from: Layout,
        widths: Widths,
        /// Whether it went anywhere yet, and is no click (`LINE_SLACK`).
        moved: bool,
    },
    /// A column's title, pressed at `x` of the cells in the layout `from`, on its way to `lands`.
    Title {
        column: Column,
        x: f32,
        from: Layout,
        lands: Landing,
    },
    /// The bottom edge of a row, `from` high at the press and `now` now. (The list knows its own
    /// row's number, which may change: `List::dragged`.)
    Row { at: RowAt, from: f32, now: f32 },
}

/// Where a dragged column would land.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Landing {
    /// The column it was dropped before; none after the last.
    before: Option<Column>,
    /// Where it starts then, from the start of the first cell: in the middle of a gap, in the
    /// table's pixels (`tokens::table_unit`).
    pub line: f32,
}

/// Whether `message` does nothing in mid-drag: a key, but Esc, which gives the drag up; the
/// wheel, which would take a row from under the pointer; and a menu.
pub(crate) fn waits(message: &Message) -> bool {
    match message {
        Message::Key(key) => *key != Press::Esc,
        Message::Wheel(_)
        | Message::OpenMenu(_)
        | Message::HeaderMenu(_)
        | Message::RowMenu(_)
        | Message::ListedMenu(..)
        | Message::TopMenu(_) => true,
        _ => false,
    }
}

/// How far to a side the line between two titles goes before it moves: the hand shakes in a
/// double-click.
const LINE_SLACK: f32 = 3.0;

impl App {
    /// The mouse has hold of `grip` of the table, `at` this point of it. A second press on the
    /// line after a column fits that column, as the menu does.
    pub(crate) fn grab(&mut self, grip: Grip, at: Point) -> Task<Message> {
        // One that opened since the press.
        if self.menu.is_some() {
            return Task::none();
        }
        let (from, unit) = (self.table_now(), tokens::table_unit());
        self.drag = match grip {
            Grip::Divider(after) => {
                let again = self.clicked_again(Clicked::Divider(after));
                if let Some(cell) = from.cells.get(after).filter(|_| again) {
                    return self.change(Change::Fit(cell.column));
                }
                let widths = self.table_pane().widths;
                Some(Drag::Divider {
                    after,
                    from,
                    widths,
                    moved: false,
                })
            }
            Grip::Title(column) => {
                let cell = from.cells.iter().find(|c| c.column == column);
                cell.map(|c| c.x + at.x / unit).map(|x| Drag::Title {
                    column,
                    x,
                    lands: self.landing(&from, column, x),
                    from,
                })
            }
            Grip::Row(at, from) => {
                // Nothing scrolls it from under the pointer.
                self.glide = None;
                if let RowAt::List(i) = at {
                    self.list.drag_row(Some((i, from)));
                }
                Some(Drag::Row {
                    at,
                    from,
                    now: from,
                })
            }
        };
        Task::none()
    }

    /// The pointer is `by` from where it took hold of the table; whether that changed anything.
    pub(crate) fn drag_by(&mut self, by: Vector) -> bool {
        // Nothing once the drag was given up, though the button is still down.
        let Some(mut drag) = self.drag.take() else {
            return false;
        };
        let along = by.x / tokens::table_unit();
        let changed = match &mut drag {
            Drag::Divider {
                after,
                from,
                widths,
                moved,
            } => {
                if !*moved && by.x.abs() >= LINE_SLACK {
                    *moved = true;
                    // The next press is no second click.
                    self.last_click = None;
                }
                if !*moved {
                    self.drag = Some(drag);
                    return false;
                }
                let now = from.trade(&self.table_pane().widths, *after, along);
                std::mem::replace(widths, now) != now
            }
            Drag::Title {
                column,
                x,
                from,
                lands,
            } => {
                let now = self.landing(from, *column, *x + along);
                std::mem::replace(lands, now) != now
            }
            Drag::Row { from, now, .. } => {
                let dy = by.y.round();
                let row = self.list.dragged().map(|(i, _)| i);
                // A row with a line of its file's text is never lower than that needs.
                let known = row.is_some_and(|i| self.list.inside_at(i).is_some());
                let least = if self.list.quotes || known {
                    tokens::ROW_TALL
                } else {
                    0.0
                };
                let was = *now;
                *now = if dy == 0.0 {
                    *from
                } else {
                    dragged_height((*from + dy).max(least))
                };
                if let Some(i) = row {
                    self.list.drag_row(Some((i, *now)));
                }
                *now != was
            }
        };
        self.drag = Some(drag);
        changed
    }

    /// Where `column` of the layout `from` lands when it is let go at `x`: before the first other
    /// column whose middle is past `x`, as far as the table moves it (`Table::move_before`).
    fn landing(&self, from: &Layout, column: Column, x: f32) -> Landing {
        let mut others = from.cells.iter().skip(1).filter(|c| c.column != column);
        let before = others.find(|c| x < c.x + c.w / 2.0).map(|c| c.column);
        let mut table = self.table.clone();
        table.move_before(column, before, &self.fitting_now());
        // The last of those left of it then that shows now.
        let left = table.columns.iter().take_while(|&&c| c != column);
        let place = |of: &Column| from.cells.iter().position(|c| c.column == *of);
        let i = left.filter_map(place).last().unwrap_or(0);
        let end = from.cells[i].x + from.cells[i].w;
        let line = match from.cells.get(i + 1) {
            Some(next) => (end + next.x) / 2.0,
            None => end + view::COL_GAP / 2.0,
        };
        Landing { before, line }
    }

    /// Whether what is dragged is still there, and where it was: the columns that show may change
    /// under it (the window's size, the other window, an index that stops keeping one), and the
    /// rows (`List::dragged`).
    pub(super) fn drag_holds(&self) -> bool {
        let covered = self.settings_open || self.menu.is_some();
        !covered
            && match &self.drag {
                Some(Drag::Divider { from, .. } | Drag::Title { from, .. }) => {
                    let widths = &self.table_pane().widths;
                    self.header_shows() && self.table.solve(widths, &self.fitting_now()) == *from
                }
                Some(Drag::Row { at, .. }) => match *at {
                    // What follows the pointer is the widget of the row that had this number.
                    RowAt::List(i) => {
                        let (a, b) = self.list.shown();
                        self.list.dragged().is_some() && (a..b).contains(&i)
                    }
                    RowAt::Top(k) => k < self.top_hits().len(),
                    RowAt::Other(k) => {
                        let other = self.readings.other.as_ref();
                        self.reading_heads().is_some() && other.is_some_and(|o| k < o.items.len())
                    }
                },
                None => false,
            }
    }

    /// Whether the mouse has hold of a part of the window that follows it, but for the
    /// scrollbar's thumb.
    pub(crate) fn drags(&self) -> bool {
        self.pane_drag.is_some() || self.drag.is_some()
    }

    /// The row whose edge is dragged, and how high that makes it.
    pub(crate) fn dragged_row(&self) -> Option<(RowAt, f32)> {
        match (&self.drag, self.list.dragged()) {
            (Some(Drag::Row { .. }), Some((i, h))) => Some((RowAt::List(i), h)),
            (Some(Drag::Row { at, now, .. }), None) => Some((*at, *now)),
            _ => None,
        }
    }

    /// The mouse has hold of the preview pane's edge.
    pub(crate) fn grab_pane(&mut self) {
        self.pane_drag = Some((self.pane_width(), self.pane_width));
    }

    /// The pointer is `by` to the right of where it took hold of that; whether the pane's width
    /// changed.
    pub(crate) fn drag_pane(&mut self, by: f32) -> bool {
        let Some((from, _)) = self.pane_drag else {
            return false;
        };
        let was = self.pane_width();
        self.pane_width = Some(from - by);
        let now = self.pane_width();
        self.pane_width = Some(now);
        now != was
    }

    /// The window lost the focus. The system may have taken the mouse with it, as Windows does to
    /// lock the screen or to ask for an administrator, and then never says that the button came
    /// up: a drag would go on with none held. So it is given up, as with Esc.
    pub(crate) fn let_drags_go(&mut self) {
        self.give_up_drag();
        self.list.bar_release();
        if let Some((_, was)) = self.pane_drag.take() {
            self.pane_width = was;
            self.fit_list();
        }
    }

    /// The table is as it was before the drag.
    pub(crate) fn give_up_drag(&mut self) {
        self.drag = None;
        self.list.drag_row(None);
    }

    /// The list is not where it was in the window, or not as high: a row of it that is dragged
    /// may be out from under the pointer.
    pub(crate) fn give_up_list_row(&mut self) {
        if self.list.dragged().is_some() {
            self.give_up_drag();
        }
    }

    /// The button came up: the table is what the drag made of it, for every window and the next
    /// start.
    pub(crate) fn end_drag(&mut self) -> Task<Message> {
        let mut table = self.table.clone();
        match self.drag.take() {
            Some(Drag::Divider { widths, .. }) if self.summon => table.summon.widths = widths,
            Some(Drag::Divider { widths, .. }) => table.full.widths = widths,
            Some(Drag::Title { column, lands, .. }) => {
                table.move_before(column, lands.before, &self.fitting_now());
            }
            Some(Drag::Row { from, now, .. }) if now != from => table.row = now,
            _ => {}
        }
        if table != self.table {
            self.change_table(table);
        }
        self.list.drag_row(None);
        self.fetch()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::testing::{item, table_window, Live};
    use appcore::columns::Table;
    use iced::mouse::Interaction;
    use iced::Size;
    use view::{results_top, COL_GAP};

    /// Where the first cell of a row starts, in the full window.
    const LEFT: f32 = tokens::LIST_PAD + tokens::ROW_PAD + tokens::ICON + COL_GAP;
    /// Under a row's icon.
    const ICON: f32 = 20.0;

    fn many() -> Table {
        let mut table = Table::default();
        table.columns.extend([Column::Type, Column::Owner]);
        table
    }

    /// A window on 60 results in `table`, `width` wide, once it knows how high its list is.
    fn live(table: Table, width: f32) -> Live {
        let mut app = table_window(table, width);
        let rows = (0..60).map(|i| item(&format!("notes-{i}.txt"), "/home", "notes"));
        app.list.put(0, rows.collect(), 60);
        app.list.set_total(60);
        let mut live = Live::new(app);
        for _ in 0..2 {
            live.go(width / 2.0, 400.0);
        }
        live
    }

    /// The middle of the header, and of the line after its column `i`.
    fn line(app: &App, i: usize) -> Point {
        let cells = app.table_now().cells;
        let gap = (cells[i].x + cells[i].w + cells[i + 1].x) / 2.0;
        let gap = gap * tokens::table_unit();
        Point::new(LEFT + gap.floor() + 0.5, results_top(app) - 14.0)
    }

    /// The middle of the title of `column`.
    fn title(app: &App, column: Column) -> Point {
        let cells = app.table_now().cells;
        let c = cells.iter().find(|c| c.column == column).unwrap();
        let middle = (c.x + c.w / 2.0) * tokens::table_unit();
        Point::new(LEFT + middle, results_top(app) - 14.0)
    }

    /// Where the top and the bottom of row `i` are in the window.
    fn row(app: &App, i: usize) -> (f32, f32) {
        let top = results_top(app) + (app.list.top(i) - app.list.scroll) as f32;
        (top, top + app.list.row_height(i))
    }

    fn columns(app: &App) -> Vec<Column> {
        app.table_now().cells.iter().map(|c| c.column).collect()
    }

    /// Take hold of `at`, and say so.
    fn hold(live: &mut Live, at: Point) {
        live.go(at.x, at.y);
        live.press(at.x, at.y);
    }

    #[test]
    fn the_line_between_two_titles_stays_under_the_pointer() {
        for (table, width) in [(Table::default(), 1000.0), (many(), 1400.0)] {
            let mut live = live(table.clone(), width);
            let from = live.app.table_now();
            for i in 0..from.cells.len() - 1 {
                let at = line(&live.app, i);
                // Anywhere in the 11 px over the gap.
                hold(&mut live, Point::new(at.x + 5.0, at.y));
                let mut stopped = 0;
                for by in (-60..60).map(|k| k as f32 * 13.0) {
                    live.go(at.x + 5.0 + by, at.y);
                    let now = live.app.table_now();
                    let went = line(&live.app, i).x - at.x;
                    let said = format!("line {i} of {width}, {by}: {:?}", now.cells);
                    // Widths are whole in the table's pixels, and `line` in the window's.
                    if (went - by).abs() <= 0.5 + tokens::table_unit() {
                        continue;
                    }
                    stopped += 1;
                    // As far as it goes: the side that grows is as wide as it gets, or the
                    // other has no more to give.
                    assert!(went.abs() < by.abs() && went * by >= 0.0, "{said}");
                    let (left, right) = now.cells.split_at(i + 1);
                    let (grows, gives) = if by > 0.0 {
                        (left.last(), right)
                    } else {
                        (right.first(), left)
                    };
                    let full = grows.is_some_and(|c| c.w == c.max);
                    assert!(full || gives.iter().all(|c| c.w == c.min), "{said}");
                }
                assert!(stopped > 0, "line {i} of {width}");
                // Back where it began, with nothing to keep.
                live.go(at.x + 5.0, at.y);
                live.release();
                assert_eq!(live.app.table_now(), from);
                assert_eq!(live.app.table, table);
            }
        }
    }

    /// One message a frame, a pointer of a shape of its own, and rows that show the widths.
    #[test]
    fn what_is_dragged_shows_in_the_next_frame() {
        let mut live = live(Table::default(), 1000.0);
        let size = Size::new(1000.0, 600.0);
        let place = |live: &Live, words: &str| {
            let texts = view::testing::placed(&live.app, size);
            texts.into_iter().find(|(s, _)| s == words).unwrap().1.x
        };
        let was = (place(&live, "Folder"), place(&live, "/home"));
        let at = line(&live.app, 0);
        assert_eq!(live.shape(at.x, at.y), Interaction::ResizingHorizontally);
        assert_eq!(live.shape(at.x - 7.0, at.y), Interaction::Pointer);
        assert_eq!(live.shape(at.x, at.y + 200.0), Interaction::Pointer);
        hold(&mut live, at);
        for x in 1..40 {
            let position = Point::new(at.x - x as f32, 300.0);
            let moved = iced::mouse::Event::CursorMoved { position };
            assert!(live.event(iced::Event::Mouse(moved)).is_empty());
        }
        let sent = live.go(at.x - 40.0, 300.0);
        assert!(matches!(sent[..], [Message::TableDrag(_)]), "{sent:?}");
        // Whatever it is over.
        assert_eq!(live.shape(300.0, 300.0), Interaction::ResizingHorizontally);
        let now = (place(&live, "Folder"), place(&live, "/home"));
        assert_eq!(now.0, now.1);
        // Widths are whole in the table's pixels.
        let off = was.0 - 40.0 - now.0;
        assert!(off.abs() <= tokens::table_unit() / 2.0, "{was:?}, {now:?}");
        live.release();
        assert_eq!(live.shape(300.0, 300.0), Interaction::Pointer);
    }

    /// Prefs are written once, on the release, which counts wherever it is.
    #[test]
    fn a_drag_that_ends_outside_the_window_is_kept_once() {
        let dir = testkit::TempDir::new();
        let file = dir.join("prefs.tsv");
        let load = || store::Prefs::load(Some(&dir)).table;
        let mut live = live(Table::default(), 1000.0);
        live.app.store_dir = Some(dir.to_path_buf());
        let grips = [
            line(&live.app, 1),
            title(&live.app, Column::Folder),
            Point::new(ICON, row(&live.app, 2).1 - 2.0),
        ];
        for at in grips {
            let was = live.app.table.clone();
            let said = std::fs::read(&file);
            let _ = std::fs::remove_file(&file);
            hold(&mut live, at);
            for to in [(at.x + 40.0, at.y + 11.0), (4000.0, 9000.0)] {
                live.go(to.0, to.1);
                assert!(live.app.drag.is_some(), "{at:?}");
                assert_eq!(live.app.table, was, "{at:?}");
            }
            assert!(wait_for_running(Duration::from_secs(10)));
            assert!(!file.exists(), "{at:?}: written in mid-drag");
            if let Ok(said) = said {
                std::fs::write(&file, said).unwrap();
            }
            live.release();
            assert!(live.app.drag.is_none());
            assert_ne!(live.app.table, was, "{at:?}");
            assert_eq!(load(), live.app.table);
            assert!(wait_for_running(Duration::from_secs(10)));
            let said = std::fs::read(&file).unwrap();
            std::fs::remove_file(&file).unwrap();
            // The shell says the release too, for a widget that is gone by then.
            let _ = live.app.update(Message::BarRelease);
            live.go(300.0, 300.0);
            assert!(wait_for_running(Duration::from_secs(10)));
            assert!(!file.exists(), "{at:?}: written again");
            std::fs::write(&file, said).unwrap();
        }
        // As it was before the press, there is nothing to write.
        std::fs::remove_file(&file).unwrap();
        let at = line(&live.app, 1);
        hold(&mut live, at);
        live.go(at.x + 9.0, at.y);
        live.go(at.x, at.y);
        live.release();
        assert!(wait_for_running(Duration::from_secs(10)));
        assert!(!file.exists());
    }

    #[test]
    fn esc_puts_back_what_was() {
        let mut live = live(many(), 1200.0);
        live.app.list.scroll = 333.0;
        let (table, from) = (live.app.table.clone(), live.app.table_now());
        let grips = [
            line(&live.app, 2),
            title(&live.app, Column::Size),
            Point::new(ICON, row(&live.app, 14).1 - 2.0),
        ];
        for at in grips {
            hold(&mut live, at);
            live.go(at.x - 50.0, at.y + 20.0);
            assert!(live.app.drag.is_some(), "{at:?}");
            let _ = live.app.update(Message::Key(Press::Esc));
            assert!(live.app.drag.is_none(), "{at:?}");
            assert_eq!(live.app.line.text, "notes", "Esc did no more than that");
            // The button is still down.
            live.go(at.x + 90.0, at.y - 9.0);
            live.release();
            assert_eq!(
                (&live.app.table, live.app.table_now()),
                (&table, from.clone())
            );
            assert_eq!(live.app.list.dragged(), None);
            assert_eq!(live.app.list.scroll, 333.0);
        }
    }

    #[test]
    fn a_second_press_on_a_line_fits_the_column_left_of_it() {
        let mut live = live(Table::default(), 1000.0);
        let mut menu = self::live(Table::default(), 1000.0).app;
        let _ = menu.update(Message::Table(Change::Fit(Column::Folder)));
        let at = line(&live.app, 1);
        for _ in 0..2 {
            assert_eq!(live.app.table, Table::default(), "a click changes nothing");
            hold(&mut live, at);
            // The hand shakes.
            live.go(at.x + 2.0, at.y - 1.0);
            live.release();
        }
        assert_ne!(live.app.table, Table::default());
        assert_eq!(live.app.table, menu.table);

        // A press after a drag is a new one, though it comes soon.
        let at = line(&live.app, 1);
        hold(&mut live, at);
        live.go(at.x + 30.0, at.y);
        live.release();
        let was = live.app.table.clone();
        let at = line(&live.app, 1);
        hold(&mut live, at);
        live.release();
        assert_eq!(live.app.table, was);
    }

    /// Five pixels are a hand that shook, seven a drag; but Name is dragged nowhere.
    #[test]
    fn a_click_on_a_title_that_moves_a_little_still_sorts() {
        for (column, by, sorts) in [
            (Column::Size, 5.0, true),
            (Column::Size, -5.0, true),
            (Column::Size, 7.0, false),
            (Column::Size, -7.0, false),
            (Column::Name, 7.0, true),
        ] {
            let mut live = live(Table::default(), 1000.0);
            let at = title(&live.app, column);
            hold(&mut live, at);
            live.go(at.x + by, at.y);
            assert_eq!(live.app.drag.is_some(), !sorts, "{column:?}, {by}");
            live.release();
            assert_eq!(live.app.order.column == column, sorts, "{column:?}, {by}");
            assert_eq!(live.app.table, Table::default(), "{column:?}, {by}");
        }
    }

    #[test]
    fn a_title_lands_before_the_one_it_is_let_go_over_the_first_half_of() {
        use Column::{Folder, Modified, Name, Size};
        // Where the title goes, from the middle of another's.
        for (column, over, by, order) in [
            (Modified, Folder, -9.0, [Name, Modified, Folder, Size]),
            (Modified, Folder, 9.0, [Name, Folder, Modified, Size]),
            (Modified, Name, -200.0, [Name, Modified, Folder, Size]),
            (Folder, Size, 9.0, [Name, Size, Folder, Modified]),
            (Folder, Modified, 9.0, [Name, Size, Modified, Folder]),
            (Folder, Modified, 900.0, [Name, Size, Modified, Folder]),
            (Size, Size, 20.0, [Name, Folder, Size, Modified]),
            (Size, Name, 0.0, [Name, Size, Folder, Modified]),
        ] {
            let mut live = live(Table::default(), 1000.0);
            let (at, to) = (title(&live.app, column), title(&live.app, over));
            hold(&mut live, at);
            live.go(to.x + by, at.y + 300.0);
            assert_eq!(live.shape(300.0, 300.0), Interaction::Grabbing);
            live.release();
            let made = format!("{column:?} to {over:?} and {by}");
            assert_eq!(live.app.table.columns, order, "{made}");
            assert_eq!(live.app.order.column, Modified, "{made}");
        }
    }

    /// Wherever a title is let go, its column shows after, right of the line that said so, in a
    /// window with room for all of them and in one that leaves some out.
    #[test]
    fn a_column_lands_where_the_line_says_and_never_out_of_sight() {
        let every = Table {
            columns: Column::ALL.to_vec(),
            ..Table::default()
        };
        let mut left_out = 0;
        for width in [700.0, 900.0, 1100.0, 1300.0, 1900.0] {
            let live = live(every.clone(), width);
            let from = live.app.table_now();
            left_out += from.dropped.len();
            let end = from.cells.last().map_or(0.0, |c| c.x + c.w);
            for c in &from.cells[1..] {
                for x in (-3..=20).map(|k| end * k as f32 / 17.0) {
                    let mut app = table_window(every.clone(), width);
                    let lands = app.landing(&from, c.column, x);
                    app.drag = Some(Drag::Title {
                        column: c.column,
                        x,
                        from: from.clone(),
                        lands,
                    });
                    let _ = app.end_drag();
                    let now = columns(&app);
                    let made = format!("{:?} to {x} of {width}: {now:?}, {lands:?}", c.column);
                    let at = now.iter().position(|&n| n == c.column).expect(&made);
                    assert!(at > 0, "{made}");
                    // The column it stands after was the last to end left of the line.
                    let mut before = from.cells.iter().filter(|c| c.x + c.w <= lands.line);
                    let before = before.rfind(|b| b.column != c.column).unwrap();
                    assert_eq!(now[at - 1], before.column, "{made}");
                }
            }
        }
        assert!(left_out > 4, "{left_out}");
    }

    #[test]
    fn the_edge_of_a_row_stays_under_the_pointer_and_then_every_row_is_as_high() {
        let mut live = live(Table::default(), 1000.0);
        for scroll in [0.0, 333.0, live.app.list.max_scroll()] {
            let _ = live.app.update(Message::Table(Change::Rows(28.0)));
            live.app.list.scroll = scroll;
            let (a, b) = live.app.list.shown();
            for i in [a + 1, b - 2] {
                let made = format!("row {i} from {scroll}");
                let (top, bottom) = row(&live.app, i);
                let before = row(&live.app, i - 1);
                let at = Point::new(ICON, bottom - 2.0);
                assert_eq!(live.shape(at.x, at.y), Interaction::ResizingVertically);
                hold(&mut live, at);
                for (by, high) in [
                    (3.0, 31.0),
                    (6.0, 36.0),
                    (9.0, 36.0),
                    (-900.0, 24.0),
                    (900.0, 72.0),
                    (0.0, 28.0),
                    (23.4, 51.0),
                ] {
                    live.go(400.0, at.y + by);
                    assert_eq!(live.app.list.row, 28.0, "{made}: the others stay");
                    assert_eq!(row(&live.app, i), (top, top + high), "{made}, {by}");
                    assert_eq!(row(&live.app, i - 1), before, "{made}, {by}");
                    assert_eq!(live.shape(400.0, 300.0), Interaction::ResizingVertically);
                }
                live.release();
                assert_eq!((live.app.table.row, live.app.list.row), (51.0, 51.0));
                // A list at its top stays there; elsewhere the row does.
                let now = row(&live.app, i).0;
                if scroll == 0.0 {
                    assert_eq!(live.app.list.scroll, 0.0);
                } else {
                    assert_eq!(now, top, "{made}");
                }
                let _ = live.app.update(Message::Table(Change::Rows(28.0)));
                live.app.list.scroll = scroll;
            }
        }
    }

    #[test]
    fn a_press_on_a_rows_edge_that_goes_nowhere_is_a_click_and_a_right_one_the_rows() {
        let mut live = live(Table::default(), 1000.0);
        let at = Point::new(ICON, row(&live.app, 3).1 - 2.0);
        hold(&mut live, at);
        live.go(at.x + 9.0, at.y - 2.0);
        assert!(live.app.drag.is_none());
        live.release();
        assert_eq!(live.app.list.selected, 3);
        assert_eq!(live.app.table, Table::default());
        // Right of the icon, and above the edge, a press that strays is no drag of it.
        for off in [Vector::new(20.0, 0.0), Vector::new(0.0, -5.0)] {
            hold(&mut live, at + off);
            live.go(at.x, at.y + 30.0);
            assert!(live.app.drag.is_none(), "{off:?}");
            live.release();
        }
        live.go(at.x, at.y);
        let right = iced::mouse::Event::ButtonPressed(iced::mouse::Button::Right);
        live.event(iced::Event::Mouse(right));
        assert!(live.app.menu.is_some());
    }

    /// Two-line rows are for heights with room for them, on the dragged row as it moves.
    #[test]
    fn a_dragged_row_looks_as_it_will_when_it_is_let_go() {
        // Folder has no column: the second line of a row says it.
        let table = Table {
            columns: vec![Column::Name, Column::Size],
            ..Table::default()
        };
        let mut live = live(table, 1000.0);
        let texts = |live: &Live| view::testing::placed(&live.app, Size::new(1000.0, 600.0));
        let folders = |live: &Live| texts(live).iter().filter(|(s, _)| s == "/home").count();
        let label = |live: &Live| texts(live).iter().any(|(s, _)| s == "44 px");
        // What stands in the fourth row, and how far from its top. (All names move aside for the
        // wider pictures once every row has the height.)
        let fourth = |live: &Live| {
            let (top, bottom) = row(&live.app, 3);
            let mut within = texts(live);
            within.retain(|(s, at)| s != "44 px" && at.y >= top && at.y + at.height <= bottom);
            let place = |(s, at): (String, iced::Rectangle)| (s, at.y - top);
            within.into_iter().map(place).collect::<Vec<_>>()
        };
        assert_eq!(folders(&live), 0);
        let at = Point::new(ICON, row(&live.app, 3).1 - 2.0);
        hold(&mut live, at);
        live.go(at.x, at.y + 16.0);
        assert_eq!(folders(&live), 1);
        assert!(label(&live));
        let dragged = fourth(&live);
        assert_eq!(dragged.len(), 2, "the folder and the size: {dragged:?}");
        live.release();
        for ((s, at), (was, at_first)) in fourth(&live).iter().zip(&dragged) {
            assert!(
                s == was && (at - at_first).abs() < 0.01,
                "{s} at {at}, {at_first}"
            );
        }
        assert_eq!(fourth(&live).len(), dragged.len());
        assert!(folders(&live) > 5);
        assert!(!label(&live));
    }

    /// A line of a file's text needs its room: in a search inside files every row has one, and
    /// below names the files known to hold the words.
    #[test]
    fn a_row_with_a_line_of_text_is_made_no_lower_than_that_needs() {
        let mut inside = live(Table::default(), 1000.0);
        inside.app.list.quotes = true;
        let mut known = live(Table::default(), 1000.0);
        let files = ["a.txt", "b.txt"].map(|name| item(name, "/home", ""));
        known.app.list.set_total(5);
        known.app.list.set_inside(files.into(), 2);
        assert!(known.app.list.inside_at(6).is_some());
        let lowest = |live: &mut Live, i: usize| {
            let at = Point::new(ICON, row(&live.app, i).1 - 2.0);
            hold(live, at);
            live.go(at.x, at.y - 40.0);
            let dragged = live.app.list.dragged();
            let _ = live.app.update(Message::Key(Press::Esc));
            live.release();
            dragged
        };
        assert_eq!(lowest(&mut inside, 2), Some((2, tokens::ROW_TALL)));
        assert_eq!(lowest(&mut known, 6), Some((6, tokens::ROW_TALL)));
        assert_eq!(lowest(&mut known, 2), Some((2, 24.0)));
    }

    /// The rows over the list have the same edge.
    #[test]
    fn a_top_hit_and_the_other_reading_make_the_rows_higher_too() {
        let mut live = live(Table::default(), 1000.0);
        let top = |name: &str| TopItem {
            item: item(name, "/home", ""),
            why: Default::default(),
            of: Top::Hit,
        };
        live.app.top = vec![top("a.txt"), top("b.txt")];
        live.app.fit_list();
        live.go(400.0, 400.0);
        let edges = |live: &mut Live| {
            let ys = (0..150).map(|y| y as f32 * 4.0);
            let vertical = |y: &f32| live.shape(ICON, *y) == Interaction::ResizingVertically;
            ys.filter(vertical).collect::<Vec<_>>()
        };
        // The first is a top hit's.
        let y = edges(&mut live)[0];
        assert!(y < results_top(&live.app) + 2.0 * tokens::ROW);
        hold(&mut live, Point::new(ICON, y));
        live.go(ICON, y + 8.0);
        assert_eq!(live.app.dragged_row(), Some((RowAt::Top(0), 36.0)));
        assert_eq!(live.app.list.dragged(), None);
        // It is gone with the next word.
        let gone = |live: &mut Live| {
            live.app.top.clear();
            let _ = live.app.update(Message::BarOver(false));
            live.app.drag.is_none()
        };
        live.release();
        assert_eq!((live.app.table.row, live.app.list.row), (36.0, 36.0));
        hold(&mut live, Point::new(ICON, y + 8.0));
        live.go(ICON, y);
        assert_eq!(live.app.dragged_row(), Some((RowAt::Top(0), 28.0)));
        assert!(gone(&mut live));
        live.release();
        assert_eq!(live.app.table.row, 36.0);
    }

    #[test]
    fn a_drag_ends_where_what_it_has_hold_of_goes() {
        let start = |table: Table, at: fn(&App) -> Point| {
            let mut live = live(table, 1400.0);
            let at = at(&live.app);
            hold(&mut live, at);
            live.go(at.x + 30.0, at.y + 30.0);
            assert!(live.app.drag.is_some());
            live
        };
        let edge = |app: &App| Point::new(ICON, row(app, 4).1 - 2.0);
        let of_title = |app: &App| title(app, Column::Type);
        let of_line = |app: &App| line(app, 1);
        for at in [of_title, of_line] {
            let gone = |what: &str, change: &dyn Fn(&mut App)| {
                let mut live = start(many(), at);
                change(&mut live.app);
                let _ = live.app.update(Message::BarOver(false));
                assert!(live.app.drag.is_none(), "{what}");
                let table = live.app.table.clone();
                live.go(700.0, 90.0);
                live.release();
                assert_eq!(live.app.table, table, "{what}");
            };
            gone("the other window hid a column", &|app| {
                let mut table = app.table.clone();
                table.columns.retain(|&c| c != Column::Size);
                app.set_table(table);
            });
            gone("the index keeps no owners now", &|app| {
                app.kept = engine::AttrSet::EMPTY;
            });
            gone("the window is narrower", &|app| {
                let _ = app.update(Message::Resized(Size::new(1200.0, 600.0)));
            });
            gone("no row is left", &|app| app.list.set_total(0));
            gone("the settings opened", &|app| app.settings_open = true);
        }
        // A row that is drawn no more has nothing to say where the pointer goes.
        let mut live = start(Table::default(), edge);
        live.app.list.scroll = live.app.list.max_scroll();
        let _ = live.app.update(Message::BarOver(false));
        assert!(live.app.drag.is_none());
        // A row goes with the rows; the columns are the same for a new query.
        for (at, stays) in [(edge as fn(&App) -> Point, false), (of_line, true)] {
            let mut live = start(Table::default(), at);
            let _ = live.app.update(Message::QueryChanged("note".into()));
            assert_eq!(live.app.drag.is_some(), stays);
        }
    }

    /// A new run of the same query, as a change on disk brings, leaves the drag where it is.
    #[test]
    fn a_new_run_in_mid_drag_changes_nothing_under_the_pointer() {
        let mut live = live(Table::default(), 1000.0);
        let at = Point::new(ICON, row(&live.app, 4).1 - 2.0);
        hold(&mut live, at);
        live.go(at.x, at.y + 22.0);
        live.app.list.restart(false);
        let rows = (0..61).map(|i| item(&format!("notes-{i}.txt"), "/home", "notes"));
        live.app.list.put(0, rows.collect(), 61);
        live.go(at.x, at.y + 24.0);
        assert_eq!(live.app.dragged_row(), Some((RowAt::List(4), 52.0)));
        live.release();
        assert_eq!(live.app.table.row, 52.0);
    }

    /// What the pointer passes on its way does not light up.
    #[test]
    fn a_drag_goes_over_nothing_else() {
        let over = |sent: &[Message]| sent.iter().any(|m| matches!(m, Message::BarOver(true)));
        let mut live = live(Table::default(), 1000.0);
        assert!(over(&live.go(996.0, 300.0)));
        let at = line(&live.app, 0);
        hold(&mut live, at);
        live.go(at.x + 20.0, at.y);
        let sent = live.go(996.0, 300.0);
        assert!(!over(&sent), "{sent:?}");
        assert!(sent.iter().any(|m| matches!(m, Message::TableDrag(_))));
        live.release();
        assert!(over(&live.go(996.0, 301.0)));
    }

    /// No key, wheel, menu or second button does anything in mid-drag.
    #[test]
    fn nothing_else_happens_in_mid_drag() {
        let grips: [fn(&App) -> Point; 3] = [
            |app| line(app, 1),
            |app| title(app, Column::Size),
            |app| Point::new(ICON, row(app, 4).1 - 2.0),
        ];
        for at in grips {
            let mut live = live(Table::default(), 1000.0);
            let at = at(&live.app);
            hold(&mut live, at);
            live.go(at.x + 30.0, at.y + 30.0);
            let (selected, scroll) = (live.app.list.selected, live.app.list.scroll);
            let said = format!("{:?}", live.app.drag);
            for message in [
                Message::Key(Press::CtrlI),
                Message::Wheel(iced::mouse::ScrollDelta::Lines { x: 0.0, y: -3.0 }),
                Message::OpenMenu(MenuKind::Columns),
                Message::HeaderMenu(None),
                Message::RowMenu(2),
            ] {
                let what = format!("{message:?}");
                let _ = live.app.update(message);
                assert!(live.app.menu.is_none(), "{what}");
                assert_eq!(format!("{:?}", live.app.drag), said, "{what}");
            }
            for button in [iced::mouse::Button::Right, iced::mouse::Button::Middle] {
                live.event(iced::Event::Mouse(iced::mouse::Event::ButtonPressed(
                    button,
                )));
                live.event(iced::Event::Mouse(iced::mouse::Event::ButtonReleased(
                    button,
                )));
            }
            assert!(live.app.menu.is_none());
            assert_eq!(format!("{:?}", live.app.drag), said);
            let now = (live.app.list.selected, live.app.list.scroll);
            assert_eq!(now, (selected, scroll));
            live.release();
            assert!(live.app.drag.is_none());
        }
    }

    /// The summon window is as high as its rows need, once they are let go.
    #[test]
    fn the_summon_window_keeps_its_height_while_a_row_is_dragged() {
        let mut app = table_window(Table::default(), 720.0);
        app.summon = true;
        app.list.set_total(5);
        app.height = app.summon_height();
        let mut live = Live::new(app);
        for _ in 0..2 {
            live.go(400.0, 200.0);
        }
        let was = live.app.height;
        assert_eq!(live.app.summon_height(), was);
        let at = Point::new(ICON, row(&live.app, 1).1 - 2.0);
        hold(&mut live, at);
        live.go(at.x, at.y + 16.0);
        assert_eq!(live.app.dragged_row(), Some((RowAt::List(1), 44.0)));
        assert_eq!(live.app.summon_height(), was);
        // Nor for a match that came meanwhile.
        live.app.list.set_total(6);
        assert_eq!(live.app.summon_height(), was);
        live.release();
        assert_eq!(live.app.summon_height(), was + 5.0 * 16.0 + 44.0);
    }

    /// The rows' laid-out text is kept through every part of a drag.
    #[test]
    fn a_drag_builds_no_row_anew() {
        let grips: [fn(&App) -> Point; 3] = [
            |app| line(app, 1),
            |app| title(app, Column::Size),
            |app| Point::new(ICON, row(app, 4).1 - 2.0),
        ];
        for at in grips {
            let mut live = live(Table::default(), 1000.0);
            let at = at(&live.app);
            let before = live.states();
            hold(&mut live, at);
            assert_eq!(live.lost(&before), 0, "pressed at {at:?}");
            live.go(at.x + 12.0, at.y + 5.0);
            assert_eq!(live.lost(&before), 0, "dragged from {at:?}");
            let _ = live.app.update(Message::Key(Press::Esc));
            assert_eq!(live.lost(&before), 0, "given up at {at:?}");
        }
    }

    /// The preview's edge, which has the same widget.
    #[test]
    fn the_previews_edge_stays_under_the_pointer() {
        let mut app = table_window(Table::default(), 1400.0);
        let _ = app.update(Message::TogglePreview);
        let _ = app.frame(Instant::now() + Duration::from_secs(5));
        let mut live = Live::new(app);
        let was = live.app.pane_width();
        let x = 1400.0 - was - 2.0;
        assert_eq!(live.shape(x, 300.0), Interaction::ResizingHorizontally);
        hold(&mut live, Point::new(x, 300.0));
        for by in [-80.0, 35.0, -20.0] {
            live.go(x + by, 700.0);
            assert_eq!(live.app.pane_width(), was - by);
        }
        live.release();
        live.go(x - 200.0, 300.0);
        assert_eq!(live.app.pane_width(), was + 20.0);
    }

    /// A finger scrolls the rows, which have no edge there, and a tablet's titles stay where the
    /// menus put them.
    #[test]
    fn a_touch_screen_drags_none_of_it() {
        system::set_touch_for_test(true);
        let mut live = live(Table::default(), 1000.0);
        let edges = (0..150).filter(|&y| {
            let shape = live.shape(ICON, y as f32 * 4.0);
            shape == Interaction::ResizingVertically
        });
        assert_eq!(edges.count(), 0);
        assert!(live.app.header_shows());
        let y = view::results_top(&live.app) - 20.0;
        for x in (0..1000).step_by(3) {
            let shape = live.shape(x as f32, y);
            assert_ne!(shape, Interaction::ResizingHorizontally, "{x}");
        }
        let sent = live.press(600.0, y);
        let moved = live.go(400.0, y);
        assert!(live.app.drag.is_none(), "{sent:?}, {moved:?}");
        system::set_touch_for_test(false);
    }
}
