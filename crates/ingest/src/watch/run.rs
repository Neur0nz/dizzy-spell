//! The watcher's thread: takes events in, batches them, and applies them when they settle.

use super::aside::{Aside, Probed, PART};
use super::catch_up::{remove_entries, send_found, Found};
use super::checks::LeftOff;
use super::handle::{is_wake, wake_event, ShareNow};
use super::idle::IDLE_CHECK;
use super::inbox::{moves, only_read};
use super::lost::RETRY_CHECK;
use super::marks::Marks;
use super::poll::Poll;
use super::shares::{ShareClock, SHARE_CHECK};
use super::sharing::Others;
use super::watches::{recheck, PER_FOLDER};
use super::Watcher;
use crate::apply::{Closed, Sink};
use crate::changes;
use index_core::FullListing;
use notify::Event;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(super) struct Run<S: Sink> {
    pub(super) w: Watcher,
    pub(super) sink: Arc<S>,
    /// The long walk under way, if any.
    pub(super) aside: Option<Aside>,
    /// What came of looking whether roots of `rewatch` are back, while that is asked.
    pub(super) probe: Option<Receiver<Probed>>,
    pub(super) stop: Arc<AtomicBool>,
    /// Folders to list again at the next flush; those listed only just now wait in
    /// `Watcher::paces` first (`list_soon`). Sorted, so a parent comes before its children.
    pub(super) lists: BTreeSet<PathBuf>,
    /// Folders to walk whole.
    pub(super) trees: BTreeSet<PathBuf>,
    /// Of both, those that wait for the long walk under way, none without one.
    pub(super) held: Held,
    /// Walk every root again.
    pub(super) rescan: bool,
    /// Events were lost, maybe those of watched folders' ends (Linux): ask after each watch.
    recheck: bool,
    /// Roots to walk again only because events were lost. Where folders are watched one at a
    /// time none were a share's, whose folders are polled: what is unchanged there is skipped.
    pub(super) lost_roots: BTreeSet<PathBuf>,
    /// Events were lost: catch up from the last mark (`catch_up_since_mark`) at the flush.
    pub(super) catch_up: bool,
    /// When no event was last left to read: every one that came before was noted.
    pub(super) heard: Instant,
    /// Set when the system says its record of changes moved on (`Changes::observe`): polled
    /// folders are then looked at only after that, not on a timer.
    pub(super) woke: Option<(Arc<AtomicBool>, changes::Wake)>,
    pub(super) poll: Poll,
    /// Roots whose watch is gone (the share went offline) or was never set up (not reachable
    /// at the start), with when to try again and the wait after that.
    pub(super) rewatch: BTreeMap<PathBuf, (Instant, Duration)>,
    /// Each share's rescan clock, by the folder a rescan walks: a root on a share, or a
    /// network mount below a local root (`share_targets`).
    pub(super) shares: BTreeMap<PathBuf, ShareClock>,
    /// When the watcher started: a share seen first counts as rescanned then.
    pub(super) started: Instant,
    /// When `share_tick` last looked.
    pub(super) share_checked: Option<Instant>,
    /// When `retry_tick` last looked.
    retry_checked: Option<Instant>,
    pub(super) marks: Marks,
    /// What `WatchHandle::shares_now` reads.
    pub(super) shown: Arc<Mutex<Vec<ShareNow>>>,
    /// What `WatchHandle::journals_now` reads.
    pub(super) journals: Arc<Mutex<Vec<crate::JournalNow>>>,
    /// Shares whose events were lost (`missed_events`).
    pub(super) missed: BTreeSet<PathBuf>,
    /// What `WatchHandle::stop` returns.
    pub(super) left: Arc<Mutex<Option<LeftOff>>>,
    /// What is done for the other computers that index the shares.
    pub(super) others: Others,
    /// How long a part of a share's walk takes (`PART`).
    pub(super) part: Duration,
}

/// Folders that wait for the long walk under way (`Run::held`): apart from what is to be done
/// now, so that nothing goes through all of them each time something else changes.
#[derive(Default)]
pub(super) struct Held {
    pub(super) lists: BTreeSet<PathBuf>,
    pub(super) trees: BTreeSet<PathBuf>,
}

/// How often polled folders are looked at.
pub(super) const POLL_TICK: Duration = Duration::from_millis(100);

/// The longest wait between two polling rounds before looking whether searches began.
const POLL_LOOK: Duration = Duration::from_secs(2);

/// The longest the watcher waits with nothing due. What it waits for wakes it or has its time
/// in `wait`; this is how often it looks at the rest: how fast the journals fill, and whether
/// the last mark is old (`mark_tick`).
const IDLE_LOOK: Duration = Duration::from_secs(60);

impl<S: Sink + Send + Sync + 'static> Run<S> {
    pub(super) fn new(w: Watcher, sink: S) -> Run<S> {
        Run {
            w,
            sink: Arc::new(sink),
            aside: None,
            probe: None,
            stop: Arc::new(AtomicBool::new(false)),
            lists: BTreeSet::new(),
            trees: BTreeSet::new(),
            held: Held::default(),
            rescan: false,
            recheck: false,
            lost_roots: BTreeSet::new(),
            catch_up: false,
            heard: Instant::now(),
            woke: None,
            poll: Poll::default(),
            rewatch: BTreeMap::new(),
            shares: BTreeMap::new(),
            started: Instant::now(),
            share_checked: None,
            retry_checked: None,
            marks: Marks::default(),
            shown: Arc::default(),
            journals: Arc::default(),
            missed: BTreeSet::new(),
            left: Arc::default(),
            others: Others::default(),
            part: PART,
        }
    }

    pub(super) fn run(&mut self) -> Result<(), Closed> {
        // Everything before the watcher's first position is in the index already: the walk
        // or catch-up that came before attaching listed it.
        if let Some(m) = self.w.start_mark.take() {
            self.send_mark(m)?;
        }
        // A first index holds what this watcher walked: every share folder was listed since it
        // was made, so the next start reads only what changed. What another computer listed is
        // older.
        let copied = self.check_copied().unwrap_or(i64::MAX);
        let shares = self.w.roots.iter().any(|r| self.w.rules.net.any_under(r));
        if shares && !self.w.caught_up && self.w.full_listing.is_none() {
            let full = FullListing {
                began: self.w.created.min(copied),
                settings: self.w.settings_key,
            };
            self.w.send_full_listing(&*self.sink, full)?;
        }
        self.lists.append(&mut self.w.checks.again);
        // Told also where shares are not rescanned, which is what keeps them up to date.
        self.refresh_shares();
        self.show_shares();
        if self.has_work() {
            self.flush()?;
        }
        if PER_FOLDER {
            if let Some(j) = &self.w.journal {
                let flag = Arc::new(AtomicBool::new(false));
                let f = flag.clone();
                let tx = self.w.wake.clone();
                let wake: changes::Wake = Arc::new(move || {
                    f.store(true, Relaxed);
                    tx.send(wake_event());
                });
                // Kept while this runs: the system's side may hold only a weak reference.
                if j.observe(wake.clone()) {
                    self.woke = Some((flag, wake));
                }
            }
        }
        while !self.stop.load(Relaxed) {
            self.aside_tick()?;
            self.places_tick()?;
            self.gone_tick()?;
            self.idle_tick()?;
            self.waited_tick()?;
            if PER_FOLDER {
                self.polled_tick()?;
            }
            if !self.rewatch.is_empty() || self.probe.is_some() {
                self.rewatch_tick()?;
            }
            self.check_tick();
            self.others_tick()?;
            if self
                .share_checked
                .is_none_or(|t| t.elapsed() >= SHARE_CHECK)
            {
                self.share_tick(Instant::now())?;
            }
            if self
                .retry_checked
                .is_none_or(|t| t.elapsed() >= RETRY_CHECK)
            {
                self.retry_checked = Some(Instant::now());
                self.retry_tick(Instant::now())?;
            }
            let now = Instant::now();
            self.w.paces.lock().unwrap().trim(now);
            let next = match self.w.rx.try_recv() {
                Some(ev) => Some(ev),
                None => {
                    self.heard = now;
                    // Before each wait, not when one runs out: events can come all the time, if
                    // only from folders that are left out, and then none does.
                    self.mark_tick()?;
                    self.w.rx.recv_timeout(self.wait())
                }
            };
            let first = match next {
                Some(ev) if is_wake(&ev) => continue,
                Some(ev) => ev,
                None => continue,
            };
            self.note(first);
            // Events of folders that wait anyway need no gathering: with a file written all
            // the time that would wake this thread twice more for each.
            if !self.has_work() {
                continue;
            }
            let began = Instant::now();
            while began.elapsed() < self.w.opt.max_delay {
                match self.w.rx.recv_timeout(self.w.opt.quiet) {
                    Some(ev) => self.note(ev),
                    None => break,
                }
            }
            self.flush()?;
        }
        Ok(())
    }

    /// How long to wait for an event before looking again at what is due: until the first
    /// thing that is, and at most `IDLE_LOOK`, so that with nothing to do the watcher sleeps.
    /// Requests from other threads wake the wait (`WatchHandle::wake`), and so do the system's
    /// change record and what runs beside this thread (`on_the_side`). A polling round under
    /// way looks every tick (each polls for its share of the time since the last).
    fn wait(&self) -> Duration {
        let pace = self.poll_pace();
        if self.poll.cursor.is_some() {
            return pace.tick;
        }
        let now = Instant::now();
        let until = |at: Instant| at.saturating_duration_since(now);
        let mut wait = IDLE_LOOK;
        if PER_FOLDER && self.round_wanted() {
            let round = self.round_from().map_or(Duration::ZERO, until);
            // Woken sooner than a calm round is due, to see whether searches began.
            wait = wait.min(round.max(POLL_TICK)).min(POLL_LOOK);
        }
        if self.probe.is_none() {
            for (at, _) in self.rewatch.values() {
                wait = wait.min(until(*at));
            }
        }
        if let Some(at) = self.w.paces.lock().unwrap().next() {
            wait = wait.min(until(at));
        }
        if let Some(at) = self.next_share_look(now) {
            wait = wait.min(until(at));
        }
        if let Some(at) = self.w.rules.learnt.failures.next_due() {
            let checked = self.retry_checked.map_or(now, |t| t + RETRY_CHECK);
            wait = wait.min(until(at.max(checked)));
        }
        if self.w.deferred.is_some() {
            wait = wait.min(IDLE_CHECK);
        }
        if let Some(at) = self.next_look_for_others() {
            wait = wait.min(until(at));
        }
        if let Some(at) = self.next_mark_look(now) {
            wait = wait.min(until(at));
        }
        wait.max(Duration::from_millis(1))
    }

    /// Whether the events noted ask for anything now.
    fn has_work(&self) -> bool {
        self.rescan || self.catch_up || !self.trees.is_empty() || !self.lists.is_empty()
    }

    /// Something changed in `dir`: list it again at the next flush, or later when it was listed
    /// only just now (`Paces`). `names`: names came or went in it. Whether it waits is asked
    /// here and not again: a folder in `lists` stays there until it is listed.
    fn list_soon(&mut self, dir: &Path, names: bool) {
        if self.lists.contains(dir) {
            return;
        }
        if self.walked_aside(dir) {
            // Listed once the walk is done, whatever its pace.
            if !self.held.lists.contains(dir) {
                self.held.lists.insert(dir.to_path_buf());
                self.marks.dirty.get_or_insert_with(Instant::now);
            }
            return;
        }
        let mut paces = self.w.paces.lock().unwrap();
        if paces.hold(dir, names, self.heard, Instant::now()) {
            // To be covered by a mark, as what a flush sends is.
            self.marks.dirty.get_or_insert_with(Instant::now);
        } else {
            self.lists.insert(dir.to_path_buf());
        }
    }

    /// Take out of the index what this program took off the disk (`WatchHandle::gone`).
    pub(super) fn gone_tick(&mut self) -> Result<(), Closed> {
        let gone = std::mem::take(&mut *self.w.gone.lock().unwrap());
        for p in &gone {
            // A root's own entry stays, as when its drive goes.
            let root = self.w.root_of(p).filter(|r| *r != p);
            let there = std::fs::symlink_metadata(p);
            if root.is_none() || !there.is_err_and(|e| e.kind() == ErrorKind::NotFound) {
                continue;
            }
            self.w.forget(p);
            self.went(p);
            remove_entries(&*self.sink, p)?;
        }
        Ok(())
    }

    /// List the folders that waited long enough.
    fn waited_tick(&mut self) -> Result<(), Closed> {
        let due = self.w.paces.lock().unwrap().due(Instant::now());
        if due.is_empty() {
            return Ok(());
        }
        self.lists.extend(due);
        self.flush()
    }

    /// Record what an event asks for.
    pub(super) fn note(&mut self, ev: notify::Result<Event>) {
        if is_wake(&ev) {
            return;
        }
        self.w.stats.events.fetch_add(1, Relaxed);
        let ev = match ev {
            Ok(ev) => ev,
            Err(e) => {
                // One of a share's own folder tells that the share went, not that events did.
                let own = e.paths.iter().all(|p| self.shares.contains_key(p));
                if e.paths.is_empty() || !own {
                    self.missed_events(&e.paths);
                }
                self.lost(&e.paths);
                self.watch_lost(&e.paths);
                return;
            }
        };
        if ev.need_rescan() {
            self.missed_events(&ev.paths);
            self.lost(&ev.paths);
            return;
        }
        if only_read(&ev) {
            return;
        }
        for (i, p) in ev.paths.iter().enumerate() {
            let (from, to) = moves(&ev.kind, i);
            self.touched(p, from, to);
        }
    }

    /// `p` changed. `gone`: it may have left this path. `new`: it may have arrived here.
    /// What is left out by name or path is dropped here; by attributes, at `flush`.
    pub(super) fn touched(&mut self, p: &Path, gone: bool, new: bool) {
        if !self.shares.is_empty() {
            if self.is_shared_folder(p, new && !gone) {
                return;
            }
            self.share_used(p, Instant::now());
        }
        let Some(root) = self.w.root_of(p) else {
            return;
        };
        if self.w.rules.skipped(Some(root), p) {
            return;
        }
        if self.w.roots.iter().any(|r| r == p) {
            // A root's parent is not ours to list.
            self.trees.insert(p.to_path_buf());
            if gone {
                // On Windows notify reports a share root that went offline as removed, with
                // no error, and drops its watch.
                self.watch_lost(&[p.to_path_buf()]);
            }
            return;
        }
        if let Some(parent) = p.parent() {
            self.list_soon(parent, gone || new);
        }
        if gone {
            self.w.forget(p);
            self.went(p);
        }
        // A folder that could not be listed may have become readable (its permissions
        // changed), and one left out by its attributes may no longer be: walk it. `flush`
        // drops it again if it is still left out.
        let retry =
            !gone && !new && (self.w.rules.was_unreadable(p) || self.w.rules.was_skipped_dir(p));
        // A folder said to be gone that is there: a new folder took its place, and the old
        // one's event came late (the old folder's own DELETE_SELF or MOVE_SELF can arrive in a
        // later batch than the parent's report of the new folder, which may already be walked
        // and watched). Forgetting dropped the new folder's watches too: walk it again.
        if (new || retry || gone)
            && self.w.may_walk(p)
            && std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
        {
            self.trees.insert(p.to_path_buf());
        }
    }

    /// Something was lost: walk again what it concerns. Nothing below a skipped entry is in
    /// the index, so a loss there can only concern the folder holding that entry: that folder
    /// is listed again, never walked.
    fn lost(&mut self, paths: &[PathBuf]) {
        self.w.stats.rescans.fetch_add(1, Relaxed);
        let mine: Vec<&PathBuf> = paths.iter().filter(|p| self.w.under_roots(p)).collect();
        // Marks taken before now may claim events that were dropped: none of them is sent.
        self.marks.samples.clear();
        if mine.is_empty() {
            self.recheck = PER_FOLDER;
            // An overflow (inotify's queue filled, as while the system froze the app): what
            // changed since the last mark is in the system's record, where there is one.
            if self.w.journal.is_some() && self.marks.last_sent.is_some() {
                self.catch_up = true;
            } else {
                self.rescan = true;
            }
        } else {
            for p in mine {
                let root = self.w.root_of(p);
                if let Some(s) = self.w.rules.skipped_at(root, p) {
                    if let Some(holder) = s.parent().filter(|h| self.w.under_roots(h)) {
                        self.list_soon(holder, true);
                    }
                    continue;
                }
                // A root stays itself even when it cannot be read now: its parent is not ours
                // to walk.
                let p = if p.is_dir() || self.w.roots.contains(p) {
                    p.clone()
                } else {
                    p.parent().map_or(p.clone(), Path::to_path_buf)
                };
                self.trees.insert(p);
            }
        }
    }

    /// Send what the gathered events ask for. When the writer ends first, the folders are still
    /// in `lists` and `trees`, for `left_off`.
    pub(super) fn flush(&mut self) -> Result<(), Closed> {
        let (lists, trees) = (self.lists.clone(), self.trees.clone());
        let sent = self.flush_now();
        if sent.is_err() {
            self.lists.extend(lists);
            self.trees.extend(trees);
        }
        sent
    }

    /// The long walk is over: what waited for it is to be done.
    pub(super) fn let_go(&mut self) {
        let Held {
            mut lists,
            mut trees,
        } = std::mem::take(&mut self.held);
        self.lists.append(&mut lists);
        self.trees.append(&mut trees);
    }

    /// After a loss, stop watching the folders that went unheard, which would count against the
    /// watches there may be for good, and watch those that took their place. Not beside a long
    /// walk, which watches folders itself: what a loss has walked again waits for it too.
    fn recheck_watches(&mut self) {
        if !self.recheck || self.aside.is_some() {
            return;
        }
        self.recheck = false;
        let backend = Arc::clone(&self.w.watches.lock().unwrap().backend);
        for p in recheck(&backend) {
            self.w.forget(&p);
            if std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir()) {
                self.trees.insert(p);
            }
        }
    }

    fn flush_now(&mut self) -> Result<(), Closed> {
        self.recheck_watches();
        if std::mem::take(&mut self.catch_up) && !self.rescan {
            self.catch_up_since_mark();
        }
        if std::mem::take(&mut self.rescan) {
            // Roots still waiting for the PC to be idle are walked whole then anyway.
            let waiting = self.w.deferred.as_ref().map_or(&[][..], |d| &d.roots[..]);
            let roots = self.w.roots.iter().filter(|r| !waiting.contains(r));
            // Folders on a share are polled where each is watched by itself: no event of theirs
            // was lost.
            let own = self.w.per_folder;
            let heard = |r: &&PathBuf| !own || !self.w.rules.net.is_remote(r);
            let lost: Vec<PathBuf> = roots.filter(heard).cloned().collect();
            if own {
                self.lost_roots.extend(lost.iter().cloned());
            }
            self.trees.extend(lost);
        }
        self.forget_missed()?;
        self.leave_to_checks()?;
        let mut seen = HashMap::new();
        let trees = self
            .w
            .outer_trees(std::mem::take(&mut self.trees), &mut seen);
        if !trees.is_empty() || !self.lists.is_empty() {
            self.marks.dirty.get_or_insert_with(Instant::now);
        }
        let trees = self.set_aside(trees);
        if self.aside.is_some() {
            let (mut held, now) = std::mem::take(&mut self.lists)
                .into_iter()
                .partition(|d| self.walked_aside(d));
            self.lists = now;
            self.held.lists.append(&mut held);
        }
        let (sink, stop) = (&self.sink, &self.stop);
        let mut walked = Vec::new();
        let r = self.w.gather(&trees, &mut self.lists, &mut seen, &mut |f| {
            if let Found::Walk(w) = &f {
                // Cut short by `stop`: what it found is not all there is.
                if stop.load(Relaxed) {
                    return Err(Closed);
                }
                walked.extend(w.roots().iter().cloned());
            }
            send_found(sink, &f)
        });
        self.w.undefer(&walked);
        self.walked_whole(&walked);
        r?;
        self.w.stats.flushes.fetch_add(1, Relaxed);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::watch::lost::REWATCH_FIRST;
    use crate::watch::testing::*;
    use crate::watch::watches::PER_FOLDER;
    use crate::watch::{WatchOptions, Watcher};
    use index_core::{BuildOptions, Snapshot, Writer, WriterOptions};
    use notify::event::{Flag, ModifyKind};
    use notify::EventKind;
    use std::sync::mpsc::channel;

    /// A change of permissions or attributes lists its folder again, which reads the new
    /// flags (see `list`).
    #[test]
    fn a_metadata_change_lists_its_folder_again() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::write(root.join("a/f"), b"1").unwrap();
        let watcher = Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        let mut run = Run::new(watcher, Collect(Arc::default()));
        let chmod = EventKind::Modify(ModifyKind::Metadata(notify::event::MetadataKind::Any));
        run.note(Ok(Event::new(chmod).add_path(root.join("a/f"))));
        assert_eq!(run.lists, BTreeSet::from([root.join("a")]));
        assert!(run.trees.is_empty());
        run.flush().unwrap();
        assert_eq!(run.w.stats.relists.load(Relaxed), 1);
    }

    /// A loss signal re-walks the roots, finding changes no event reported.
    #[test]
    fn a_rescan_finds_what_events_missed() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::write(root.join("a/b/old"), b"1").unwrap();
        let watcher = Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        let walked = watcher.walk();
        let first = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
        let mut w = Writer::new(&first, WriterOptions::default());

        std::fs::remove_file(root.join("a/b/old")).unwrap();
        std::fs::create_dir_all(root.join("a/c/d")).unwrap();
        std::fs::write(root.join("a/c/d/new"), b"22").unwrap();

        let items = Arc::new(Mutex::new(Vec::new()));
        let mut run = Run::new(watcher, Collect(items.clone()));
        // The queued events are never read: only the loss signal drives this.
        run.note(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
        run.flush().unwrap();
        run.settle().unwrap();
        for item in items.lock().unwrap().drain(..) {
            item(&mut w);
        }
        assert!(find(&w, &root.join("a/b/old")).is_none());
        assert_eq!(find(&w, &root.join("a/c/d/new")).map(|f| f.size), Some(2));
        assert_eq!(run.w.stats.rescans.load(Relaxed), 1);
        assert_eq!(run.w.stats.tree_walks.load(Relaxed), 1);

        // A watcher error naming a folder re-walks that folder only.
        std::fs::write(root.join("a/c/later"), b"333").unwrap();
        run.note(Err(
            notify::Error::generic("lost").add_path(root.join("a/c"))
        ));
        run.flush().unwrap();
        run.settle().unwrap();
        for item in items.lock().unwrap().drain(..) {
            item(&mut w);
        }
        assert_eq!(find(&w, &root.join("a/c/later")).map(|f| f.size), Some(3));
        assert_eq!(run.w.stats.tree_walks.load(Relaxed), 2);
    }

    /// Folders that went while the system's queue was full keep no watch, which would count
    /// against the watches there may be for good, and one that a new folder took the place of
    /// is followed.
    #[cfg(target_os = "linux")]
    #[test]
    fn after_a_loss_only_the_folders_there_are_stay_watched() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        for n in ["stays", "gone/in", "replaced/old", "moved"] {
            std::fs::create_dir_all(root.join(n)).unwrap();
        }
        let watcher = Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        let ix = live(&watcher.walk());
        let mut run = Run::new(watcher, Live(ix.0.clone()));
        std::fs::remove_dir_all(root.join("gone")).unwrap();
        std::fs::remove_dir_all(root.join("replaced")).unwrap();
        std::fs::create_dir(root.join("replaced")).unwrap();
        std::fs::rename(root.join("moved"), root.join("stays/here")).unwrap();
        // What the system told of it is lost.
        std::thread::sleep(Duration::from_millis(100));
        while run.w.rx.recv_timeout(Duration::from_millis(50)).is_some() {}
        assert_eq!(run.w.watches.lock().unwrap().watched(), 7);
        run.note(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
        run.flush().unwrap();
        run.settle().unwrap();
        let backend = run.w.watches.lock().unwrap().backend.clone();
        let mut watched = backend.watched_paths();
        watched.sort();
        let there = ["", "replaced", "stays", "stays/here"].map(|n| root.join(n));
        assert_eq!(watched, there.map(|p| p.components().collect::<PathBuf>()));
        assert_eq!(run.w.stats.watches.load(Relaxed), 4);
        while run.w.rx.try_recv().is_some() {}
        std::fs::write(root.join("replaced/new"), b"1").unwrap();
        let heard = run.w.rx.recv_timeout(Duration::from_secs(5));
        let heard = heard.expect("its changes are told").unwrap();
        assert_eq!(heard.paths, [root.join("replaced/new")]);
    }

    /// Where a share's folders are polled, events lost elsewhere say nothing of it: it is not
    /// read whole for them.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_loss_of_local_events_reads_no_share_again() {
        let d = testkit::TempDir::new();
        let base = crate::path::normalise(d.path()).unwrap();
        let roots = [base.join("here"), base.join("nas")];
        for r in &roots {
            std::fs::create_dir_all(r.join("a")).unwrap();
        }
        let mut watcher = Watcher::new(&roots, &WatchOptions::default()).unwrap();
        mount_nas(&mut watcher, &roots[1]);
        let ix = live(&watcher.walk());
        let mut run = Run::new(watcher, Live(ix.0.clone()));
        run.refresh_shares();
        assert_eq!(run.shares.len(), 1);
        let slow = crate::net::Held::new(&roots[0].join("a"));
        run.note(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
        run.flush().unwrap();
        assert_eq!(run.aside.as_ref().unwrap().tree, roots[0]);
        assert!(run.held.trees.is_empty() && run.missed.is_empty());
        drop(slow);
        run.settle().unwrap();
        assert_eq!(run.w.stats.tree_walks.load(Relaxed), 1);
        crate::net::MOUNTED
            .lock()
            .unwrap()
            .retain(|p| p != &roots[1]);
    }

    /// Folders that could not be read are not remembered once they are gone.
    #[test]
    fn an_unreadable_folder_that_went_is_forgotten() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let watcher = Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        let mut run = run_for(watcher, &Arc::new(Mutex::new(Vec::new())));
        let (tmp, stays) = (root.join("private-1"), root.join("private-10"));
        run.w.rules.note_unreadable(&tmp.join("in"));
        run.w.rules.note_unreadable(&stays);
        run.w.rules.learnt.skipped_dirs.insert(tmp.clone());
        run.touched(&tmp, true, false);
        assert!(!run.w.rules.was_unreadable(&tmp.join("in")));
        assert!(!run.w.rules.was_skipped_dir(&tmp));
        assert!(run.w.rules.was_unreadable(&stays));
    }

    /// A loss signalled inside a skipped folder walks nothing there: the skipped folder and
    /// what is below it stay out of the index.
    #[test]
    fn a_loss_inside_a_skipped_folder_indexes_nothing_there() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        std::fs::create_dir_all(root.join("node_modules/.cache/x")).unwrap();
        std::fs::write(root.join("node_modules/.cache/x/f"), b"1").unwrap();
        std::fs::write(root.join("kept"), b"1").unwrap();
        let watcher = Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        let walked = watcher.walk();
        let first = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
        let mut w = Writer::new(&first, WriterOptions::default());
        assert!(find(&w, &root.join("node_modules")).is_none());

        let items = Arc::new(Mutex::new(Vec::new()));
        let mut run = Run::new(watcher, Collect(items.clone()));
        std::fs::write(root.join("later"), b"22").unwrap();
        for p in [
            "node_modules/.cache/x",
            "node_modules/.cache/x/f",
            "node_modules",
        ] {
            run.note(Err(notify::Error::generic("lost").add_path(root.join(p))));
        }
        run.flush().unwrap();
        for item in items.lock().unwrap().drain(..) {
            item(&mut w);
        }
        assert!(find(&w, &root.join("node_modules")).is_none());
        assert_eq!(find(&w, &root.join("kept")).map(|f| f.size), Some(1));
        // The folder holding the skipped one is listed again, which is all a loss there can
        // concern.
        assert_eq!(find(&w, &root.join("later")).map(|f| f.size), Some(2));
        assert_eq!(run.w.stats.tree_walks.load(Relaxed), 0);
    }

    /// With folders to poll and no round under way, the watcher sleeps until the next round.
    #[cfg(target_os = "linux")]
    #[test]
    fn between_polling_rounds_the_watcher_sleeps() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let nas = root.join("nas");
        std::fs::create_dir(&nas).unwrap();
        // Far apart, so that the next is not due however slowly the test runs.
        let opt = WatchOptions {
            min_round: Duration::from_secs(600),
            ..WatchOptions::default()
        };
        let mut watcher = Watcher::new(std::slice::from_ref(&root), &opt).unwrap();
        mount_nas(&mut watcher, &nas);
        watcher.walk();
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);
        let mut run = run_for(watcher, &Arc::new(Mutex::new(Vec::new())));
        assert_eq!(run.wait(), POLL_TICK, "a first round is due");
        run.poll_tick().unwrap();
        assert_eq!(run.w.stats.rounds.load(Relaxed), 1);
        assert_eq!(run.wait(), POLL_LOOK, "the next is far");
        run.poll.cursor = Some(nas);
        assert_eq!(run.wait(), POLL_TICK, "a round under way");
    }

    /// With nothing due the watcher sleeps long; what is due shortens the wait.
    #[test]
    fn an_idle_watcher_sleeps_until_something_is_due() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        std::fs::create_dir(root.join("a")).unwrap();
        let watcher = Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        watcher.walk();
        let mut run = run_for(watcher, &Arc::new(Mutex::new(Vec::new())));
        // Without the change journal of the drive the test runs on, which has marks to take.
        run.w.journal = None;
        assert_eq!(run.wait(), IDLE_LOOK);
        // A folder whose listing failed is tried again after a while.
        let failures = run.w.rules.learnt.failures.clone();
        let err = std::io::Error::other("io");
        failures.record(&root.join("a"), crate::FailureKind::ReadError, &err, true);
        assert!(run.wait() < IDLE_LOOK, "{:?}", run.wait());
        failures.listed(&root.join("a"));
        assert_eq!(run.wait(), IDLE_LOOK);
        // A change in a folder listed just now waits for its time: ten seconds, as if the
        // listing had taken long.
        run.note(Ok(created(root.join("a/x"))));
        assert!(run.has_work());
        run.flush().unwrap();
        assert_eq!(run.wait(), IDLE_LOOK);
        listed_slowly(&run.w, &root.join("a"), Instant::now());
        run.note(Ok(created(root.join("a/y"))));
        assert!(!run.has_work());
        assert!(run.wait() <= Duration::from_secs(11), "{:?}", run.wait());
    }

    /// `dir` was listed at `at`, which took so long that a new name waits ten seconds, and a
    /// file changed in place a minute.
    fn listed_slowly(w: &Watcher, dir: &Path, at: Instant) {
        let took = Duration::from_secs(60);
        w.paces.lock().unwrap().listed(dir, took, at);
    }

    /// A new file in a folder listed long enough ago for new names is listed at once, though a
    /// file changed in place there would still wait: also after the events that came with it
    /// were gathered.
    #[test]
    fn a_new_file_does_not_wait_as_a_changed_one_does() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let watcher = Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        let ix = live(&watcher.walk());
        listed_slowly(&watcher, &root, Instant::now() - Duration::from_secs(12));
        let handle = watcher.attach(Live(ix.0.clone()));
        std::fs::write(root.join("new"), b"1").unwrap();
        let began = Instant::now();
        while ix.find(&root.join("new")).is_none() {
            assert!(began.elapsed() < Duration::from_secs(20), "it waits");
            std::thread::sleep(Duration::from_millis(10));
        }
        handle.stop();
    }

    /// What this program took away leaves the index at once, with what is in it, though its
    /// folder would wait to be listed; what is there, or in no root, changes nothing.
    #[test]
    fn what_this_program_deleted_does_not_wait_for_its_folder() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        std::fs::create_dir_all(root.join("sub/in")).unwrap();
        for f in ["file", "stays", "sub/in/deep"] {
            std::fs::write(root.join(f), b"1").unwrap();
        }
        let watcher = Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        let ix = live(&watcher.walk());
        let mut run = Run::new(watcher, Live(ix.0.clone()));
        let tell = |run: &mut Run<Live>, names: &[&str]| {
            let paths = names.iter().map(|n| root.join(n));
            run.w.gone.lock().unwrap().extend(paths);
            run.gone_tick().unwrap();
        };
        std::fs::remove_file(root.join("file")).unwrap();
        std::fs::remove_dir_all(root.join("sub")).unwrap();
        tell(&mut run, &["file", "stays", "sub", "../elsewhere"]);
        for gone in ["file", "sub", "sub/in", "sub/in/deep"] {
            assert!(ix.find(&root.join(gone)).is_none(), "{gone}");
        }
        assert!(ix.find(&root.join("stays")).is_some());
        assert!(run.w.gone.lock().unwrap().is_empty());
        // Its drive went, say: a root keeps its entry.
        std::fs::remove_dir_all(&root).unwrap();
        tell(&mut run, &[""]);
        run.w.gone.lock().unwrap().push(root.clone());
        run.gone_tick().unwrap();
        assert!(ix.find(&root).is_some());
        std::fs::create_dir(&root).unwrap();
    }

    /// A folder let through that waits for a long walk is listed when the walk is done, however
    /// many events come in it meanwhile.
    #[test]
    fn a_folder_that_waits_for_a_long_walk_is_not_held_again() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        std::fs::create_dir(root.join("a")).unwrap();
        let watcher = Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        let ix = live(&watcher.walk());
        let mut run = Run::new(watcher, Live(ix.0.clone()));
        let slow = crate::net::Held::new(&root.join("a"));
        run.trees.insert(root.clone());
        run.flush().unwrap();
        assert!(run.aside.is_some());
        let at = Instant::now() - Duration::from_secs(12);
        listed_slowly(&run.w, &root.join("a"), at);
        run.note(Ok(created(root.join("a/x"))));
        run.flush().unwrap();
        let written = EventKind::Modify(ModifyKind::Data(notify::event::DataChange::Any));
        run.note(Ok(Event::new(written).add_path(root.join("a/x"))));
        run.flush().unwrap();
        assert!(run.held.lists.contains(&root.join("a")) && !run.has_work());
        drop(slow);
        run.settle().unwrap();
        assert!(run.lists.is_empty());
        assert!(run.w.paces.lock().unwrap().next().is_none());
    }

    fn created(p: PathBuf) -> Event {
        Event::new(EventKind::Create(notify::event::CreateKind::File)).add_path(p)
    }

    /// While a change waits, a mark claims only what came before it.
    #[test]
    fn no_mark_claims_a_change_that_waits() {
        use crate::journal::tests::Fake;
        use crate::watch::marks::MARK_SETTLE;
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let mut watcher =
            Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        let fake = Arc::new(Fake::default());
        let roots = [root.clone()];
        watcher.journal = Some(Box::new(crate::journal::Journal::new(fake, 5, &roots)));
        let mut run = run_for(watcher, &Arc::new(Mutex::new(Vec::new())));
        let sent = |run: &Run<Collect>| {
            let last = run.marks.last_sent.as_deref().map(<[u8]>::to_vec);
            (run.w.stats.marks.load(Relaxed), last)
        };
        let now = Instant::now();
        // The change came after `heard`, and waits.
        run.heard = now - MARK_SETTLE;
        listed_slowly(&run.w, &root, now);
        run.note(Ok(created(root.join("x"))));
        assert!(!run.has_work());
        let before = run.heard - MARK_SETTLE;
        run.marks.dirty = Some(before);
        run.marks.samples = [(before, vec![1]), (run.heard, vec![2])].into();
        run.mark_tick().unwrap();
        assert_eq!(sent(&run), (1, Some(vec![1])));
        // The other is safe once the change is listed.
        run.marks.dirty = Some(run.heard);
        run.mark_tick().unwrap();
        assert_eq!(sent(&run).0, 1, "it waits");
        assert!(run.wait() > POLL_TICK, "nothing to do for it meanwhile");
        let due = run.w.paces.lock().unwrap().due(now + IDLE_LOOK);
        run.lists.extend(due);
        run.mark_tick().unwrap();
        assert_eq!(sent(&run).0, 1, "nor just before");
        run.flush().unwrap();
        run.mark_tick().unwrap();
        assert_eq!(sent(&run), (2, Some(vec![2])));
    }

    /// The watcher does not spin while it is asked whether a lost root is back.
    #[test]
    fn asking_for_a_lost_root_does_not_spin() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let watcher = Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        let mut run = run_for(watcher, &Arc::new(Mutex::new(Vec::new())));
        run.rewatch
            .insert(root.clone(), (Instant::now(), REWATCH_FIRST));
        assert!(run.wait() < POLL_TICK, "due");
        let (_asked, answer) = channel();
        run.probe = Some(answer);
        run.rewatch_tick().unwrap();
        assert!(run.wait() >= POLL_TICK);
    }

    /// The event that an old folder left can arrive in a later batch than the event that a
    /// new folder took its place, after the new folder was walked and watched. The new folder
    /// must stay watched.
    #[test]
    fn a_late_removal_of_a_replaced_folder_keeps_the_new_one_watched() {
        if !PER_FOLDER {
            return;
        }
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let x = root.join("x");
        std::fs::create_dir_all(x.join("old")).unwrap();
        let watcher = Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        let walked = watcher.walk();
        let first = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
        let mut w = Writer::new(&first, WriterOptions::default());
        let items = Arc::new(Mutex::new(Vec::new()));
        let mut run = run_for(watcher, &items);
        let watched = |run: &Run<Collect>, p: &Path| {
            let ws = run.w.watches.lock().unwrap();
            ws.is_watched(p) || ws.polled.contains_key(p)
        };
        assert!(watched(&run, &x.join("old")));

        // x is replaced. The parent's watcher reports the removal and the new folder, in one
        // batch; the new folder is walked and watched.
        std::fs::remove_dir_all(&x).unwrap();
        std::fs::create_dir_all(x.join("new")).unwrap();
        run.note(Ok(Event::new(EventKind::Remove(
            notify::event::RemoveKind::Folder,
        ))
        .add_path(x.clone())));
        run.note(Ok(Event::new(EventKind::Create(
            notify::event::CreateKind::Folder,
        ))
        .add_path(x.clone())));
        run.flush().unwrap();
        assert!(watched(&run, &x) && watched(&run, &x.join("new")));
        // Then the old folder's own watcher reports that it went, in the next batch.
        run.note(Ok(Event::new(EventKind::Remove(
            notify::event::RemoveKind::Folder,
        ))
        .add_path(x.clone())));
        run.flush().unwrap();
        assert!(watched(&run, &x), "the new folder lost its watch");
        assert!(watched(&run, &x.join("new")));
        assert!(!watched(&run, &x.join("old")));
        for item in items.lock().unwrap().drain(..) {
            item(&mut w);
        }
        assert!(find(&w, &x.join("new")).is_some_and(|f| f.is_dir));
        assert!(find(&w, &x.join("old")).is_none());
    }
}
