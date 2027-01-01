//! The watcher: keeps a running writer current from change notifications.
//!
//! Notifications only say that something changed, never what is there now.
//! So every event becomes "list this folder again", and a folder that appeared is walked whole.
//! A listing is applied as "this folder holds exactly this" (see `apply`), so events may be
//! late, repeated or merged without harm. Any sign of loss (an overflow, a watcher error)
//! re-walks the roots it concerns; nothing tries to guess what was lost.
//!
//! Events are watched for before anything is listed, so nothing changes unseen between a
//! listing and its watch; events wait in a queue until `attach`. On Windows (and macOS) each
//! root is watched recursively from `Watcher::new` on. On Linux inotify watches one folder at a
//! time: `Watcher::walk` watches each batch of folders just before listing it, within a share
//! of the user's watch limit.
//!
//! Folders over the limit are polled instead: their modified time is read before they are
//! listed, and checked again round after round. A folder's modified time moves when an entry
//! is added, removed or renamed in it, so a moved time means "list this folder again". Every
//! `full_every` rounds each polled folder is listed whatever its time, which catches files
//! changed in place. Polling spends at most `poll_share` of one core, so a round over many
//! folders takes longer; `WatchStats::round_ms` says how long, which bounds how stale a polled
//! folder can be. A watch freed by a removed folder goes to a polled one, and so do those of a
//! limit that was raised meanwhile, which a button in Settings asks for (`room`).
//!
//! A folder that keeps changing (a log written in it, a browser's cache) is not listed for each
//! event: after the first, its changes wait and are listed together (`pace`).
//!
//! All of this is one thread, but for walks of a whole root or share, which can take minutes:
//! those run beside it, one at a time (`Aside`), while changes elsewhere go on landing.

mod aside;
mod catch_up;
mod checks;
mod gone;
mod handle;
mod idle;
mod inbox;
mod lost;
mod marks;
mod pace;
mod places;
mod poll;
mod relist;
mod room;
mod run;
mod settings_key;
mod shares;
mod sharing;
#[cfg(test)]
mod testing;
mod watches;

pub use catch_up::{remove_entries, CatchUp};
pub use checks::{CheckHow, CheckNow, EverythingWhy, LeftOff, StartCheck, SHORT_BREAK};
pub use handle::{PlacesChanged, ShareNow, WatchHandle, Watching};
pub use room::WatchRoom;

use crate::apply::Sink;
use crate::changes::{self, Changes};
use crate::flight::{Flights, START};
use crate::list::Rules;
use crate::path::roots as normalise_roots;
use crate::settings::WalkReport;
use crate::shared::{Patience, Sharing};
use crate::table::Tables;
use crate::walk::{
    tiny_unasked, walk_first_normalised, Baseline, First, FirstOptions, Hook, Seen, ToWatch,
    WalkOptions, Walked,
};
use aside::walk_watched;
use checks::Checks;
use handle::PlacesRequest;
use idle::Deferred;
pub(crate) use inbox::Outbox;
#[cfg(test)]
pub(crate) use inbox::{inbox, Inbox};
#[cfg(not(test))]
use inbox::{inbox, Inbox};
use index_core::{AttrSet, BuildError, BuildOptions, FullListing, Snapshot};
use lost::REWATCH_FIRST;
use mft::Want;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
use notify::EventKindMask;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
use notify::RecommendedWatcher;
#[cfg(not(any(target_os = "linux", target_os = "android")))]
use notify::Watcher as _;
use pace::Paces;
use run::Run;
use settings_key::settings_key;
use shares::rescan_millis;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
#[cfg(not(any(target_os = "linux", target_os = "android")))]
use watches::to_io;
use watches::{add_watches, max_user_watches, Watches, PER_FOLDER};

/// How to watch.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct WatchOptions {
    /// Used for folders that appear, and for re-walks. Its `skip` and `settings` apply to the
    /// first walk and to everything after.
    pub walk: WalkOptions,
    /// Events are gathered until none has come for this long...
    pub quiet: Duration,
    /// ...or until the first of them is this old.
    pub max_delay: Duration,
    /// The share of the user's inotify watch limit this process may use. Linux only.
    pub watch_share: f64,
    /// A fixed number of watches instead of a share of the limit. Linux only.
    pub max_watches: Option<usize>,
    /// The share of one core that polling folders without a watch may use.
    pub poll_share: f64,
    /// The shortest time between two polling rounds.
    pub min_round: Duration,
    /// When someone last searched: after a while without, polling slows down. `None` never
    /// slows it.
    pub searched: Option<Searched>,
    /// Every this many rounds, polled folders are listed whatever their modified time.
    pub full_every: u32,
    /// The low-priority flag for walks the watcher starts once attached (folders that
    /// appeared, re-walks after a loss, roots set aside by `walk_when_idle`): see
    /// `WalkOptions::low_priority`. `walk.low_priority` applies to `walk` and `walk_staged`.
    pub background: Option<Arc<AtomicBool>>,
    /// How often to walk shares again: roots on a network file system, and network mounts
    /// below a root. Change notification on a share misses changes (Samba reports changes
    /// made on the server itself only for the watched folder; a Windows watch can end
    /// silently on a reconnect), so a rescan is the backstop. `None` never rescans. Can be
    /// changed while the watcher runs (`WatchHandle::set_share_rescan`).
    ///
    /// A rescan reads every folder's metadata, which wakes a NAS whose disks have spun down.
    /// So once a share's rescan is due it waits until the share is in use (see `share_due`),
    /// for at most as long again: a share nobody touches is still rescanned at twice the
    /// interval.
    pub share_rescan: Option<Duration>,
    /// Every this many share rescans lists every folder; the others skip folders that did not
    /// change since they were last listed (see `walk::Seen`). The full one catches
    /// files changed in place. So does a rescan, or the catch-up after a restart, once the
    /// last full listing the index keeps is `full_rescan_every` times an idle share's rescan
    /// interval old (twice `share_rescan`; 24 hours when rescans are off): until then a restart
    /// skips what did not change too.
    pub full_rescan_every: u32,
    /// Read the tables of the drives that the roots are on with administrator rights, for
    /// `walk` and `walk_first` (Windows; see `admin`): Windows asks the person, so only for a
    /// walk that they just caused themselves, never for one at a start. The most bytes that the
    /// listings may take in memory; `None` never asks. Good until `attach`: a change of places
    /// says it anew (`WatchHandle::change_places`), and no other walk of a running watcher asks.
    pub admin: Option<u64>,
    /// Share what is found on the network shares with the other computers that index them, and
    /// use what they found, in a folder on each share (`shared`), while the setting is on
    /// (`IndexSettings::share_listings`, `WatchHandle::set_share_listings`). `None` never does.
    pub sharing: Option<Sharing>,
}

impl Default for WatchOptions {
    fn default() -> WatchOptions {
        WatchOptions {
            walk: WalkOptions::default(),
            quiet: Duration::from_millis(30),
            max_delay: Duration::from_millis(300),
            watch_share: 0.5,
            max_watches: None,
            poll_share: 0.05,
            min_round: Duration::from_secs(1),
            searched: None,
            full_every: 20,
            background: None,
            share_rescan: Some(Duration::from_secs(24 * 3600)),
            full_rescan_every: 7,
            admin: None,
            sharing: None,
        }
    }
}

/// Tells how long ago someone last searched the index the watcher keeps current.
#[derive(Clone)]
pub struct Searched(Arc<dyn Fn() -> Duration + Send + Sync>);

impl Searched {
    pub fn new(ago: impl Fn() -> Duration + Send + Sync + 'static) -> Searched {
        Searched(Arc::new(ago))
    }

    fn ago(&self) -> Duration {
        (self.0)()
    }
}

impl std::fmt::Debug for Searched {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Searched").field(&self.ago()).finish()
    }
}

/// Counters, for the interface and for tests.
#[derive(Debug, Default)]
pub struct WatchStats {
    /// Events received.
    pub events: AtomicU64,
    /// Folders listed again.
    pub relists: AtomicU64,
    /// Folders walked whole: ones that appeared, and roots after a loss.
    pub tree_walks: AtomicU64,
    /// Losses signalled: overflows and watcher errors without a path.
    pub rescans: AtomicU64,
    /// Of those, the ones answered from the system's record of changes since the last mark
    /// (the change journal, MediaStore) instead of walking the roots whole.
    pub caught_up: AtomicU64,
    /// Times the system said its record of changes moved on (MediaStore's observer), which
    /// is when folders without a watch are looked at instead of on a timer.
    pub woken: AtomicU64,
    /// Marks sent to the writer (`Writer::set_mark`), the first being where the system's
    /// record stood when the watcher started.
    pub marks: AtomicU64,
    /// Folders with a watch of their own (Linux).
    pub watches: AtomicU64,
    /// Folders without a watch of their own for lack of watch budget, kept current by polling
    /// (Linux). A gauge, not a count of events.
    pub unwatched: AtomicU64,
    /// Rounds of events whose items have all been sent.
    pub flushes: AtomicU64,
    /// Polled folders checked, and of those found changed.
    pub polls: AtomicU64,
    pub poll_changes: AtomicU64,
    /// Polling rounds completed, and how long the last one took: the most a change in a polled
    /// folder waits before it is seen.
    pub rounds: AtomicU64,
    pub round_ms: AtomicU64,
    /// Roots set aside by `walk_when_idle` and not walked yet. A gauge.
    pub waiting_for_idle: AtomicU64,
    /// Which those are, for `waiting_roots`.
    pub(crate) waiting: Mutex<Vec<PathBuf>>,
    /// Share folders a rescan did not list because they had not changed since listed.
    pub unchanged_skipped: AtomicU64,
    /// Share rescans begun (`WatchOptions::share_rescan`).
    pub share_rescans: AtomicU64,
    /// Folders walked again because their listing had failed (`Failures::due`).
    pub retries: AtomicU64,
}

impl WatchStats {
    /// The roots set aside until the PC is idle (`Watcher::walk_when_idle`): what the index
    /// holds of them is as it was saved, until they are walked.
    pub fn waiting_roots(&self) -> Vec<PathBuf> {
        self.waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn set_waiting(&self, roots: &[PathBuf]) {
        *self.waiting.lock().unwrap_or_else(|e| e.into_inner()) = roots.to_vec();
    }
}

/// A watcher that is buffering events until it is attached to a writer.
pub struct Watcher {
    watches: Arc<Mutex<Watches>>,
    rx: Inbox,
    /// Wakes the watcher thread out of its wait (`wake_event`): for a request from another
    /// thread, which would otherwise wait for its next look.
    wake: Outbox,
    roots: Vec<PathBuf>,
    rules: Rules,
    /// Roots that could not be reached, or (Windows) a share root whose recursive watch could
    /// not be set up: tried again once the watcher runs.
    rewatch: Vec<PathBuf>,
    /// Roots set aside by `walk_when_idle`.
    deferred: Option<Deferred>,
    /// `share_rescan` in milliseconds, 0 for never: set from `WatchHandle` while running.
    rescan_every: Arc<AtomicU64>,
    /// Whether listings of the shares are shared: set from `WatchHandle` while running.
    share_listings: Arc<AtomicBool>,
    /// The roots whose entries came from another computer's last listing, which may be old, and
    /// when every folder in it had been listed (`copies`).
    copied: Mutex<BTreeMap<PathBuf, i64>>,
    /// How long another computer is waited for.
    patience: Patience,
    /// Paths the user just used (`WatchHandle::share_used`), not yet looked at.
    used: Arc<Mutex<Vec<PathBuf>>>,
    /// Paths this program just took away (`WatchHandle::gone`), not yet looked at.
    gone: Arc<Mutex<Vec<PathBuf>>>,
    /// A change of places asked for (`WatchHandle::change_places`), not yet made.
    places: Arc<Mutex<Option<PlacesRequest>>>,
    opt: WatchOptions,
    stats: Arc<WatchStats>,
    /// How many folders on a share to stat at once while polling: apart from the listings'
    /// (`WalkOptions::flight`), since a stat is one round trip and a listing three or more,
    /// and one controller would take the listings for a queue.
    polls_in_flight: Arc<Flights>,
    /// The system's record of changes under the roots, where it keeps one: the NTFS change
    /// journal (Windows), MediaStore (Android). See `changes`.
    journal: Option<Box<dyn Changes>>,
    /// Where the journals stood once the watches were in place: the first mark sent.
    start_mark: Option<Vec<u8>>,
    /// Set by `refuse_walks`: a catch-up that would walk a root whole does nothing instead.
    no_walks: bool,
    /// Set by `set_baseline`, for the next catch-up's walk.
    baseline: Option<Arc<dyn Baseline>>,
    /// A key of the settings that decide what a listing keeps (`FullListing::settings`).
    settings_key: u64,
    /// The last listing of every share folder the index keeps, under these settings
    /// (`set_full_listing`); kept up to date by this watcher's own full listings.
    full_listing: Option<FullListing>,
    /// Whether the index kept a full listing of other settings.
    listed_otherwise: bool,
    /// When this watcher was made (Unix seconds), before it listed anything.
    created: i64,
    /// Whether it caught up a saved index, rather than walked a first one.
    caught_up: bool,
    /// Whether each folder is watched by itself (`PER_FOLDER`), so that a share must be walked
    /// before it is followed.
    per_folder: bool,
    /// The shares to check once attached.
    checks: Checks,
    /// When folders that keep changing are listed again.
    paces: Mutex<Paces>,
}

impl Watcher {
    /// Start watching. Call before the first walk, so that nothing that changes during it is
    /// missed.
    pub fn new(roots: &[PathBuf], opt: &WatchOptions) -> io::Result<Watcher> {
        let created = oskit::now();
        let roots = normalise_roots(roots, opt.walk.roots_are_places)?;
        let (rules, roots) = Rules::for_roots(&opt.walk, roots);
        let (tx, rx) = inbox();
        rx.set_roots(&roots);
        let wake = tx.clone();
        // Close-after-write is when a written file's size is final. Opens and reads are noise,
        // and listing a folder would cause one each. (`crate::inotify` asks for the same.)
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        let mut inner = {
            let config = notify::Config::default()
                .with_follow_symlinks(false)
                .with_event_kinds(EventKindMask::CORE | EventKindMask::ACCESS_CLOSE);
            let to = move |event| {
                tx.send(event);
            };
            RecommendedWatcher::new(to, config).map_err(to_io)?
        };
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let inner = crate::inotify::Inotify::new(tx)?;
        // A root that could not be reached (a share that is offline, a drive that is not
        // plugged in) is watched, and walked, once it resolves; the others meanwhile.
        #[cfg_attr(any(target_os = "linux", target_os = "android"), allow(unused_mut))]
        let mut rewatch = rules.unresolved.clone();
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        {
            for r in roots.iter().filter(|r| !rules.unresolved.contains(r)) {
                if let Err(e) = inner.watch(r, notify::RecursiveMode::Recursive) {
                    // So is a share root that resolved but cannot be watched (it went offline
                    // just now, or its server refuses change notification).
                    if !rules.net.is_remote(r) {
                        return Err(to_io(e));
                    }
                    rewatch.push(r.clone());
                }
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        let inner = Mutex::new(inner);
        let limit = (PER_FOLDER && opt.max_watches.is_none())
            .then(|| (max_user_watches(), opt.watch_share));
        let budget = match limit {
            Some((limit, share)) => (limit as f64 * share) as usize,
            None => opt.max_watches.filter(|_| PER_FOLDER).unwrap_or(0),
        };
        // Taken after the watches are in place: a change after this point is in the journal
        // after the mark, and seen by the watcher. See `journal`.
        // The built-in lists too: a release that skips more walks once.
        let settings_key = settings_key(&opt.walk.settings, &opt.walk.skip, &rules);
        let journal = changes::system(settings_key, &roots);
        let start_mark = journal.as_ref().and_then(|j| j.sample()).map(|(_, m)| m);
        Ok(Watcher {
            journal,
            start_mark,
            watches: Arc::new(Mutex::new(Watches {
                backend: Arc::new(inner),
                polled: BTreeMap::new(),
                budget,
                limit,
                offered: None,
                net: rules.net.clone(),
                pending: 0,
            })),
            rx,
            wake,
            rules,
            rewatch,
            deferred: None,
            no_walks: false,
            baseline: None,
            rescan_every: Arc::new(AtomicU64::new(rescan_millis(opt.share_rescan))),
            share_listings: Arc::new(AtomicBool::new(opt.walk.settings.share_listings)),
            copied: Mutex::default(),
            patience: Patience::default(),
            used: Arc::new(Mutex::new(Vec::new())),
            gone: Arc::new(Mutex::new(Vec::new())),
            places: Arc::new(Mutex::new(None)),
            roots,
            polls_in_flight: Arc::new(Flights::new(START, 1, opt.walk.remote_threads.max(1))),
            opt: WatchOptions {
                walk: WalkOptions {
                    // The watcher's walks, rescans and listings of changed folders on a share
                    // share one controller, so each starts from what the last found.
                    flight: Some(opt.walk.flight.clone().unwrap_or_else(|| {
                        Arc::new(Flights::new(START, 1, opt.walk.remote_threads.max(1)))
                    })),
                    ..opt.walk.clone()
                },
                ..opt.clone()
            },
            stats: Arc::new(WatchStats::default()),
            settings_key,
            full_listing: None,
            listed_otherwise: false,
            created,
            caught_up: false,
            per_folder: PER_FOLDER,
            checks: Checks::default(),
            paces: Mutex::default(),
        })
    }

    /// Walk the roots, watching each folder before it is listed. Roots set aside by
    /// `walk_when_idle` are left out.
    pub fn walk(&self) -> Walked {
        self.rules.reset();
        let roots = match &self.deferred {
            Some(d) => self
                .roots
                .iter()
                .filter(|r| !d.roots.contains(r))
                .cloned()
                .collect(),
            None => self.roots.clone(),
        };
        let opt = WalkOptions {
            tables: self.tables(&roots),
            ..self.opt.walk.clone()
        };
        walk_watched(
            roots,
            &self.rules,
            &opt,
            &self.watches,
            &self.stats,
            &Seen::new(None),
        )
    }

    /// What a first walk of `roots` may list them from: the drives' tables, and other computers'
    /// listings of the shares.
    fn tables(&self, roots: &[PathBuf]) -> Tables {
        self.drives_tables(roots).with(self.copies(roots))
    }

    /// The drives' tables that a walk of `roots` may list them from (`WatchOptions::admin`).
    /// Read after the watches were set: what changes from here on comes as an event, whatever
    /// the tables say of it.
    fn drives_tables(&self, roots: &[PathBuf]) -> Tables {
        let Some(limit) = self.opt.admin.filter(|_| !roots.is_empty()) else {
            return Tables::default();
        };
        let times = self.rules.wanted.contains(AttrSet::CREATED)
            || self.rules.wanted.contains(AttrSet::ACCESSED);
        let want = if times { Want::Times } else { Want::Listing };
        let never = AtomicBool::new(false);
        let cancel = self.opt.walk.cancel.as_deref().unwrap_or(&never);
        crate::admin::read(roots, want, limit, cancel)
    }

    /// Make `catch_up_skipping` refuse rather than walk a root whole: for a catch-up in the
    /// background (Android's job), where only the system's record of changes is cheap enough.
    /// A refused catch-up reads and finds nothing and says which roots it would have walked
    /// (`CatchUp::refused`); the index then keeps its old mark, so nothing is missed.
    pub fn refuse_walks(&mut self) {
        self.no_walks = true;
    }

    /// What the index this watcher's next catch-up is sent to holds now, with no change applied
    /// since: that catch-up's walk compares each listing with it as it lists, and leaves out the
    /// folders that did not change (`Baseline`). Used once.
    pub fn set_baseline(&mut self, baseline: Option<Arc<dyn Baseline>>) {
        self.baseline = baseline;
    }

    /// Walk the roots into a first index, watching each folder before it is listed. Whenever a
    /// stage is due, a snapshot of what was found so far goes to `on_stage`, so search works
    /// while the walk runs. Returns the snapshot of everything: start the writer from it, then
    /// `attach`.
    pub fn walk_staged(
        &self,
        build: &BuildOptions,
        on_stage: &mut dyn FnMut(Snapshot),
    ) -> Result<Snapshot, BuildError> {
        let to = FirstOptions {
            build: *build,
            ..FirstOptions::default()
        };
        match self.walk_first(&to, Some(on_stage))? {
            First::Index(s) => Ok(*s),
            First::Tiny(_) => Err(tiny_unasked()),
        }
    }

    /// `walk_staged`, its first index built and ended as `to` says: possibly
    /// written as a tiny file, with no snapshot built. Without `on_stage`, no stages.
    pub fn walk_first(
        &self,
        to: &FirstOptions,
        on_stage: Option<&mut dyn FnMut(Snapshot)>,
    ) -> Result<First, BuildError> {
        self.rules.reset();
        let roots = self.roots.clone();
        let mut to = to.clone();
        // A tiny file holds what the walk found from the journal's mark taken before it: a
        // start catches up from there (Windows), as from a saved store.
        if let Some(out) = &mut to.tiny_first {
            out.mark = self.start_mark.clone();
        }
        // Shares listed now are noted, so that the first rescan can skip what did not change;
        // not on the way to a tiny file, which keeps no times (and they take memory).
        let seen = on_stage.is_some().then(|| Seen::new(None));
        let (watches, stats) = (&self.watches, &self.stats);
        let hook = |batch: &[ToWatch<'_>]| add_watches(watches, batch, stats);
        let hook: Option<Hook<'_>> = PER_FOLDER.then_some(&hook);
        let opt = WalkOptions {
            tables: self.tables(&roots),
            ..self.opt.walk.clone()
        };
        walk_first_normalised(roots, &self.rules, &opt, hook, seen.as_ref(), &to, on_stage)
    }

    /// Walk the roots, as `walk`, but skip the share folders that did not change since they
    /// were last listed, as the index behind `index` keeps it (see `walk::Seen`): what share
    /// rescans do. `index` must hold what this watcher's walks found and sent. A file changed
    /// in place inside a skipped folder keeps its old size and date until a full walk.
    pub fn walk_skipping_unchanged(&self, index: &(dyn Sink + Sync)) -> Walked {
        self.walk_paths_skipping(self.roots.clone(), Some(index), None, &[])
    }

    fn walk_paths(&self, paths: Vec<PathBuf>) -> Walked {
        self.walk_paths_skipping(paths, None, None, &[])
    }

    fn walk_paths_skipping(
        &self,
        paths: Vec<PathBuf>,
        index: Option<&(dyn Sink + Sync)>,
        baseline: Option<&dyn Baseline>,
        apart: &[PathBuf],
    ) -> Walked {
        let (watches, stats) = (&self.watches, &self.stats);
        let mut seen = Seen::new(index);
        seen.baseline = baseline;
        seen.apart = apart;
        walk_watched(paths, &self.rules, &self.opt.walk, watches, stats, &seen)
    }

    pub fn stats(&self) -> &Arc<WatchStats> {
        &self.stats
    }

    /// Start applying changes to the writer behind `sink`, whose state came from this
    /// watcher's walk (built into a base, or sent with `ingest::send`).
    pub fn attach(mut self, sink: impl Sink + Send + Sync + 'static) -> WatchHandle {
        // From here on, every walk runs behind an index that answers searches, and stopping
        // the watcher cuts a walk short rather than waiting for it (a hard drive's whole
        // root, walked by one thread, can take minutes).
        self.opt.walk.low_priority = self.opt.background.clone();
        // Nor does any of them have Windows ask the person.
        self.opt.admin = None;
        let stats = self.stats.clone();
        let rescan_every = self.rescan_every.clone();
        let share_listings = self.share_listings.clone();
        let used = self.used.clone();
        let gone = self.gone.clone();
        let places = self.places.clone();
        let wake = self.wake.clone();
        let settings = Mutex::new(self.opt.walk.settings.clone());
        let mut run = Run::new(self, sink);
        let shown = run.shown.clone();
        let journals = run.journals.clone();
        let watches = run.w.watches.clone();
        let stop = run.stop.clone();
        let left = run.left.clone();
        run.w.opt.walk.cancel = Some(stop.clone());
        run.w.opt.walk.outage_wait = run
            .w
            .opt
            .walk
            .outage_wait
            .min(crate::walk::WATCHER_OUTAGE_WAIT);
        let now = Instant::now();
        for r in std::mem::take(&mut run.w.rewatch) {
            run.rewatch.insert(r, (now, REWATCH_FIRST));
        }
        let thread = std::thread::Builder::new()
            .name("dizzy-watch".into())
            .spawn(move || {
                // Its way to the writer is closed before it is told to stop.
                let sent = run.run().is_ok();
                let left = run.left_off(sent);
                *run.left.lock().unwrap() = left;
            })
            .expect("spawning the watcher thread");
        WatchHandle {
            stop,
            stats,
            rescan_every,
            share_listings,
            used,
            gone,
            places,
            wake,
            settings,
            shown,
            journals,
            watches,
            left,
            thread: Some(thread),
        }
    }

    fn under_roots(&self, p: &Path) -> bool {
        self.root_of(p).is_some()
    }

    fn root_of(&self, p: &Path) -> Option<&Path> {
        self.roots
            .iter()
            .find(|r| p.starts_with(r))
            .map(PathBuf::as_path)
    }

    /// Whether `p`, under a root, is left out by the rules: by a skipped path or name at or
    /// above it, or (Windows) by the attributes of it or of a folder between its root and it.
    /// Listing leaves such entries out, but listing a folder below one, or walking one, would
    /// put it and the folders above it in the index. `seen` keeps the attributes looked at,
    /// for one round of events.
    fn left_out(&self, p: &Path, seen: &mut HashMap<PathBuf, bool>) -> bool {
        let Some(root) = self.root_of(p) else {
            return false;
        };
        if self.rules.skipped(Some(root), p) {
            return true;
        }
        if !self.rules.by_meta_applies() {
            return false;
        }
        let Ok(rest) = p.strip_prefix(root) else {
            return false;
        };
        // The root itself is never matched, as with names.
        let mut at = root.to_path_buf();
        for c in rest.components() {
            at.push(c);
            let skipped = match seen.get(&at) {
                Some(&s) => s,
                None => match std::fs::symlink_metadata(&at) {
                    Ok(m) => {
                        let s = self.rules.by_meta(&m).is_some();
                        seen.insert(at.clone(), s);
                        s
                    }
                    // Gone, and so is what is below it: listing finds that out.
                    Err(_) => return false,
                },
            };
            if skipped {
                return true;
            }
        }
        false
    }

    /// What the rules left out since the last full walk (and in listings since).
    pub fn report(&self) -> WalkReport {
        self.rules.report(&self.opt.walk.settings.skip_names)
    }
}
