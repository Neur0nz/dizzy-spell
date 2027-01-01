//! Starting an index: opening what is saved, or walking and saving a first one, and installing
//! it.

use crate::catch_up::Guarded;
use crate::identity::{
    identity, identity_attrs, open_other_attributes, outside_roots, saved_before, FAILED,
};
use crate::left_off::{Saved, LEFT_OFF};
use crate::limit::BuildLimit;
use crate::rows::with_folder_sizes;
use crate::share_listings::SHARED_ON;
use crate::trim::warm;
use crate::{
    limit, room, tiny, AttrSet, Engine, Feed, Index, IndexSettings, Profile, Progress, Speed,
    Status,
};
use index_core::{
    spawn, spawn_saved, Base, BuildOptions, OpenError, Publisher, Snapshot, Store, ThreadOptions,
    Writer, WriterOptions,
};
use oskit::lock;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The folders to walk for `settings`, or the folders `given` by the caller.
pub(crate) fn walk_roots(settings: &IndexSettings, given: &[PathBuf]) -> Vec<PathBuf> {
    ingest::walk_roots(&settings.places, given, oskit::dirs::home().as_deref())
}

/// Which client lists Windows shares, as `settings` say (`IndexSettings::own_smb_client`):
/// from the next folder listed, so a walk under way changes client without walking again.
pub(crate) fn use_own_smb_client(settings: &IndexSettings) {
    #[cfg(windows)]
    ingest::OWN_SMB.store(settings.own_smb_client, Ordering::Relaxed);
    #[cfg(not(windows))]
    let _ = settings;
}

/// Why the folders are walked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cause {
    /// The person asked for the index to be built, just now.
    Asked,
    /// The person changed the settings, just now. A damaged index is built again the same way
    /// (`Engine::reindex`), which `may_ask` tells apart.
    Settings,
    /// Nobody did: a start, whatever it finds of the saved index, or a program without a window.
    Unasked,
}

/// Whether Windows may ask the person for administrator rights before a walk for `cause`, with
/// the setting for it `on` (`IndexSettings::admin_access`) and the index `damaged` or not. A
/// question that comes when they did nothing is one they cannot tell from another program's, and
/// a window that opens would have nothing to search until it is answered.
pub(crate) fn may_ask(on: bool, cause: Cause, damaged: bool) -> bool {
    on && match cause {
        Cause::Asked => true,
        Cause::Settings => !damaged,
        Cause::Unasked => false,
    }
}

/// The part of the memory there is, one in this many, that the drives' listings may take while a
/// walk is made from them: the index is built beside them, and the helper that reads them holds
/// as much again.
const SHARE_FOR_TABLES: u64 = 3;

/// The most bytes that the drives' listings may take, with `room` for this process now and
/// under the memory `limit`.
pub(crate) fn most_for_tables(limit: Option<u64>, room: Option<u64>) -> u64 {
    let room = room.unwrap_or(4 << 30);
    limit.map_or(room, |l| l.min(room)) / SHARE_FOR_TABLES
}

/// How `catch_up_without_walking` says it stopped rather than walk.
pub(crate) const NO_WALK: &str = "not caught up without walking";

/// How long nobody may have used the PC before a restart's catch-up walks roots on a hard
/// drive (`Background::wait_for_idle`). Rustyfiles waits as long, after reports of hard
/// drives heard seeking and fans at full speed for days.
pub(crate) const IDLE_BEFORE_WALK: Duration = Duration::from_secs(60);

/// How often a save another program holds is looked at again, and for how long
/// (`Engine::take_over_soon`): a copy that is ending is gone within seconds, or a minute when it
/// writes a large index to a hard drive.
const TAKE_OVER_LOOK: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 1000 });
const TAKE_OVER_WITHIN: Duration = Duration::from_secs(120);

/// How long the catch-up waits at most for the first search of a window that opens
/// (`Engine::after_first_search`), and how long after a search the next one of the same view
/// may come.
pub(crate) const WINDOW_FIRST: Duration = Duration::from_millis(500);
const WINDOW_QUIET: Duration = Duration::from_millis(50);

/// An index about to be installed: what takes time to make (about 10 ms a million entries),
/// made before the run lock is taken, which the window's thread waits for.
struct Next {
    index: Index,
    writer: Writer,
    publisher: Publisher<Snapshot>,
}

impl Next {
    fn new(snapshot: Arc<Snapshot>, opt: WriterOptions) -> Next {
        warm(&snapshot);
        let snapshot = with_folder_sizes(snapshot);
        let writer = Writer::new(&snapshot, opt);
        let (publisher, index) = Index::of(snapshot);
        Next {
            index,
            writer,
            publisher,
        }
    }
}

/// How far a walk has got and its stop, which its options carry (`Engine::run_walk`).
pub(crate) struct Walking {
    pub(crate) progress: Arc<AtomicU64>,
    pub(crate) cancel: Arc<AtomicBool>,
    /// Set once every folder is listed, for work that goes on after its walk.
    pub(crate) all_listed: Arc<AtomicBool>,
    /// About how many entries it will find, where that can be told (`Listed::of`).
    pub(crate) expected: Option<u64>,
}

impl Walking {
    /// Of the walk that `opt` is for.
    pub(crate) fn of(opt: &mut ingest::WatchOptions) -> Walking {
        let w = Walking {
            progress: Arc::default(),
            cancel: Arc::default(),
            all_listed: Arc::default(),
            expected: None,
        };
        opt.walk.progress = Some(w.progress.clone());
        opt.walk.cancel = Some(w.cancel.clone());
        w
    }

    /// How far it is.
    fn now(&self) -> Progress {
        let entries = self.progress.load(Ordering::Relaxed);
        match self.all_listed.load(Ordering::Relaxed) {
            true if entries > 0 => Progress::Finishing,
            _ => Progress::listing(entries, self.expected),
        }
    }
}

/// What a walk of a first index made (`Engine::walk`).
enum Found {
    /// In memory, not saved yet.
    Built(Arc<Snapshot>),
    /// Saved as it was built.
    Saved(Arc<Snapshot>, Box<Store>),
    /// Written as the tiny file, with the hold on its folder.
    Tiny(Option<index_core::FolderLock>),
}

impl Engine {
    /// As `open`, with the index saved in `dir`.
    pub fn open_saved(roots: Vec<PathBuf>, dir: PathBuf) -> Engine {
        Engine::saved(roots, dir).indexing()
    }

    /// As `open_saved`, for a window about to show: once the saved index is open, its audit and
    /// catch-up let the window draw and search first (`after_first_search`).
    pub fn open_saved_for_window(roots: Vec<PathBuf>, dir: PathBuf) -> Engine {
        let e = Engine::saved(roots, dir);
        e.shared.window_first.store(true, Ordering::Relaxed);
        e.indexing()
    }

    /// An engine that indexes its roots in the background and follows changes. Returns at
    /// once.
    pub fn open(roots: Vec<PathBuf>) -> Engine {
        Engine::new(roots).indexing()
    }

    /// Runs `index_now` on a thread of its own.
    pub(crate) fn indexing(self) -> Engine {
        let e = self.clone();
        oskit::spawn("index", move || e.index_now());
        self
    }

    /// Walk the roots (or open the saved index and catch up), install the result and follow
    /// changes, on the calling thread. Returns once the index is searchable and up to date
    /// with the walk; watching goes on in the background until `shutdown`. Does nothing after
    /// `shutdown`.
    pub fn index_now(&self) {
        self.index_with(true, Cause::Unasked)
    }

    /// As `index_now`, without following changes: for one-shot clients such as the CLI. With
    /// a save folder it only reads the save, never taking it from the app. What the app has
    /// seen change since it last wrote the save is not in it: seconds of changes as a rule,
    /// under the tiny profile up to `tiny::DELTA_CAP` of them.
    pub fn index_once(&self) {
        self.index_with(false, Cause::Unasked)
    }

    /// Open what is saved, read-only, and never walk: for a client that answers from the
    /// save while the app may be closed, such as Android's file picker provider, where a walk
    /// of shared storage would run in someone else's Open dialog. Never takes the folder from
    /// the app, and opens the save of other places when the places changed since it was
    /// saved, as `index_now` would. `Err` says why there is nothing to search: no save folder,
    /// nothing saved yet, or a save that cannot be read.
    pub fn read_save(&self) -> Result<(), String> {
        let Some(dir) = self.shared.store_dir() else {
            return Err("the index has no save folder".into());
        };
        if let Some(why) = self.folder_unusable() {
            return Err(why);
        }
        let wanted = lock(&self.shared.settings).now.attributes.set();
        let attrs = saved_before(&dir, wanted, self.lag()).unwrap_or(wanted);
        if let Some(read) = self.read_tiny(&dir, attrs) {
            return read.map_err(|e| e.to_string());
        }
        let (id, _) = self.saved_for_places(&dir, attrs);
        let snap = Store::open_read(&dir, &id).map_err(|e| e.to_string())?;
        self.show_read_only(snap, "read from the save without following changes".into());
        Ok(())
    }

    /// `index_now`, if indexing failed and left nothing: for want of room or of the index's
    /// folder, say, once the person chose another folder. Not where an index is installed, which
    /// a failed rebuild leaves searchable and followed: it holds its save folder, so opening that
    /// again would put a read-only index in its place, or walk everything into memory. False
    /// when it did nothing, also while another call indexes.
    pub fn index_if_stopped(&self) -> bool {
        let Ok(_one) = self.shared.restarting.try_lock() else {
            return false;
        };
        let failed = matches!(*lock(&self.shared.status), Status::Failed(_));
        if !failed || !self.nothing_runs() {
            return false;
        }
        self.index_with(true, Cause::Asked);
        true
    }

    /// Whether no index is installed with a writer or a watcher. A stage of a first walk that
    /// failed may still be shown: nothing follows changes into it.
    pub(crate) fn nothing_runs(&self) -> bool {
        let r = lock(&self.shared.run);
        r.feed.is_none() && r.route.is_none() && r.watch.is_none() && r.writers.is_empty()
    }

    fn index_with(&self, follow: bool, cause: Cause) {
        if self.shared.closing.load(Ordering::SeqCst) {
            return;
        }
        let _job = self.job();
        if follow {
            self.clear_unfinished(Duration::from_secs(60));
            self.read_folder_again();
            if !self.shared.catch_up_only.load(Ordering::SeqCst) {
                self.move_index();
            }
        }
        if let Some(why) = self.folder_unusable().filter(|_| follow) {
            self.report(None, Status::Failed(why.clone()));
            self.wait_for_folder(why);
            return;
        }
        // Not beside another walk, for settings just set or of a second call: each would say how
        // far it is over the other.
        let _one = lock(&self.shared.reindexing);
        match self.shared.store_dir() {
            Some(dir) => self.index_saved(&dir, follow, cause),
            None => self.walk_and_install(follow, None, cause),
        }
    }

    /// Open the saved index, or build and save one, for `cause`.
    pub(crate) fn index_saved(&self, dir: &Path, follow: bool, cause: Cause) {
        let wanted = lock(&self.shared.settings).now.attributes.set();
        // A save from before the index kept what is online only is opened as it is, so that it
        // answers and nothing in it is lost, then built again (`lags`).
        let attrs = saved_before(dir, wanted, self.lag()).unwrap_or(wanted);
        let late = attrs != wanted;
        let catch_up_only = self.shared.catch_up_only.load(Ordering::SeqCst);
        if late && follow && !catch_up_only && self.builds_into(dir) && self.roots_in_reach() {
            // Too large to hold whole beside the save it replaces: built into its folder like a
            // first index, not searchable until its first stage is.
            return self.first_index(dir, cause);
        }
        let (id, other_roots) = self.saved_for_places(dir, attrs);
        // Which folders the saved index lacks the contents of. The walks that follow forget
        // those they look at again.
        if let Ok(b) = std::fs::read(dir.join(FAILED)) {
            lock(&self.shared.failures).restore(&b);
        }
        if !follow {
            // A one-shot reader: never take the folder from the app.
            match self.read_tiny(dir, attrs) {
                Some(Ok(())) => return,
                // Not walked into memory: the profile is for when there is too little of it.
                Some(Err(e @ tiny::Unread::Broken(_))) => {
                    self.report(None, Status::Failed(e.to_string()));
                    return;
                }
                Some(Err(tiny::Unread::Other)) => return self.walk_and_install(false, None, cause),
                None => {}
            }
            // A save of other roots holds what it cannot remove, and lacks what it cannot
            // walk: walk instead.
            if other_roots {
                return self.walk_and_install(false, None, cause);
            }
            return match Store::open_read(dir, &id) {
                Ok(snap) => self.show_read_only(snap, "read without following changes".into()),
                Err(_) => self.walk_and_install(false, None, cause),
            };
        }
        if self.start_from_tiny(dir, attrs, late) {
            return;
        }
        match Store::open(dir, &id, self.store_options(dir)) {
            Ok((store, snap)) => {
                // The store holds the folder and is the index from now on.
                tiny::retire_tiny(dir);
                self.take_left_off(dir, Some(Saved::Store(snap.version())));
                *lock(&self.shared.pager) = Some(store.pager().clone());
                // The identity names the set, so the save keeps exactly `attrs`.
                debug_assert_eq!(snap.attrs(), attrs);
                let catching_up = Status::CatchingUp(Progress::Starting);
                // Where the change journal stood when this state was saved (Windows).
                let mark = snap.mark().map(<[u8]>::to_vec);
                let opened = snap.clone();
                // When it last listed every share folder: until that is old, the catch-up skips
                // share folders that did not change since.
                let listing = snap.full_listing();
                let left = if other_roots {
                    outside_roots(&snap, &self.shared.roots())
                } else {
                    Vec::new()
                };
                if let Some(n) = self.install_owned(snap, Some(store), catching_up, None) {
                    self.after_first_search(n);
                    self.audit_soon(n, opened);
                    // Before the catch-up, which walks the roots the save lacks.
                    if let Some(feed) = self.feed_for(n).filter(|_| !left.is_empty()) {
                        let sink = Guarded {
                            feed,
                            shared: &self.shared,
                            id: n,
                        };
                        for p in &left {
                            if ingest::remove_entries(&sink, p).is_err() {
                                return;
                            }
                        }
                    }
                    if late && !catch_up_only && self.roots_in_reach() {
                        // Follows changes as it is if it cannot be built again.
                        let _ = self.rebuild(n, true, false);
                    } else {
                        self.catch_up_with(n, true, late, mark, listing);
                    }
                }
            }
            Err(e) if catch_up_only => {
                self.report(
                    None,
                    Status::Failed(format!("{NO_WALK}: the save does not open as it is ({e})")),
                );
            }
            Err(OpenError::Locked) => match Store::open_read(dir, &id) {
                Ok(snap) => {
                    warm(&snap);
                    self.show_read_only(snap, OpenError::Locked.to_string());
                    self.take_over_soon(dir.to_path_buf());
                }
                // The owner saves other roots there, or has not saved yet: index in memory.
                Err(e) => self.walk_and_install(
                    true,
                    Some(format!(
                        "{} and has no save for these roots ({e}); this index is kept in memory",
                        OpenError::Locked
                    )),
                    cause,
                ),
            },
            Err(_) => {
                // A save of these roots keeping other attributes: the settings changed while
                // the app was closed, or a rebuild for them failed and the app was closed
                // before one succeeded. Open it and rebuild it as a settings change does
                // (`catch_up` finds the attributes differ): until a walk is whole (every root
                // reached, every folder listed) it stays, rather than being replaced by a walk
                // that lacks an offline share's entries.
                let places = self.shared.given.is_empty();
                let opt = self.store_options(dir);
                if let Some((store, snap)) =
                    open_other_attributes(dir, &self.shared.roots(), wanted, places, opt)
                {
                    tiny::retire_tiny(dir);
                    self.take_left_off(dir, None);
                    *lock(&self.shared.pager) = Some(store.pager().clone());
                    let catching_up = Status::CatchingUp(Progress::Starting);
                    if let Some(n) = self.install_owned(snap, Some(store), catching_up, None) {
                        // The attributes differ, so this rebuilds from a whole walk; a mark
                        // taken under other settings could not be used anyway.
                        self.catch_up(n, true, None, None);
                    }
                    return;
                }
                // Missing, damaged or from another version: the index is a cache, so build it
                // from a walk. That walk is the only index there is, so it is kept even when a
                // root could not be reached or a folder not listed: they are missing from it
                // until the watcher reaches them again.
                self.first_index(dir, cause);
            }
        }
    }

    /// With a window about to show, wait until its first search of install `n`, just made, is
    /// done, for `WINDOW_FIRST` at most. The threads of a walk and the audit take every core and,
    /// at low priority too, slow the first frames and that search down (1M entries, 4 cores: the
    /// first results after 206 ms instead of 169).
    pub(crate) fn after_first_search(&self, n: u64) {
        if !self.shared.window_first.swap(false, Ordering::Relaxed) {
            return;
        }
        let opened = Instant::now();
        while opened.elapsed() < WINDOW_FIRST && !self.shared.stopped(n) {
            let searched = self.shared.searched.quiet_for() < opened.elapsed();
            if searched && !self.shared.searched.busy(WINDOW_QUIET) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The program that holds the save in `dir` may be a copy of this one that is still ending:
    /// look for a while whether it has let go, and then open the save as at a start, instead of
    /// following no changes until the next one.
    fn take_over_soon(&self, dir: PathBuf) {
        let left = self.downgrade();
        oskit::spawn("take-over", move || {
            let until = Instant::now() + TAKE_OVER_WITHIN;
            while Instant::now() < until {
                std::thread::sleep(TAKE_OVER_LOOK);
                let Some(e) = left.upgrade() else {
                    return;
                };
                let Ok(_one) = e.shared.restarting.try_lock() else {
                    continue;
                };
                // Closed, or indexed some other way meanwhile (other settings, say).
                let as_left = matches!(&*lock(&e.shared.status),
                    Status::ReadOnly(why) if *why == OpenError::Locked.to_string());
                if e.is_shut_down() || !as_left || !e.nothing_runs() {
                    return;
                }
                if index_core::lock_folder(&dir).is_ok() {
                    return e.index_now();
                }
            }
        });
    }

    /// Build the index from a walk, save it in `dir` in place of what is there, and follow
    /// changes.
    fn first_index(&self, dir: &Path, cause: Cause) {
        self.take_left_off(dir, None);
        let Some((found, Some(watcher))) = self.walk(true, Some(dir), cause) else {
            return;
        };
        if self.shared.closing.load(Ordering::SeqCst) {
            return;
        }
        match found {
            // Too large for its limit, the index was saved as it was built.
            Found::Saved(last, store) => {
                tiny::retire_tiny(dir);
                self.shared.first_saves.fetch_add(1, Ordering::Relaxed);
                *lock(&self.shared.pager) = Some(store.pager().clone());
                self.follow(last, Some(*store), watcher, None)
            }
            Found::Built(last) => self.save_and_follow(dir, last, watcher),
            Found::Tiny(lock) => self.follow_first_tiny(dir, lock, watcher),
        }
    }

    /// Whether no root is out of reach now. Asks the disk, or a share's server.
    pub(crate) fn roots_in_reach(&self) -> bool {
        #[cfg(test)]
        if lock(&self.shared.unwhole).is_some() {
            return false;
        }
        !self.shared.roots().iter().any(|r| ingest::root_away(r))
    }

    /// Whether the index saved in `dir`, which no other process has open, is one to build into
    /// the folder (`first_index`) rather than in memory beside the old one (`rebuild`): the
    /// tiny profile's, or one past the bound a first index is held to.
    fn builds_into(&self, dir: &Path) -> bool {
        if self.memory_settings().profile == Profile::Tiny || tiny::newest(dir).is_some() {
            return index_core::lock_folder(dir).is_ok();
        }
        let saved =
            Store::saved_identity(dir).map(|id| Store::open(dir, &id, self.store_options(dir)));
        let Ok(Ok((_store, snap))) = saved else {
            return false;
        };
        let bound = limit::build_limit(
            self.memory_settings().limit,
            || self.room(),
            self.shared.save_per_entry.load(Ordering::Relaxed),
        );
        bound.is_some_and(|b| b.saves(snap.rows()))
    }

    /// The identity to open the save in `dir` with, and whether it is of other roots. The
    /// save of the roots the settings walk now (`identity`), unless the roots come from the
    /// places (no folders given) and the save is of other roots with the same attributes:
    /// places changed while the app ran are changed in the index without building it again,
    /// and its save keeps the name it was made under (`Engine::change_places`), as it does
    /// when they changed while the app was closed. Such a save is opened as it is: what it
    /// holds outside the roots now is removed (`outside_roots`), and the catch-up walks the
    /// roots it lacks, which no journal mark names.
    fn saved_for_places(&self, dir: &Path, attrs: AttrSet) -> (Vec<u8>, bool) {
        let id = identity(&self.shared.roots(), attrs);
        if !self.shared.given.is_empty() {
            return (id, false);
        }
        match Store::saved_identity(dir) {
            Ok(saved) if saved != id && identity_attrs(&saved) == Some(attrs) => (saved, true),
            _ => (id, false),
        }
    }

    /// Save a freshly walked index in `dir`, replacing what is there, under the identity of
    /// the attributes its base keeps, and follow changes; in memory if it cannot be saved.
    pub(crate) fn save_and_follow(&self, dir: &Path, last: Arc<Snapshot>, w: Watch) {
        // The identity names what the base holds, never what the settings asked for: a save
        // named for a set its base does not keep would open with columns missing. The walk
        // builds with the set it read, so the two agree; if they ever did not, the index is
        // kept in memory rather than saved under a wrong name.
        let attrs = last.attrs();
        debug_assert_eq!(attrs, w.attrs, "the walk's base keeps the set it read");
        if attrs != w.attrs {
            let why = format!(
                "the index cannot be saved: it keeps attributes {:#x}, the settings ask for {:#x}",
                attrs.bits(),
                w.attrs.bits()
            );
            return self.follow(last, None, w, Some(why));
        }
        let id = identity(&self.shared.roots(), attrs);
        if !self.folder_answers() {
            let why = "the network drive does not answer; the index is kept in memory until the \
                       next start";
            return self.follow(last, None, w, Some(why.into()));
        }
        if let Some(why) = self.folder_unusable() {
            return self.follow(last, None, w, Some(why));
        }
        // The tiny profile's hold on the folder gives way to the store's own.
        lock(&self.shared.run).lock = None;
        // A save that cannot fit is not begun: it would fill the drive first, and the save
        // there, which it would replace, may still open at the next start.
        let need = room::Need::of(
            last.rows(),
            last.base().names().dictionary().len_bytes() as u64,
        );
        let there = limit::disk_use(dir).unwrap_or(0);
        if let Some(why) = self.no_space_for(need.store, there, dir) {
            return self.follow(last, None, w, Some(why));
        }
        let _floors = self.keep_floors(&[dir]);
        // The walk's snapshot is handed to the save, so that the index is not held twice while
        // it is saved (its rows moved to disk, its names compressed under a limit); the store's
        // snapshot keeps the times the walk listed share folders at, so that the first rescan
        // skips what did not change. The budget applies to its cache and readouts from now on.
        match Store::create_from(dir, &id, last, self.store_options(dir)) {
            Ok((store, snap)) => {
                tiny::retire_tiny(dir);
                *lock(&self.shared.pager) = Some(store.pager().clone());
                self.follow(snap, Some(store), w, None)
            }
            Err((e, last)) => self.follow(
                last,
                None,
                w,
                Some(format!("the index cannot be saved: {e}")),
            ),
        }
    }

    fn show_read_only(&self, snap: Arc<Snapshot>, why: String) {
        if self.shared.closing.load(Ordering::SeqCst) {
            return;
        }
        self.show_arc(with_folder_sizes(snap));
        self.report(None, Status::ReadOnly(why));
    }

    /// Run `walk` on a thread of its own and give what it returns, setting the status from how
    /// far it is meanwhile: `Finishing` once it is over, for what the caller does with it. Once
    /// the index path `id` must stop, the walk is cancelled and the answer is `None`: what a walk
    /// cut short found is not to be used.
    pub(crate) fn run_walk<T: Send + 'static>(
        &self,
        walking: &Walking,
        id: Option<u64>,
        status: impl Fn(Progress) -> Status,
        walk: impl FnOnce() -> T + Send + 'static,
    ) -> Option<std::thread::Result<T>> {
        // A walk of its own, though another may just have ended: a rebuild that could not be, say.
        self.report(id, status(Progress::Starting));
        // Dropped as the walk ends, however it does.
        let (running, ended) = std::sync::mpsc::channel::<()>();
        let job = oskit::spawn("walk", move || {
            let _running = running;
            walk()
        });
        let mut last = (Progress::Starting, None);
        while let Err(RecvTimeoutError::Timeout) = ended.recv_timeout(Duration::from_millis(100)) {
            if self.must_stop(id) {
                walking.cancel.store(true, Ordering::Relaxed);
            }
            let now = walking.now();
            // What a drive's table gives counts once its folders are gone through.
            let reading = ingest::admin::reading();
            if (now, reading) != last {
                last = (now, reading);
                self.report(id, status(now));
            }
        }
        walking.all_listed.store(true, Ordering::Relaxed);
        // One that listed nothing (its record of changes named none) has nothing to finish.
        if walking.now() != last.0 && walking.now() == Progress::Finishing {
            self.report(id, status(Progress::Finishing));
        }
        // The speed chosen for this walk ends with it (`set_speed`), here rather than in the
        // window that chose it: that one may be hidden or closed by now, or see the next walk
        // start before it saw this one end.
        self.shared.pace.set(Speed::Auto);
        let found = job.join();
        (!self.must_stop(id)).then_some(found)
    }

    /// Walk the roots, reporting progress and making each stage of the first index searchable
    /// as it is built; with `follow`, also the watcher that was on during the walk. Returns the
    /// last stage. `None` after setting a failed status. With `save`, a first index too large
    /// for the memory limit, or under Auto for half the room the process has
    /// (`limit::build_limit`), is saved there as it is built (`ingest::SaveFirst`), and the
    /// store comes back too: the snapshot is then that store's.
    ///
    /// Under the tiny profile, or when the index cannot fit otherwise, it goes straight into
    /// the tiny file (`room::FirstEnding` chooses once the walk has shown the tree's size).
    fn walk(
        &self,
        follow: bool,
        save: Option<&Path>,
        cause: Cause,
    ) -> Option<(Found, Option<Watch>)> {
        self.report(None, Status::Indexing(Progress::Starting));
        let (mut opt, gen) = self.watch_options();
        opt.admin = self.admin_reads(cause);
        let mut to = self.first_options();
        let walking = Walking::of(&mut opt);
        let attrs = opt.walk.settings.attributes.set();
        *lock(&self.shared.walk_attrs) = Some(attrs);
        let saved = Arc::new(Mutex::new(None));
        // Under a memory limit, or under Auto with too little memory for the staged build, a
        // first index past the bound is saved as it is built (docs/perf/build-memory.md).
        let bound = save.and_then(|_| {
            limit::build_limit(
                self.memory_settings().limit,
                || self.room(),
                self.shared.save_per_entry.load(Ordering::Relaxed),
            )
        });
        if save.is_some() {
            *lock(&self.shared.last_build_limit) = bound;
        }
        if let Some(dir) = save {
            // Without a bound the index is saved as it is built only when nothing else is
            // left (`room::FirstEnding`).
            let b = bound.unwrap_or(BuildLimit {
                limit: u64::MAX,
                per_entry: 0,
                grant: index_core::SPILL_OVER as u64,
            });
            let grant = usize::try_from(b.grant).unwrap_or(usize::MAX);
            // Under Auto the spill starts at the same grant (never later than without a bound).
            to.spill_over = to.spill_over.min(grant);
            to.save_first = Some(ingest::SaveFirst {
                dir: dir.to_path_buf(),
                identity: identity(&self.shared.roots(), attrs),
                store: self.store_options(dir),
                limit: b.limit,
                per_entry: b.per_entry,
                grant,
                saved: saved.clone(),
            });
        }
        let ending = save.map(|dir| Arc::new(self.first_ending(dir, bound)));
        let staged = self.memory_settings().profile != Profile::Tiny
            || ending.as_ref().is_none_or(|e| !e.tiny_allowed);
        let _floors = save.map(|dir| {
            let scratch = to.scratch();
            self.keep_floors(&[dir, &scratch])
        });
        if let (Some(dir), Some(e)) = (save, &ending) {
            to.ending = Some(e.clone());
            to.tiny_first = Some(self.tiny_out(dir, attrs, gen));
        }
        to.build = build_options(attrs, self.packed());
        let roots = self.shared.roots();
        let engine = self.clone();
        let status = Status::Indexing;
        to.all_listed = Some(walking.all_listed.clone());
        let walked = self.run_walk(
            &walking,
            None,
            status,
            move || -> Result<(ingest::First, Option<ingest::Watcher>), String> {
                let mut stage = |s: Snapshot| engine.show_stage(s);
                if follow {
                    let w = ingest::Watcher::new(&roots, &opt).map_err(|e| e.to_string())?;
                    let on_stage: Option<&mut dyn FnMut(Snapshot)> =
                        if staged { Some(&mut stage) } else { None };
                    let last = w.walk_first(&to, on_stage).map_err(|e| e.to_string())?;
                    Ok((last, Some(w)))
                } else {
                    let last = ingest::walk_staged(&roots, &opt.walk, &to, &mut stage)
                        .map_err(|e| e.to_string())?;
                    Ok((ingest::First::Index(Box::new(last)), None))
                }
            },
        );
        match walked? {
            Ok(Ok((last, w))) => {
                let store = lock(&saved).take();
                let found = match (last, store) {
                    (ingest::First::Index(s), Some(store)) => {
                        Found::Saved(Arc::new(*s), Box::new(store))
                    }
                    (ingest::First::Index(s), None) => Found::Built(Arc::new(*s)),
                    (ingest::First::Tiny(_), _) => {
                        Found::Tiny(ending.and_then(|e| e.lock.lock().unwrap().take()))
                    }
                };
                Some((found, w.map(|w| Watch { w, gen, attrs })))
            }
            Ok(Err(e)) => {
                self.report(None, Status::Failed(e));
                None
            }
            Err(_) => {
                self.report(None, Status::Failed("the walker panicked".into()));
                None
            }
        }
    }

    /// Walk the roots and install the result: following changes in memory with `follow`
    /// (`unsaved` says why it is not saved, if it should have been), or once, read-only.
    fn walk_and_install(&self, follow: bool, unsaved: Option<String>, cause: Cause) {
        let Some((Found::Built(snap), watcher)) = self.walk(follow, None, cause) else {
            return;
        };
        match watcher {
            Some(w) => self.follow(snap, None, w, unsaved),
            // Nothing will change this index, so it needs no writer.
            None => self.show_read_only(snap, "walked once; changes are not followed".into()),
        }
    }

    /// Install a first index built from `w`'s walk and attach `w` to follow changes. Ready
    /// at install: the watcher has held every change since before the walk.
    pub(crate) fn follow(
        &self,
        snap: Arc<Snapshot>,
        store: Option<Store>,
        w: Watch,
        unsaved: Option<String>,
    ) {
        let ready = Status::Ready {
            entries: 0,
            unsaved: None,
        };
        let saved = store.is_some();
        if let Some(n) = self.install_owned(snap, store, ready, unsaved) {
            if self.attach(n, w.w, w.gen, true) && saved {
                self.tiny_soon(n);
            }
        }
    }

    /// Watch options with the current settings, and the settings' generation.
    pub(crate) fn watch_options(&self) -> (ingest::WatchOptions, u64) {
        let mut opt = ingest::WatchOptions::default();
        // Walks after the first one run behind an index that answers searches.
        opt.background = Some(self.shared.low_priority.clone());
        opt.walk.pace = Some(self.shared.pace.clone());
        opt.walk.failures = Some(lock(&self.shared.failures).clone());
        let searched = Arc::downgrade(&self.shared.searched);
        opt.searched = Some(ingest::Searched::new(move || {
            searched.upgrade().map_or(Duration::MAX, |a| a.quiet_for())
        }));
        let gen = {
            let s = lock(&self.shared.settings);
            opt.walk.settings = s.now.clone();
            opt.share_rescan = s.now.share_rescan();
            s.gen
        };
        // A place marked Index that is gone waits, rather than failing the others; a folder
        // named by the caller that is not there fails, as a mistyped one should.
        opt.walk.roots_are_places = self.shared.given.is_empty();
        opt.walk.skip.extend(self.own_files());
        opt.sharing = self.sharing();
        (opt, gen)
    }

    /// Whether a walk for `cause` may read the drives' own tables with administrator rights
    /// (`may_ask`), and the most memory that may take.
    pub(crate) fn admin_reads(&self, cause: Cause) -> Option<u64> {
        let on = lock(&self.shared.settings).now.admin_access;
        let damaged = lock(&self.shared.damaged).is_some();
        let ask = may_ask(on, cause, damaged);
        #[cfg(test)]
        lock(&self.shared.may_ask).push(ask);
        (ask && ingest::admin::available())
            .then(|| most_for_tables(self.memory_settings().limit.bytes(), self.room()))
    }

    /// Whether a drive that the person has measured just now may be read by its own table
    /// (`MeasureOptions::admin`), as the setting for that says, and the most memory it may take.
    pub fn admin_measures(&self) -> Option<u64> {
        self.admin_reads(Cause::Asked)
    }

    /// How a first index is built with the current settings.
    pub(crate) fn first_options(&self) -> ingest::FirstOptions {
        let limit = self.memory_settings().limit.bytes();
        let (rows, names) = limit::placement(self.profile_there(), self.on_slow_drive());
        ingest::FirstOptions {
            // The spill and scratch files go beside the saved index when the temporary folder
            // is a tmpfs, where they would stay in RAM (docs/perf/build-memory.md).
            scratch_on_disk: self.shared.store_dir(),
            // Under a memory limit it holds no more than the budget's build grant.
            spill_over: index_core::Budget::new(limit)
                .build_grant()
                .map_or(index_core::SPILL_OVER, |g| {
                    usize::try_from(g).unwrap_or(usize::MAX)
                }),
            // Names the save would compress are compressed before the rest of the base is
            // built, so that the build never holds them raw beside its working tables.
            names_over: names.first_build_over(limit),
            // So are rows the save would page: put on disk as the build finishes them.
            rows_over: rows
                .first_build_over(limit)
                .map(|over| (over, index_core::Pager::new(index_core::Budget::new(limit)))),
            ..Default::default()
        }
    }

    /// What is never indexed: the index itself, and the settings files older versions keep
    /// beside it, with the `.tmp` names those wrote them under first. A saved index is known by
    /// this list (`tiny_identity`, the watcher's settings key): another one would have every
    /// index walked again.
    pub(crate) fn own_files(&self) -> Vec<PathBuf> {
        let mut own: Vec<PathBuf> = self.shared.store_dir().into_iter().collect();
        for f in [&self.shared.settings_file, &self.shared.memory_file] {
            let beside = f.iter().map(|f| &f.beside);
            own.extend(beside.flat_map(|p| [p.clone(), p.with_extension("tmp")]));
        }
        own
    }

    /// Remove what a crash left of writes to the settings files, `older` than that, which walks
    /// would find, as they know only the files' own names (`own_files`); and to the notes beside
    /// the index.
    pub(crate) fn clear_unfinished(&self, older: Duration) {
        let settings = [&self.shared.settings_file, &self.shared.memory_file];
        let dir = self.shared.store_dir();
        let notes = [FAILED, LEFT_OFF, SHARED_ON];
        let notes = dir.iter().flat_map(|d| notes.map(|n| d.join(n)));
        let notes: Vec<PathBuf> = notes.collect();
        for p in settings
            .into_iter()
            .flatten()
            .map(|f| &f.path)
            .chain(&notes)
        {
            oskit::file::clear_unfinished(p, older);
        }
    }

    /// Make `base` the searchable index and start a writer thread for it, returning the feed
    /// that changes go through. The writer is the caller's: it ends when the caller drops
    /// the feed and its clones, and `shutdown` does not wait for it. Replaces any earlier
    /// index, stopping the engine's own watcher and writer for it; never waits for an
    /// earlier writer.
    #[doc(hidden)]
    pub fn install(&self, base: Base) -> Feed {
        let snapshot = Snapshot::new(Arc::new(base));
        self.install_snapshot(snapshot, WriterOptions::default())
    }

    /// As `install`, from a snapshot already made, such as one loaded from disk, with a
    /// writer that uses `opt`. For tests and benchmarks.
    #[doc(hidden)]
    pub fn install_snapshot(&self, snapshot: Snapshot, opt: WriterOptions) -> Feed {
        let next = Next::new(Arc::new(snapshot), opt);
        let mut r = lock(&self.shared.run);
        // The caller holds the feed and so decides when this writer ends: it is not joined.
        let (feed, _detached, before) = self.start(next, None);
        let old = std::mem::take(&mut *r);
        r.writers = old.writers;
        self.begin(Status::Ready {
            entries: 0,
            unsaved: None,
        });
        drop(r);
        drop(before);
        drop(old.watch);
        drop(old.feed);
        feed
    }

    /// Install a snapshot the engine keeps up to date itself, saving through `store` when
    /// given, with `status`. Returns the install's number; `None` once `shutdown` began, and
    /// then nothing is started.
    fn install_owned(
        &self,
        snapshot: Arc<Snapshot>,
        store: Option<Store>,
        status: Status,
        unsaved: Option<String>,
    ) -> Option<u64> {
        let attrs = snapshot.attrs();
        if self.shared.closing.load(Ordering::SeqCst) {
            return None;
        }
        let next = Next::new(snapshot, WriterOptions::default());
        let mut r = lock(&self.shared.run);
        if self.shared.closing.load(Ordering::SeqCst) {
            return None;
        }
        let (feed, join, before) = self.start(next, store);
        let mut old = std::mem::take(&mut *r);
        r.feed = Some(feed);
        r.unsaved = unsaved;
        r.attrs = attrs;
        r.writers = std::mem::take(&mut old.writers);
        r.writers.push(join);
        let n = self.begin(status);
        drop(r);
        drop(before);
        drop(old);
        Some(n)
    }

    /// Make `index` what searches read, or nothing. Returns the one before, which the caller
    /// lets go of once it holds no lock: it may be hundreds of megabytes to free.
    #[must_use]
    pub(crate) fn set_index(&self, index: Option<Index>) -> Option<Index> {
        std::mem::replace(&mut *lock(&self.shared.index), index)
    }

    /// Start `next`'s writer thread, saving through `store` when given, and make it the
    /// searchable index. Called with the run lock held. Returns the feed, a function that waits
    /// for the thread, and the index before (`set_index`).
    fn start(
        &self,
        next: Next,
        store: Option<Store>,
    ) -> (Feed, Box<dyn FnOnce() + Send>, Option<Index>) {
        let Next {
            index,
            writer,
            publisher,
        } = next;
        let changes = self.shared.changes.clone();
        index.cell.on_publish(Arc::new(move || changes.ring()));
        let (feed, join): (Feed, Box<dyn FnOnce() + Send>) = match store {
            Some(store) => {
                let (f, t) = spawn_saved(writer, publisher, store, ThreadOptions::default());
                (f, Box::new(move || drop(t.join())))
            }
            None => {
                let (f, t) = spawn(writer, publisher, ThreadOptions::default());
                (f, Box::new(move || drop(t.join())))
            }
        };
        let old = self.set_index(Some(index));
        self.shared.changes.ring();
        (feed, join, old)
    }
}

/// A watcher, and the settings it walked with: their generation, and the optional attributes
/// of the index built from its walk.
pub(crate) struct Watch {
    pub(crate) w: ingest::Watcher,
    pub(crate) gen: u64,
    pub(crate) attrs: AttrSet,
}

/// How the engine builds a base: the defaults, keeping `attrs`, packed when the memory
/// profile asks for it (`Engine::packed`).
pub(crate) fn build_options(attrs: AttrSet, packed: bool) -> BuildOptions {
    let mut opt = BuildOptions::default();
    opt.attrs = attrs;
    opt.packed = packed;
    opt
}
