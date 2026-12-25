//! What the engine is doing, as its clients are told.

use crate::{AttrSet, Engine, Index, WalkReport};
use index_core::Snapshot;
use oskit::lock;
use std::num::NonZeroU64;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What the engine is doing, as facts. How it is shown is the client's choice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    /// Nothing indexed yet and nothing started.
    Idle,
    /// The first walk is running. Search answers from what was indexed before, which may be
    /// nothing.
    Indexing(Progress),
    /// A saved index is searchable and is being brought up to date with the disk.
    CatchingUp(Progress),
    /// Searchable and following changes. `unsaved` is the reason why changes are not being saved,
    /// while that lasts: the save folder cannot be written, or another process owns it. Always
    /// `None` for an engine made without a save folder.
    Ready {
        entries: u64,
        unsaved: Option<String>,
    },
    /// Searchable but not following changes: another process's saved index as of its last
    /// save, a one-shot walk, or the index as it was at `shutdown`. The reason says which.
    ReadOnly(String),
    /// Indexing failed; search answers from what was indexed before.
    Failed(String),
}

/// How far what a status tells of has come. A number is only there where it says something: a
/// client cannot show "0 found" for a catch-up that has nothing to list, nor a count that
/// stopped growing for one still going.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Progress {
    /// Nothing is listed yet, and maybe nothing has to be: the index opens, the system's record
    /// of changes is read, files are moved.
    #[default]
    Starting,
    /// Folders are being listed.
    Listing(Listed),
    /// Every folder is listed. What was found is put into the index, and saved.
    Finishing,
}

/// The entries listed so far: at least one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Listed {
    entries: NonZeroU64,
    of: Option<NonZeroU64>,
}

impl Progress {
    /// `entries` listed so far, of about `of` where that can be told.
    pub fn listing(entries: u64, of: Option<u64>) -> Progress {
        match NonZeroU64::new(entries) {
            Some(entries) => Progress::Listing(Listed {
                entries,
                of: of.and_then(NonZeroU64::new),
            }),
            None => Progress::Starting,
        }
    }
}

impl Listed {
    pub fn entries(self) -> u64 {
        self.entries.get()
    }

    /// About how many there will be when the walk ends: for a walk of the whole index again,
    /// what the index holds. `None` for a first index and a catch-up, which cannot tell. An
    /// estimate: entries may have come or gone since, so there may be more already.
    pub fn of(self) -> Option<u64> {
        self.of.map(NonZeroU64::get)
    }
}

impl Status {
    /// What is told when `next` is reported after this: `next` itself, unless it would have a
    /// client show a walk going backwards. Every status passes here (`Shared::put_status`), so
    /// whatever the paths that build the index do, and in whatever order, this holds of what is
    /// told:
    ///
    /// - a walk begins with `Starting`;
    /// - its count never falls, and what it is expected to reach stays the same;
    /// - nothing more is listed once it is `Finishing`, and it is only that after it began.
    ///
    /// It looks at one status and the next alone, and at which count is larger: so the test that
    /// goes through every pair of them proves it for every sequence.
    pub(crate) fn then(&self, next: Status) -> Status {
        use Progress::*;
        let (now, walk): (_, fn(Progress) -> Status) = match next {
            Status::Indexing(p) => (p, Status::Indexing),
            Status::CatchingUp(p) => (p, Status::CatchingUp),
            _ => return next,
        };
        // Of the walk under way, if it is this kind.
        let before = match (self, &next) {
            (Status::Indexing(p), Status::Indexing(_)) => Some(*p),
            (Status::CatchingUp(p), Status::CatchingUp(_)) => Some(*p),
            _ => None,
        };
        walk(match (before, now) {
            (_, Starting) | (None, _) => Starting,
            (Some(Starting), _) | (Some(Listing(_) | Finishing), Finishing) => now,
            (Some(Listing(a)), Listing(b)) if a.of == b.of && a.entries <= b.entries => now,
            (Some(before), Listing(_)) => before,
        })
    }

    /// How far the walk is that it tells of, if it does.
    pub fn progress(&self) -> Option<Progress> {
        match self {
            Status::Indexing(p) | Status::CatchingUp(p) => Some(*p),
            _ => None,
        }
    }
}

/// How a saved index was brought up to date at start.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct CatchUpReport {
    /// Roots the system's record of changes answered for: the change journal (Windows,
    /// NTFS) or MediaStore (Android).
    pub journal_roots: Vec<PathBuf>,
    /// Roots walked whole: no journal, or it could not tell what changed.
    pub walked_roots: Vec<PathBuf>,
    /// Each root walked whole, with why the journal could not answer for it.
    /// `WhyWalked::Wrapped` says the journal is too small for how long the app was closed.
    pub walked_why: Vec<(PathBuf, ingest::WhyWalked)>,
    /// Journal records read.
    pub records: u64,
    /// Folders the journal named, listed again, and new folders it named, walked.
    pub relisted: usize,
    pub new_folders: usize,
    /// Share folders not listed because they had not changed since the saved index listed
    /// them (`ingest::Watcher::catch_up_skipping`).
    pub skipped_unchanged: u64,
    /// Folders the walk listed as the tiny file holds them, compared on the walk's threads
    /// and not sent (`ingest::Baseline`): a catch-up from a tiny file at a start.
    pub same_as_file: u64,
    /// From the start of catch-up until its changes were published.
    pub took: Duration,
}

impl From<&ingest::CatchUp> for CatchUpReport {
    /// All but the time it took.
    fn from(c: &ingest::CatchUp) -> CatchUpReport {
        CatchUpReport {
            journal_roots: c.answered_roots.clone(),
            walked_roots: c.walked_roots.clone(),
            walked_why: c.walked_why.clone(),
            records: c.records,
            relisted: c.lists.len(),
            new_folders: c.trees.len(),
            skipped_unchanged: c.skipped_unchanged,
            same_as_file: c.same_as_baseline,
            took: Duration::ZERO,
        }
    }
}

/// What keeps the indexing settings from being used as they are (see
/// `Engine::settings_problem`). Each holds the engine's words, which `Display` gives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsProblem {
    /// The saved settings could not be read; the defaults are in use until settings are set.
    Unreadable(String),
    /// The index could not be built again for newly turned-on attributes; it keeps the ones
    /// it had, and setting the settings again tries again.
    NotApplied(String),
    /// An attribute turned on that this platform does not index (the owner on Windows); the
    /// rest of the settings are in use.
    NotOnThisPlatform(String),
}

impl std::fmt::Display for SettingsProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SettingsProblem::Unreadable(m)
            | SettingsProblem::NotApplied(m)
            | SettingsProblem::NotOnThisPlatform(m) => f.write_str(m),
        }
    }
}

/// Work that indexes, for as long as it runs. A status tells of a walk only while there is one of
/// these: whichever way the last of them ends, by an early return or a panic too, nothing is left
/// that says "catching up" for good.
pub(crate) struct Job<'a>(&'a Engine);

impl Drop for Job<'_> {
    fn drop(&mut self) {
        let shared = &self.0.shared;
        // Counted under the lock that a status is set under: a job that begins now sets its own
        // after this.
        let mut at = lock(&shared.status);
        let last = shared.jobs.fetch_sub(1, Ordering::SeqCst) == 1;
        // (`shutdown` leaves a status of its own.)
        if last && at.progress().is_some() && !shared.closing.load(Ordering::SeqCst) {
            shared.put_status(&mut at, Status::Failed(CUT_SHORT.into()));
        }
    }
}

/// Said when indexing ended without saying how.
pub(crate) const CUT_SHORT: &str =
    "indexing ended before it was done; Settings can build the index again";

impl Engine {
    /// Held by whatever builds the index, or brings it up to date, from before its first status.
    #[must_use]
    pub(crate) fn job(&self) -> Job<'_> {
        self.shared.jobs.fetch_add(1, Ordering::SeqCst);
        Job(self)
    }

    /// Whether an index path must stop: the one that made install `id`, or with `None` one that
    /// has not installed yet.
    pub(crate) fn must_stop(&self, id: Option<u64>) -> bool {
        match id {
            Some(n) => self.shared.stopped(n),
            None => self.shared.closing.load(Ordering::SeqCst),
        }
    }

    /// What keeps the settings from being used as they are, when something does:
    /// - the saved settings could not be read: the engine then indexes with the defaults and
    ///   leaves the file as it is, until `set_settings` replaces it;
    /// - otherwise, the index could not be built again for the attributes they ask for (a
    ///   share out of reach): the index keeps the attributes it had and follows changes with
    ///   them, and `set_settings`, even with the same settings, tries again;
    /// - otherwise, an attribute turned on that this platform does not index (the owner on
    ///   Windows, see `Attributes`): the settings are kept as set and the rest is in use.
    pub fn settings_problem(&self) -> Option<SettingsProblem> {
        let s = lock(&self.shared.settings);
        if let Some(e) = &s.error {
            return Some(SettingsProblem::Unreadable(e.clone()));
        }
        if let Some(e) = &s.not_applied {
            return Some(SettingsProblem::NotApplied(e.clone()));
        }
        s.now
            .attributes
            .not_indexed()
            .map(SettingsProblem::NotOnThisPlatform)
    }

    /// How the last catch-up of a saved index went, once one has.
    pub fn catch_up_report(&self) -> Option<CatchUpReport> {
        lock(&self.shared.catch_up).clone()
    }

    /// What the last full walk left out, once one has run with the watcher on.
    pub fn walk_report(&self) -> Option<WalkReport> {
        lock(&self.shared.walk_report).clone()
    }

    /// The folders that could not be listed, and why, as of now: during a first walk or a
    /// catch-up, those it has met so far. A walk never stops for one: it indexes everything
    /// else, keeps each failed folder's entry, and leaves what the index held inside it as it
    /// was (an index built anew has nothing there). Each walk of every root starts the list
    /// afresh, and a folder leaves it once a walk lists it. Folders that failed for another
    /// reason than permission (`FailureKind::ReadError`), on a share or a local disk, are
    /// walked again by the watcher on their own, later each time (`FolderFailure::next_try`);
    /// a root out of reach once it is there; one without permission once that changes. A
    /// rebuild for new settings keeps its own list, which is shown from when its index is
    /// installed; until then, this is the current index's. Kept with their path up to
    /// `Failures::KEPT`, counted past it (`FailedFolders::not_kept`).
    pub fn failed_folders(&self) -> ingest::FailedFolders {
        lock(&self.shared.failures).snapshot()
    }

    /// The watcher's counters, once it runs.
    pub fn watch_stats(&self) -> Option<Arc<ingest::WatchStats>> {
        lock(&self.shared.run)
            .watch
            .as_ref()
            .map(|h| h.stats().clone())
    }

    /// Count a new install and set its first status; returns its number.
    pub(crate) fn begin(&self, status: Status) -> u64 {
        let mut s = lock(&self.shared.status);
        let n = self.shared.installs.fetch_add(1, Ordering::SeqCst) + 1;
        self.shared.put_status(&mut s, status);
        n
    }

    /// Set a status for an index path: the one that made install `id`, or with `None` one
    /// that has not installed yet. Ignored once that path must stop, so that a stopped or
    /// replaced path never overwrites a later status.
    pub(crate) fn report(&self, id: Option<u64>, s: Status) -> bool {
        let mut at = lock(&self.shared.status);
        if self.must_stop(id) {
            return false;
        }
        self.shared.put_status(&mut at, s);
        true
    }

    /// Make a stage of a first index searchable while the walk goes on. It has no writer: the
    /// walk's last snapshot is installed with `install_snapshot`, which starts one.
    pub(crate) fn show_stage(&self, snapshot: Snapshot) {
        self.show_arc(Arc::new(snapshot));
    }

    pub(crate) fn show_arc(&self, snapshot: Arc<Snapshot>) {
        if self.shared.closing.load(Ordering::SeqCst) {
            return;
        }
        let (_publisher, index) = Index::of(snapshot);
        let before = self.set_index(Some(index));
        self.shared.bump();
        drop(before);
    }

    /// The optional attributes the index will keep once the walk in progress ends, when that
    /// makes an index anew: a first one, or one for settings set. Settings set while it ran are
    /// not in it; their own walk follows. `None` for a catch-up, which keeps those there are.
    pub fn walk_attrs(&self) -> Option<AttrSet> {
        *lock(&self.shared.walk_attrs)
    }

    pub fn status(&self) -> Status {
        let s = lock(&self.shared.status).clone();
        match s {
            // The entry count follows the live index, and saving errors the writer's report.
            Status::Ready { .. } => Status::Ready {
                entries: match self.pin() {
                    Some(s) => s.rows(),
                    None => self.tiny().map_or(0, |v| v.rows()),
                },
                unsaved: self.unsaved(),
            },
            s => s,
        }
    }

    /// Why the engine's own index is not being saved, if it should be.
    pub(crate) fn unsaved(&self) -> Option<String> {
        let r = lock(&self.shared.run);
        if let Some(why) = &r.unsaved {
            return Some(why.clone());
        }
        // Of the tiny file alone: an index installed since is saved by its own store.
        if self.uses_tiny() {
            if let Some(why) = &*lock(&self.shared.tiny_unsaved) {
                return Some(why.clone());
            }
        }
        r.feed.as_ref()?.status().saving?.error
    }

    /// For tests: say `s`, whatever the engine is doing.
    #[doc(hidden)]
    pub fn set_status(&self, s: Status) {
        *lock(&self.shared.status) = s;
        self.shared.bump();
    }

    /// A number that changes whenever the data or the status changes. Cheap: a client may
    /// ask once per frame.
    pub fn generation(&self) -> u64 {
        let v = lock(&self.shared.index)
            .as_ref()
            .map_or(0, |i| i.cell.version());
        v.wrapping_add(self.shared.events.load(Ordering::Acquire) << 32)
    }

    /// Wait on the calling thread until `generation()` differs from `seen` or `timeout`
    /// passes. Returns the generation then. For a client's background thread, never the
    /// interface thread. Sleeps until a change wakes it: no wakeups while nothing changes.
    pub fn wait_change(&self, seen: u64, timeout: Duration) -> u64 {
        let mut now = seen;
        self.shared.changes.wait(Instant::now() + timeout, || {
            now = self.generation();
            now != seen
        });
        now
    }

    /// Whether an index is installed to search: false before the first one opens or is built.
    pub fn searchable(&self) -> bool {
        self.pin().is_some() || self.tiny().is_some()
    }
}
