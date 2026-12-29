//! What the "Inside files" section of Settings changes (`appcore::inside`): at once, and kept
//! for the next start.

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::inside::Edit;
use crate::settings::Msg;
use crate::*;

/// Whether the offer after a slow search was turned down: that holds for every window, and for the
/// ones made later.
pub(crate) static NOT_NOW: AtomicBool = AtomicBool::new(false);

impl App {
    /// Settings opens: read what is chosen and known, and look for folders to offer.
    pub(crate) fn open_inside(&mut self) -> Task<Message> {
        let Some(chosen) = inside::chosen() else {
            return Task::none();
        };
        let page = self.settings.inside.get_or_insert_default();
        page.open(chosen, &inside::on_share);
        page.report = inside::report();
        let engine = self.engine.clone();
        blocking(
            move || inside::offered(&engine),
            |folders| Message::Settings(Msg::InsideOffered(folders)),
        )
    }

    pub(crate) fn inside_offered(&mut self, folders: Vec<PathBuf>) {
        if let Some(page) = &mut self.settings.inside {
            let shares = folders.iter().filter(|p| inside::on_share(p));
            page.shares.extend(shares.cloned());
            page.offered = folders;
            self.count_inside();
        }
    }

    /// Have the files counted of the folders that are listed but off, while they are shown.
    pub(crate) fn count_inside(&self) {
        let page = self.settings.inside.iter().filter(|_| self.settings_open);
        let rows = page.flat_map(|p| p.rows());
        inside::count(rows.filter(|f| !f.on).map(|f| f.path).collect());
    }

    pub(crate) fn edit_inside(&mut self, mut edit: Edit) -> Task<Message> {
        let Some(page) = &mut self.settings.inside else {
            return Task::none();
        };
        let clear = matches!(edit, Edit::Clear);
        match &mut edit {
            Edit::Scans(true, first) => *first = inside::first_languages(),
            Edit::Fetch => inside::fetch_again(),
            _ => {}
        }
        let changed = page.update(edit, &inside::readable);
        if !changed && !clear {
            return Task::none();
        }
        let chosen = page.chosen.clone();
        match clear {
            true => inside::clear(chosen.clone()),
            false => inside::choose(chosen.clone()),
        }
        page.report = inside::report();
        self.count_inside();
        // The group of files in the results is of what was chosen before.
        self.behind = true;
        let again = self.catch_up();
        let Some(dir) = self.store_dir.clone() else {
            return again;
        };
        let store = in_turn(
            move || store::store_inside(&dir, &chosen).map_err(|e| e.to_string()),
            |r| Message::Settings(Msg::InsideSaved(r)),
        );
        Task::batch([again, store])
    }

    pub(crate) fn inside_saved(&mut self, r: Result<(), String>) {
        if let (Some(page), Err(e)) = (&mut self.settings.inside, r) {
            page.problem = Some(format!("The choice lasts until Dizzy Spell closes: {e}."));
        }
    }

    /// Ask for folders to add, or for some in `of` to leave out of it.
    pub(crate) fn pick_inside(&mut self, of: Option<PathBuf>) -> Task<Message> {
        let say = |e| Message::Settings(Msg::Inside(e));
        match of {
            Some(of) => blocking(
                move || {
                    let picked = system::pick_folders(&of, "Choose folders to leave out");
                    Edit::Except(of, picked.into_iter().map(inside::real).collect())
                },
                say,
            ),
            None => blocking(
                || {
                    let home = oskit::dirs::home().unwrap_or_default();
                    let picked = system::pick_folders(&home, "Choose folders to search inside");
                    let with_share = |p: PathBuf| {
                        let p = inside::real(p);
                        let share = inside::on_share(&p);
                        (p, share)
                    };
                    Edit::Add(picked.into_iter().map(with_share).collect())
                },
                say,
            ),
        }
    }

    /// Once a search inside files has read all it was to: if that took long, offer to keep its
    /// folder ready.
    pub(crate) fn look_slow(&mut self) -> Task<Message> {
        let h = self.run.handle.clone();
        let took = h.as_ref().and_then(|h| h.read_time());
        let Some((h, took)) = h.zip(took.filter(|t| *t >= inside::SLOW)) else {
            return Task::none();
        };
        if NOT_NOW.load(Ordering::Relaxed) || std::mem::replace(&mut self.run.slow_seen, true) {
            return Task::none();
        }
        let Some(chosen) = inside::chosen() else {
            return Task::none();
        };
        let (seq, scope) = (self.seq, self.line.scope.clone());
        self.job(
            move || {
                let (files, beneath) = h.read_beneath()?;
                let folder = inside::real(scope.unwrap_or(beneath));
                let home = inside::real(oskit::dirs::home()?);
                inside::Slow::new(files, took, folder, &chosen, &home)
            },
            move |offer| Message::Slow { seq, offer },
        )
    }

    /// Keep a folder's files ready, or no longer, by a choice made outside Settings.
    pub(crate) fn keep_ready(&mut self, folder: PathBuf, on: bool) -> Task<Message> {
        self.run.slow = None;
        if !on {
            self.read_inside_page();
            let name = folder_name(&folder);
            let change = self.edit_inside(Edit::Turn(folder, false));
            let said = self.flash(format!("The files of {name} are not kept ready any more"));
            return Task::batch([change, said]);
        }
        blocking(
            move || {
                let folder = inside::real(folder);
                let share = inside::on_share(&folder);
                (folder, share)
            },
            |(folder, share)| Message::KeepFolder(folder, share),
        )
    }

    pub(crate) fn keep_folder(&mut self, folder: PathBuf, share: bool) -> Task<Message> {
        self.read_inside_page();
        let name = folder_name(&folder);
        let change = self.edit_inside(Edit::Keep(folder, share));
        let page = self.settings.inside.as_ref();
        let asks = page.is_some_and(|p| !p.asking.is_empty() || p.problem.is_some());
        let then = match asks {
            // It says there what reading the share takes, or why the folder cannot be kept.
            true => self.update(Message::OpenSettingsAt(settings::Section::Inside)),
            false => self.flash(format!("Reading the files of {name}, to keep them ready")),
        };
        Task::batch([change, then])
    }

    /// The section's state, for a change made while Settings is closed.
    fn read_inside_page(&mut self) {
        if let Some(chosen) = inside::chosen() {
            let page = self.settings.inside.get_or_insert_default();
            page.open(chosen, &inside::on_share);
        }
    }

    /// How often to read again what `tick_settings` does; `None` while it is not shown.
    pub(crate) fn inside_every(&self) -> Option<Duration> {
        if !self.settings_open || self.is_away() {
            return None;
        }
        let Some(page) = &self.settings.inside else {
            // Only a look for a new version is then followed to its end.
            use crate::updates::Check::{Downloading, Looking};
            let looks = matches!(self.settings_unsaid.0, Looking | Downloading(_));
            return looks.then_some(Duration::from_secs(1));
        };
        Some(Duration::from_millis(match page.report.doing {
            _ if page
                .report
                .models
                .iter()
                .any(|(_, m)| matches!(m, inside::Model::Coming(_))) =>
            {
                200
            }
            inside::Doing::Counting | inside::Doing::Reading(_) => 200,
            // It goes on when files change.
            _ => 1000,
        }))
    }

    /// What the background reading is at, for Settings, and what else its page shows that no
    /// message tells of; whether that changed.
    pub(crate) fn tick_settings(&mut self) -> bool {
        if self.inside_every().is_none() {
            return false;
        }
        let unsaid = settings::unsaid(self);
        let mut changed = unsaid != self.settings_unsaid;
        self.settings_unsaid = unsaid;
        if let Some(page) = &mut self.settings.inside {
            let report = inside::report();
            changed |= report != page.report;
            page.report = report;
        }
        changed
    }
}

/// A folder's name, as a sentence has it.
fn folder_name(folder: &Path) -> String {
    let name = folder.file_name().unwrap_or(folder.as_os_str());
    data::isolated(&name.to_string_lossy()).into_owned()
}

/// What a folder's menu says of keeping its files ready to search inside, and whether that turns
/// it on; `None` where it is in a folder that is kept.
pub(crate) fn keep_words(chosen: &inside::Chosen, folder: &Path) -> Option<(&'static str, bool)> {
    match chosen.decides(folder) {
        Some(f) if f.on && f.path == folder => Some(("Stop keeping its files ready", false)),
        Some(f) if f.on => None,
        _ => Some(("Keep its files ready to search", true)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inside::Page;
    use crate::testing::run;

    fn edit(app: &mut App, e: Edit) {
        let task = app.update(Message::Settings(Msg::Inside(e)));
        run(app, task);
    }

    #[test]
    fn what_is_chosen_is_kept_for_the_next_start_and_a_share_is_asked_about() {
        let store = testkit::TempDir::new();
        let mut app = App::blank(Engine::new(Vec::new()));
        app.store_dir = Some(store.to_path_buf());
        let (docs, nas) = (PathBuf::from("/data/Documents"), PathBuf::from("/mnt/nas"));
        app.settings.inside = Some(Page {
            shares: vec![nas.clone()],
            ..Page::default()
        });
        let folders = Msg::InsideOffered(vec![docs.clone(), nas.clone()]);
        let _ = app.update(Message::Settings(folders));
        let kept = || store::load_inside(&store).unwrap();

        edit(&mut app, Edit::Turn(docs.clone(), true));
        edit(&mut app, Edit::Turn(nas.clone(), true));
        assert!(kept().folders.iter().all(|f| f.on && f.path == docs));
        edit(&mut app, Edit::Answer(nas.clone(), true));
        assert_eq!(kept().folders.iter().filter(|f| f.on).count(), 2);

        edit(&mut app, Edit::Clear);
        assert!(!kept().any_on());
        assert_eq!(kept().folders.len(), 2, "with their types");
    }

    #[test]
    fn a_choice_that_cannot_be_kept_says_so() {
        let store = testkit::TempDir::new();
        std::fs::write(store.join("file"), "").unwrap();
        let mut app = App::blank(Engine::new(Vec::new()));
        app.store_dir = Some(store.join("file"));
        app.settings.inside = Some(Page::default());
        edit(&mut app, Edit::Add(vec![("/data".into(), false)]));
        let page = app.settings.inside.as_ref().unwrap();
        assert!(page.problem.is_some() && page.chosen.any_on());
    }

    #[test]
    fn a_folder_says_whether_its_files_are_kept_ready() {
        let kept = |path: &str, on| inside::Folder {
            on,
            ..inside::Folder::new(path.into())
        };
        let chosen = inside::Chosen {
            folders: vec![kept("/a", true), kept("/a/off", false), kept("/b", false)],
            ..Default::default()
        };
        let turns = |path: &str| keep_words(&chosen, path.as_ref()).map(|(_, on)| on);
        assert_eq!(turns("/a"), Some(false));
        assert_eq!(turns("/a/in it"), None);
        for off in ["/a/off", "/b", "/b/in it", "/c"] {
            assert_eq!(turns(off), Some(true), "{off}");
        }
    }

    /// The offer goes with its answer, and a no lasts until the app closes; one that comes once
    /// another search runs is dropped.
    #[test]
    fn the_offer_after_a_slow_search_is_made_once() {
        let mut app = App::blank(Engine::new(Vec::new()));
        app.settings.inside = Some(Page::default());
        let offer = inside::Slow {
            files: 9,
            took: inside::SLOW,
            folder: Some("/data".into()),
        };
        let slow = |seq| Message::Slow {
            seq,
            offer: Some(offer.clone()),
        };
        let _ = app.update(slow(app.seq + 1));
        assert!(app.run.slow.is_none());
        let _ = app.update(slow(app.seq));
        assert!(app.run.slow.is_some());
        let task = app.update(Message::KeepReady("/data".into(), true));
        run(&mut app, task);
        assert!(app.run.slow.is_none());
        let page = app.settings.inside.as_ref().unwrap();
        assert!(page.chosen.folders[0].on && page.chosen.folders[0].path == Path::new("/data"));
        assert!(app.notice.as_ref().unwrap().contains("data"));

        let _ = app.update(slow(app.seq));
        let _ = app.update(Message::NotNow);
        assert!(app.run.slow.is_none() && NOT_NOW.load(Ordering::Relaxed));
    }

    /// Only a page that is open is read again, and seldom once there is nothing to do.
    #[test]
    fn the_open_page_follows_the_reading() {
        let mut app = App::blank(Engine::new(Vec::new()));
        app.settings.inside = Some(Page::default());
        assert_eq!(app.inside_every(), None);
        app.settings_open = true;
        assert_eq!(app.inside_every(), Some(Duration::from_secs(1)));
        app.settings.inside.as_mut().unwrap().report.doing = inside::Doing::Counting;
        assert_eq!(app.inside_every(), Some(Duration::from_millis(200)));
        // It is drawn again only where something it shows changed.
        let drawn = |app: &mut App| {
            app.changed = Shows::Nowhere;
            let _ = app.update(Message::Tick);
            app.changed != Shows::Nowhere
        };
        assert!(drawn(&mut app), "nothing is counted any more");
        assert!(!drawn(&mut app));
        // An update came in that no message told of.
        app.settings_unsaid.0 = crate::updates::Check::Ready("0.0.1".into());
        assert!(drawn(&mut app) && !drawn(&mut app));
        app.away = true;
        assert_eq!(app.inside_every(), None);
        // With no folders to follow, only a look for a new version is followed, to its end.
        (app.away, app.settings.inside) = (false, None);
        assert_eq!(app.inside_every(), None);
        app.settings_unsaid.0 = crate::updates::Check::Looking;
        assert_eq!(app.inside_every(), Some(Duration::from_secs(1)));
        assert!(drawn(&mut app));
        assert_eq!(app.inside_every(), None);
    }
}
