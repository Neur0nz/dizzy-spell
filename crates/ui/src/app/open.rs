//! Opening an entry, and what another app asks for: a search, a place, or a file to give it.

use crate::*;
use appcore::actions::record;

impl App {
    /// Open an entry off this thread: opening can block until the app has started. The worker
    /// writes the history itself, so the entry is kept even when the window has gone (or the
    /// program is stopping) by the time the result comes back.
    pub(crate) fn start_open(
        &mut self,
        typed: String,
        open: impl FnOnce() -> Acted + Send + 'static,
    ) -> Task<Message> {
        self.opening = true;
        let engine = self.engine.clone();
        let open = move || {
            let acted = open();
            if let Acted::Opened(path) = &acted {
                record(&engine, path, &acted, &typed);
            }
            acted
        };
        // `opening` stands until the answer, and the summon window stays up for it.
        let lost = Acted::Notice(Some("Something went wrong while opening it".into()));
        finishing(or_if_lost(open, lost), Message::OpenDone)
    }

    /// Open an entry known by its path, found by the words `typed`; or give it to the app that
    /// waits for a file.
    pub(crate) fn open_path(&mut self, path: PathBuf, typed: String) -> Task<Message> {
        let pick = self.pick.as_ref().map(|p| p.id);
        self.start_open(typed, move || {
            if pick.is_none() && engine::apps::is_launcher(&path) {
                let name = path.file_stem().unwrap_or_default().to_string_lossy();
                return start_app(&path, &name);
            }
            if std::fs::symlink_metadata(&path).is_err() {
                return Acted::Notice(Some(format!("{} no longer exists", path.display())));
            }
            match pick {
                Some(id) => choose(id, path),
                None => open_file(path),
            }
        })
    }

    /// Do what another app or the launcher asked (`system::Ask`). A search or a place asked
    /// while a file is being chosen leaves that going: it is a way to find the file.
    pub(crate) fn asked(&mut self, ask: system::Ask) -> Task<Message> {
        match ask {
            system::Ask::Search { query, keyboard } => self.show_asked(query, None, keyboard),
            system::Ask::Show { folder, name } => {
                // The file's own name finds it however many files the folder holds, and
                // clearing the name shows the rest of the folder. A name the query line would
                // read as something else (`ext:a`, a quote in it): the folder alone.
                let query = name
                    .filter(|n| !n.contains('"'))
                    .map(|n| format!("\"{n}\""))
                    .filter(|q| {
                        engine::parse(q, now()).is_ok_and(|q| {
                            let terms = q.terms.clone();
                            terms.len() == 1
                                && q == Query {
                                    terms,
                                    ..Query::default()
                                }
                        })
                    })
                    .unwrap_or_default();
                self.show_asked(query, Some(folder), false)
            }
            system::Ask::Pick(pick) => {
                // Something after the filter makes it a token, and typing go on from there.
                let query = match picking::filter(&pick.types) {
                    f if f.is_empty() => f,
                    f => f + " ",
                };
                self.pick = Some(pick);
                self.show_asked(query, None, false)
            }
            system::Ask::PickOver(id) => {
                // The end of an earlier pick says nothing of the one going on.
                if self.pick.take_if(|p| p.id == id).is_none() {
                    return Task::none();
                }
                self.show_asked(String::new(), None, false)
            }
        }
    }

    /// Search for `query` in `scope`: it takes the place of the query before, filters and
    /// folder included, and the results show with nothing over them (no menu, Settings,
    /// status panel or preview page).
    fn show_asked(
        &mut self,
        query: String,
        scope: Option<PathBuf>,
        keyboard: bool,
    ) -> Task<Message> {
        self.uncover();
        self.line.filters.clear();
        self.line.scope = scope;
        // The keyboard must not go on from the words it last typed.
        system::empty_keyboard();
        let search = self.set_text(query);
        if keyboard {
            system::show_keyboard();
        }
        Task::batch([search, operation::focus(self.query_id())])
    }

    /// Close all that covers the results or takes their keys.
    pub(crate) fn uncover(&mut self) {
        self.drop_menu();
        self.deleting = None;
        // (One that is still on its way out shows it until it is gone.)
        if self.leaving.is_none() {
            self.status_panel = None;
        }
        if std::mem::take(&mut self.settings_open) {
            self.count_inside();
        }
        self.recording = None;
        self.page = false;
        self.line.cycle = None;
    }

    /// Open a row of the other reading's block.
    pub(crate) fn open_other(&mut self, path: PathBuf) -> Task<Message> {
        let words = match &self.readings.other {
            Some(o) if !self.readings.swapped => o.reading.words.clone(),
            _ => data::typed_words(&self.line.text),
        };
        let typed = self.typed_for_history(words);
        self.open_path(path, typed)
    }

    /// Do what `message` says to the selected entry.
    pub(crate) fn act_on_selected(&mut self, message: Message) -> Task<Message> {
        let Some(item) = self.selected_item() else {
            return Task::none();
        };
        let action = match message {
            Message::Open => Action::Open,
            Message::Reveal => Action::Reveal,
            Message::CopyPath => Action::Copy,
            Message::Act(a) => a,
            _ => Action::CopyName,
        };
        let row = item.row.clone();
        let typed = self.typed_for_history(self.readings.list_typed(&self.line.text));
        if let Some(id) = self.pick.as_ref().map(|p| p.id) {
            if action == Action::Open && row.is_dir {
                return self.update(Message::SearchIn(row.path));
            }
            if action == Action::Open {
                // The first tap's file is on its way: a second one chooses no other.
                if self.opening {
                    return Task::none();
                }
                return self.start_open(typed, move || match engine::act(&row) {
                    Ok(path) => choose(id, path),
                    Err(e) => Acted::Notice(Some(e.to_string())),
                });
            }
        }
        // Windows' question takes the focus: the summon window stays up for the answer.
        if matches!(action, Action::Open | Action::RunAsAdmin) {
            return self.start_open(typed, move || act(action, &row));
        }
        // Off this thread: the existence check touches the disk, and revealing is a
        // blocking D-Bus call on Linux.
        let engine = self.engine.clone();
        if action == Action::OpenWith {
            // As long as the chooser is up: quitting does not wait for it, and by then
            // the notice may be another action's.
            self.notice = None;
            let done = |acted| match acted {
                Acted::Notice(None) => Task::none(),
                acted => Task::done(Message::Acted(acted)),
            };
            return blocking(move || act(action, &row), done).then(|done| done);
        }
        finishing(
            move || {
                let acted = act(action, &row);
                record(&engine, &row.path, &acted, &typed);
                acted
            },
            Message::Acted,
        )
    }

    /// Ask before the selected file is deleted for good.
    pub(crate) fn ask_delete(&mut self) -> Task<Message> {
        let Some(item) = self.selected_item().filter(|i| !i.row.is_dir) else {
            return Task::none();
        };
        self.deleting = Some(item.row.clone());
        if let Some(m) = &mut self.menu {
            m.query.clear();
            // On the no: Enter keeps the file.
            m.at = 1;
            m.scroll = 0.0;
        }
        Task::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;

    /// `opening` keeps the summon window up: it ends however the open does.
    #[test]
    fn an_open_that_panics_still_ends() {
        let mut app = app();
        let task = app.start_open(String::new(), || panic!("an open that fails"));
        assert!(app.opening);
        run(&mut app, task);
        assert!(!app.opening && app.notice.is_some());
    }

    #[test]
    fn a_place_to_show_is_the_folder_and_a_file_there_by_its_name() {
        let mut app = app();
        let _ = app.update(Message::QueryChanged("ext:png old".into()));
        let show = |name: Option<&str>| {
            Message::Asked(system::Ask::Show {
                folder: "/r/My Files".into(),
                name: name.map(str::to_string),
            })
        };
        let _ = app.update(show(None));
        assert_eq!(app.line.scope, Some(PathBuf::from("/r/My Files")));
        assert!(app.line.text.is_empty() && app.line.filters.is_empty());
        for name in ["Trip a|b (1).pdf", "notes -old.txt", "@home.txt"] {
            let _ = app.update(show(Some(name)));
            assert_eq!(app.line.scope, Some(PathBuf::from("/r/My Files")));
            let q = app.line.query().unwrap();
            assert_eq!(q.terms, [name.as_bytes().to_ascii_lowercase()], "{name}");
            assert!(
                q.excluded.is_empty() && app.line.filters.is_empty(),
                "{name}"
            );
            assert!(!app.home());
        }
        // What cannot be written as a name shows the folder alone.
        for name in ["a \"b\".txt", "ext:pdf a.pdf", "!in *.txt"] {
            let _ = app.update(show(Some(name)));
            assert_eq!(app.line.scope, Some(PathBuf::from("/r/My Files")));
            assert_eq!(app.line.full().trim(), "", "{name}");
        }
    }

    #[test]
    fn a_tap_while_choosing_opens_the_file_and_goes_into_a_folder() {
        system::set_touch_for_test(true);
        let mut app = app();
        let _ = app.update(Message::Asked(pick(7, &["image/*"])));
        let words: Vec<&str> = app.line.filters.iter().map(|f| f.word.as_str()).collect();
        assert_eq!(
            (app.line.text.trim(), &words[..]),
            ("", &["type:image"][..])
        );
        let mut items: Vec<Item> = rows(2).into_iter().map(|r| Item::new(r, &[])).collect();
        items[1].row.is_dir = true;
        app.list.put(0, items, 2);
        let _ = app.update(Message::Click(0));
        assert!(
            app.opening && !app.page,
            "chosen, with no preview page first"
        );
        app.opening = false;
        let _ = app.update(Message::Click(1));
        assert_eq!(app.line.scope, Some(PathBuf::from("/r/1")));
        assert!(!app.opening);
        // Only this pick's end ends it, and takes its filter with it.
        let _ = app.update(Message::Asked(system::Ask::PickOver(6)));
        assert!(app.pick.is_some());
        let _ = app.update(Message::Asked(system::Ask::PickOver(7)));
        assert!(app.pick.is_none() && app.line.full().trim().is_empty());
        assert_eq!(app.line.scope, None);
    }

    #[test]
    fn back_while_choosing_clears_what_was_typed_then_goes_back_to_the_app() {
        let mut app = app();
        let _ = app.update(Message::Asked(pick(1, &["application/pdf"])));
        let _ = app.update(Message::QueryChanged("bill".into()));
        let _ = app.update(Message::Key(Press::Esc));
        assert!(app.pick.is_some() && app.line.text.is_empty());
        // The filter the app asked for is no step of its own.
        let _ = app.update(Message::Key(Press::Esc));
        assert!(app.pick.is_none());
    }

    #[test]
    fn a_file_the_asking_app_does_not_get_says_why_and_the_choice_goes_on() {
        let dir = testkit::TempDir::new();
        let file = dir.join("a.txt");
        std::fs::write(&file, "a").unwrap();
        let mut app = app();
        let _ = app.update(Message::Asked(pick(1, &[])));
        // The desktop has no app to hand a file to: `system::choose` always refuses here.
        let task = app.update(Message::OpenPath(file));
        run(&mut app, task);
        assert!(app.notice.is_some() && app.pick.is_some() && !app.opening);
    }

    #[test]
    fn the_summon_window_goes_once_an_entry_is_opened_or_shown() {
        for done in [Acted::Opened("/x/a.txt".into()), Acted::Revealed] {
            let mut app = app();
            app.summon = true;
            let _ = app.update(Message::Acted(Acted::Notice(Some("Copied".into()))));
            assert!(!app.dismiss);
            let _ = app.update(Message::Acted(done));
            assert!(app.dismiss);
        }
    }
}
