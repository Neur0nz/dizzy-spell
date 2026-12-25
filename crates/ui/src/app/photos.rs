//! The photos among the rows on screen, which show their own pictures where rows are high enough
//! (`thumbs`).

use crate::*;

impl App {
    /// The results that rows show now, from the top: those above the list, unless they are
    /// scrolled out of view, and the list's.
    pub(crate) fn on_screen(&self) -> impl Iterator<Item = &Item> {
        let (a, b) = self.list.shown();
        let listed = (a..b).filter_map(|i| match self.list.slot(i) {
            list::Slot::Item(item) => Some(item),
            _ => None,
        });
        let other = self.readings.other.as_ref();
        let other = other.filter(|_| self.reading_heads().is_some());
        let above = other.into_iter().flat_map(|o| &o.items);
        let above = above.chain(self.top_hits().iter().map(|top| &top.item));
        let above = above.filter(|_| self.list.above_shows());
        above.chain(listed)
    }

    /// Ask for the pictures of the photos on screen, and of no others: what scrolled away, or
    /// went with its search, is not read any more. What shows changes in as many places as the
    /// table's layout does (`fit_list`), so this too follows every message and frame.
    pub(crate) fn ask_photos(&mut self) {
        let touch = system::touch();
        if self.away || !touch && self.lead() <= tokens::ICON {
            self.photos.let_go();
            return;
        }
        // A phone's row with a line of the file's text has no room for one.
        let phone = self.phone();
        let high = |item: &Item| !phone || item.quote.is_none();
        let seen = !self.home() && !self.unseen() && !self.short();
        let photos = self.on_screen().filter(|item| seen && high(item));
        let photos = photos.map(|item| &item.row);
        let photos = photos.filter(|row| thumbs::wanted(&row.path, row.is_dir));
        let photos = photos.map(thumbs::key);
        self.photos.show(photos.collect());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{row, rows, run};
    use appcore::columns::Table;

    /// The photos asked for, by name.
    fn asked(app: &App) -> Vec<String> {
        let name = |path: &Path| path.file_name().unwrap().to_string_lossy().into_owned();
        app.photos.shown().into_iter().map(name).collect()
    }

    /// A window on a search that found, for each of `n` numbers, a photo and a text.
    fn window(n: usize, high: f32) -> App {
        thumbs::on_for_test();
        let mut app = crate::testing::app();
        app.line.text = "holiday".into();
        let found = (0..2 * n).map(|i| {
            let kind = ["jpg", "txt"][i % 2];
            Item::new(row(&format!("/nowhere/{}.{kind}", i / 2)), &[])
        });
        app.list.put(0, found.collect(), 2 * n);
        // Three rows and a bit.
        app.list.height = 3.2 * high;
        app.set_table(Table {
            row: high,
            ..Table::default()
        });
        app.ask_photos();
        app
    }

    #[test]
    fn rows_of_44_px_ask_for_the_photos_that_show_and_lower_ones_for_none() {
        for (high, photos) in [
            (24.0, &[][..]),
            (43.0, &[]),
            (44.0, &["0.jpg", "1.jpg"]),
            (72.0, &["0.jpg", "1.jpg"]),
        ] {
            assert_eq!(asked(&window(20, high)), photos, "{high}");
        }
    }

    #[test]
    fn what_scrolled_away_or_went_is_not_asked_for() {
        let mut app = window(20, 44.0);
        let scroll = Message::Wheel(iced::mouse::ScrollDelta::Pixels { x: 0.0, y: -440.0 });
        let _ = app.update(scroll);
        assert_eq!(asked(&app), ["5.jpg", "6.jpg"]);
        // A lower window.
        app.list.height = 50.0;
        let _ = app.update(Message::Noop);
        assert_eq!(asked(&app), ["5.jpg"]);
        // Another search.
        app.list.scroll = 0.0;
        app.list.put(0, vec![Item::new(rows(1).remove(0), &[])], 1);
        let _ = app.update(Message::Noop);
        assert!(asked(&app).is_empty());
    }

    #[test]
    fn a_window_whose_rows_do_not_show_asks_for_none() {
        let asked_with = |change: &dyn Fn(&mut App)| {
            let mut app = window(20, 44.0);
            assert_eq!(asked(&app).len(), 2);
            change(&mut app);
            let _ = app.update(Message::Noop);
            asked(&app).len()
        };
        assert_eq!(asked_with(&|_| ()), 2);
        assert_eq!(asked_with(&|app| app.away = true), 0);
        assert_eq!(asked_with(&|app| app.settings_open = true), 0);
        let first_view = |app: &mut App| {
            app.first.saved = store::default_saved();
            app.line.text.clear();
        };
        assert_eq!(asked_with(&first_view), 0);
        assert_eq!(asked_with(&|app| app.table.row = 43.0), 0);
    }

    /// A touch screen's rows are all high enough for them, whatever the mouse's are.
    #[test]
    fn a_touch_screen_asks_for_its_own_rows() {
        crate::system::set_touch_for_test(true);
        let mut app = window(20, 28.0);
        (app.width, app.height) = (390.0, 800.0);
        app.ask_photos();
        let narrow = asked(&app);
        // A short window's have one line.
        app.height = 135.0;
        app.ask_photos();
        let short = asked(&app);
        app.height = 800.0;
        // A line of the file's text takes the second line's place.
        let mut found = Item::new(row("/nowhere/0.jpg"), &[]);
        found.quote = Some("words".into());
        app.list.put(0, vec![found], 40);
        app.ask_photos();
        let quoted = asked(&app);
        // On a tablet that line is under the table's, and leaves the picture its place.
        app.width = 1280.0;
        app.ask_photos();
        let wide = asked(&app);
        crate::system::set_touch_for_test(false);
        assert_eq!(narrow[0], "0.jpg");
        assert!(!quoted.contains(&narrow[0]), "{quoted:?}");
        assert!(short.is_empty(), "{short:?}");
        assert_eq!(wide[0], "0.jpg");
    }

    /// The whole way: a photo on disk, found and shown, first by its icon and then by its picture.
    #[test]
    fn a_photo_s_picture_comes_to_its_row() {
        let dir = testkit::TempDir::new();
        let path = dir.path().join("sea.png");
        let sea = image::RgbImage::from_pixel(400, 300, image::Rgb([20, 90, 200]));
        sea.save(&path).unwrap();
        let mut app = window(1, 56.0);
        let found = row(path.to_str().unwrap());
        app.list.put(0, vec![Item::new(found.clone(), &[])], 1);
        let picture = || thumbs::get(&found);
        assert!(picture().is_none());
        let _ = run(&mut app, Task::done(Message::Noop));
        let until = Instant::now() + Duration::from_secs(20);
        while picture().is_none() {
            assert!(Instant::now() < until, "no picture");
            std::thread::sleep(Duration::from_millis(5));
        }
        // Rows too low for it, and a window that goes, let it go.
        app.table.row = 28.0;
        let _ = app.update(Message::Noop);
        assert!(asked(&app).is_empty());
    }
}
