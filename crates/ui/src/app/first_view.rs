//! The first view: saved filters, suggestions and what was opened, before anything is searched.

use crate::*;

impl App {
    /// Read the saved filters from disk: at start, and before each change, so that a change
    /// never drops a filter another window or process saved since. A file that is there but
    /// cannot be read leaves the list as it is, and nothing writes over the file.
    pub(crate) fn reload_saved(&mut self) {
        let Some(dir) = &self.store_dir else {
            return;
        };
        match store::load_saved(dir) {
            Ok(saved) => {
                self.first.saved = saved;
                self.saved_writable = true;
            }
            Err(e) => {
                self.saved_writable = false;
                self.notice = Some(format!("Could not read the saved filters: {e}"));
            }
        }
    }

    /// Whether the first view shows: saved filters and recently opened entries, in place of
    /// results, while nothing is asked yet or the query starts with `@`.
    pub fn home(&self) -> bool {
        if self.space.is_some() {
            return false;
        }
        let empty = self.line.text.trim().is_empty()
            && self.line.filters.is_empty()
            && self.line.scope.is_none();
        (empty || self.line.text.starts_with('@')) && !self.first.is_empty(&self.line.text)
    }

    /// The lines of the first view (`FirstView::entries`).
    pub fn home_entries(&self) -> Vec<Home> {
        self.first.entries(&self.line.text)
    }

    /// The entries the first view lists above the saved filters: suggested, then last opened.
    pub fn recent(&self) -> &[Opened] {
        &self.first.suggested
    }

    /// The highlighted line of the first view.
    pub fn home_line(&self) -> Option<Home> {
        self.first.line(&self.line.text)
    }

    pub(crate) fn activate_home(&mut self) -> Task<Message> {
        match self.home_line() {
            Some(Home::Saved(i)) => self.update(Message::ApplySaved(i)),
            Some(Home::Opened(i)) => {
                let path = self.recent()[i].path.clone();
                if self.pick.is_some() && self.recent()[i].is_dir {
                    return self.update(Message::SearchIn(path));
                }
                self.update(Message::OpenPath(path))
            }
            None => Task::none(),
        }
    }

    /// Write the saved filters, off this thread.
    pub(crate) fn store_saved(&mut self) -> Task<Message> {
        let Some(dir) = self.store_dir.clone() else {
            return Task::none();
        };
        if !self.saved_writable {
            self.notice = Some(
                "Kept until the window closes: the saved filters file could not be read".into(),
            );
            return Task::none();
        }
        let saved = self.first.saved.clone();
        in_turn(
            move || {
                store::store_saved(&dir, &saved)
                    .err()
                    .map(|e| format!("Could not save filters: {e}"))
            },
            |failed| match failed {
                Some(e) => Message::Acted(Acted::Notice(Some(e))),
                None => Message::Noop,
            },
        )
    }

    /// The highlighted line of the first view, when it is an entry rather than a saved filter.
    pub(crate) fn home_opened(&self) -> Option<&Opened> {
        match self.home_line() {
            Some(Home::Opened(i)) => self.recent().get(i),
            _ => None,
        }
    }

    /// Read the highlighted entry of the first view from the disk (off this thread: a share
    /// can be slow), then its preview, as for a selected result.
    pub(crate) fn load_home_item(&mut self) -> Task<Message> {
        if !self.home() {
            return Task::none();
        }
        let Some(path) = self.home_opened().map(|o| o.path.clone()) else {
            // A saved filter has no pane.
            self.unstand();
            return Task::none();
        };
        if self.selected_item().is_some() {
            return self.load_preview();
        }
        let hold = self.await_entry();
        let read = blocking(
            move || {
                let item = data::row_on_disk(&path).map(|r| Box::new(Item::new(r, &[])));
                (path, item)
            },
            |(path, item)| Message::HomeItem(path, item),
        );
        Task::batch([hold, read])
    }

    /// The path the history actions are for: the selected entry, or in the first view, the
    /// highlighted suggestion.
    pub(crate) fn usage_target(&self) -> Option<PathBuf> {
        if self.home() && self.listed.is_none() {
            return self.home_opened().map(|o| o.path.clone());
        }
        // What the menu does with the history is about entries of the index.
        let item = self.subject().filter(|i| !i.page)?;
        Some(item.row.path.clone())
    }

    /// Search with saved filter `i`.
    pub(crate) fn apply_saved(&mut self, i: usize) -> Task<Message> {
        let Some(s) = self.first.saved.get(i).cloned() else {
            return Task::none();
        };
        self.write_line(&s.query);
        // The folder becomes the folder token, as if chosen; a file written before the
        // folder had a field of its own holds it as `in:` in the query.
        self.line.scope = s
            .folder
            .clone()
            .or_else(|| filters::take_folder(&mut self.line.text));
        let gone = self.flash(format!("@{}", s.name));
        Task::batch([gone, self.search_line(), self.to_query()])
    }

    /// Save the filters, the words and the folder under `name`.
    pub(crate) fn save_as(&mut self, name: String) -> Task<Message> {
        let name = name.trim().trim_start_matches('@').trim().to_string();
        let query = self.line.to_save();
        // One in the words (`in:docs`) stands alone: a search has one folder.
        let named = || engine::parse(&query, 0).is_ok_and(|q| q.scope.is_some());
        let folder = match &self.space {
            Some(w) => w.searched(&self.engine).filter(|_| !named()),
            None => self.line.scope.clone(),
        };
        if name.is_empty() || (query.is_empty() && folder.is_none()) {
            self.say(Some("Nothing to save yet: add a filter or a word".into()));
            return Task::none();
        }
        self.reload_saved();
        if !store::put(&mut self.first.saved, &name, &query, folder.as_deref()) {
            self.say(Some("This folder's name cannot be saved".into()));
            return Task::none();
        }
        let gone = self.flash(format!("Saved as @{name}"));
        Task::batch([gone, self.store_saved()])
    }

    /// Forget saved filter `i`.
    pub(crate) fn remove_saved(&mut self, i: usize) -> Task<Message> {
        // `i` is a line of the list the person saw; the file may have changed since.
        let Some(name) = self.first.saved.get(i).map(|s| s.name.clone()) else {
            return Task::none();
        };
        self.reload_saved();
        self.first
            .saved
            .retain(|s| !s.name.eq_ignore_ascii_case(&name));
        let gone = self.flash(format!("Removed @{name}"));
        Task::batch([gone, self.store_saved()])
    }

    /// A click on line `i` of the first view: a saved filter is used at once, a suggestion is
    /// selected, and a second click opens it, as with a result. A tap on a touch screen, which
    /// marks no line there, uses either at once.
    pub(crate) fn click_home(&mut self, i: usize) -> Task<Message> {
        self.keyed = false;
        let again = self.clicked_again(Clicked::Home(i));
        let on = self.first.at == i;
        self.first.at = i;
        if self.home_opened().is_none() || system::touch() || again && on {
            return self.activate_home();
        }
        if on {
            return Task::none();
        }
        self.load_home_item()
    }

    /// A right-click on line `i` of the first view.
    pub(crate) fn home_menu(&mut self, i: usize) -> Task<Message> {
        self.keyed = false;
        // The history's actions go by the path, the entry's own ones need it read.
        // The menu waits for that a moment, then opens with what there is (a share
        // can be slow to say); the entry's actions join it when they come.
        self.first.at = i;
        let read = self.load_home_item();
        if self.selected_item().is_some() || self.home_opened().is_none() {
            return Task::batch([read, self.open_context_menu()]);
        }
        self.menu_waits = Some(i);
        Task::batch([read, after(MENU_WAIT, Message::MenuWaited(i))])
    }

    /// The highlighted suggestion as it is on the disk now.
    pub(crate) fn home_item_came(
        &mut self,
        path: PathBuf,
        item: Option<Box<Item>>,
    ) -> Task<Message> {
        if self.home_opened().is_none_or(|o| o.path != path) {
            return Task::none();
        }
        self.home_item = item.map(|i| *i);
        let preview = self.load_preview();
        if let Some(i) = self.menu_waits.take() {
            if self.first.at == i {
                return Task::batch([preview, self.open_context_menu()]);
            }
        }
        preview
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;

    // On Windows it would open Explorer.
    #[cfg(not(windows))]
    #[test]
    fn an_app_with_no_file_is_started_from_the_first_view() {
        let mut app = app();
        let path = format!("{}x", engine::apps::SHELL_APPS);
        let task = app.update(Message::OpenPath(path.into()));
        run(&mut app, task);
        let said = app.notice.unwrap();
        assert!(said.starts_with("Could not start"), "{said}");
    }

    #[test]
    fn a_saved_filter_leaves_out_a_filter_still_being_written() {
        let mut app = app();
        let _ = app.update(Message::QueryChanged("report :ex".into()));
        assert_eq!(app.line.to_save(), "report");
    }

    #[test]
    fn filters_are_saved_by_name_and_applied_again() {
        let mut app = app();
        app.line.scope = Some(PathBuf::from("/home/a/My Work"));
        let _ = app.update(Message::QueryChanged("type:doc invoice".into()));
        let _ = app.update(Message::Key(Press::CtrlS));
        assert_eq!(app.menu.as_ref().map(|m| m.kind), Some(MenuKind::Save));
        let _ = app.update(Message::MenuQuery("Invoices".into()));
        let _ = app.update(Message::Key(Press::Enter));
        assert_eq!(app.first.saved.len(), 1);
        assert_eq!(app.first.saved[0].name, "Invoices");
        assert_eq!(app.first.saved[0].query, "type:doc invoice");
        assert_eq!(
            app.first.saved[0].folder,
            Some(PathBuf::from("/home/a/My Work"))
        );

        // Back to an empty query: the first view lists the saved filter; Enter uses it.
        let _ = app.update(Message::Key(Press::Esc));
        let _ = app.update(Message::Key(Press::Esc));
        assert!(app.home());
        assert_eq!(app.home_entries(), [Home::Saved(0)]);
        assert!(app.selected_item().is_none());
        let _ = app.update(Message::Key(Press::Enter));
        assert!(!app.home());
        assert_eq!(app.file_type(), Some(FileType::Documents));
        let q = app.line.query().unwrap();
        assert_eq!(q.scope, Some(PathBuf::from("/home/a/My Work")));
        assert_eq!(q.terms, vec![b"invoice".to_vec()]);

        // `@` and part of a name, then Tab, picks it from anywhere.
        let _ = app.update(Message::Key(Press::Esc));
        let _ = app.update(Message::Key(Press::Esc));
        let _ = app.update(Message::QueryChanged("@inv".into()));
        assert_eq!(app.home_entries(), [Home::Saved(0)]);
        let _ = app.update(Message::Key(Press::Tab));
        assert_eq!(app.file_type(), Some(FileType::Documents));

        // Saving under the same name replaces; removing forgets.
        let _ = app.update(Message::SaveAs("@invoices".into()));
        assert_eq!(app.first.saved.len(), 1);
        let _ = app.update(Message::RemoveSaved(0));
        assert!(app.first.saved.is_empty());
    }

    #[test]
    fn the_first_view_lists_suggestions_once_there_are_any() {
        let mut app = app();
        let _ = app.update(Message::Suggested(vec![
            Opened {
                path: "/b/pinned".into(),
                at: 0,
                is_dir: true,
                latest: false,
            },
            Opened {
                path: "/a/one.txt".into(),
                at: 5,
                is_dir: false,
                latest: false,
            },
        ]));
        assert_eq!(app.home_entries(), [Home::Opened(0), Home::Opened(1)]);
        assert_eq!(app.recent()[0].path, PathBuf::from("/b/pinned"));
        // Suggestions sit above the saved filters, and the first one is highlighted.
        app.first.saved = store::default_saved();
        let home = app.home_entries();
        assert_eq!(home[..2], [Home::Opened(0), Home::Opened(1)]);
        assert!(home[2..].iter().all(|h| matches!(h, Home::Saved(_))));
        assert_eq!(app.home_line(), Some(Home::Opened(0)));
        app.first.saved.clear();
        // The menu of a suggestion can stop it being suggested.
        let names: Vec<String> = app
            .menu_entries(MenuKind::Item)
            .into_iter()
            .map(|e| e.name)
            .collect();
        assert!(names.iter().any(|n| n == "Never suggest it"), "{names:?}");
    }

    #[test]
    fn a_saved_filter_in_the_first_view_can_be_used_and_removed_from_its_menu() {
        let mut app = app();
        app.first.saved = vec![saved("Big", "size:>1gb", None)];
        assert_eq!(app.home_entries(), [Home::Saved(0)]);
        app.pointer = Some(Anchor { x: 40.0, y: 90.0 });
        let _ = app.update(Message::HomeMenu(0));
        let names: Vec<String> = app.shown_entries().into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["Search with @Big", "Remove @Big"]);
        let _ = app.update(Message::Key(Press::Enter));
        assert_eq!(app.line.filters.len(), 1);

        let _ = app.update(Message::TakeBack);
        let _ = app.update(Message::ClearQuery);
        let _ = app.update(Message::HomeMenu(0));
        let _ = app.update(Message::MenuRun(1));
        assert!(app.first.saved.is_empty());
    }

    #[test]
    fn an_opened_entry_is_suggested_until_it_is_forgotten() {
        let dir = testkit::TempDir::new();
        let (one, two) = (dir.join("one.txt"), dir.join("two"));
        std::fs::write(&one, "x").unwrap();
        std::fs::create_dir(&two).unwrap();
        let engine = Engine::new(vec![dir.to_path_buf()]);
        engine.index_once();
        let mut app = App::blank(engine);
        app.first.saved.clear();
        assert!(!app.home(), "nothing to show: results instead");
        for path in [&one, &two] {
            let done = Acted::Opened(path.clone());
            let task = app.start_open(String::new(), move || done);
            run(&mut app, task);
        }
        assert!(app.home() && !app.opening);
        assert_eq!(app.home_entries(), [Home::Opened(0), Home::Opened(1)]);
        let folder = app.recent().iter().find(|o| o.path == two);
        assert!(folder.unwrap().is_dir, "for its icon");
        let _ = app.update(Message::Key(Press::Down));
        assert_eq!(app.home_line(), Some(Home::Opened(1)));

        let task = app.update(Message::Remember(Remember::Forget));
        run(&mut app, task);
        assert_eq!(app.recent().len(), 1);
        app.engine.clear_history().unwrap();
        let task = app.suggest();
        run(&mut app, task);
        assert!(app.recent().is_empty());
    }

    /// One click on a suggestion selects it, as with a result, and a second one opens it. A saved
    /// filter needs one, and so does a tap.
    #[test]
    fn a_suggestion_opens_by_a_double_click() {
        let dir = testkit::TempDir::new();
        // They are not there, so that opening one says so and starts nothing.
        let gone = |name: &str| Opened {
            path: dir.join(name),
            at: 0,
            is_dir: false,
            latest: false,
        };
        let suggested = || vec![gone("one.txt"), gone("two.txt")];
        let new = || {
            let mut app = app();
            let _ = app.update(Message::Suggested(suggested()));
            app
        };
        // Whether a click on line `i` opened it.
        let opens = |app: &mut App, i: usize| {
            app.notice = None;
            let task = app.update(Message::HomeClick(i));
            run(app, task);
            assert_eq!(app.home_line(), Some(Home::Opened(i)));
            app.notice.is_some()
        };
        let mut app = new();
        let _ = app.update(Message::HomeClick(1));
        assert_eq!(app.home_line(), Some(Home::Opened(1)));
        assert!(app.notice.is_none());
        assert!(opens(&mut app, 1));
        // The line highlighted from the start needs both clicks too, and two lines clicked in
        // turn are no double click.
        let mut app = new();
        assert!(!opens(&mut app, 0));
        assert!(!opens(&mut app, 1));
        assert!(!opens(&mut app, 0));
        // Nor is a click on each side of a key, or of a change of what the line holds.
        let _ = app.update(Message::Key(Press::Down));
        assert!(!opens(&mut app, 0));
        let _ = app.update(Message::Suggested(vec![gone("two.txt"), gone("one.txt")]));
        assert!(!opens(&mut app, 0));
        // Enter opens what one click selected.
        let _ = app.update(Message::Suggested(suggested()));
        assert!(!opens(&mut app, 1));
        let task = app.update(Message::Key(Press::Enter));
        run(&mut app, task);
        assert!(app.notice.is_some());

        let mut app = new();
        system::set_touch_for_test(true);
        let tapped = opens(&mut app, 1);
        system::set_touch_for_test(false);
        assert!(tapped);

        let mut app = new();
        store::put(&mut app.first.saved, "Invoices", "type:doc invoice", None);
        assert_eq!(app.home_entries().last(), Some(&Home::Saved(0)));
        let _ = app.update(Message::HomeClick(2));
        assert!(!app.home());
        assert_eq!(app.file_type(), Some(FileType::Documents));
    }

    /// The first view has a pane only for an entry: it stays from one to the next, which is read
    /// from the disk first, and is not closed and opened again.
    #[test]
    fn the_first_views_pane_stays_from_entry_to_entry() {
        let dir = testkit::TempDir::new();
        let mut app = app();
        app.width = 1400.0;
        let opened = ["one.md", "two.md"].map(|name| {
            let path = dir.join(name);
            std::fs::write(&path, "# words").unwrap();
            Opened {
                path,
                at: 0,
                is_dir: false,
                latest: false,
            }
        });
        let task = app.update(Message::Suggested(opened.to_vec()));
        run(&mut app, task);
        let shown = |app: &App| app.pane_item().map(|i| i.row.path.clone());
        assert_eq!(shown(&app), Some(opened[0].path.clone()));
        assert!(app.pane_beside().is_some());
        let task = app.update(Message::Key(Press::Down));
        assert!(app.selected_item().is_none());
        assert_eq!(shown(&app), Some(opened[0].path.clone()));
        assert!(app.pane_beside().is_some());
        run(&mut app, task);
        assert_eq!(shown(&app), Some(opened[1].path.clone()));
        assert!(app.shown.is_some() && !app.pane_waits());
        // And to the first result.
        let _ = app.update(Message::QueryChanged("o".into()));
        assert!(!app.home() && app.selected_item().is_none());
        assert_eq!(shown(&app), Some(opened[1].path.clone()));
        assert!(app.shown.is_some());
    }

    /// A suggested or pinned entry of the first view previews and has a result's actions, by
    /// keyboard and by right-click, once it is read from the disk.
    #[test]
    fn the_first_views_entries_preview_and_have_actions() {
        let dir = testkit::TempDir::new();
        let (one, two) = (dir.join("one.txt"), dir.join("Two.MD"));
        std::fs::write(&one, "first").unwrap();
        std::fs::write(&two, "# second").unwrap();
        let mut app = app();
        let _ = app.update(Message::Suggested(vec![
            Opened {
                path: one.clone(),
                at: 0,
                is_dir: false,
                latest: false,
            },
            Opened {
                path: two.clone(),
                at: 0,
                is_dir: false,
                latest: false,
            },
        ]));
        assert!(app.home());
        // Nothing is selected until the highlighted entry has been read.
        assert!(app.selected_item().is_none());
        let read = |p: &Path| {
            Message::HomeItem(
                p.into(),
                data::row_on_disk(p).map(|r| Box::new(Item::new(r, &[]))),
            )
        };
        let _ = app.update(read(&one));
        assert_eq!(app.selected_item().unwrap().row.path, one);
        assert_eq!(app.selected_item().unwrap().row.size, 5);
        let names = |app: &App| -> Vec<String> {
            app.menu_entries(MenuKind::Item)
                .into_iter()
                .map(|e| e.name)
                .collect()
        };
        assert!(names(&app).iter().any(|n| n == "Copy path"));
        // Moving on: the old entry no longer counts, and a late read of it is dropped.
        let _ = app.update(Message::Key(Press::Down));
        assert!(app.selected_item().is_none());
        let _ = app.update(read(&one));
        assert!(app.selected_item().is_none());
        let _ = app.update(read(&two));
        assert_eq!(app.selected_item().unwrap().row.ext, "md");
        // A right-click highlights the line; its menu waits for the entry to be read, so
        // that the entry's own actions are there from the start.
        let _ = app.update(Message::HomeMenu(0));
        assert_eq!(app.home_line(), Some(Home::Opened(0)));
        assert!(app.menu.is_none());
        let _ = app.update(read(&one));
        assert_eq!(app.menu.as_ref().map(|m| m.kind), Some(MenuKind::Item));
        assert!(names(&app).iter().any(|n| n == "Show in folder"));
        assert!(names(&app).iter().any(|n| n == "Never suggest it"));
        // A late timer for it opens nothing more.
        let _ = app.update(Message::MenuWaited(0));
        // A slow read: after the wait the menu opens with what the history can do.
        let _ = app.update(Message::CloseMenu);
        let _ = app.update(Message::HomeMenu(1));
        assert!(app.menu.is_none());
        let _ = app.update(Message::MenuWaited(1));
        assert!(app.menu.is_some());
        assert!(!names(&app).iter().any(|n| n == "Show in folder"));
        let _ = app.update(read(&two));
        assert!(names(&app).iter().any(|n| n == "Show in folder"));
        let _ = app.update(Message::Key(Press::Esc));
        let _ = app.update(Message::Key(Press::Up));
        // Moving on while a read is out opens nothing by itself.
        let _ = app.update(Message::CloseMenu);
        let _ = app.update(Message::Key(Press::Down));
        let _ = app.update(read(&two));
        assert!(app.menu.is_none());
        // An entry that is gone still gets the menu, with what the history can do.
        let _ = app.update(Message::CloseMenu);
        let _ = app.update(Message::HomeMenu(1));
        std::fs::remove_file(&two).unwrap();
        let _ = app.update(read(&two));
        assert_eq!(app.menu.as_ref().map(|m| m.kind), Some(MenuKind::Item));
        assert!(!names(&app).iter().any(|n| n == "Copy path"));
    }

    #[test]
    fn a_saved_folder_comes_back_as_the_folder_token() {
        let mut app = app();
        let odd = PathBuf::from("/a \"quoted\" folder");
        app.line.scope = Some(odd.clone());
        let _ = app.update(Message::QueryChanged("type:doc invoice".into()));
        let _ = app.update(Message::SaveAs("Odd".into()));
        assert_eq!(
            app.first.saved,
            [saved(
                "Odd",
                "type:doc invoice",
                Some("/a \"quoted\" folder")
            )]
        );

        // Saved before the folder had its own field: the `in:` word becomes the token. It
        // must be a full path, which on Windows names its drive.
        let xy = if cfg!(windows) { "C:/x y" } else { "/x y" };
        app.first
            .saved
            .push(saved("Old", &format!("in:\"{xy}\" type:doc report"), None));
        for (i, folder) in [(0, odd), (1, PathBuf::from(xy))] {
            let _ = app.update(Message::ClearQuery);
            let _ = app.update(Message::ClearQuery);
            assert_eq!(app.line.scope, None);
            let _ = app.update(Message::ApplySaved(i));
            assert_eq!(app.line.scope.as_ref(), Some(&folder), "{i}");
            assert!(!app.line.text.contains("in:"), "{:?}", app.line.text);
            let q = app.line.query().unwrap();
            assert_eq!(q.scope, Some(folder));
            assert_eq!(q.file_type, Some(FileType::Documents));
            // The Filter menu says where the search is.
            let _ = app.update(Message::OpenMenu(MenuKind::Filter));
            let inside = app
                .shown_entries()
                .into_iter()
                .find(|e| e.name == "In folder");
            assert!(inside.is_some_and(|e| e.on && e.note != "Everywhere"));
            let _ = app.update(Message::CloseMenu);
        }
        // A folder alone can be saved.
        let _ = app.update(Message::ClearQuery);
        let _ = app.update(Message::ClearQuery);
        app.line.scope = Some(PathBuf::from("/only"));
        let _ = app.update(Message::SaveAs("Only".into()));
        assert_eq!(
            app.first.saved.last(),
            Some(&saved("Only", "", Some("/only")))
        );
    }

    #[test]
    fn enter_with_no_name_saves_nothing() {
        let mut app = app();
        app.first.saved = store::default_saved();
        let before = app.first.saved.clone();
        let _ = app.update(Message::QueryChanged("type:doc invoice".into()));
        let _ = app.update(Message::Key(Press::CtrlS));
        let first = &app.shown_entries()[0];
        assert!(matches!(first.msg, Message::Noop), "{}", first.name);
        let _ = app.update(Message::Key(Press::Enter));
        assert_eq!(app.first.saved, before, "nothing was replaced");
        assert!(app.menu.as_ref().is_some_and(|m| m.kind == MenuKind::Save));
        // Replacing one takes moving to it first.
        let _ = app.update(Message::Key(Press::Down));
        let at = app.menu.as_ref().unwrap().at;
        assert_eq!(app.shown_entries()[at].name, "@Recent code");
        let _ = app.update(Message::Key(Press::Enter));
        assert_eq!(
            app.first.saved[0],
            saved("Recent code", "type:doc invoice", None)
        );
        // A typed name that is taken says so.
        let _ = app.update(Message::Key(Press::CtrlS));
        let _ = app.update(Message::MenuQuery("@big files".into()));
        let first = &app.shown_entries()[0];
        assert_eq!(
            (first.name.as_str(), first.note.as_str()),
            ("Save as @big files", "replaces it")
        );
    }

    /// A window that keeps its saved filters and history in `dir`, read from there.
    fn stored_app(dir: &Path) -> App {
        let mut app = app();
        app.store_dir = Some(dir.to_path_buf());
        app.reload_saved();
        app
    }

    #[test]
    fn saving_keeps_what_another_process_saved_meanwhile() {
        let dir = testkit::TempDir::new();
        store::store_saved(&dir, &[saved("Old", "type:doc", None)]).unwrap();
        let mut app = stored_app(&dir);
        // `dizzy-spell --summon` saves @mine after this window read the file.
        let mine = saved("Mine", "type:code", None);
        store::store_saved(&dir, &[saved("Old", "type:doc", None), mine.clone()]).unwrap();
        let _ = app.update(Message::QueryChanged("report".into()));
        let save = app.update(Message::SaveAs("Report".into()));
        run(&mut app, save);
        assert_eq!(
            app.first
                .saved
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            ["Old", "Mine", "Report"]
        );
        assert_eq!(app.notice.as_deref(), Some("Saved as @Report"));
        // The other process removes @Old; this window still lists it, and removes the second
        // line it shows, @Mine: by name, not by where it is in the file now.
        store::store_saved(&dir, &[mine, saved("Report", "report", None)]).unwrap();
        let removal = app.update(Message::RemoveSaved(1));
        run(&mut app, removal);
        assert_eq!(app.first.saved, [saved("Report", "report", None)]);
    }
}
