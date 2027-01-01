//! The engine interface: the one surface the window and the command line use.
//! Clients never touch a snapshot, a column or the writer.
//!
//! Shape:
//! - `Engine::new(roots)` makes an engine with nothing indexed; `Engine::open(roots)` also
//!   starts indexing in the background and returns at once.
//! - `search(text, sort)` parses and pins the current snapshot into a `Handle`. It never
//!   waits on indexing. Rows and counts are read from the handle, so every window of one handle
//!   is consistent with every other.
//! - `generation()` changes whenever the data or the status does; `wait_change` blocks a
//!   client's own background thread until it does. A client re-runs its query on a change.
//! - `act(row)` confirms a row still exists and gives the exact path to open or reveal.
//!
//! Paths: every root is stored as its full path components under the index's root folder, so
//! `/home/u` is `home`, `u` and `C:\Users` is `C:`, `Users`. Names are the bytes of
//! `OsStr::as_encoded_bytes`. Modified times are Unix seconds.

pub mod apps;
mod catch_up;
pub mod content;
mod copies;
mod folder;
mod handle;
mod identity;
pub mod layout;
mod left_off;
mod limit;
mod memory;
mod overview;
pub mod pages;
mod pattern;
mod prefault;
mod profile;
pub mod query;
mod rebuild;
mod room;
mod rows;
mod search;
mod settings_files;
mod share_listings;
mod similar;
mod space;
mod start;
mod status;
mod tiny;
mod trim;
mod usage;
mod users;

pub use apps::{App, AppHit, APPS_SHOWN};
pub use content::{
    ContentProgress, Guard as ContentGuard, KnownFiles, KnownInside, Recall, Recalled, TextSource,
    TextWords, Unread,
};
pub use folder::{index_folder_path, IndexFolder};
pub use handle::{Count, Handle, TypeCounts};
pub use identity::{default_index_dir, indexed_before, usage_path};
pub use index_core::fuzzy;
pub use index_core::{fold_char, fold_name, AttrSet, Feed, Fold, QueryWatch};
/// What takes administrator rights: reading whole drives (`IndexSettings::admin_access`) and
/// larger change journals (`Engine::journal_reach`).
pub use ingest::admin;
pub use ingest::{
    drives, drives_after, lower_this_thread, may_fetch, measure, on_spinning_disk, real_roots,
    remote, Attributes, Background, CheckHow, CheckNow, Drive, EverythingWhy, FailedFolders,
    FailureKind, FlightNow, FolderFailure, IndexSettings, Indexed, JournalReach, Limit, Measure,
    MeasureOptions, MeasuredFile, MeasuredFolder, Place, Share, ShareNow, Shares, Speed,
    StartCheck, Sums, WalkNow, WalkReport, WatchRoom, WhyWalked,
};
pub use limit::{HardDriveNeed, MemoryLimit, MemorySettings, Profile, SlowDrive};
pub use memory::{
    private_resident_memory, process_memory, trim_allocator, IndexMemory, ProcessMemory,
};
pub use overview::{Overview, PlaceCounts, Storage};
pub use query::{
    is_separator, parse, FileType, Flags, KindFilter, NameExpr, NamePattern, Owner, ParseError,
    PatternForm, Query,
};
pub use rows::{act, components, path_from_bytes, path_of, ActError, Row};
pub use search::{NotIndexed, Sort, SortBy, Unanswered};
pub use settings_files::{memory_settings_path, settings_dir, settings_path};
pub use similar::{SimilarRow, SIMILAR_ROWS};
pub use space::{ExtTotal, Lens, Space, SpaceChild, SpaceFolder, SpaceItem, SpaceKind, SpaceWhat};
pub use status::{CatchUpReport, Listed, Progress, SettingsProblem, Status};
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub use trim::ARENA_MAX;
pub use trim::{ask_for_trim, tune_allocator, MMAP_THRESHOLD};
pub use usage::jump::{fold_keywords, jump_matches, Jump};
pub use usage::rank::{TopHit, UsedItem, Why};
pub use usage::replay::Replay;
pub use usage::{key_of_text, Use, LONG_HALF_LIFE_DAYS, SHORT_HALF_LIFE_DAYS};

use handle::{Hits, Pinned, Tab};
use identity::{identity, FAILED};
use index_core::{Cell, CellKind, LiveRow, Publisher, Reader, Snapshot, TinyView};
use limit::BuildLimit;
use oskit::{lock, now};
use rows::{os, row};
use search::ShownNames;
use settings_files::SettingsFile;
use start::{build_options, use_own_smb_client, walk_roots, Watch};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use trim::{trim_when_idle, IDLE_TRIM};

struct Index {
    cell: Arc<Cell<Snapshot>>,
    reader: Reader<Snapshot>,
}

impl Index {
    fn of(snapshot: Arc<Snapshot>) -> (Publisher<Snapshot>, Index) {
        let version = snapshot.version();
        let (publisher, cell) = Cell::new(snapshot, version, READER_SLOTS, CellKind::LockFree);
        let reader = Cell::reader(&cell).expect("a new cell has free slots");
        (publisher, Index { cell, reader })
    }
}

/// What the engine runs to keep an index it installed itself up to date. Index paths and
/// `shutdown` change it under one lock, so a path either attaches before shutdown takes what
/// it attached, or sees `closing` and starts nothing.
#[derive(Default)]
pub(crate) struct Running {
    /// The engine's own feed into the installed writer. Index paths clone it only while they
    /// send, never while they walk; shutdown drops it, so the writer ends once they stop.
    feed: Option<Feed>,
    /// Follows changes into the installed index; dropping it stops watching.
    watch: Option<ingest::WatchHandle>,
    /// Where `watch` sends: the writer, or the tiny profile's live layer. Closed with it.
    route: Option<Arc<tiny::Route>>,
    /// The writer threads the engine started for itself, joined at shutdown so that their
    /// last checkpoint is written. A writer started by the public `install` is the caller's,
    /// ends when the caller drops its feed, and is not here.
    writers: Vec<Box<dyn FnOnce() + Send>>,
    /// Why the installed index is not saved, when the engine was given a folder to save it in.
    unsaved: Option<String>,
    /// The settings generation `watch` walked with.
    watch_gen: u64,
    /// The optional attributes the installed index keeps, as its saved identity names them.
    attrs: AttrSet,
    /// The save folder, owned while the tiny profile reads its file there and no store does.
    lock: Option<index_core::FolderLock>,
}

/// What an engine reads of the machine and the index, set by the `Engine::pretend_*` of each
/// field; `None` reads the real one.
#[derive(Default)]
struct Pretend {
    index_bytes: Option<u64>,
    room: Option<u64>,
    total_memory: Option<u64>,
    free_space: Option<index_core::FreeSpace>,
}

/// What the clones of an engine and its threads share.
///
/// A thread that takes several of the locks takes them in this order: `stopping`, `restarting`,
/// `folder_use`, `to_tiny`, `reindexing` and `ending`, each held for as long as what it names
/// takes; then `run`, then `status`, then any other. Of those, `pager` comes before `damaged`.
struct Shared {
    /// The folders the caller named (the command line), which replace the places marked
    /// Index; empty to walk the places (`ingest::walk_roots`).
    given: Vec<PathBuf>,
    /// The folders walked now, which name the save (`identity`). They change when new
    /// settings change the places marked Index, through a rebuild (`reindex`).
    roots: Mutex<Vec<PathBuf>>,
    /// Whether accents count in searches (`false`: "resume" finds "résumé"). Case never does.
    match_accents: AtomicBool,
    /// Folder names as the system shows them, with the name each folder has on disk
    /// (`set_shown_names`).
    shown_names: Mutex<ShownNames>,
    /// What reads files' text for `content:` searches, and when a scan asks first
    /// (`set_text_source`).
    text_source: Mutex<Option<(Arc<dyn TextSource>, ContentGuard)>>,
    /// Files the last such searches found not to match.
    content_memory: Arc<content::Memory>,
    /// Held while the usage history's file is read for the first time.
    usage_read: Mutex<()>,
    /// The usage history: in memory until `attach_history` names its file.
    usage: Mutex<usage::Usage>,
    /// The apps the system's menu lists (`apps`).
    apps: apps::Catalog,
    index: Mutex<Option<Index>>,
    /// Set while a summon prefault runs (`Engine::prefault`).
    prefaulting: Arc<AtomicBool>,
    status: Mutex<Status>,
    /// Bumped on every status change and every install (`Shared::bump`).
    events: AtomicU64,
    /// Rung whenever `generation()` may have changed, for `wait_change`.
    changes: Arc<Signal>,
    /// Where the index is saved unless a folder was chosen for it; `None` keeps it in memory
    /// only.
    home_dir: Option<PathBuf>,
    /// Where the index is saved now (`Shared::store_dir`).
    store_dir: Mutex<Option<PathBuf>>,
    /// The folder chosen for the index, and why it is not used (`folder`). Saved
    /// under `folder_use`.
    folder: Mutex<folder::Kept>,
    /// Held while the index is moved or another folder for it is looked at, which may take
    /// long: never waited for by the window's thread, which reads `folder`.
    folder_use: Mutex<()>,
    /// Held by `index_if_stopped`.
    restarting: Mutex<()>,
    run: Mutex<Running>,
    /// Held while a rebuild ends the old index's threads, whose handles it has taken out of
    /// `run`. Taken before `run`, never while holding it.
    ending: Mutex<()>,
    /// Held by `shutdown`, so that a second call returns no sooner than the save is done.
    stopping: Mutex<()>,
    /// Set by `shutdown`, first and for good. Index paths then install nothing, attach no
    /// watcher, send nothing more and report no status.
    closing: AtomicBool,
    /// Set by `catch_up_without_walking`: every path that would walk a root whole (a first
    /// index, a rebuild, a save that does not open as it is, a root the system's record of
    /// changes cannot answer for) stops instead, with a `Status::Failed` saying why.
    catch_up_only: AtomicBool,
    /// Set by `open_saved_for_window`, until the catch-up waited once: `after_first_search`.
    window_first: AtomicBool,
    /// Counts installs, under the status lock. An index path keeps the number of the install
    /// it made and stops once a later install has replaced it.
    installs: AtomicU64,
    /// The indexing settings in use. The window's thread takes this lock at every change to the
    /// index, so nothing waits for the disk under it.
    settings: Mutex<Settings>,
    /// Held while new ones are saved and put in use: one call at a time, so that the file never
    /// holds other settings than those in use, with `settings` free to read for as long as the
    /// disk takes.
    settings_saving: Mutex<()>,
    /// Where the settings are saved, when there is a save folder.
    settings_file: Option<SettingsFile>,
    /// The memory limit and profile, and why the saved ones could not be read.
    memory: Mutex<(MemorySettings, Option<String>)>,
    /// Held while new ones are saved: one save at a time, with `memory` free to read for as
    /// long as the disk takes.
    memory_saving: Mutex<()>,
    /// The page cache and budget of the saved index the engine owns, once opened: a new
    /// limit applies to it at once; a new profile at the next opening.
    pager: Mutex<Option<index_core::Pager>>,
    /// What makes the save folder's drive slow, once probed (`Engine::slow_drive`).
    slow_drive: Mutex<Option<Option<SlowDrive>>>,
    /// A thread waits for the chosen folder's drive (`Engine::wait_for_folder`).
    folder_awaited: AtomicBool,
    /// Where the memory settings are saved, when there is a save folder.
    memory_file: Option<SettingsFile>,
    /// The profile the index was last laid out by (opened, created or fully built); a
    /// new choice waits for the next of those (`Engine::profile_in_use`).
    laid_out: Mutex<Profile>,
    /// The tiny profile's index, once searches read it instead of the installed one.
    tiny: Mutex<Option<Arc<TinyView>>>,
    /// The folder totals of the tiny file, while a `Space` holds them (`space`).
    tiny_totals: Mutex<std::sync::Weak<index_core::TinyTotals>>,
    /// Why the tiny profile is not in use although chosen (a hard drive, a failed write).
    tiny_problem: Mutex<Option<String>>,
    /// A switch to the tiny profile failed: not tried again until the next start or change of
    /// the memory settings.
    tiny_failed: AtomicBool,
    /// Whether the tiny file cannot be opened, for tests.
    #[cfg(test)]
    tiny_unreadable: AtomicBool,
    /// Views of the live layer published for searches (`LiveSink::settle`).
    tiny_views: AtomicU64,
    /// The tiny file open now.
    tiny_file: Mutex<Option<PathBuf>>,
    /// The identity the tiny file is written again with: that of the settings the live
    /// layer has caught up with (`Engine::tiny_identity`).
    tiny_id: Mutex<Option<Vec<u8>>>,
    /// The tiny file just opened, with no change over it yet: the next catch-up's walk
    /// compares with it (`ingest::Baseline`). Taken by that catch-up, whatever it does.
    tiny_baseline: Mutex<Option<Arc<index_core::Tiny>>>,
    /// How the last run left the shares: for the next catch-up, whatever it does.
    left_off: Mutex<Option<left_off::Left>>,
    /// The tiny file and the changes over it, as the thread that followed them ended with
    /// every one it was sent.
    tiny_layer: Mutex<Option<index_core::TinyLive>>,
    /// What the watcher tells as it stops, in place of its own.
    #[cfg(test)]
    pretend_left: Mutex<Option<ingest::LeftOff>>,
    /// Set by `catch_up_once`: the catch-up checks the shares too before it is done, since no
    /// watcher stays to do it.
    one_shot: AtomicBool,
    /// See `tiny_rewrites`, `tiny_rewrite_soon`.
    tiny_rewrites: AtomicU64,
    tiny_rewrite_now: AtomicBool,
    /// What the last full walk left out.
    walk_report: Mutex<Option<WalkReport>>,
    /// The folders the walks feeding the current index could not list, and why
    /// (`Engine::failed_folders`). A rebuild walks with a log of its own, put here only when
    /// its index is installed: the old index's watcher keeps its own meanwhile, and a rebuild
    /// that is not used leaves that one as it was.
    failures: Mutex<Arc<ingest::Failures>>,
    /// How the last restart catch-up went.
    catch_up: Mutex<Option<CatchUpReport>>,
    /// Held while the index is built or walked again, so that two walks never mix.
    reindexing: Mutex<()>,
    /// Held while the index is switched to the tiny file: two would write the same one.
    to_tiny: Mutex<()>,
    /// The settings' `background`, read by walks as they start, so that a change applies
    /// without walking again.
    low_priority: Arc<AtomicBool>,
    /// The indexing speed the person chose (`set_speed`), read by every walk as it runs.
    pace: Arc<ingest::Pace>,
    /// How many index paths run now (`Engine::job`).
    jobs: AtomicUsize,
    /// The optional attributes the walk in progress reads for an index of its own, when it makes
    /// one (`walk_attrs`).
    walk_attrs: Mutex<Option<AttrSet>>,
    /// Bytes per entry a first build is taken to hold, against the memory limit, to decide
    /// whether to save it as it is built (`ingest::SaveFirst`); tests set more.
    save_per_entry: AtomicU64,
    /// First indexes saved as they were built, for tests.
    first_saves: AtomicU64,
    /// What tests and benchmarks have the engine take the machine for.
    pretend: Mutex<Pretend>,
    /// Why the changes over the tiny file are not being written into it, while that lasts.
    tiny_unsaved: Mutex<Option<String>>,
    /// The bound the last first build ran under (`limit::build_limit`), for tests and
    /// benchmarks.
    last_build_limit: Mutex<Option<BuildLimit>>,
    wait_for_idle: Arc<AtomicBool>,
    /// When a search last asked for anything: the audit makes way while searches run.
    searched: Arc<Activity>,
    /// Why the saved index failed its audit, until a rebuild replaces it.
    damaged: Mutex<Option<String>>,
    /// Every status set, in order, for tests that check the order.
    #[cfg(test)]
    history: Mutex<Vec<Status>>,
    /// While set, a rebuild's walk counts as not whole for this reason, as for a share out of
    /// reach: tests cannot take one offline from here.
    #[cfg(test)]
    unwhole: Mutex<Option<String>>,
    /// What an index may lack (`Engine::lag`): only Windows tells what is online only, so
    /// tests take another attribute for it.
    #[cfg(test)]
    lag: Mutex<AttrSet>,
    /// While set, the audit of an opened save reports this damage: tests cannot make a save
    /// that opens and fails its audit from here.
    #[cfg(test)]
    fail_audit: Mutex<Option<String>>,
    /// Whether Windows might have asked for administrator rights before each walk so far
    /// (`Engine::admin_reads`), which it never does in a test.
    #[cfg(test)]
    may_ask: Mutex<Vec<bool>>,
}

/// When searches last did anything, and how many are doing something now, for work that
/// makes way for them.
struct Activity {
    epoch: Instant,
    /// Milliseconds from `epoch` to the last search's last call, plus one; 0 for never.
    last: AtomicU64,
    /// Search calls running now (`enter`).
    running: AtomicUsize,
    /// The thread that trims memory once searches go quiet (`trim_when_idle`), which sleeps
    /// until one is made.
    trimmer: OnceLock<std::thread::Thread>,
}

impl Drop for Activity {
    fn drop(&mut self) {
        self.wake_trimmer();
    }
}

/// A search call running, from `Activity::enter` until dropped.
struct Busy<'a>(&'a Activity);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        self.0.running.fetch_sub(1, Ordering::Relaxed);
        self.0.touch();
    }
}

impl Activity {
    fn new() -> Activity {
        Activity {
            epoch: Instant::now(),
            last: AtomicU64::new(0),
            running: AtomicUsize::new(0),
            trimmer: OnceLock::new(),
        }
    }

    fn touch(&self) {
        let ms = self.epoch.elapsed().as_millis() as u64 + 1;
        self.last.fetch_max(ms, Ordering::Relaxed);
        self.wake_trimmer();
    }

    fn wake_trimmer(&self) {
        if let Some(t) = self.trimmer.get() {
            t.unpark();
        }
    }

    /// A search call starts; it runs until the guard is dropped.
    fn enter(&self) -> Busy<'_> {
        self.touch();
        self.running.fetch_add(1, Ordering::Relaxed);
        Busy(self)
    }

    /// Whether a search call is running now, or one ended less than `grace` ago.
    fn busy(&self, grace: Duration) -> bool {
        self.running.load(Ordering::Relaxed) > 0 || self.quiet_for() < grace
    }

    /// How long no search has done anything.
    fn quiet_for(&self) -> Duration {
        match self.last.load(Ordering::Relaxed) {
            0 => Duration::MAX,
            ms => self
                .epoch
                .elapsed()
                .saturating_sub(Duration::from_millis(ms - 1)),
        }
    }
}

impl Shared {
    fn roots(&self) -> Vec<PathBuf> {
        lock(&self.roots).clone()
    }
}

/// The indexing settings in use.
struct Settings {
    now: IndexSettings,
    /// How many times they were set: a walk with older settings than the latest is walked
    /// again.
    gen: u64,
    /// Why the saved settings could not be read, until `set_settings` replaces them.
    error: Option<String>,
    /// Why the index does not keep the attributes these settings ask for: building it again
    /// for them failed. Until `set_settings` is called again or a rebuild succeeds. Nothing
    /// tries again on its own when a share comes back: the watcher does not tell the engine
    /// (and on Linux does not look for an unreachable root again), so it waits for
    /// `set_settings`, even with the same settings, or the next start.
    not_applied: Option<String>,
}

impl Shared {
    /// Whether the index path that made install `id` must stop.
    fn stopped(&self, id: u64) -> bool {
        self.closing.load(Ordering::SeqCst) || self.installs.load(Ordering::SeqCst) != id
    }

    /// The only way a status comes to be told. What it lets through is `Status::then`'s to say;
    /// a path that reports anything else is at fault, which every test that indexes shows.
    fn put_status(&self, at: &mut Status, s: Status) {
        let told = at.then(s.clone());
        debug_assert_eq!(told, s, "reported after {at:?}");
        debug_assert!(
            s.progress().is_none() || self.jobs.load(Ordering::SeqCst) > 0,
            "{s:?} reported outside of a job"
        );
        #[cfg(test)]
        lock(&self.history).push(told.clone());
        *at = told;
        self.bump();
    }

    /// Wait until `seen`, which a publish makes true and rings for; false once install `id`
    /// must stop.
    fn published(&self, id: u64, seen: impl Fn() -> bool) -> bool {
        while !seen() {
            if self.stopped(id) {
                return false;
            }
            // Not every stop rings, so it is looked for now and then.
            let end = Instant::now() + Duration::from_millis(100);
            self.changes.wait(end, || seen() || self.stopped(id));
        }
        true
    }

    /// Count an event, and wake whoever waits for a change.
    fn bump(&self) {
        self.events.fetch_add(1, Ordering::Release);
        self.changes.ring();
    }
}

/// Wakes the threads in `Engine::wait_change`, so that a client sleeps until the index or the
/// status changes instead of asking on a timer.
#[derive(Default)]
struct Signal {
    lock: Mutex<()>,
    rung: Condvar,
}

impl Signal {
    /// Wake every waiter. Taking the lock first means a waiter is either before its check of
    /// the generation, and sees the change, or already asleep, and is woken.
    fn ring(&self) {
        drop(lock(&self.lock));
        self.rung.notify_all();
    }

    /// Wait until `done`, or until `end`: asked again at each ring.
    fn wait(&self, end: Instant, mut done: impl FnMut() -> bool) {
        let mut held = lock(&self.lock);
        while !done() {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            held = match self.rung.wait_timeout(held, left) {
                Ok((held, _)) => held,
                Err(poisoned) => poisoned.into_inner().0,
            };
        }
    }
}

/// The engine. Cheap to clone; every clone is the same engine.
#[derive(Clone)]
pub struct Engine {
    shared: Arc<Shared>,
}

/// An engine that may have gone (`Engine::downgrade`).
#[derive(Clone)]
pub struct WeakEngine(std::sync::Weak<Shared>);

impl WeakEngine {
    /// The engine, while anything else keeps it.
    pub fn upgrade(&self) -> Option<Engine> {
        self.0.upgrade().map(|shared| Engine { shared })
    }
}

/// How long `shutdown` waits for the watcher: as a rule it ends within milliseconds, or, while
/// it lists a folder on a share that does not answer, only when the system gives that up, which
/// can take minutes.
const WATCHER_STOP: Duration = Duration::from_secs(2);

/// How many readers may pin at once: one per client thread is plenty.
const READER_SLOTS: usize = 64;

impl Engine {
    /// An engine for these roots with nothing indexed and nothing started.
    pub fn new(roots: Vec<PathBuf>) -> Engine {
        Engine::build(roots, None)
    }

    /// An engine whose index is saved in `dir`, with nothing started. A later `index_now`
    /// opens what is saved there, searchable at once, and catches up with the disk.
    pub fn saved(roots: Vec<PathBuf>, dir: PathBuf) -> Engine {
        Engine::build(roots, Some(dir))
    }

    fn build(roots: Vec<PathBuf>, home_dir: Option<PathBuf>) -> Engine {
        let kept = home_dir.as_deref().map(folder::Kept::load);
        let kept = kept.unwrap_or_default();
        let store_dir = home_dir.as_deref().map(|h| kept.choice.now(h));
        let settings_file = home_dir.as_deref().map(SettingsFile::indexing);
        let settings_from = settings_file.as_ref().map(SettingsFile::to_read);
        // Settings that cannot be read: index with the defaults, say why in `settings_problem`,
        // and leave the file for the person to see until they set new settings.
        let found = settings_from.is_some_and(Path::exists);
        let (mut now, error) = match settings_from.map(|p| (p, IndexSettings::load(p))) {
            None => (IndexSettings::default(), None),
            Some((_, Ok(s))) => (s, None),
            Some((p, Err(e))) => (
                IndexSettings::default(),
                Some(format!(
                    "the settings in {} cannot be read ({e}); the defaults are used until \
                     settings are set",
                    p.display()
                )),
            ),
        };
        // Places start from the home folder, once: with no settings saved since places
        // (`IndexSettings::before_places`, or no file at all). An app from before places
        // walked the home folder and every share mounted below it, and saved its settings
        // only when they were set, so an index it saved counts as much as its file: that
        // walk goes on (`ingest::upgraded`). Saved at once, so that a share mounted later is
        // not taken in by a later start. Settings that cannot be read are left for the person
        // to see: the places are made as for a file from before them, and not saved.
        if roots.is_empty() && (now.before_places || !found || error.is_some()) {
            if let Some(home) = oskit::dirs::home() {
                let ran_before = found || store_dir.as_deref().is_some_and(indexed_before);
                now.places = if ran_before {
                    ingest::upgraded(&now.places, &home)
                } else {
                    vec![ingest::Place::index(home)]
                };
                now.before_places = false;
                if let (Some(f), None) = (&settings_file, &error) {
                    let _ = now.save(&f.path);
                }
            }
        }
        let walked = walk_roots(&now, &roots);
        let memory_file = home_dir.as_deref().map(SettingsFile::memory);
        let memory_from = memory_file.as_ref().map(SettingsFile::to_read);
        let memory = match memory_from.map(|p| (p, MemorySettings::load(p))) {
            None => (MemorySettings::default(), None),
            Some((_, Ok(m))) => (m, None),
            Some((p, Err(e))) => (
                MemorySettings::default(),
                Some(format!(
                    "the memory settings in {} cannot be read ({e}); the defaults are used \
                     until they are set",
                    p.display()
                )),
            ),
        };
        let low_priority = Arc::new(AtomicBool::new(now.background.low_priority));
        use_own_smb_client(&now);
        let wait_for_idle = Arc::new(AtomicBool::new(now.background.wait_for_idle));
        let engine = Engine {
            shared: Arc::new(Shared {
                match_accents: AtomicBool::new(false),
                shown_names: Mutex::new(Arc::from([])),
                text_source: Mutex::new(None),
                content_memory: Arc::default(),
                usage_read: Mutex::new(()),
                usage: Mutex::new(usage::Usage::default()),
                apps: apps::Catalog::default(),
                given: roots,
                roots: Mutex::new(walked),
                index: Mutex::new(None),
                prefaulting: Arc::new(AtomicBool::new(false)),
                status: Mutex::new(Status::Idle),
                events: AtomicU64::new(0),
                changes: Arc::default(),
                home_dir,
                store_dir: Mutex::new(store_dir),
                folder: Mutex::new(kept),
                folder_use: Mutex::new(()),
                restarting: Mutex::new(()),
                run: Mutex::new(Running::default()),
                ending: Mutex::new(()),
                stopping: Mutex::new(()),
                closing: AtomicBool::new(false),
                catch_up_only: AtomicBool::new(false),
                window_first: AtomicBool::new(false),
                installs: AtomicU64::new(0),
                settings: Mutex::new(Settings {
                    now,
                    gen: 0,
                    error,
                    not_applied: None,
                }),
                settings_saving: Mutex::new(()),
                settings_file,
                laid_out: Mutex::new(memory.0.profile),
                memory: Mutex::new(memory),
                memory_saving: Mutex::new(()),
                pager: Mutex::new(None),
                slow_drive: Mutex::new(None),
                folder_awaited: AtomicBool::new(false),
                memory_file,
                tiny: Mutex::new(None),
                tiny_totals: Mutex::default(),
                tiny_problem: Mutex::new(None),
                tiny_failed: AtomicBool::new(false),
                #[cfg(test)]
                tiny_unreadable: AtomicBool::new(false),
                tiny_views: AtomicU64::new(0),
                tiny_file: Mutex::new(None),
                tiny_id: Mutex::new(None),
                tiny_baseline: Mutex::new(None),
                left_off: Mutex::new(None),
                tiny_layer: Mutex::new(None),
                #[cfg(test)]
                pretend_left: Mutex::new(None),
                one_shot: AtomicBool::new(false),
                tiny_rewrites: AtomicU64::new(0),
                tiny_rewrite_now: AtomicBool::new(false),
                walk_report: Mutex::new(None),
                failures: Mutex::default(),
                catch_up: Mutex::new(None),
                reindexing: Mutex::new(()),
                to_tiny: Mutex::new(()),
                low_priority,
                pace: Arc::new(ingest::Pace::new()),
                jobs: AtomicUsize::new(0),
                walk_attrs: Mutex::new(None),
                save_per_entry: AtomicU64::new(ingest::BUILD_BYTES_PER_ENTRY),
                first_saves: AtomicU64::new(0),
                pretend: Mutex::default(),
                tiny_unsaved: Mutex::new(None),
                last_build_limit: Mutex::new(None),
                wait_for_idle,
                searched: Arc::new(Activity::new()),
                damaged: Mutex::new(None),
                #[cfg(test)]
                history: Mutex::new(Vec::new()),
                #[cfg(test)]
                unwhole: Mutex::new(None),
                #[cfg(test)]
                lag: Mutex::new(AttrSet::ONLINE),
                #[cfg(test)]
                fail_audit: Mutex::new(None),
                #[cfg(test)]
                may_ask: Mutex::default(),
            }),
        };
        if IDLE_TRIM.load(Ordering::Relaxed) {
            trim_when_idle(&engine.shared.searched);
        }
        engine
    }

    /// Stop for good: stop watching, and end the writer threads the engine started, waiting
    /// for each to apply what is queued and save its last checkpoint. Safe at any time, also
    /// while indexing or catching up: indexing then stops at its next step and starts no
    /// writer or watcher afterwards. Searches keep answering from the last snapshot, and the
    /// status says the index no longer follows changes. A writer started by `install` ends
    /// when its caller drops the feed; shutdown does not wait for it. A watcher still asking a
    /// share that does not answer after `WATCHER_STOP` is left to end on its own, so that it does
    /// not keep the index from being saved: it can send nothing more.
    pub fn shutdown(&self) {
        let _stopping = lock(&self.shared.stopping);
        let (feed, watch, writers, folder) = {
            let mut r = lock(&self.shared.run);
            self.shared.closing.store(true, Ordering::SeqCst);
            if let Some(route) = r.route.take() {
                route.close();
            }
            (
                r.feed.take(),
                r.watch.take(),
                std::mem::take(&mut r.writers),
                r.lock.take(),
            )
        };
        // Dropping the handle joins the watcher's thread, whose way to the writer is closed.
        let mut left = None;
        if let Some(watch) = watch {
            let (tx, rx) = std::sync::mpsc::channel();
            let stop = move || {
                let _ = tx.send(watch.stop());
            };
            if oskit::done_within(WATCHER_STOP, "watch-stop", stop) {
                left = rx.try_recv().ok().flatten().map(left_off::Left::now);
            }
            self.note(Engine::save_failures);
        }
        drop(feed);
        for join in writers {
            join();
        }
        // Those a rebuild is ending.
        drop(lock(&self.shared.ending));
        #[cfg(test)]
        if let Some(l) = lock(&self.shared.pretend_left).take() {
            left = Some(left_off::Left::now(l));
        }
        // One not used yet is as good for the next start.
        let unused = lock(&self.shared.left_off).take();
        if let Some(left) = left.or(unused) {
            self.note(move |e| e.leave_off(left));
        }
        drop(lock(&self.shared.tiny_layer).take());
        // The tiny profile's hold on the save folder ends with its writer, as a store's does:
        // left to the last clone of the engine, a thread still finishing kept it, and the next
        // engine on the folder came up read-only.
        drop(folder);
        let installed = lock(&self.shared.index).is_some();
        let mut s = lock(&self.shared.status);
        if matches!(
            *s,
            Status::Indexing(_) | Status::CatchingUp(_) | Status::Ready { .. }
        ) {
            let next = if installed {
                Status::ReadOnly("stopped: changes are no longer followed".into())
            } else {
                Status::Idle
            };
            self.shared.put_status(&mut s, next);
        } else {
            // Whoever waits for a change (`wait_change`) hears of it whatever the status.
            self.shared.bump();
        }
    }

    /// Write a note beside the index. A network drive that does not answer is not waited for
    /// long: the note is only missed.
    pub(crate) fn note(&self, write: impl FnOnce(&Engine) + Send + 'static) {
        if self.slow_drive() != Some(SlowDrive::Network) {
            return write(self);
        }
        let e = self.clone();
        oskit::done_within(WATCHER_STOP, "note", move || write(&e));
    }

    /// Whether `shutdown` was called: nothing the engine holds changes from then on, once what
    /// was queued is applied.
    pub fn is_shut_down(&self) -> bool {
        self.shared.closing.load(Ordering::SeqCst)
    }

    /// A handle that does not keep the engine alive: for a part of the program that searches
    /// with another part's engine while that part runs, and opens its own once it has gone.
    pub fn downgrade(&self) -> WeakEngine {
        WeakEngine(Arc::downgrade(&self.shared))
    }

    /// What this has, for a measure beside it. `places` are the roots (`real_roots`).
    pub fn indexed(&self, places: Vec<PathBuf>) -> Indexed {
        Indexed {
            places,
            settings: self.settings(),
            skip: self.own_files(),
        }
    }

    /// The indexing settings in use.
    pub fn settings(&self) -> IndexSettings {
        lock(&self.shared.settings).now.clone()
    }

    /// The folders walked now: those named by the caller, else the places marked Index.
    pub fn roots(&self) -> Vec<PathBuf> {
        self.shared.roots()
    }

    /// The network shares this computer can reach now, for choosing which to index.
    pub fn shares(&self) -> Vec<ingest::Share> {
        ingest::shares()
    }

    /// Set the indexing speed (`ingest::Speed`) of the walk in progress, within a batch of
    /// folders, and of the walks that run until it ends (the watcher's too). Back to Auto when
    /// a walk the status reports (`Status::Indexing`, `Status::CatchingUp`) ends; never saved.
    pub fn set_speed(&self, speed: Speed) {
        self.shared.pace.set(speed);
    }

    pub fn speed(&self) -> Speed {
        self.shared.pace.speed()
    }
}

#[cfg(test)]
mod tests;
