//! What the Settings screen changes.

use crate::*;
use appcore::themes::Look;

impl App {
    /// Every setting of the Settings page back to its default, each as if the person had set
    /// it, so that each is applied, saved and answered for as ever. The folders, and what the
    /// system keeps (the start at sign-in, `dz` in the shells), stay.
    pub(crate) fn reset_settings(&mut self) -> Task<Message> {
        use settings::{Edit::*, Msg::*};
        // What another window's Columns menu turned on is reset too.
        self.settings.rebase(self.engine.settings());
        self.pane_width = None;
        self.keyboards.layout_ids.clear();
        if let Some(dir) = &self.store_dir {
            keep_pref(dir, store::PREF_PANE_WIDTH, "");
            keep_pref(dir, store::PREF_LAYOUTS, "");
            // The table's too where the file was changed by hand since it was read.
            for (key, _) in Table::default().format() {
                keep_pref(dir, key, "");
            }
        }
        self.change_table(Table::default());
        let each = [
            Message::Shell(ForShell::ChooseTheme(None)),
            Message::Shell(ForShell::ChooseLook(Look::default())),
            Message::SetAnimations(true),
            Message::SetTwoLayouts(false),
        ];
        let settings = [
            ResetHotkeys,
            MatchAccents(false),
            MergeCopies(false),
            AnswerSums(true),
            RunCommands(true),
            FindPages(true),
            ShowUsage(false),
            Memory(Default::default()),
            // Changes not applied yet go first, so that the folders stay as they are in use.
            Edit(Discard),
            Edit(Defaults),
            Edit(Apply),
        ];
        // One after the other: `Apply` sends what the two before it left.
        each.into_iter()
            .chain(settings.map(Message::Settings))
            .fold(Task::none(), |t, m| t.chain(Task::done(m)))
    }

    /// Whether a search is read on a second keyboard layout too.
    pub(crate) fn set_two_layouts(&mut self, on: bool) -> Task<Message> {
        self.keyboards.two_layouts = on;
        if let Some(dir) = &self.store_dir {
            // Not saved only means the choice lasts until the app closes.
            keep_switch(dir, store::PREF_TWO_LAYOUTS, on);
        }
        if self.set_pairs() {
            return self.search();
        }
        Task::none()
    }

    /// Make this layout one of the two a search is read on.
    pub(crate) fn pick_layout(&mut self, id: String) -> Task<Message> {
        let before = self.keyboards.layout_ids.clone();
        // A layout no longer installed makes no pair: it goes first, so that the pick
        // never pushes out an installed one in its place.
        let installed = &self.keyboards.layouts;
        self.keyboards
            .layout_ids
            .retain(|kept| installed.iter().any(|l| &l.id == kept));
        // Start from the pair in use, so the first pick replaces one of those.
        if self.keyboards.layout_ids.len() < 2 {
            self.keyboards.layout_ids = self.keyboards.pair_ids();
        }
        if !self.keyboards.layout_ids.contains(&id) {
            self.keyboards.layout_ids.push(id);
        }
        while self.keyboards.layout_ids.len() > 2 {
            self.keyboards.layout_ids.remove(0);
        }
        if self.keyboards.layout_ids != before {
            if let Some(dir) = &self.store_dir {
                keep_pref(
                    dir,
                    store::PREF_LAYOUTS,
                    &self.keyboards.layout_ids.join(","),
                );
            }
            if self.set_pairs() {
                return self.search();
            }
        }
        Task::none()
    }

    /// Show Settings over the results.
    pub(crate) fn open_settings(&mut self) -> Task<Message> {
        self.drop_menu();
        self.back = None;
        let was_open = std::mem::replace(&mut self.settings_open, true);
        if !was_open {
            crate::updates::opened();
        }
        self.settings_unsaid = settings::unsaid(self);
        // Another window may have changed them; a draft in progress stays.
        if self.settings.changes() == 0 && self.settings.applying.is_none() {
            let nav = std::mem::take(&mut self.settings.nav);
            let new = settings::Settings::new(self.engine.settings());
            let old = std::mem::replace(&mut self.settings, new);
            // What the last page read stays until it is read again.
            self.settings.shares = old.shares;
            self.settings.index_disk = old.index_disk;
            self.settings.hard_drive = old.hard_drive;
            self.settings.inside = old.inside;
            self.settings.journals = old.journals;
            let running = |l: &_| *l == settings::Asking::Running;
            self.settings.lengthening = old.lengthening.filter(running);
            self.settings.watch_room = old.watch_room;
            self.settings.raising = old.raising.filter(running);
            if was_open {
                self.settings.nav = nav;
            }
        } else {
            self.settings.rebase(self.engine.settings());
        }
        // A page already open keeps its layout: its sections report their heights
        // only when they change. A page opened anew measures itself again, draft or
        // not, so a jump waits for that rather than using heights from a page laid
        // out at another width.
        if !was_open {
            self.settings.nav = Default::default();
        }
        self.settings.report = self.engine.walk_report();
        let index_use = self.read_index_use();
        if self.memory_writes == 0 {
            self.settings.memory = self.engine.memory_settings();
        }
        self.settings.memory_problem = self
            .engine
            .memory_settings_error()
            .or_else(|| self.engine.tiny_problem());
        self.settings.index_folder_problem = None;
        self.settings.engine_problem = self.engine.settings_problem();
        // Read off this thread: a mapped drive whose server is gone can take many
        // seconds to answer. A keyboard layout may have been added or removed since.
        let engine = self.engine.clone();
        let shares = blocking(move || engine.shares(), Message::SharesRead);
        let layouts = blocking(layouts::installed, Message::LayoutsRead);
        let starts = in_turn(autostart::state, |state| {
            Message::StartsAtLogin(state, None)
        });
        let inside = self.open_inside();
        Task::batch([
            index_use,
            shares,
            layouts,
            starts,
            inside,
            self.read_reach(),
        ])
    }

    /// How far back the change journals of the drives indexed now reach, and how far the limit
    /// on watched folders goes.
    fn read_reach(&self) -> Task<Message> {
        let (journals, watches) = (self.engine.clone(), self.engine.clone());
        let page = |p| Message::Settings(settings::Msg::Page(p));
        Task::batch([
            blocking(
                move || journals.journal_reach(),
                move |all| page(settings::Page::Journals(all)),
            ),
            blocking(
                move || watches.watch_room(),
                move |r| page(settings::Page::WatchRoom(r)),
            ),
        ])
    }

    /// What the index takes on the disk, and what a hard drive would need.
    pub(crate) fn index_disk_came(
        &mut self,
        bytes: Option<u64>,
        need: Option<engine::HardDriveNeed>,
    ) -> Task<Message> {
        self.settings.index_disk = Some(bytes);
        if let Some(u) = &mut self.usage {
            u.disk = bytes;
        }
        self.settings.hard_drive = need;
        if self.index_use.take() == Some(true) && (self.settings_open || self.status_open()) {
            return self.read_index_use();
        }
        Task::none()
    }

    /// Make accents count in searches, or not.
    pub(crate) fn match_accents(&mut self, on: bool) -> Task<Message> {
        let same = self.engine.match_accents() == on;
        self.engine.set_match_accents(on);
        if let Some(dir) = &self.store_dir {
            // Not saved only means the choice lasts until the app closes.
            keep_switch(dir, store::PREF_ACCENTS, on);
        }
        if !same {
            return self.search();
        }
        Task::none()
    }

    /// Teach the shells the jump command, or take it back.
    pub(crate) fn set_shell_jump(&mut self, on: bool) -> Task<Message> {
        self.shells_said = Some(if on { "Adding…" } else { "Removing…" }.into());
        let running = Running::start();
        Task::perform(
            async move {
                tokio::task::spawn_blocking(move || {
                    let _running = running;
                    settings::shells(on)
                })
                .await
                .unwrap_or_else(|e| e.to_string())
            },
            Message::ShellsSaid,
        )
    }

    /// Build the index again.
    pub(crate) fn rebuild(&mut self) -> Task<Message> {
        self.settings.rebuild = Some(settings::Rebuild::Running);
        let engine = self.engine.clone();
        // Quitting stops the walk; the index before is saved as ever.
        blocking(
            move || {
                engine.rebuild_index()?;
                Ok(match engine.status() {
                    Status::Ready { entries, .. } => entries,
                    _ => 0,
                })
            },
            |r| Message::Settings(settings::Msg::Page(settings::Page::Rebuilt(r))),
        )
    }

    /// Make the change journals larger that the page says fall short: Windows asks the person.
    fn lengthen_journals(&mut self) -> Task<Message> {
        self.settings.lengthening = Some(settings::Asking::Running);
        let (engine, shown) = (self.engine.clone(), self.settings.journals.clone());
        blocking(
            move || {
                let made = engine::admin::lengthen_journals(&shown);
                (made, engine.journal_reach())
            },
            |(made, now)| {
                Message::Settings(settings::Msg::Page(settings::Page::Lengthened(made, now)))
            },
        )
    }

    /// Raise the limit on watched folders to what the page said: the system asks the person.
    fn raise_watch_limit(&mut self) -> Task<Message> {
        let Some(room) = self.settings.watch_room.filter(|r| r.is_short()) else {
            return Task::none();
        };
        self.settings.raising = Some(settings::Asking::Running);
        let engine = self.engine.clone();
        blocking(
            move || {
                let made = engine::admin::raise_watch_limit(room.wanted);
                (made, engine.watch_room())
            },
            |(made, now)| Message::Settings(settings::Msg::Page(settings::Page::Raised(made, now))),
        )
    }

    /// Show copies of a file as one result, or not.
    pub(crate) fn merge_copies(&mut self, on: bool) -> Task<Message> {
        let same = std::mem::replace(&mut self.merge_copies, on) == on;
        if let Some(dir) = &self.store_dir {
            // Not saved only means the choice lasts until the app closes.
            keep_switch(dir, store::PREF_MERGE_COPIES, on);
        }
        if !same {
            return self.search();
        }
        Task::none()
    }

    /// Show the app's own use of the machine in the bottom bar, or not.
    pub(crate) fn set_show_usage(&mut self, on: bool) -> Task<Message> {
        self.show_usage = on;
        self.sampler.reset();
        // Read at once, so the bar does not wait a whole period to say anything.
        self.usage = None;
        let read = if on {
            self.sample_usage()
        } else {
            Task::none()
        };
        if let Some(dir) = &self.store_dir {
            keep_switch(dir, store::PREF_SHOW_USAGE, on);
        }
        read
    }

    /// Hold the index another way.
    pub(crate) fn set_memory(&mut self, m: engine::MemorySettings) -> Task<Message> {
        // Shown as chosen at once; nothing re-indexes.
        self.settings.memory = m;
        self.memory_writes += 1;
        let engine = self.engine.clone();
        in_turn(
            move || engine.set_memory_settings(m),
            |r| Message::Settings(settings::Msg::MemorySet(r)),
        )
    }

    /// What the engine answered to a memory choice.
    pub(crate) fn memory_set(&mut self, answer: Result<(), String>) -> Task<Message> {
        self.memory_writes -= 1;
        // The answer to an earlier choice says nothing of the one now shown.
        if self.memory_writes == 0 {
            self.settings.memory_problem = answer.err();
            self.settings.memory = self.engine.memory_settings();
            self.settings.in_use = Some(self.engine.storage());
        }
        Task::none()
    }

    /// Ask for a folder to keep the index in.
    #[cfg(not(target_os = "android"))]
    pub(crate) fn pick_index_folder(&mut self) -> Task<Message> {
        let at = self
            .settings
            .index_folder
            .as_ref()
            .and_then(|f| f.now.parent().map(Path::to_path_buf))
            .unwrap_or_default();
        blocking(
            move || system::pick_folder(&at, "Choose where to keep the index"),
            |picked| match picked {
                Some(f) => Message::Settings(settings::Msg::IndexFolder(Some(f))),
                None => Message::Noop,
            },
        )
    }

    /// Keep the index in this folder, or in the default one.
    pub(crate) fn set_index_folder(&mut self, folder: Option<PathBuf>) -> Task<Message> {
        // Looks at both drives, which may be asleep, and writes the choice.
        let engine = self.engine.clone();
        finishing(
            move || engine.set_index_folder(folder.as_deref()),
            |r| Message::Settings(settings::Msg::IndexFolderSet(r)),
        )
    }

    /// What the engine answered to that.
    pub(crate) fn index_folder_set(&mut self, answer: Result<(), String>) -> Task<Message> {
        let set = answer.is_ok();
        self.settings.index_folder_problem = answer.err();
        self.settings.index_folder = self.engine.index_folder();
        if set {
            // Where nothing is indexed, for want of room or of the folder, there is no
            // need to wait for the next start.
            let engine = self.engine.clone();
            let _ = std::thread::Builder::new()
                .name("dizzy-index".into())
                .spawn(move || engine.index_if_stopped());
        }
        Task::none()
    }

    /// Ask for a folder for place `at`.
    pub(crate) fn pick_folder(&mut self, at: PathBuf, index: bool) -> Task<Message> {
        let title = if index {
            "Choose folders to index"
        } else {
            "Choose folders to leave out"
        };
        blocking(
            move || system::pick_folders(&at, title),
            move |picked| {
                Message::Settings(settings::Msg::Edit(settings::Edit::Picked(index, picked)))
            },
        )
    }

    /// A change to the draft of what is indexed.
    pub(crate) fn edit_settings(&mut self, e: settings::Edit) -> Task<Message> {
        if matches!(e, settings::Edit::Apply) {
            // Not over what another window's Columns menu had indexed since.
            self.settings.rebase(self.engine.settings());
        }
        let entries = self.entries_now();
        let rules = self.settings.update(e, entries);
        rules.map_or_else(Task::none, |rules| self.send_settings(rules))
    }

    /// The entries in the index, 0 while they change.
    pub(crate) fn entries_now(&self) -> u64 {
        match self.status {
            Status::Ready { entries, .. } => entries,
            _ => 0,
        }
    }

    /// Give the engine new rules for the index. It saves them and re-indexes in the background;
    /// the bottom bar follows its status.
    pub(crate) fn send_settings(&self, rules: settings::Rules) -> Task<Message> {
        let engine = self.engine.clone();
        finishing(
            move || engine.set_settings(rules),
            |r| Message::Settings(settings::Msg::Applied(r)),
        )
    }

    /// What was pressed or answered on the Settings page.
    pub(crate) fn settings_said(&mut self, m: settings::Msg) -> Task<Message> {
        match m {
            settings::Msg::SubmitHotkey => {
                let words = std::mem::take(&mut self.settings.hotkey_field);
                if words.trim().is_empty() {
                    return Task::none();
                }
                return Task::done(Message::Shell(ForShell::SetHotkey(
                    desk::Shortcut::Search,
                    Some(words),
                )));
            }
            settings::Msg::MatchAccents(on) => return self.match_accents(on),
            settings::Msg::ShellJump(on) => return self.set_shell_jump(on),
            settings::Msg::OpenFolder(folder) => {
                return finishing(
                    move || open_own_folder(folder),
                    |r| Message::Settings(settings::Msg::Page(settings::Page::FolderOpened(r))),
                );
            }
            settings::Msg::Rebuild => return self.rebuild(),
            settings::Msg::CheckForUpdates => {
                self.settings_unsaid.0 = crate::updates::Check::Looking;
                return blocking(crate::updates::look, |()| {
                    Message::Settings(settings::Msg::UpdatesChecked)
                });
            }
            settings::Msg::UpdatesChecked => self.settings_unsaid = settings::unsaid(self),
            settings::Msg::Inside(e) => return self.edit_inside(e),
            settings::Msg::InsideOffered(folders) => self.inside_offered(folders),
            settings::Msg::InsideSaved(r) => self.inside_saved(r),
            settings::Msg::PickInside(of) => return self.pick_inside(of),
            settings::Msg::LengthenJournals => return self.lengthen_journals(),
            settings::Msg::RaiseWatchLimit => return self.raise_watch_limit(),
            // Not while an Apply is on its way: the reset's own would be refused.
            settings::Msg::Reset if self.settings.applying.is_some() => {}
            settings::Msg::Reset => {
                self.settings.confirm_reset = false;
                self.settings.was_reset = true;
                return self.reset_settings();
            }
            settings::Msg::StartAtLogin(on) => {
                self.start_at_login = Some(on);
                return in_turn(
                    move || (autostart::set(on).err(), autostart::state()),
                    |(trouble, state)| Message::StartsAtLogin(state, trouble),
                );
            }
            settings::Msg::AnswerSums(on) => return self.set_answer_sums(on),
            settings::Msg::RunCommands(on) => return self.set_run_commands(on),
            settings::Msg::FindPages(on) => return self.set_find_pages(on),
            settings::Msg::MergeCopies(on) => return self.merge_copies(on),
            settings::Msg::ShowUsage(on) => return self.set_show_usage(on),
            settings::Msg::Memory(m) => return self.set_memory(m),
            settings::Msg::MemorySet(answer) => return self.memory_set(answer),
            // Android has no such dialog; its index stays in the app's own folder.
            #[cfg(target_os = "android")]
            settings::Msg::PickIndexFolder => {}
            #[cfg(not(target_os = "android"))]
            settings::Msg::PickIndexFolder => return self.pick_index_folder(),
            settings::Msg::IndexFolder(folder) => return self.set_index_folder(folder),
            settings::Msg::IndexFolderSet(answer) => return self.index_folder_set(answer),
            settings::Msg::Page(p) => {
                return settings::scroll_to(self.settings.page(p));
            }
            settings::Msg::Pick(at, index) => return self.pick_folder(at, index),
            settings::Msg::ResetHotkeys => {
                let search = Some(desk::DEFAULT_HOTKEY.to_string());
                let set =
                    |which, words| Task::done(Message::Shell(ForShell::SetHotkey(which, words)));
                // First, as it may have the search's keys.
                let off = set(desk::Shortcut::Processes, None);
                let win_key = Task::done(Message::Shell(ForShell::SetWinKey(false)));
                return off
                    .chain(set(desk::Shortcut::Search, search))
                    .chain(win_key);
            }
            settings::Msg::Applied(answer) => {
                let follows = self.engine.follows_settings();
                self.status = self.engine.status();
                self.follow_walk();
                self.settings.applied(answer, &self.status, follows);
                self.settings.engine_problem = self.engine.settings_problem();
                // The places may be on other drives now.
                return self.read_reach();
            }
            settings::Msg::Edit(e) => return self.edit_settings(e),
        }
        Task::none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;

    /// While a shortcut is recorded, keys do not act; the combination becomes the shortcut.
    #[test]
    fn recording_a_shortcut_takes_the_next_combination() {
        let mut app = App::blank(Engine::new(Vec::new()));
        let _ = app.update(Message::OpenSettings);
        let _ = app.update(Message::RecordHotkey(Some(desk::Shortcut::Processes)));
        let _ = app.update(Message::Key(Press::F12));
        assert!(app.recording.is_some() && !app.tokens.dark);
        let _ = app.update(Message::HotkeyPressed("Ctrl+Shift+K".into()));
        assert!(app.recording.is_none());
        let _ = app.update(Message::RecordHotkey(Some(desk::Shortcut::Processes)));
        let _ = app.update(Message::Key(Press::Esc));
        assert!(
            app.recording.is_none() && app.settings_open,
            "Esc stops recording only"
        );
    }

    #[test]
    fn a_reset_puts_every_setting_back_and_keeps_the_folders() {
        use settings::Msg;
        let dir = testkit::TempDir::new();
        std::fs::create_dir_all(dir.join("root")).unwrap();
        let engine = Engine::saved(Vec::new(), dir.join("index"));
        let folder = engine::Place::index(dir.join("root"));
        engine
            .set_settings(settings::Rules {
                places: vec![folder.clone()],
                skip_hidden: !settings::Rules::default().skip_hidden,
                skip_names: vec!["*.reset".into()],
                ..Default::default()
            })
            .unwrap();
        let mut app = App::blank(engine.clone());
        app.store_dir = Some(dir.join("settings"));
        let _ = app.update(Message::OpenSettings);
        for m in [
            Message::SetTwoLayouts(true),
            Message::Settings(Msg::MatchAccents(true)),
            Message::Settings(Msg::MergeCopies(true)),
            Message::Settings(Msg::AnswerSums(false)),
            Message::Settings(Msg::RunCommands(false)),
            Message::Settings(Msg::FindPages(false)),
            Message::Settings(Msg::ShowUsage(true)),
            Message::Settings(Msg::Memory(engine::MemorySettings {
                limit: engine::MemoryLimit::Bytes(2 << 30),
                profile: engine::Profile::RowsOnDisk,
            })),
            // A change not applied: a reset does not apply it on the way.
            Message::Settings(Msg::Edit(settings::Edit::Picked(
                true,
                vec![dir.join("other")],
            ))),
        ] {
            let task = app.update(m);
            if app.memory_writes > 0 {
                run(&mut app, task);
            }
        }
        app.pane_width = Some(500.0);
        let mut table = app.table.clone();
        (table.row, table.full.header) = (44.0, false);
        app.change_table(table);

        let _ = app.update(Message::Settings(Msg::Page(settings::Page::ConfirmReset(
            true,
        ))));
        assert!(app.settings.confirm_reset);
        // Its rules would be refused while others are being applied, so nothing is reset.
        app.settings.applying = Some(settings::Applying {
            before: 0,
            previous: app.settings.current.clone(),
            rewalk: true,
            saved: true,
        });
        let _ = app.update(Message::Settings(Msg::Reset));
        assert!(!app.settings.was_reset && app.merge_copies);
        app.settings.applying = None;
        let task = app.update(Message::Settings(Msg::Reset));
        let up = run(&mut app, task);

        assert!(
            matches!(&up[..], [
                ForShell::ChooseTheme(None),
                ForShell::ChooseLook(look),
                ForShell::SetHotkey(desk::Shortcut::Processes, None),
                ForShell::SetHotkey(desk::Shortcut::Search, Some(k)),
                ForShell::SetWinKey(false),
            ] if *look == Look::default() && k == desk::DEFAULT_HOTKEY),
            "{up:?}"
        );
        assert!(!app.settings.confirm_reset && app.settings.was_reset);
        let defaults = settings::Rules {
            places: vec![folder],
            ..Default::default()
        };
        assert_eq!(engine.settings(), defaults);
        assert_eq!(app.settings.draft, defaults);
        assert_eq!(engine.memory_settings(), Default::default());
        assert!(!engine.match_accents() && !app.merge_copies && !app.show_usage);
        assert!(app.answer_sums && app.run_commands && app.find_pages);
        assert!(!app.keyboards.two_layouts && motion::wanted());
        assert_eq!(app.pane_width, None);
        assert_eq!(app.table, Table::default());
        assert_eq!(app.list.row, tokens::ROW);
        // On disk too, once the writes that quitting waits for are done.
        assert!(wait_for_running(Duration::from_secs(10)));
        let kept = std::fs::read_to_string(dir.join("settings/prefs.tsv")).unwrap();
        let off = format!("{}\toff", store::PREF_MERGE_COPIES);
        assert!(kept.lines().any(|l| l == off), "{kept}");
        let table = store::Prefs::load(Some(&dir.join("settings"))).table;
        assert_eq!(table, Table::default(), "{kept}");
        engine.shutdown();
    }

    #[test]
    fn a_rebuild_asked_for_in_settings_says_how_it_went() {
        use settings::{Msg, Rebuild};
        let dir = testkit::TempDir::new();
        std::fs::create_dir_all(dir.join("root")).unwrap();
        std::fs::write(dir.join("root/report.txt"), "x").unwrap();
        let engine = Engine::saved(vec![dir.join("root")], dir.join("index"));
        let mut app = App::blank(engine.clone());
        let _ = app.update(Message::OpenSettings);
        let task = app.update(Message::Settings(Msg::Rebuild));
        assert_eq!(app.settings.rebuild, Some(Rebuild::Running));
        run(&mut app, task);
        assert!(
            matches!(app.settings.rebuild, Some(Rebuild::Failed(_))),
            "nothing indexed yet"
        );
        engine.index_now();
        let task = app.update(Message::Settings(Msg::Rebuild));
        run(&mut app, task);
        let entries = match engine.status() {
            Status::Ready { entries, .. } => entries,
            s => panic!("{s:?}"),
        };
        assert_eq!(app.settings.rebuild, Some(Rebuild::Done(entries)));
        engine.shutdown();
    }

    /// Where there are journals to make larger, what came of it shows, and an answer that comes
    /// after Settings was opened again is not lost.
    #[test]
    fn larger_journals_asked_for_in_settings_say_how_it_went() {
        use settings::{Asking, Msg};
        let mut app = App::blank(Engine::new(Vec::new()));
        let _ = app.update(Message::OpenSettings);
        let short = engine::JournalReach {
            drive: "C:".into(),
            volume: [0; 16],
            size: 32 << 20,
            per_day: None,
            wanted: 512 << 20,
        };
        let page = |p| Message::Settings(Msg::Page(p));
        let _ = app.update(page(settings::Page::Journals(vec![short.clone()])));
        let task = app.update(Message::Settings(Msg::LengthenJournals));
        assert_eq!(app.settings.lengthening, Some(Asking::Running));
        let _ = app.update(Message::OpenSettings);
        assert_eq!(app.settings.lengthening, Some(Asking::Running));
        // A test may not ask Windows, and nothing else has such journals.
        run(&mut app, task);
        assert!(matches!(app.settings.lengthening, Some(Asking::Failed(_))));
        let no = Err(engine::admin::NotDone::Declined);
        let _ = app.update(page(settings::Page::Lengthened(no, vec![short.clone()])));
        assert_eq!(app.settings.lengthening, Some(Asking::Declined));
        // It was said: not again the next time.
        let _ = app.update(Message::OpenSettings);
        assert_eq!(app.settings.lengthening, None);
        let long = engine::JournalReach {
            size: short.wanted,
            ..short
        };
        let _ = app.update(page(settings::Page::Lengthened(Ok(()), vec![long.clone()])));
        assert_eq!(app.settings.lengthening, None);
        assert_eq!(app.settings.journals, [long]);
    }

    /// The same of a higher limit on watched folders, which is offered only where folders go
    /// without a watch.
    #[test]
    fn a_higher_watch_limit_asked_for_in_settings_says_how_it_went() {
        use settings::{Asking, Msg};
        let mut app = App::blank(Engine::new(Vec::new()));
        let _ = app.update(Message::OpenSettings);
        let _ = app.update(Message::Settings(Msg::RaiseWatchLimit));
        assert_eq!(app.settings.raising, None);
        let short = engine::WatchRoom {
            limit: 134_000,
            watched: 67_000,
            polled: 120_000,
            wanted: 524_288,
            share: 0.5,
        };
        let page = |p| Message::Settings(Msg::Page(p));
        let _ = app.update(page(settings::Page::WatchRoom(Some(short))));
        let task = app.update(Message::Settings(Msg::RaiseWatchLimit));
        let _ = app.update(Message::OpenSettings);
        assert_eq!(app.settings.raising, Some(Asking::Running));
        // A test may not ask the person.
        run(&mut app, task);
        assert!(matches!(app.settings.raising, Some(Asking::Failed(_))));
        let no = Err(engine::admin::NotDone::Declined);
        let _ = app.update(page(settings::Page::Raised(no, Some(short))));
        assert_eq!(app.settings.raising, Some(Asking::Declined));
        let enough = engine::WatchRoom {
            limit: short.wanted,
            polled: 0,
            ..short
        };
        let _ = app.update(page(settings::Page::Raised(Ok(()), Some(enough))));
        assert_eq!(app.settings.raising, Some(Asking::Done));
        assert_eq!(app.settings.watch_room, Some(enough));
        let _ = app.update(Message::OpenSettings);
        assert_eq!(app.settings.raising, None);
    }

    #[test]
    fn a_folder_for_the_index_is_kept_for_the_next_start_and_told() {
        let dir = testkit::TempDir::new();
        std::fs::create_dir_all(dir.join("root")).unwrap();
        std::fs::create_dir_all(dir.join("big")).unwrap();
        let engine = Engine::saved(vec![dir.join("root")], dir.join("index"));
        engine.index_now();
        let mut app = App::blank(engine.clone());
        let _ = app.update(Message::OpenSettings);
        let shown = |app: &App| app.settings.index_folder.clone().unwrap();
        assert_eq!(
            (shown(&app).now, shown(&app).next),
            (dir.join("index"), None)
        );

        let answer = engine.set_index_folder(Some(&dir.join("big")));
        let _ = app.update(Message::Settings(settings::Msg::IndexFolderSet(answer)));
        let next = shown(&app).next.expect("waits for the next start");
        assert!(next.starts_with(dir.join("big")));
        assert_eq!(app.settings.index_folder_problem, None);
        assert_eq!(app.settings.changes(), 0, "not part of the indexing draft");

        let answer = engine.set_index_folder(Some(Path::new("relative")));
        let _ = app.update(Message::Settings(settings::Msg::IndexFolderSet(answer)));
        assert!(app.settings.index_folder_problem.is_some());
        assert_eq!(shown(&app).next, Some(next), "the choice before stays");
        engine.shutdown();
    }

    #[test]
    fn memory_choices_go_to_the_engine_at_once_and_readouts_follow_the_index() {
        let dir = testkit::TempDir::new();
        std::fs::create_dir_all(dir.join("root")).unwrap();
        std::fs::write(dir.join("root/report.txt"), "x").unwrap();
        let engine = Engine::saved(vec![dir.join("root")], dir.join("index"));
        engine.index_now();
        let mut app = App::blank(engine.clone());
        let task = app.update(Message::OpenSettings);
        // What takes the disk (a drive may not answer) is read after the page opened.
        assert_eq!(app.settings.index_disk, None);
        assert_eq!(app.settings.shares, None);
        run(&mut app, task);
        assert!(app.settings.shares.is_some());
        assert_eq!(app.settings.memory, engine::MemorySettings::default());
        let m = app.settings.index_memory.expect("an index is installed");
        // The same count `perf memory` reads; a warm-up thread may still be adding to it.
        assert!(m.total() > 0 && m.entries > 0);
        assert!(app.settings.index_disk.flatten().is_some_and(|b| b > 0));
        assert!(
            settings::memory_words(Some(&m)).ends_with("MB")
                || settings::memory_words(Some(&m)).ends_with(')')
        );
        assert_eq!(settings::memory_words(None), "Nothing indexed yet");

        let chosen = engine::MemorySettings {
            limit: engine::MemoryLimit::Bytes(2 << 30),
            profile: engine::Profile::RowsOnDisk,
        };
        let first = engine::MemorySettings {
            profile: engine::Profile::Packed,
            ..chosen
        };
        let one = app.update(Message::Settings(settings::Msg::Memory(first)));
        let two = app.update(Message::Settings(settings::Msg::Memory(chosen)));
        assert_eq!(app.settings.memory, chosen, "shown before the disk answers");
        run(&mut app, one);
        assert_eq!(app.settings.memory, chosen, "the first one's answer is old");
        run(&mut app, two);
        assert_eq!(engine.memory_settings(), chosen);
        assert_eq!(app.settings.memory, chosen);
        assert_eq!(app.settings.changes(), 0, "not part of the indexing draft");
        assert_eq!(
            engine::MemorySettings::load(&engine::memory_settings_path(&dir.join("index")))
                .unwrap(),
            chosen
        );

        let small = engine::MemorySettings {
            limit: engine::MemoryLimit::Bytes(1 << 20),
            ..chosen
        };
        let task = app.update(Message::Settings(settings::Msg::Memory(small)));
        run(&mut app, task);
        assert!(app.settings.memory_problem.is_some());
        assert_eq!(
            app.settings.memory, chosen,
            "the screen shows what the engine kept"
        );
        engine.shutdown();
    }

    #[test]
    fn settings_over_the_results_leave_them_until_it_closes() {
        let mut app = app();
        let _ = app.update(Message::QueryChanged("r".into()));
        let _ = app.update(Message::OpenSettings);
        let _ = app.update(Message::EngineChanged);
        let seq = app.seq;
        let _ = app.update(Message::EngineChanged);
        let _ = app.catch_up();
        assert_eq!(app.seq, seq);
        let _ = app.update(Message::CloseSettings);
        let _ = app.catch_up();
        assert!(app.seq > seq);
    }

    #[test]
    fn settings_open_with_ctrl_comma_and_esc_goes_back_without_touching_the_list() {
        let mut app = app();
        let _ = app.update(page(&app, 0, rows(3), false));
        let _ = app.update(Message::Key(Press::CtrlComma));
        assert!(app.settings_open);
        let _ = app.update(Message::Key(Press::Down));
        assert_eq!(app.list.selected, 0, "arrows do not move the hidden list");
        let _ = app.update(Message::Key(Press::Esc));
        assert!(!app.settings_open);
    }

    #[test]
    fn settings_asked_for_in_the_summon_window_are_the_full_window_s() {
        let mut app = app();
        app.summon = true;
        let _ = app.update(Message::Key(Press::CtrlK));
        let entries = app.shown_entries();
        assert!(entries.iter().any(|e| e.name == "Open settings"));
        for m in [
            Message::Key(Press::CtrlComma),
            Message::OpenSettings,
            Message::OpenSettingsAt(settings::Section::Inside),
        ] {
            let asked = messages(app.update(m));
            assert!(
                matches!(&asked[..], [Message::Shell(ForShell::InFull(m))]
                    if matches!(**m, Message::OpenSettings | Message::OpenSettingsAt(_))),
                "{asked:?}"
            );
            assert!(!app.settings_open);
        }
    }

    #[test]
    fn applying_to_an_engine_that_does_not_follow_changes_ends_at_once() {
        let mut app = app();
        app.engine.set_status(Status::ReadOnly(
            "another process owns the saved index".into(),
        ));
        let _ = app.update(Message::OpenSettings);
        app.settings.engine_problem = Some(engine::SettingsProblem::Unreadable(
            "the settings in x cannot be read".into(),
        ));
        let _ = app.update(Message::Settings(settings::Msg::Edit(
            settings::Edit::SkipHidden(true),
        )));
        let _ = app.update(Message::Settings(settings::Msg::Edit(
            settings::Edit::Apply,
        )));
        assert!(app.settings.applying.is_some());
        // The engine saved them (it has no file here) and walks nothing.
        let answer = app.engine.set_settings(app.settings.current.clone());
        let _ = app.update(Message::Settings(settings::Msg::Applied(answer)));
        assert!(app.settings.applying.is_none());
        assert_eq!(
            app.settings.done.as_deref(),
            Some(settings::SAVED_FOR_LATER)
        );
        assert_eq!(app.settings.engine_problem, None, "the file was replaced");
        assert!(app.engine.settings().skip_hidden);
    }

    #[test]
    fn a_typed_hotkey_goes_to_the_shell_and_the_field_empties() {
        let mut app = app();
        let _ = app.update(Message::Settings(settings::Msg::Edit(
            settings::Edit::HotkeyField("Alt+K".into()),
        )));
        let _ = app.update(Message::Settings(settings::Msg::SubmitHotkey));
        assert!(app.settings.hotkey_field.is_empty());
    }
}
