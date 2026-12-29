//! Taking an entry off the disk: into the bin, or for good once the person said yes to that.

use crate::*;
use appcore::actions::Stays;

/// An entry on its way out: its row is faded until the results come without it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Going {
    path: PathBuf,
    /// Off the disk already, and still in the results.
    gone: bool,
}

/// The entry the menu asks about deleting for good, and why the bin does not take it, if that is
/// what it asks for.
#[derive(Debug, Clone)]
pub struct Doomed {
    pub row: Row,
    pub why: Option<String>,
}

/// How it went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Taken {
    /// In the bin.
    Binned,
    /// Deleted for good.
    Deleted,
    /// It was gone before.
    Missing,
    Not(Stays),
}

/// How long an entry may take before the window says that it is on its way. Most are gone sooner,
/// and words that come and go at once only flicker.
const SAY_AFTER: Duration = Duration::from_millis(300);

impl App {
    /// The keys that delete, in the list of files: `for_good`, or into the bin.
    pub(crate) fn delete_key(&mut self, for_good: bool) -> Task<Message> {
        // The first row is selected as results come, and nobody chose it.
        // Nor is the folder previewed what was just clicked in its preview.
        let chosen = self.moved
            && !self.in_listing
            && !self.home()
            && !self.on_lead()
            && self.procs.is_none();
        if self.listed.is_none() && !chosen {
            return Task::none();
        }
        let Some(row) = self.subject().map(|i| i.row.clone()) else {
            return Task::none();
        };
        // An app's launcher is not a file to throw away.
        if self.is_going(&row.path) || engine::apps::is_launcher(&row.path) {
            return Task::none();
        }
        let deeds = system::deeds();
        match for_good || !deeds.trash {
            true if deeds.trash || deeds.delete && !row.is_dir => self.ask_delete(row, None),
            false => self.take_away(row, false),
            _ => Task::none(),
        }
    }

    /// Whether the entry at `path` is on its way out.
    pub(crate) fn is_going(&self, path: &Path) -> bool {
        self.going.iter().any(|g| g.path == path)
    }

    /// Move the entry to the bin, or delete it `for_good`, off this thread. Its row is faded at
    /// once, and the index is told, so that it goes from the results as soon as it is off the disk.
    pub(crate) fn take_away(&mut self, row: Row, for_good: bool) -> Task<Message> {
        if self.is_going(&row.path) {
            return Task::none();
        }
        let path = row.path.clone();
        self.going.push(Going {
            path: path.clone(),
            gone: false,
        });
        let (engine, of) = (self.engine.clone(), row.clone());
        let work = move || {
            let taken = take(&engine, &of, for_good);
            if !matches!(taken, Taken::Not(_)) {
                engine.gone(std::slice::from_ref(&of.path));
            }
            taken
        };
        let lost = Taken::Not(Stays::Trouble("something went wrong".into()));
        let row = Box::new(row);
        let done = finishing(or_if_lost(work, lost), move |taken| {
            Message::TakenAway(row.clone(), taken)
        });
        Task::batch([done, after(SAY_AFTER, Message::StillGoing(path, for_good))])
    }

    /// The entry at `path` takes a while: say that it is on its way.
    pub(crate) fn still_going(&mut self, path: &Path, for_good: bool) {
        if self.going.iter().any(|g| g.path == path && !g.gone) {
            let name = path.file_name().unwrap_or(path.as_os_str());
            let name = name.to_string_lossy();
            self.say(Some(match for_good {
                true => format!("Deleting {name}\u{2026}"),
                false => format!("Moving {name} to the {}\u{2026}", system::TRASH),
            }));
        }
    }

    pub(crate) fn taken_away(&mut self, row: Row, taken: Taken) -> Task<Message> {
        let gone = !matches!(taken, Taken::Not(_));
        for g in self.going.iter_mut().filter(|g| g.path == row.path) {
            g.gone = gone;
        }
        let name = &row.name;
        let said = match taken {
            Taken::Binned => format!("Moved {name} to the {}", system::TRASH),
            Taken::Deleted => format!("Deleted {name}"),
            Taken::Missing => format!("{name} was gone already"),
            Taken::Not(stays) => {
                self.going.retain(|g| g.path != row.path);
                return self.stays(row, stays);
            }
        };
        self.notice = None;
        let said = self.flash(said);
        // The first view's lines are read from the disk, not from the index.
        let home = match self.home() {
            true => self.suggest(),
            false => Task::none(),
        };
        Task::batch([said, home, self.list_again(&row.folder)])
    }

    /// It is still there. Where no bin takes it, ask whether to delete it for good, unless the
    /// person is at something else by now.
    fn stays(&mut self, row: Row, stays: Stays) -> Task<Message> {
        let busy = self.menu.is_some() || self.settings_open || self.away;
        match stays {
            Stays::NoBin(why) if !busy => {
                self.notice = None;
                self.ask_delete(row, Some(why))
            }
            Stays::NoBin(why) | Stays::Trouble(why) => {
                self.say(Some(format!("{} is still there: {why}", row.name)));
                Task::none()
            }
        }
    }

    /// New results: those that went are not in them.
    pub(crate) fn forget_gone(&mut self) {
        self.going.retain(|g| !g.gone);
    }

    /// Ask, in the menu, before `row` is deleted for good.
    pub(crate) fn ask_delete(&mut self, row: Row, why: Option<String>) -> Task<Message> {
        let open = match self.menu.as_ref().map(|m| m.kind) {
            Some(MenuKind::Item) => Task::none(),
            _ => {
                self.drop_menu();
                // The keys pressed over the question are of what it is about, too.
                let selected = self.selected_item().map(|i| &i.row.path);
                if selected != Some(&row.path) {
                    self.listed = Some(Item::new(row.clone(), &[]));
                }
                self.open_menu(MenuKind::Item)
            }
        };
        system::ready_more_options(None);
        self.deleting = Some(Doomed { row, why });
        if let Some(m) = &mut self.menu {
            m.query.clear();
            // On the no: Enter keeps the file.
            m.at = 1;
            m.scroll = 0.0;
        }
        open
    }
}

/// Take what `row` was read of off the disk. Blocks.
fn take(engine: &Engine, row: &Row, for_good: bool) -> Taken {
    let path = match engine::act(row) {
        Ok(path) => path,
        Err(engine::ActError::Gone(_)) => return Taken::Missing,
        Err(e) => return Taken::Not(Stays::Trouble(e.to_string())),
    };
    #[cfg(windows)]
    crate::shellmenu::let_go();
    let done = match for_good {
        true => system::delete(&path, || tray::kept(engine)).map_err(Stays::Trouble),
        false => system::trash(&path),
    };
    match done {
        Ok(()) if for_good => Taken::Deleted,
        Ok(()) => Taken::Binned,
        Err(stays) => Taken::Not(stays),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;

    /// Three files of a new folder, as results.
    fn files() -> (testkit::TempDir, Vec<PathBuf>, App) {
        let dir = testkit::TempDir::new();
        let paths: Vec<PathBuf> = (0..3).map(|i| dir.join(format!("f{i}.txt"))).collect();
        let mut rows = Vec::new();
        for p in &paths {
            std::fs::write(p, b"x").unwrap();
            rows.push(row(&p.display().to_string()));
        }
        let mut app = app();
        let _ = app.update(Message::QueryChanged("f".into()));
        let _ = app.update(page(&app, 0, rows, false));
        (dir, paths, app)
    }

    fn names(app: &App) -> Vec<String> {
        app.shown_entries().into_iter().map(|e| e.name).collect()
    }

    /// Deleting for good asks first, in the menu, with the no highlighted; only the yes deletes,
    /// and only the file asked about.
    #[test]
    fn delete_asks_first_and_deletes_only_the_file_asked_about() {
        let (_dir, paths, mut app) = files();
        let _ = app.update(Message::Click(1));
        let _ = app.update(Message::OpenMenu(MenuKind::Item));
        let _ = app.update(Message::AskDelete);
        assert_eq!(names(&app), ["Delete for good", "Cancel"]);
        assert!(app.shown_entries()[0].about.contains("f1.txt"));
        assert_eq!(app.menu.as_ref().map(|m| m.at), Some(1), "on the no");
        // What is typed does not find the yes.
        let _ = app.update(Message::MenuQuery("d".into()));
        assert_eq!(names(&app).len(), 2);
        // Enter keeps the file and closes the menu; it opens again as it was.
        let _ = app.update(Message::Key(Press::Enter));
        assert!(app.menu.is_none() && app.deleting.is_none());
        assert!(paths[1].exists());
        let _ = app.update(Message::OpenMenu(MenuKind::Item));
        assert!(names(&app).iter().any(|n| n == "Open"));
        // Esc (Android's Back) is a no as well.
        let _ = app.update(Message::AskDelete);
        let _ = app.update(Message::Key(Press::Esc));
        assert!(app.menu.is_none() && app.deleting.is_none());
        // The yes carries the file it was asked about, whatever is selected by then. Its row is
        // on its way out until results come without it.
        let _ = app.update(Message::Key(Press::ShiftDelete));
        assert_eq!(app.menu.as_ref().map(|m| m.at), Some(1), "on the no");
        let _ = app.update(Message::Select(2));
        let going = app.update(Message::MenuRun(0));
        assert!(app.menu.is_none() && app.is_going(&paths[1]));
        let again = app.update(Message::Delete(Box::new(row(&paths[1]
            .display()
            .to_string()))));
        assert_eq!(again.units(), 0, "once");
        run(&mut app, going);
        assert_eq!(app.notice.as_deref(), Some("Deleted f1.txt"));
        assert!(!paths[1].exists() && paths[0].exists() && paths[2].exists());
        assert!(app.is_going(&paths[1]));
        let left = [0, 2].map(|i| row(&paths[i].display().to_string()));
        let _ = app.update(page(&app, 0, left.to_vec(), false));
        assert!(app.going.is_empty());
    }

    /// The first result is selected as it comes: the Delete key is of a row that was chosen, and
    /// of files alone.
    #[test]
    fn the_delete_key_is_for_a_row_that_was_chosen() {
        let (_dir, paths, mut app) = files();
        for key in [Press::Delete, Press::ShiftDelete] {
            assert_eq!(app.update(Message::Key(key)).units(), 0);
        }
        assert!(app.menu.is_none() && app.going.is_empty());
        let _ = app.update(Message::Key(Press::Down));
        // (Not run: it would go to the trash of whoever runs this.)
        let going = app.update(Message::Key(Press::Delete));
        assert_eq!(app.is_going(&paths[1]), system::deeds().trash);
        assert_eq!(app.update(Message::Key(Press::Delete)).units(), 0, "once");
        drop(going);
        // Typing again, nothing is chosen.
        app.going.clear();
        let _ = app.update(Message::QueryChanged("f1".into()));
        assert_eq!(app.update(Message::Key(Press::Delete)).units(), 0);
    }

    #[test]
    fn what_no_bin_takes_is_asked_about_and_stays_until_a_yes() {
        let (_dir, paths, mut app) = files();
        let one = || Box::new(row(&paths[1].display().to_string()));
        let _ = app.update(Message::Click(1));
        drop(app.update(Message::ToBin));
        // It takes a while: a word says so, and the answer takes its place.
        let _ = app.update(Message::StillGoing(paths[1].clone(), false));
        assert!(app.notice.as_deref().unwrap().starts_with("Moving f1.txt"));
        let no = || Taken::Not(Stays::NoBin("its drive has no Recycle Bin".into()));
        let _ = app.update(Message::TakenAway(one(), no()));
        assert!(app.notice.is_none() && app.going.is_empty());
        let about = app.shown_entries()[0].about.clone();
        assert_eq!(
            about,
            "Its drive has no Recycle Bin. Delete f1.txt for good?"
        );
        assert_eq!(app.menu.as_ref().map(|m| m.at), Some(1), "on the no");
        let _ = app.update(Message::Key(Press::Esc));
        // At something else by then, the person is told and not asked.
        let _ = app.update(Message::OpenSettings);
        let _ = app.update(Message::TakenAway(one(), no()));
        assert!(app.menu.is_none() && app.deleting.is_none());
        assert_eq!(
            app.notice.as_deref(),
            Some("f1.txt is still there: its drive has no Recycle Bin")
        );
        // Late, the word that it takes a while is not said.
        let _ = app.update(Message::StillGoing(paths[1].clone(), false));
        assert!(app.notice.as_deref().unwrap().contains("still there"));
        assert!(paths[1].exists());
    }

    #[test]
    fn a_folder_goes_for_good_with_all_in_it_but_not_one_that_is_needed() {
        let dir = testkit::TempDir::new();
        let (sub, own) = (dir.join("sub"), dir.join("own"));
        for d in [&sub, &own] {
            std::fs::create_dir_all(d.join("in")).unwrap();
            std::fs::write(d.join("in/f"), b"x").unwrap();
        }
        let real = own.canonicalize().unwrap();
        let kept = || appcore::aside::Kept::new(vec![(real, appcore::aside::Reach::Below)]);
        let no = system::delete(&own.join("in"), kept).unwrap_err();
        assert!(no.contains("not deleted from here"), "{no}");
        assert!(own.join("in/f").exists());
        let all = || appcore::aside::Kept::default();
        assert_eq!(system::delete(&sub, all), Ok(()));
        assert!(!sub.exists());
        // What is gone already is said to be, and leaves the index too.
        let engine = Engine::new(Vec::new());
        let gone = row(&sub.display().to_string());
        assert_eq!(take(&engine, &gone, true), Taken::Missing);
    }
}
