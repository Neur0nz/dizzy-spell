//! The results table in this window: its columns laid out in the room the list has, and what a
//! change to the table brings.

use super::drags::Drag;
use crate::*;
use appcore::columns::{self, row_height, Fitting, Layout, Pane, Table, Widths};
use tokens::table_unit;

impl App {
    /// What the table has of its own in this window: the widths, and whether the header shows.
    pub(crate) fn table_pane(&self) -> &Pane {
        if self.summon {
            &self.table.summon
        } else {
            &self.table.full
        }
    }

    /// The table's columns in rows with `inner` pixels inside their padding: the same for the
    /// header, every row of the list and the rows above it, so it is made once for them all.
    pub(crate) fn table_layout(&self, inner: f32) -> Layout {
        let to = self.fitting(inner);
        self.table.solve(self.widths(), &to).scaled(table_unit())
    }

    /// The room in which a row's content has plenty (`Table::plenty`).
    pub(crate) fn plenty(&self) -> f32 {
        (self.table.plenty(self.kept) * table_unit()).round()
    }

    /// This window's widths as they show: while a line between two is dragged, what that makes
    /// of them.
    fn widths(&self) -> &Widths {
        match &self.drag {
            Some(Drag::Divider { widths, .. }) => widths,
            _ => &self.table_pane().widths,
        }
    }

    fn fitting(&self, inner: f32) -> Fitting {
        Fitting {
            room: (inner - self.lead() - view::COL_GAP) / table_unit(),
            sorted: self.order.column,
            kept: self.kept,
            phone: self.phone(),
        }
    }

    /// How wide the place for a row's icon is. In a phone's rows a photo's picture fills it, and
    /// takes what rows made larger for photos have more.
    pub(crate) fn lead(&self) -> f32 {
        if !system::touch() {
            columns::lead(self.table.row)
        } else if self.short() {
            tokens::sizes().icon
        } else if self.narrow() {
            tokens::TOUCH_LEAD + self.touch_row() - tokens::sizes().row_tall
        } else {
            columns::lead(self.touch_row())
        }
    }

    /// What a phone's rows show besides the name: the columns under it, and the one at the right
    /// end. None but on a phone.
    pub(crate) fn phone_fields(&self) -> Option<(Vec<Column>, Column)> {
        let to = self.fitting(0.0);
        to.end().map(|end| (self.table.under(&to), end))
    }

    /// What this window lays the table out for now.
    pub(crate) fn fitting_now(&self) -> Fitting {
        self.fitting(view::row_width(self.list_width()).1)
    }

    /// The table as this window shows it now, in its own pixels (`table_unit`).
    pub(crate) fn table_now(&self) -> Layout {
        let to = self.fitting_now();
        self.table.solve(self.widths(), &to)
    }

    /// Whether the rows have a header over them: in a window it is on in, but not over a phone's
    /// rows, which have no columns, nor where the soft keyboard leaves room for two rows.
    pub(crate) fn headed(&self) -> bool {
        self.table_pane().header && !self.phone() && !self.short()
    }

    /// Whether the header stands over the results: only while rows show, not over the first view
    /// or an empty list.
    pub fn header_shows(&self) -> bool {
        let files = !self.home() && self.asks_pages().is_none();
        self.headed() && files && self.list.row_count() > 0
    }

    /// The selected row's folder shows under it where there is no room for the column, and the list
    /// has room over its rows for what stands there. What the
    /// layout depends on changes in many places (the window's size, the pane beside the list, the
    /// order, the index), so this follows every message, and every frame of an animation.
    pub(crate) fn fit_list(&mut self) {
        self.fit_tall();
        if self.drag.is_some() && !self.drag_holds() {
            self.give_up_drag();
        }
        // After the drag, which may hold one of the rows that stand over the list.
        let above = f64::from(view::above_list(self));
        if above != self.list.above() {
            self.give_up_list_row();
            let held = matches!(
                self.drag,
                Some(Drag::Row {
                    at: RowAt::Top(_) | RowAt::Other(_),
                    ..
                })
            );
            self.list.set_above(above, held);
        }
    }

    /// The part of `fit_list` that is about the selected row. What stands over the list may still
    /// change by the end of the same message (`drop_echoed_top`).
    pub(crate) fn fit_tall(&mut self) {
        let in_list = self.top_at.is_none() && !self.on_lead();
        let tall = !system::touch() && in_list && self.folder_dropped();
        if tall != self.list.tall {
            self.list.set_tall(tall);
        }
    }

    /// Whether the folder has no room for its column, and stands under the selected row's name.
    pub(crate) fn folder_dropped(&self) -> bool {
        self.table_now().dropped.contains(&Column::Folder)
    }

    /// The table as another window, or the preferences, have it.
    pub(crate) fn set_table(&mut self, table: Table) {
        let (above, held) = (self.list.above(), self.list.held_row());
        if table.row != self.list.row {
            self.list.set_row(table.row);
        }
        self.table = table;
        // Other rows in the window as it is now.
        self.top_window = self.top_window.map(|_| self.window_height);
        if system::touch() && self.touch_row() != self.list.touch_row {
            self.list.set_touch_row(self.touch_row());
        }
        self.fit_list();
        // The rows over the list have other heights too.
        if let Some(held) = held.filter(|_| self.list.above() != above) {
            self.list.put_back(held);
        }
        self.ask_photos();
    }

    /// The table with `change` made to what this window shows now.
    ///
    /// The room is that of the table as it is. A column more or less may change it, where the
    /// preview has the width it starts with, but only where every column has room already
    /// (`Table::plenty`), so none is seated otherwise than it would be.
    fn changed(&self, change: Change) -> Table {
        let to = self.fitting_now();
        let widths = &self.table_pane().widths;
        let layout = self.table.solve(widths, &to);
        let mut table = self.table.clone();
        let pane = if self.summon {
            &mut table.summon
        } else {
            &mut table.full
        };
        match change {
            Change::Toggle(column) => table.toggle(column, &to),
            // The other window may have hidden it since the menu opened.
            Change::Hide(column) if !table.columns.contains(&column) => {}
            Change::Hide(column) => table.toggle(column, &to),
            Change::Show(column) if table.columns.contains(&column) => {}
            // It gets its place as if it showed already, beside what else is on its way.
            Change::Show(column) => {
                let asked = self.engine.settings().attributes.set();
                let kept = to.kept.union(asked).union(column.facts().sort.needs());
                table.toggle(column, &Fitting { kept, ..to });
            }
            Change::Fit(column) => {
                if let Some(widest) = self.widest(&layout, column) {
                    pane.widths = layout.fit(widths, column, widest);
                }
            }
            Change::Nudge { column, wider } => pane.widths = layout.nudge(widths, column, wider),
            Change::Move(column, by) => table.move_by(column, by, &to),
            Change::Rows(height) => table.row = row_height(height),
            Change::Large(large) => table.large = large,
            Change::Header => pane.header = !pane.header,
            Change::Reset => table = Table::default(),
        }
        table
    }

    /// Whether `change` would leave what this window shows as it is: a column as wide or as far
    /// to a side as it goes, or a table nobody changed.
    pub(crate) fn changes_nothing(&self, change: Change) -> bool {
        let table = self.changed(change);
        match change {
            Change::Fit(_) | Change::Nudge { .. } | Change::Move(..) => {
                let pane = if self.summon {
                    &table.summon
                } else {
                    &table.full
                };
                table.solve(&pane.widths, &self.fitting_now()) == self.table_now()
            }
            _ => table == self.table,
        }
    }

    /// The width of `column`'s widest value in the rows on screen, the list's and those above
    /// it; none where no row shows. Its title needs no more than the least width a column goes
    /// to.
    fn widest(&self, layout: &Layout, column: Column) -> Option<f32> {
        let drawn = layout.clone().scaled(table_unit());
        let cell = drawn.cells.iter().find(|c| c.column == column)?;
        self.on_screen()
            .map(|item| view::natural_width(item, item.copies > 1, cell, &drawn) / drawn.unit)
            .reduce(f32::max)
    }

    /// Change the table as a menu asks.
    pub(crate) fn change(&mut self, change: Change) -> Task<Message> {
        let table = self.changed(change);
        if table == self.table {
            return Task::none();
        }
        self.change_table(table);
        // Lower rows leave room for more of them.
        self.fetch()
    }

    /// A change to the table made in this window: kept for the next start too. The shell gives
    /// it to the other windows.
    pub(crate) fn change_table(&mut self, table: Table) {
        if let Some(dir) = &self.store_dir {
            let start = Table::default().format();
            let was = self.table.format();
            for (i, (key, value)) in table.format().into_iter().enumerate() {
                if value != was[i].1 {
                    // Not saved only means the choice lasts until the app closes. Empty, a value
                    // is what a new table has, whatever that comes to be.
                    let value = if value == start[i].1 { "" } else { &value };
                    keep_pref(dir, key, value);
                }
            }
        }
        self.set_table(table);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::testing::{table_window, touch_window};

    fn load(dir: &Path) -> Table {
        store::Prefs::load(Some(dir)).table
    }

    /// The columns that show in `app`'s window, with their widths.
    fn shown(app: &App) -> Vec<(Column, f32)> {
        app.table_now()
            .cells
            .iter()
            .map(|c| (c.column, c.w))
            .collect()
    }

    /// Every value on screen shows whole after Fit, a row's name with its chip and its inset
    /// among them, in no more room than that takes; what is not on screen does not count.
    #[test]
    fn fit_makes_a_column_as_wide_as_its_widest_value_on_screen() {
        let every = Table {
            columns: Column::ALL.to_vec(),
            ..Table::default()
        };
        let made = |name: &str, folder: &str, i: i64| {
            let mut row = crate::view::testing::item(name, folder, "").row;
            (row.created, row.accessed) = (Some(1_700_000_000 - i), Some(1_650_000_000));
            (row.owner, row.flags) = (Some("someone-with-a-long-name".into()), Some(3));
            row.ext = "numbers".into();
            Item::new(row, &data::words("notes"))
        };
        let folder = "/home/ada/Documents/Finance/2026/Q3";
        let mut rows: Vec<Item> = (0..60).map(|i| made("notes.txt", "/home", i)).collect();
        rows[3] = made(
            "notes on the northern bridge and its approach roads.txt",
            folder,
            0,
        );
        rows[4].copies = 12;
        rows[50] = made(&"far down ".repeat(20), &folder.repeat(3), 0);
        for column in Column::ALL {
            let mut app = table_window(every.clone(), 2400.0);
            app.list.put(0, rows.clone(), 60);
            let size = iced::Size::new(app.width, app.height);
            let _ = app.update(Message::Table(Change::Fit(column)));
            let now = app.table_now();
            let cell = now.cells.iter().find(|c| c.column == column).unwrap();
            let widest = app.widest(&now, column).unwrap();
            assert!(widest <= cell.w, "{column:?}: {widest} in {}", cell.w);
            let f = column.facts();
            assert_eq!(cell.w, widest.ceil().clamp(f.min, f.max), "{column:?}");
            let texts = crate::view::testing::texts(&app, size);
            // (A name's text is cut from the same estimate: `rows::tests`.)
            for item in rows[..12].iter().filter(|_| column != Column::Name) {
                let words = item.field(column, false);
                let whole = texts.iter().any(|s| *s == words);
                // Marks and owners may be longer than their column gets.
                let most = widest.ceil() >= f.max;
                assert!(whole || most, "{column:?}: {words:?} in {texts:?}");
            }
        }
        // Rows over the list count too.
        let mut app = table_window(Table::default(), 1400.0);
        let long = made(&"a top hit ".repeat(8), "/home", 0);
        let before = app.widest(&app.table_now(), Column::Name).unwrap();
        app.top = vec![TopItem {
            item: long,
            why: Default::default(),
            of: Top::Hit,
        }];
        app.fit_list();
        assert!(app.widest(&app.table_now(), Column::Name).unwrap() > 2.0 * before);
    }

    /// On a tablet the columns are as much wider as the text is larger: what shows whole at one size
    /// does at the other, and Fit fits the text as it is drawn.
    #[test]
    fn a_tablet_s_columns_hold_the_same_words_at_any_size_of_text() {
        let size = iced::Size::new(2600.0, 800.0);
        let every = Table {
            columns: Column::ALL.to_vec(),
            ..Table::default()
        };
        let mut before: Option<Vec<(Column, f32)>> = None;
        for text in [1.0, 1.3] {
            let mut app = touch_window(every.clone(), size, text);
            for column in Column::ALL {
                let _ = app.update(Message::Table(Change::Fit(column)));
            }
            let now = app.table_now();
            let drawn = now.clone().scaled(table_unit());
            let texts = crate::view::testing::texts(&app, size);
            let list::Slot::Item(item) = app.list.slot(1) else {
                panic!("a row")
            };
            for c in &drawn.cells[1..] {
                let words = item.field(c.column, drawn.short(c));
                assert!(
                    texts.iter().any(|s| *s == words),
                    "{text}, {c:?}: {words:?}"
                );
            }
            let fixed = shown(&app).split_off(2);
            if let Some(before) = before.replace(fixed.clone()) {
                for ((c, was), (_, now)) in before.iter().zip(&fixed) {
                    assert!((was - now).abs() <= 1.0, "{c:?}: {was}, then {now}");
                }
            }
        }
    }

    /// Nothing to measure, on the first view or with no match, is not a column of nothing.
    #[test]
    fn fit_with_no_row_on_screen_changes_nothing() {
        let mut app = table_window(Table::default(), 1400.0);
        app.list.forget();
        for column in Column::ALL {
            assert!(app.changes_nothing(Change::Fit(column)), "{column:?}");
            let _ = app.update(Message::Table(Change::Fit(column)));
        }
        assert_eq!(app.table, Table::default());
    }

    /// The menu of a column stays open while the other window hides that column.
    #[test]
    fn hiding_a_column_that_went_does_not_bring_it_back() {
        let mut app = table_window(Table::default(), 1400.0);
        let hide = Message::Table(Change::Hide(Column::Size));
        for _ in 0..2 {
            let _ = app.update(hide.clone());
            assert!(!app.table.columns.contains(&Column::Size));
        }
        assert!(app.changes_nothing(Change::Hide(Column::Size)));
    }

    /// The short form of a date is for want of room: Fit gives the long one what it needs, and
    /// a column that was made too narrow for it no more than the short one takes.
    #[test]
    fn fit_leaves_a_date_in_the_form_it_has() {
        let mut app = table_window(Table::default(), 1200.0);
        for (width, fitted) in [(144.0, 112.0), (112.0, 112.0), (111.0, 80.0), (80.0, 80.0)] {
            app.table.full.widths[Column::Modified as usize] = width;
            let _ = app.update(Message::Table(Change::Fit(Column::Modified)));
            assert_eq!(shown(&app)[3], (Column::Modified, fitted), "from {width}");
        }
    }

    #[test]
    fn a_table_said_in_the_preferences_shows_in_both_windows() {
        let dir = testkit::TempDir::new();
        std::fs::write(
            dir.join("prefs.tsv"),
            "table_columns\tsize, marks,colour,name,created,size,folder\n\
             table_widths\tsize:90,marks:9000,created:x\n\
             table_widths_summon\tsize:1\n\
             table_row\t44\n\
             table_header\tfull\n",
        )
        .unwrap();
        let mut app = table_window(load(&dir), 1200.0);
        assert_eq!(app.list.row, 44.0);
        assert!(app.header_shows());
        let columns = [
            Column::Name,
            Column::Size,
            Column::Marks,
            Column::Created,
            Column::Folder,
        ];
        let now = shown(&app);
        assert_eq!(now.iter().map(|c| c.0).collect::<Vec<_>>(), columns);
        assert_eq!((now[1].1, now[2].1, now[3].1), (90.0, 160.0, 112.0));

        // The summon window has the same columns, and widths and a header of its own.
        app.summon = true;
        app.fit_list();
        assert!(!app.header_shows());
        let now = shown(&app);
        assert_eq!(now.iter().map(|c| c.0).collect::<Vec<_>>(), columns);
        assert_eq!((now[1].1, now[2].1, now[3].1), (54.0, 92.0, 112.0));
    }

    #[test]
    fn a_change_to_the_table_is_kept_for_the_next_start() {
        let dir = testkit::TempDir::new();
        let mut app = table_window(load(&dir), 1200.0);
        app.store_dir = Some(dir.to_path_buf());
        let mut table = app.table.clone();
        table.columns.push(Column::Owner);
        table.row = 36.0;
        app.change_table(table.clone());
        assert_eq!((app.list.row, &app.table), (36.0, &table));
        assert_eq!(load(&dir), table, "a window opened now has it");
        assert!(wait_for_running(Duration::from_secs(10)));
        let file = || std::fs::read_to_string(dir.join("prefs.tsv")).unwrap();
        assert!(file().contains("table_row\t36\n"), "{}", file());
        assert!(
            !file().contains("widths"),
            "what did not change: {}",
            file()
        );
        app.change_table(Table::default());
        assert!(wait_for_running(Duration::from_secs(10)));
        assert!(file().contains("table_row\t\n"), "{}", file());
        assert_eq!(load(&dir), Table::default());
    }

    #[test]
    fn the_selected_row_is_tall_while_its_folder_has_no_column() {
        let mut app = table_window(Table::default(), 1000.0);
        let mut sees = |m: Message, tall: bool| {
            let said = format!("{m:?}");
            let _ = app.update(m);
            assert_eq!(app.list.tall, tall, "{said}: {:?}", shown(&app));
        };
        let size = |w| Message::Resized(iced::Size::new(w, 700.0));
        sees(size(1000.0), false);
        sees(size(500.0), true);
        // The column the results are ordered by shows wherever it fits.
        sees(Message::SortBy(Column::Folder), false);
        sees(Message::SortBy(Column::Modified), true);
        sees(size(920.0), false);
        // The pane takes its room from the list as it slides open.
        let mut at = Instant::now();
        for tall in [true, false] {
            let _ = app.update(Message::TogglePreview);
            at += Duration::from_secs(5);
            let _ = app.frame(at);
            assert_eq!(app.list.tall, tall, "{:?}", shown(&app));
        }
        app.width = 500.0;
        app.fit_list();
        assert!(app.list.tall);
        // On a top hit, no result is the selected row.
        app.set_top_at(Some(0));
        assert!(!app.list.tall);
    }
}
