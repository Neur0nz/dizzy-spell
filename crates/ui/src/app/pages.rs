//! The pages of the system's settings: those that the words typed name, above the files
//! (`appcore::search::top_rows`), and all of them in place of files, after `settings:`.

use crate::*;
use appcore::pages;

impl App {
    /// Whether the line may list them. Not in the disk space window, which only sizes files, nor
    /// while a file is chosen for another app.
    pub(crate) fn may_list_pages(&self) -> bool {
        pages::offered() && self.space.is_none() && self.pick.is_none()
    }

    /// Whether they show above the files that the same words find.
    pub(crate) fn names_pages(&self) -> bool {
        self.find_pages && self.may_list_pages()
    }

    /// What the query line asks of the pages, if it lists them.
    pub(crate) fn asks_pages(&self) -> Option<pages::Ask<'_>> {
        pages::ask(&self.line.text).filter(|_| self.may_list_pages())
    }

    /// Whether the list is of files, or of nothing yet.
    pub(crate) fn lists_files(&self) -> bool {
        self.procs.is_none() && self.asks_pages().is_none()
    }

    /// Fill the list with the pages that the line asks for, off this thread.
    pub(crate) fn list_pages(&mut self) -> Task<Message> {
        let Some(ask) = self.asks_pages() else {
            return Task::none();
        };
        let pair = self.keyboards.filter_pair.clone();
        let readings = pages::readings(ask, pair.as_deref());
        self.line.filters.clear();
        self.line.scope = None;
        self.unsearch();
        self.behind = false;
        self.look_inside = None;
        self.list.set_offer(false);
        self.list.set_similar(Vec::new());
        self.list.set_inside(Vec::new(), 0);
        self.list.expect_quotes(false);
        self.list.growing = false;
        self.list.fetching = Some(0..1);
        let (seq, engine) = (self.seq, self.engine.clone());
        let find = move || -> Vec<Item> {
            let hits = engine.pages(&readings);
            let words = readings.concat();
            hits.iter().map(|hit| Item::page(hit, &words)).collect()
        };
        self.job(or_if_lost(find, Vec::new()), move |items| Message::Rows {
            seq,
            offset: 0,
            // One more was asked for than there are: these are all.
            asked: items.len() + 1,
            items,
            more: false,
        })
    }

    /// Show the pages that the words name above the files, or only after `settings:`.
    pub(crate) fn set_find_pages(&mut self, on: bool) -> Task<Message> {
        self.find_pages = on;
        if let Some(dir) = &self.store_dir {
            // Not saved only means the choice lasts until the app closes.
            keep_switch(dir, store::PREF_FIND_PAGES, on);
        }
        self.rerun()
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::testing::*;
    use crate::view::testing::texts;

    /// A window over `files`, whose desktop has settings for Bluetooth, displays and sound.
    fn window(files: &[&str]) -> (App, testkit::TempDir) {
        let (mut app, dir) = two_layouts(files);
        let menu = dir.join("menu");
        std::fs::create_dir(&menu).unwrap();
        for (name, panel) in [
            ("Bluetooth", "bluetooth"),
            ("Displays", "display"),
            ("Sound", "sound"),
        ] {
            let text = format!(
                "[Desktop Entry]\nType=Application\nNoDisplay=true\nName={name}\n\
                 Comment=About {panel}\nExec=gnome-control-center {panel}\n"
            );
            std::fs::write(menu.join(format!("gnome-{panel}-panel.desktop")), text).unwrap();
        }
        app.engine.use_app_folders(vec![menu]);
        app.first.saved.clear();
        (app, dir)
    }

    fn typed(app: &mut App, text: &str) {
        let search = app.update(Message::QueryChanged(text.into()));
        run(app, search);
    }

    fn over(app: &App) -> Vec<(&str, Top)> {
        app.top
            .iter()
            .map(|t| (t.item.name.as_str(), t.of))
            .collect()
    }

    fn listed(app: &App) -> Vec<&str> {
        let rows = (0..app.list.row_count()).filter_map(|i| app.list.get(i));
        rows.map(|i| i.name.as_str()).collect()
    }

    #[test]
    fn a_page_stands_over_the_files_and_enter_is_for_it() {
        let (mut app, _dir) = window(&["bluetooth notes.txt"]);
        typed(&mut app, "bluetooth");
        assert_eq!(over(&app), [("Bluetooth", Top::Page)]);
        assert_eq!(listed(&app), ["bluetooth notes.txt"]);
        let item = app.selected_item().unwrap();
        assert!(item.page && item.name == "Bluetooth" && item.folder == "About bluetooth");
        assert!(!app.previewable());
        let menu = app.menu_entries(MenuKind::Item);
        let names: Vec<&str> = menu.iter().map(|e| e.name.as_ref()).collect();
        assert_eq!(names, ["Open", "Copy name"]);
        assert!(app.why_line().is_some_and(|w| w.contains("settings")));
        // The pane has no folder and no date of the file behind it, but what the page is for.
        app.preview = Some(true);
        let texts = texts(&app, Size::new(1200.0, 700.0));
        let has = |what: &str| texts.iter().filter(|t| *t == what).count();
        assert_eq!((has("About bluetooth"), has("Open")), (2, 2), "{texts:?}");
        assert_eq!(
            (has("Modified"), has("Show in folder")),
            (1, 0),
            "{texts:?}"
        );
    }

    /// No file has the name: the page, or an app, stands over the words that say so.
    #[test]
    fn a_page_shows_where_no_file_matches() {
        let (mut app, _dir) = window(&["notes.txt"]);
        app.preview = Some(false);
        typed(&mut app, "displays");
        assert_eq!(over(&app), [("Displays", Top::Page)]);
        assert!(app.selected_top().is_some() && app.list.row_count() == 0);
        let texts = texts(&app, Size::new(900.0, 700.0));
        for (what, times) in [
            ("System settings", 1),
            ("About display", 1),
            ("All matches", 0),
        ] {
            let shown = texts.iter().filter(|t| *t == what).count();
            assert_eq!(shown, times, "{what}: {texts:?}");
        }
        assert!(texts.iter().any(|t| t.starts_with("No ")), "{texts:?}");
    }

    #[test]
    fn a_file_picked_for_the_words_goes_before_a_page_never_opened() {
        let (mut app, dir) = window(&["a/bluetooth notes.txt", "b/bluetooth.txt"]);
        // Off the first rows, where the results would show it anyway.
        for i in 0..40 {
            std::fs::write(dir.join(format!("b/new bluetooth {i}.txt")), "x").unwrap();
        }
        let file = dir.join("a/bluetooth notes.txt");
        let old = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(old)
            .unwrap();
        app.engine.index_once();
        app.engine.record_use(&file, engine::Use::Open, "bluetooth");
        typed(&mut app, "bluetooth");
        assert_eq!(
            over(&app),
            [("bluetooth notes.txt", Top::Hit), ("Bluetooth", Top::Page)]
        );
        let page = dir.join("menu/gnome-bluetooth-panel.desktop");
        app.engine.record_use(&page, engine::Use::Open, "bluetooth");
        typed(&mut app, "blue");
        assert_eq!(over(&app)[0], ("Bluetooth", Top::Page));
    }

    #[test]
    fn a_picked_file_among_the_first_rows_keeps_the_selection() {
        let (mut app, dir) = window(&["bluetooth.txt"]);
        let file = dir.join("bluetooth.txt");
        app.engine.record_use(&file, engine::Use::Open, "bluetooth");
        typed(&mut app, "bluetooth");
        assert_eq!(over(&app), [("Bluetooth", Top::Page)]);
        assert_eq!(app.selected_item().unwrap().name, "bluetooth.txt");
    }

    #[test]
    fn settings_lists_the_pages_in_place_of_files() {
        let (mut app, _dir) = window(&["settings sound.txt", "sound.txt"]);
        typed(&mut app, "type:text sound");
        let _ = app.update(Message::QueryChanged("settings:".into()));
        assert!(app.waiting(), "no word of an empty list meanwhile");
        typed(&mut app, "settings: ");
        assert_eq!(listed(&app), ["Bluetooth", "Displays", "Sound"]);
        assert!(app.top.is_empty() && app.line.filters.is_empty() && !app.waiting());
        assert_eq!(view::result_count(&app), Some(3));
        let _ = app.press(Press::CtrlF);
        assert!(app.menu.is_none(), "no filters");
        let _ = app.update(Message::CopyPath);
        assert!(app.notice.is_some(), "its file is not for the person");
        // Nor is there anything to preview or to order.
        assert!(!app.preview_on() && app.pane_beside().is_none());
        let _ = app.update(Message::TogglePreview);
        assert_eq!(app.preview, None);
        let texts = texts(&app, Size::new(1200.0, 700.0));
        assert!(!texts.iter().any(|t| t == "Newest"), "{texts:?}");
        typed(&mut app, "settings:sou");
        assert_eq!(listed(&app), ["Sound"]);
        assert!(app.selected_item().is_some_and(|i| i.page) && !app.previewable());
        // A change to the index runs nothing again.
        let _ = app.update(Message::EngineChanged);
        assert!(!app.waiting() && listed(&app) == ["Sound"]);
        // On the other keyboard layout, its name too.
        typed(&mut app, "דקאאןמעד:דםומג");
        assert_eq!(
            (app.line.text.as_str(), listed(&app)),
            ("settings:דםומג", vec!["Sound"])
        );
        typed(&mut app, "settings:xyz");
        assert!(listed(&app).is_empty());
        typed(&mut app, "sound");
        assert_eq!(over(&app), [("Sound", Top::Page)]);
        assert_eq!(app.list.row_count(), 2);
    }

    #[test]
    fn turned_off_only_the_name_lists_them() {
        let (mut app, _dir) = window(&["sound.txt"]);
        typed(&mut app, "sound");
        assert_eq!(over(&app), [("Sound", Top::Page)]);
        let off = app.update(Message::Settings(settings::Msg::FindPages(false)));
        run(&mut app, off);
        assert!(over(&app).is_empty() && !app.find_pages);
        typed(&mut app, "settings:sound");
        assert_eq!(listed(&app), ["Sound"]);
    }
}
