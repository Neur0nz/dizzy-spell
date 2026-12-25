//! The columns that the index does not keep yet: what the Columns menu says about them, and
//! asking for one there.
//!
//! One asked for is ticked in the table at once, and shows once the index has what it needs:
//! the wish is the tick. So it is kept with the table for the next start, every window has it,
//! and a pass that fails leaves it for the one that does not.

use super::menus::{FOLD_KEY, PAGE_KEY};
use crate::*;
use appcore::settings::{Attr, AttrsExt};
use engine::{AttrSet, SettingsProblem};

/// Where a column that the index does not keep yet stands.
enum Stands {
    /// Nobody asked for it, or, for this reason, the engine did not take it.
    Off(Option<String>),
    /// The index will have it, this far on or this late.
    Coming(String),
    /// The index could not be built with it.
    Failed,
}

impl App {
    /// The columns that the index does not keep and this platform can index.
    fn lacked(&self) -> impl Iterator<Item = (Column, Attr)> {
        let kept = self.kept;
        let lacked = move |c: &Column| !kept.contains(c.facts().sort.needs());
        let columns = Column::ALL.into_iter().filter(lacked);
        let known = columns.filter_map(|c| Some((c, Attr::of(c)?)));
        known.filter(|(_, a)| a.indexed_here())
    }

    /// How far the walk under way is, in percent if it can tell, when it brings `attrs`.
    fn bringing(&self, attrs: AttrSet) -> Option<Option<u64>> {
        let (Status::Indexing { entries } | Status::CatchingUp { entries }) = self.status else {
            return None;
        };
        let brings = self.engine.walk_attrs()?.contains(attrs);
        brings.then(|| pace::percent(entries, self.engine.walk_expected()))
    }

    fn stands(&self, column: Column, attr: Attr) -> Stands {
        let mine = &self.settings;
        let sent = mine.saving() && mine.current.attributes.get(attr);
        if !sent && !self.engine.settings().attributes.get(attr) {
            return Stands::Off(mine.refused_for(attr).map(String::from));
        }
        let needs = column.facts().sort.needs();
        if let Some(percent) = self.bringing(needs) {
            return Stands::Coming(pace::indexing(percent));
        }
        let problem = self.engine.settings_problem();
        if !sent && matches!(problem, Some(SettingsProblem::NotApplied(_))) {
            return Stands::Failed;
        }
        let when = match self.status {
            Status::Indexing { .. } | Status::CatchingUp { .. } => "After this pass",
            // The results are of a search from before, which reads files still.
            Status::Ready { .. } if self.engine.attrs().contains(needs) => "At the next search",
            // Its pass is about to begin.
            Status::Ready { .. } => "Indexing",
            // Not following changes now: when it next does, or at the next start.
            _ => "At the next pass",
        };
        Stands::Coming(when.into())
    }

    /// The line of the Columns menu that opens their page, if there are any, and how far a pass
    /// that brings one is.
    pub(crate) fn lacked_entry(&self) -> Option<Entry> {
        let name = match self.lacked().count() {
            0 => return None,
            1 => "1 more needs indexing".into(),
            n => format!("{n} more need indexing"),
        };
        let coming = |(c, _): (Column, Attr)| self.bringing(c.facts().sort.needs()).flatten();
        let percent = self.lacked().find_map(coming);
        let page = Message::MenuPage(Page::Index(None));
        let e = Entry::new(Group::Columns, name, page).keys(PAGE_KEY);
        let e = e.with(Glyph::More);
        Some(e.note(percent.map(|p| format!("{p}%")).unwrap_or_default()))
    }

    /// Their page: each with what it costs, or how far it is. Under the one that is `unfolded`,
    /// what it is for and the line that asks for it.
    pub(crate) fn lacked_entries(&self, unfolded: Option<Column>) -> Vec<Entry> {
        let mut v = Vec::new();
        for (column, attr) in self.lacked() {
            let line = |msg| Entry::new(Group::NeedIndex, column.facts().title, msg);
            let (note, trouble) = match self.stands(column, attr) {
                Stands::Coming(when) => {
                    v.push(line(Message::Noop).note(when).off(true));
                    continue;
                }
                Stands::Off(why) => (attr.cost(""), why),
                Stands::Failed => ("Not indexed".into(), Some(NOT_BUILT.into())),
            };
            let open = unfolded == Some(column);
            let to = (!open).then_some(column);
            let line = line(Message::MenuPage(Page::Index(to)));
            // The keys: to unfold it, and to what is under it then.
            let keys = if open { FOLD_KEY } else { PAGE_KEY };
            v.push(line.note(note).open(open).keys(keys));
            if open {
                let (name, about) = match trouble {
                    Some(why) => ("Try again", why),
                    None => ("Index it and show", attr.ask()),
                };
                let ask = Entry::new(Group::NeedIndex, name, Message::IndexColumn(column));
                // One at a time: the answer to the one before comes in a moment.
                v.push(ask.about(about).off(self.settings.saving()));
            }
        }
        v
    }

    /// Have the index keep what `column` shows, as Settings would, and show the column once it
    /// does.
    pub(crate) fn index_column(&mut self, column: Column) -> Task<Message> {
        let Some(attr) = Attr::of(column) else {
            return Task::none();
        };
        let (now, problem) = (self.engine.settings(), self.engine.settings_problem());
        let entries = self.entries_now();
        let Some(rules) = self.settings.index(attr, now, problem.as_ref(), entries) else {
            return Task::none();
        };
        let show = self.change(Change::Show(column));
        // The line that asked goes.
        self.highlight_column(column);
        Task::batch([show, self.send_settings(rules)])
    }

    /// The index the results come from keeps `kept`. The Columns menu, if it is open, follows:
    /// a column that came is last of its columns, so that those over it stay where they are, and
    /// the highlight stays on its line.
    pub(crate) fn set_kept(&mut self, kept: AttrSet) {
        if self.kept == kept {
            return;
        }
        let open = self.menu.as_ref();
        let open = open.filter(|m| m.kind == MenuKind::Columns).map(|m| m.at);
        let on = open.and_then(|at| self.shown_entries().into_iter().nth(at));
        self.kept = kept;
        self.owes_frame = true;
        let (now, lacks) = (self.menu_columns(), self.lacked().next().is_some());
        let Some(m) = self.menu.as_mut().filter(|_| open.is_some()) else {
            return;
        };
        m.columns.retain(|c| now.contains(c));
        let came: Vec<Column> = now.into_iter().filter(|c| !m.columns.contains(c)).collect();
        m.columns.extend(came);
        let gone = match m.page {
            Some(Page::Index(_)) => !lacks,
            Some(Page::Title(c)) => !m.columns.contains(&c),
            _ => false,
        };
        if gone {
            (m.page, m.at) = (None, m.columns.len() - 1);
        }
        let entries = self.shown_entries();
        let same = on.and_then(|e| entries.iter().position(|o| o.name == e.name));
        if let Some(m) = &mut self.menu {
            // Where the line went, on the one in its place: on "4 more need indexing", that is
            // the column that came.
            m.at = same.unwrap_or(m.at.min(entries.len().saturating_sub(1)));
        }
    }
}

/// Said under a column that the index could not be built with. The engine's own words name what
/// stood in the way, at more length than a menu has room for.
const NOT_BUILT: &str =
    "The index could not be built with it, and stays as it was. Settings says why.";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::run;
    use crate::view::testing::table_window;
    use engine::{IndexSettings, Place, SortBy};

    /// How many columns this platform indexes only when asked to.
    const MORE: usize = if engine::Attributes::OWNER_INDEXED {
        4
    } else {
        3
    };

    fn cells(app: &App) -> Vec<Column> {
        app.table_now().cells.iter().map(|c| c.column).collect()
    }

    /// The open menu's lines: "[x] " or "[ ] " before one that is ticked or not, "› " before the
    /// highlighted one, and its note after it.
    fn listed(app: &App) -> Vec<String> {
        let at = app.menu.as_ref().expect("a menu is open").at;
        let entries = app.shown_entries().into_iter().enumerate();
        let line = |(i, e): (usize, Entry)| {
            let lit = if i == at { "› " } else { "" };
            let tick = e.tick.map_or("", |on| if on { "[x] " } else { "[ ] " });
            let note = if e.note.is_empty() { "" } else { " | " };
            let off = if e.off { " (off)" } else { "" };
            format!("{lit}{tick}{}{note}{}{off}", e.name, e.note)
        };
        entries.map(line).collect()
    }

    /// Choose the line called `name`, and answer what that asks for.
    fn choose(app: &mut App, name: &str) {
        let entries = app.shown_entries();
        let at = entries.iter().position(|e| e.name == name);
        let at = at.unwrap_or_else(|| panic!("no {name:?} in {:?}", listed(app)));
        let task = app.update(Message::MenuRun(at));
        run(app, task);
    }

    fn open_page(app: &mut App) {
        app.menu = None;
        let _ = app.update(Message::OpenMenu(MenuKind::Columns));
        let _ = app.update(Message::MenuPage(Page::Index(None)));
    }

    fn keep(app: &mut App, columns: &[Column]) {
        let needs = columns.iter().map(|c| c.facts().sort.needs());
        app.set_kept(needs.fold(AttrSet::EMPTY, AttrSet::union));
    }

    /// A window over `n` files in `folders` of `dir`, which an engine follows, on a search that
    /// finds them all.
    fn window(dir: &Path, folders: &[&str], n: usize) -> App {
        let store = dir.join("store");
        let mut rules = IndexSettings::default();
        for folder in folders {
            let folder = dir.join(folder);
            std::fs::create_dir_all(&folder).unwrap();
            for i in 0..n {
                std::fs::write(folder.join(format!("notes-{i}.txt")), "x").unwrap();
            }
            rules.places.push(Place::index(folder));
        }
        rules.save(&engine::settings_path(&store)).unwrap();
        let given = folders.iter().map(|folder| dir.join(folder));
        started(Engine::saved(given.collect(), store.clone()), &store)
    }

    fn started(engine: Engine, store: &Path) -> App {
        engine.index_now();
        let mut app = App::blank(engine);
        (app.width, app.height) = (1600.0, 900.0);
        app.preview = Some(false);
        app.store_dir = Some(store.to_path_buf());
        app.set_table(store::Prefs::load(Some(store)).table);
        app.line.text = "notes".into();
        let task = app.search();
        run(&mut app, task);
        app
    }

    /// Tell the window of the engine's changes until `done`.
    fn follow(app: &mut App, what: &str, done: impl Fn(&App) -> bool) {
        let until = Instant::now() + Duration::from_secs(30);
        loop {
            let task = app.update(Message::EngineChanged);
            run(app, task);
            if done(app) {
                return;
            }
            assert!(Instant::now() < until, "{what}: {:?}", app.status);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn the_columns_menu_counts_what_the_index_does_not_keep() {
        let all = [
            Column::Created,
            Column::Opened,
            Column::Owner,
            Column::Marks,
        ];
        let mut app = table_window(Table::default(), 1200.0);
        let line = |app: &mut App| {
            app.menu = None;
            let _ = app.update(Message::OpenMenu(MenuKind::Columns));
            let mut lines = listed(app);
            // After the columns and before the rest.
            assert_eq!(lines[lines.len() - 3], "Row height | 28 px");
            let line = lines.remove(lines.len() - 4);
            line.contains("indexing").then_some(line)
        };
        assert_eq!(line(&mut app), None);
        keep(&mut app, &all[..3]);
        assert_eq!(line(&mut app).as_deref(), Some("1 more needs indexing"));
        keep(&mut app, &[]);
        let more = format!("{MORE} more need indexing");
        assert_eq!(line(&mut app), Some(more));
        assert_eq!(app.shown_entries().len(), 6 + 1 + 3);
    }

    #[test]
    fn each_says_what_it_costs_and_one_at_a_time_unfolds_to_what_it_is_for() {
        let mut app = table_window(Table::default(), 1200.0);
        keep(&mut app, &[Column::Owner]);
        let _ = app.update(Message::OpenMenu(MenuKind::Columns));
        // The keys go there and back as on the other pages.
        let press = |app: &mut App, keys: &[Press]| {
            for &key in keys {
                let _ = app.update(Message::Key(key));
            }
        };
        press(&mut app, &[Press::Down; 7]);
        press(&mut app, &[Press::Right]);
        let folded = [
            "‹ Columns",
            "› Created | 8 MB per million",
            "Last opened | 8 MB per million",
            "Marks | 1 MB per million",
        ];
        assert_eq!(listed(&app), folded);
        press(&mut app, &[Press::Down, Press::Right]);
        let opened = [
            "‹ Columns",
            "Created | 8 MB per million",
            "› Last opened | 8 MB per million",
            "Index it and show",
            "Marks | 1 MB per million",
        ];
        assert_eq!(listed(&app), opened);
        let entries = app.shown_entries();
        assert_eq!(entries[3].about, Attr::Accessed.ask());
        let open: Vec<_> = entries.iter().map(|e| e.open).collect();
        let (no, yes) = (Some(false), Some(true));
        assert_eq!(open, [None, no, yes, None, no]);
        // There is no more of it to open.
        press(&mut app, &[Press::Right]);
        assert_eq!(listed(&app), opened);
        // Another takes its place, and the highlight is on that, wherever it went.
        press(&mut app, &[Press::Down, Press::Down, Press::Enter]);
        let other = [folded[0], &folded[1][4..], folded[2]];
        let marks = ["› Marks | 1 MB per million", "Index it and show"];
        assert_eq!(listed(&app), [&other[..], &marks].concat());
        press(&mut app, &[Press::Enter]);
        assert_eq!(listed(&app), [&other[..], &marks[..1]].concat());
        // Back on the line that led there, and the next one's page still leads back to its own.
        for key in [Press::Left, Press::Esc] {
            press(&mut app, &[key]);
            assert!(listed(&app).contains(&"› 3 more need indexing".into()));
            press(&mut app, &[Press::Down, Press::Right, key]);
            assert!(listed(&app).contains(&"› Row height | 28 px".into()));
            press(&mut app, &[Press::Up, Press::Right]);
        }
    }

    /// From the choice to the column: with a real index, and through a restart in the middle.
    #[test]
    fn a_column_shows_by_itself_once_the_index_keeps_it() {
        let dir = testkit::TempDir::new();
        let mut app = window(&dir, &["files"], 20);
        open_page(&mut app);
        choose(&mut app, "Created");
        let before = cells(&app);
        choose(&mut app, "Index it and show");
        // Settings has it too, as if it had been turned on there, with nothing left to apply.
        assert!(app.engine.settings().attributes.created);
        assert_eq!(app.settings.changes(), 0);
        assert!(app.menu.is_some(), "the page says how far it is");
        follow(&mut app, "a column", |app| cells(app) != before);
        let after = [&before[..], &[Column::Created]].concat();
        assert_eq!(cells(&app), after);
        let made = app.list.selected_item().unwrap().row.created;
        assert!(made.is_some_and(|t| t > 0), "{made:?}");
        // The page has the others, and the menu the column, ticked.
        assert_eq!(listed(&app).len(), 1 + MORE - 1);
        let _ = app.update(Message::MenuBack);
        assert!(listed(&app).contains(&"[x] Created".into()));
        assert!(wait_for_running(Duration::from_secs(10)));
        app.engine.shutdown();
        drop(app);

        // The app closes before the pass is done: the next start has the attribute on, for its
        // own pass, and the column ticked.
        let store = dir.join("store");
        let mut rules = IndexSettings::load(&engine::settings_path(&store)).unwrap();
        assert!(rules.attributes.created);
        rules.attributes.flags = true;
        rules.save(&engine::settings_path(&store)).unwrap();
        let mut table = store::Prefs::load(Some(&store)).table;
        assert_eq!(table.columns, after);
        table.columns.push(Column::Marks);
        for (key, value) in table.format() {
            keep_pref(&store, key, &value);
        }
        assert!(wait_for_running(Duration::from_secs(10)));
        let engine = Engine::saved(vec![dir.join("files")], store.clone());
        let mut app = started(engine, &store);
        let marks = [&after[..], &[Column::Marks]].concat();
        follow(&mut app, "the column asked for", |app| cells(app) == marks);
        app.engine.shutdown();
    }

    #[test]
    fn two_asked_for_at_once_both_come() {
        let dir = testkit::TempDir::new();
        let mut app = window(&dir, &["files"], 20);
        open_page(&mut app);
        for name in ["Marks", "Created"] {
            choose(&mut app, name);
            choose(&mut app, "Index it and show");
        }
        let on = app.engine.settings().attributes;
        assert!(on.flags && on.created && !on.owner);
        let both = |app: &App| {
            let shown = cells(app);
            shown.contains(&Column::Marks) && shown.contains(&Column::Created)
        };
        follow(&mut app, "both columns", both);
        // In the order they were asked for.
        assert_eq!(cells(&app)[4..], [Column::Marks, Column::Created]);
        app.engine.shutdown();
    }

    #[test]
    fn while_a_pass_runs_the_page_says_how_far_it_is() {
        let dir = testkit::TempDir::new();
        let mut app = window(&dir, &["files"], 20);
        open_page(&mut app);
        choose(&mut app, "Created");
        choose(&mut app, "Index it and show");
        let kept = Column::Created.facts().sort.needs();
        follow(&mut app, "the pass", |app| app.kept.contains(kept));
        // As it was in the middle of that pass, which such an index ends at once.
        keep(&mut app, &[]);
        open_page(&mut app);
        let expected = app.engine.walk_expected().unwrap();
        assert!(expected >= 20, "{expected}");
        app.status = Status::CatchingUp {
            entries: expected / 2,
        };
        let p = pace::percent(expected / 2, Some(expected)).unwrap();
        let at = format!("› Created | Indexing, {p}% (off)");
        assert_eq!(listed(&app)[1], at);
        assert_eq!(listed(&app)[2], "Last opened | 8 MB per million");
        // It does not unfold.
        let _ = app.update(Message::MenuRun(1));
        assert_eq!(listed(&app)[1], at);
        let _ = app.update(Message::MenuBack);
        let more = format!("› {MORE} more need indexing | {p}%");
        assert!(listed(&app).contains(&more), "{:?}", listed(&app));
        // Turned on in the meantime, which that pass does not know. (Stopped, the engine begins
        // none for it.)
        app.engine.shutdown();
        let mut rules = app.engine.settings();
        rules.attributes.flags = true;
        app.engine.set_settings(rules).unwrap();
        open_page(&mut app);
        let marks = listed(&app).pop().unwrap();
        assert_eq!(marks, "Marks | After this pass (off)");
    }

    /// The highlight stays with its line as the lines change under it.
    #[test]
    fn a_column_that_comes_or_goes_moves_no_line_over_it() {
        let mut app = table_window(Table::default(), 1200.0);
        keep(&mut app, &[Column::Owner]);
        let _ = app.update(Message::OpenMenu(MenuKind::Columns));
        let _ = app.update(Message::Key(Press::Down));
        let before = listed(&app);
        assert_eq!(before[1], "› [x] Folder");
        keep(&mut app, &[Column::Owner, Column::Created]);
        assert_eq!(listed(&app)[..7], before[..7]);
        assert_eq!(listed(&app)[7..9], ["[ ] Created", "2 more need indexing"]);
        // On the line that counts them, the highlight goes to the column that came.
        let _ = app.update(Message::MenuPage(Page::Index(None)));
        let _ = app.update(Message::MenuBack);
        assert_eq!(listed(&app)[8], "› 2 more need indexing");
        keep(&mut app, &[Column::Owner, Column::Created, Column::Marks]);
        assert_eq!(
            listed(&app)[8..10],
            ["› [ ] Marks", "1 more needs indexing"]
        );
        // The page goes with its last line.
        let _ = app.update(Message::MenuPage(Page::Index(None)));
        assert_eq!(listed(&app)[1], "› Last opened | 8 MB per million");
        let all = [
            Column::Owner,
            Column::Created,
            Column::Marks,
            Column::Opened,
        ];
        keep(&mut app, &all);
        assert_eq!(listed(&app)[9], "› [ ] Last opened");
        // So does a column's own page, when its attribute is turned off.
        let _ = app.update(Message::MenuPage(Page::Title(Column::Created)));
        keep(&mut app, &[Column::Owner, Column::Marks, Column::Opened]);
        assert_eq!(app.menu.as_ref().unwrap().page, None);
        assert!(listed(&app).contains(&"1 more needs indexing".into()));
    }

    /// (Windows may not rename a folder that is watched.)
    #[test]
    #[cfg(unix)]
    fn a_pass_that_fails_says_so_and_can_be_asked_for_again() {
        let dir = testkit::TempDir::new();
        let mut app = window(&dir, &["files", "share"], 5);
        // Out of reach, as a drive that is unplugged.
        std::fs::rename(dir.join("share"), dir.join("away")).unwrap();
        open_page(&mut app);
        choose(&mut app, "Created");
        let before = cells(&app);
        choose(&mut app, "Index it and show");
        let failed = |app: &App| listed(app)[1] == "› Created | Not indexed";
        follow(&mut app, "the pass to fail", failed);
        assert_eq!(listed(&app)[2], "Try again");
        assert_eq!(app.shown_entries()[2].about, NOT_BUILT);
        assert_eq!(cells(&app), before);
        // Back in reach.
        std::fs::rename(dir.join("away"), dir.join("share")).unwrap();
        choose(&mut app, "Try again");
        let shows = |app: &App| cells(app).contains(&Column::Created);
        follow(&mut app, "the column", shows);
        app.engine.shutdown();
    }

    #[test]
    fn settings_the_engine_does_not_take_change_nothing_and_say_why() {
        // With no folder to index, as when the window started on folders it was given.
        let mut app = table_window(Table::default(), 1200.0);
        app.engine.set_settings(IndexSettings::default()).unwrap();
        keep(&mut app, &[]);
        open_page(&mut app);
        choose(&mut app, "Marks");
        choose(&mut app, "Index it and show");
        let e = app.shown_entries().pop().unwrap();
        assert_eq!(e.name, "Try again");
        assert!(e.about.starts_with("Index at least one folder"), "{e:?}");
        assert_eq!(app.table, Table::default());

        // They cannot be saved.
        let dir = testkit::TempDir::new();
        let mut app = window(&dir, &["files"], 2);
        let file = engine::settings_path(&dir.join("store"));
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir_all(file.join("in the way")).unwrap();
        open_page(&mut app);
        choose(&mut app, "Created");
        choose(&mut app, "Index it and show");
        assert!(!app.engine.settings().attributes.created);
        let e = app.shown_entries().remove(2);
        assert_eq!(e.name, "Try again");
        assert!(e.about.contains("cannot be saved"), "{e:?}");
        app.engine.shutdown();
    }

    #[test]
    fn turned_off_in_settings_the_column_goes_and_so_does_a_sort_by_it() {
        let dir = testkit::TempDir::new();
        let mut app = window(&dir, &["files"], 5);
        let shows = |app: &App| cells(app).contains(&Column::Created);
        open_page(&mut app);
        choose(&mut app, "Created");
        choose(&mut app, "Index it and show");
        follow(&mut app, "the column", shows);
        let task = app.update(Message::SortBy(Column::Created));
        run(&mut app, task);
        assert_eq!(app.order.sort().by, SortBy::Created);

        use settings::{Edit, Msg};
        let turn = |app: &mut App, on| {
            for e in [Edit::Attr(Attr::Created, on), Edit::Apply] {
                let task = app.update(Message::Settings(Msg::Edit(e)));
                run(app, task);
            }
        };
        turn(&mut app, false);
        follow(&mut app, "the column to go", |app| !shows(app));
        assert_eq!(app.order, Order::NEWEST);
        assert_eq!(app.list.row_count(), 5);
        open_page(&mut app);
        assert_eq!(listed(&app)[1], "› Created | 8 MB per million");
        // Turned on again there, it is still ticked.
        turn(&mut app, true);
        follow(&mut app, "the column again", shows);
        app.engine.shutdown();
    }

    /// A change on the Settings page that waits for Apply stays one, and does not take back what
    /// the summon window's menu asked for.
    #[test]
    fn a_draft_in_settings_and_the_menu_of_another_window_do_not_undo_each_other() {
        use settings::{Edit, Msg};
        let dir = testkit::TempDir::new();
        let mut full = window(&dir, &["files"], 2);
        let edit = |app: &mut App, e| {
            let task = app.update(Message::Settings(Msg::Edit(e)));
            run(app, task);
        };
        edit(&mut full, Edit::ShareRescan(5));
        let mut summon = App::blank(full.engine.clone());
        (summon.summon, summon.width, summon.height) = (true, 720.0, 460.0);
        let _ = summon.update(Message::OpenMenu(MenuKind::Columns));
        let _ = summon.update(Message::MenuPage(Page::Index(None)));
        choose(&mut summon, "Marks");
        choose(&mut summon, "Index it and show");
        assert_eq!(full.settings.changes(), 1);
        edit(&mut full, Edit::Apply);
        let now = full.engine.settings();
        assert_eq!((now.attributes.flags, now.share_rescan_hours), (true, 5));
        full.engine.shutdown();
    }

    /// A Settings page left open shows what another window's menu turned on, and can turn it off.
    #[test]
    fn an_open_settings_page_follows_the_menu_of_another_window() {
        let dir = testkit::TempDir::new();
        let mut full = window(&dir, &["files"], 2);
        full.settings_open = true;
        let mut summon = App::blank(full.engine.clone());
        summon.summon = true;
        let _ = summon.update(Message::OpenMenu(MenuKind::Columns));
        let _ = summon.update(Message::MenuPage(Page::Index(None)));
        choose(&mut summon, "Marks");
        choose(&mut summon, "Index it and show");
        assert!(full.engine.settings().attributes.flags);
        let _ = full.update(Message::EngineChanged);
        assert!(full.settings.draft.attributes.flags);
        assert_eq!(full.settings.changes(), 0);
        let task = full.update(Message::Settings(settings::Msg::Reset));
        run(&mut full, task);
        assert!(!full.engine.settings().attributes.flags);
        full.engine.shutdown();
    }
}
