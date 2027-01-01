//! When each network share is rescanned, and whether its unchanged folders are skipped.

use super::aside::Why;
use super::gone::Gone;
use super::handle::ShareNow;
use super::run::Run;
use super::Watcher;
use crate::apply::{send_retry, Closed, Sink};
use crate::walk::Walked;
use index_core::{FullListing, Target};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

impl Watcher {
    /// Tell the watcher the last full listing of the shares the index it sends to keeps
    /// (`Snapshot::full_listing`): while it is recent and of these settings, the catch-up after
    /// a restart skips share folders that did not change (`catch_up_skipping`), and rescans
    /// count from it. One of other settings is no full listing for this watcher.
    pub fn set_full_listing(&mut self, full: Option<FullListing>) {
        self.full_listing = full.filter(|f| f.settings == self.settings_key);
        self.listed_otherwise = full.is_some() && self.full_listing.is_none();
    }

    /// The last full listing of the shares, as this watcher knows it.
    pub fn full_listing(&self) -> Option<FullListing> {
        self.full_listing
    }

    /// How old the last full listing may be before the next walk of the shares lists every
    /// folder: `full_rescan_every` intervals of an idle share's rescans (twice the setting, see
    /// `share_due`), 24 hours each when rescans are off. Shorter, and an idle share's own count
    /// would never come round before the age forced a full rescan, waking its disks early.
    pub(super) fn full_listing_age(&self) -> Duration {
        let every = match self.rescan_every.load(Relaxed) {
            0 => Duration::from_secs(24 * 3600),
            ms => Duration::from_millis(ms).saturating_mul(2),
        };
        every.saturating_mul(self.opt.full_rescan_every.max(1))
    }

    /// Whether the last full listing is known and stale: by this machine's clock it is at
    /// least `full_listing_age` old, or in the future (the clock was set back).
    fn full_listing_stale(&self) -> bool {
        self.full_listing.is_some_and(|f| {
            let age = oskit::now().saturating_sub(f.began);
            age < 0 || age as u64 >= self.full_listing_age().as_secs()
        })
    }

    /// Whether a walk may skip share folders that did not change: a full listing is known, of
    /// these settings, and not stale.
    pub(super) fn may_skip(&self) -> bool {
        self.full_listing.is_some() && !self.full_listing_stale()
    }

    /// The full listing a walk of `walked_roots` that began at `began` and listed every
    /// folder makes, when it covers every share: each root on a share or with one mounted
    /// below was walked, every root was reached, and every folder listed in full. `None`
    /// when there is no share, so an index of local folders never records one.
    pub(super) fn full_listing_of(
        &self,
        walked_roots: &[PathBuf],
        walked: &[&Walked],
        began: i64,
    ) -> Option<FullListing> {
        let shares: Vec<&PathBuf> = self
            .roots
            .iter()
            .filter(|r| self.rules.net.any_under(r))
            .collect();
        let whole = |w: &&Walked| w.unreachable_roots().is_empty() && w.cut_short() == 0;
        (!shares.is_empty()
            && shares.iter().all(|r| walked_roots.contains(r))
            && walked.iter().all(whole))
        .then_some(FullListing {
            began,
            settings: self.settings_key,
        })
    }

    /// Send `full` as the index's last full listing, after everything sent before, and know it.
    pub(super) fn send_full_listing(
        &mut self,
        sink: &dyn Sink,
        full: FullListing,
    ) -> Result<(), Closed> {
        send_retry(sink, || {
            Box::new(move |w: &mut dyn Target| w.set_full_listing(Some(full)))
        })?;
        self.full_listing = Some(full);
        Ok(())
    }
}

/// When a share was last walked whole, and last seen in use.
#[derive(Clone, Copy, Debug)]
pub(super) struct ShareClock {
    rescanned: Instant,
    /// How long before `rescanned` that was, in an earlier run.
    behind: Duration,
    used: Option<Instant>,
    /// Rescans done, for `full_rescan_every`.
    done: u64,
    /// When this share's last full listing began (Unix seconds): its last rescan that listed
    /// every folder and reached them all, or the index's full listing when the share was
    /// first seen.
    full: Option<i64>,
}

impl ShareClock {
    /// How long ago the share was last walked, at `now`.
    pub(super) fn since(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.rescanned)
            .saturating_add(self.behind)
    }

    /// When it is `d` since the share was last walked.
    fn after(&self, d: Duration) -> Option<Instant> {
        self.rescanned.checked_add(d.saturating_sub(self.behind))
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn set_behind(&mut self, secs: u64) {
        self.behind = Duration::from_secs(secs);
    }

    pub(super) fn full(&self) -> Option<i64> {
        self.full
    }

    pub(super) fn set_full(&mut self, began: i64) {
        self.full = Some(began);
    }

    fn walked(&mut self, now: Instant) {
        self.rescanned = now;
        self.behind = Duration::ZERO;
    }
}

/// How long after the last sign of use a share's disks are taken to be still spinning. NAS
/// units spin idle disks down after 10 minutes at the shortest setting (Synology, QNAP), and
/// commonly 20 or more, so 5 minutes leaves margin.
const IN_USE: Duration = Duration::from_secs(5 * 60);

/// How often the watcher looks at a share whose rescan is due, and the least time between two
/// looks.
pub(super) const SHARE_CHECK: Duration = Duration::from_secs(1);

/// Whether a share last rescanned at `c.rescanned` is rescanned at `now`, with rescans `every`
/// apart: once due, as soon as it is in use (used within `IN_USE`: a change seen on it, or the
/// user opening something there), so that its disks are already awake; and in any case at
/// twice the interval, so that a share nobody touches is still rescanned. A walk does not count
/// as use, so a rescan never makes the next one run on time.
fn share_due(c: &ShareClock, every: Duration, now: Instant) -> bool {
    let since = c.since(now);
    if since < every {
        return false;
    }
    since >= every.saturating_mul(2)
        || c.used
            .is_some_and(|u| now.saturating_duration_since(u) <= IN_USE)
}

/// A share rescan interval as `Watcher::rescan_every` holds it.
pub(super) fn rescan_millis(every: Option<Duration>) -> u64 {
    every.map_or(0, |d| {
        u64::try_from(d.as_millis()).unwrap_or(u64::MAX).max(1)
    })
}

impl<S: Sink + Send + Sync + 'static> Run<S> {
    /// The folders a share rescan walks: each root on a network file system, and each network
    /// mount below a local root, less those left out.
    fn share_targets(&self) -> Vec<PathBuf> {
        self.w.shares_of(&self.w.roots)
    }

    /// Bring `shares` in line with the shares there are now: a new one counts as rescanned
    /// when the watcher started (the walk before attaching read it) unless it is known to be
    /// longer ago, one no longer there is dropped.
    pub(super) fn refresh_shares(&mut self) {
        let targets = self.share_targets();
        let started = self.started;
        let full = self.w.full_listing.map(|f| f.began);
        self.shares.retain(|t, _| targets.contains(t));
        for t in targets {
            let (_, behind) = self.w.checks.start_of(&t);
            self.shares.entry(t).or_insert(ShareClock {
                rescanned: started,
                behind,
                used: None,
                done: 0,
                full,
            });
        }
    }

    /// `p` was used or changed at `now`: the share it is on, if any, is in use. Free when no
    /// share is indexed.
    pub(super) fn share_used(&mut self, p: &Path, now: Instant) {
        if let Some((_, c)) = self.shares.iter_mut().find(|(t, _)| p.starts_with(t)) {
            c.used = Some(now);
        }
    }

    /// Trees walked whole bring the shares at or below them up to date as a rescan would
    /// (a share back online, a lost watch): the next rescan counts from now.
    pub(super) fn walked_whole(&mut self, trees: &[PathBuf]) {
        if trees.is_empty() {
            return;
        }
        // Nor need they be checked any more.
        let under = |t: &Path| trees.iter().any(|w| t.starts_with(w));
        self.w.checks.keep(|t| !under(t));
        self.walked_now(trees);
    }

    /// The shares at or below `trees` are walked now: their next rescan counts from here.
    pub(super) fn walked_now(&mut self, trees: &[PathBuf]) {
        let now = Instant::now();
        for (t, c) in &mut self.shares {
            if trees.iter().any(|w| t.starts_with(w)) {
                c.walked(now);
            }
        }
    }

    /// When `share_tick` has something to do again: when a use was reported, or the first
    /// rescan is due. One due whose share is not in use runs at twice the interval; a use
    /// before that wakes the watcher, as a change seen there or a report.
    pub(super) fn next_share_look(&self, now: Instant) -> Option<Instant> {
        let every = match self.w.rescan_every.load(Relaxed) {
            0 => return None,
            ms => Duration::from_millis(ms),
        };
        let checked = self.share_checked.map_or(now, |t| t + SHARE_CHECK);
        if !self.w.used.lock().unwrap().is_empty() {
            return Some(checked);
        }
        let due = self.shares.values().filter_map(|c| {
            let at = c.after(every)?;
            if at > now || share_due(c, every, now) {
                return Some(at);
            }
            c.after(every.saturating_mul(2))
        });
        due.min().map(|at| at.max(checked))
    }

    /// Rescan the shares that are due at `now` (`share_due`), taking in the uses reported
    /// through `WatchHandle::share_used` first.
    pub(super) fn share_tick(&mut self, now: Instant) -> Result<(), Closed> {
        self.share_checked = Some(now);
        let used = std::mem::take(&mut *self.w.used.lock().unwrap());
        let every = self.w.rescan_every.load(Relaxed);
        if every == 0 {
            self.show_shares();
            return Ok(());
        }
        self.refresh_shares();
        for p in &used {
            self.share_used(p, now);
        }
        self.show_shares();
        let every = Duration::from_millis(every);
        let due: Vec<PathBuf> = self
            .shares
            .iter()
            .filter(|(t, c)| share_due(c, every, now) && !self.w.checks.waits(t))
            .map(|(t, _)| t.clone())
            .collect();
        for t in due {
            // One long walk at a time: the others stay due.
            if self.aside.is_some() {
                break;
            }
            self.rescan_share(&t);
        }
        Ok(())
    }

    /// Publish the shares' clocks and the roots offline for `WatchHandle::shares_now`: on each
    /// tick, and as a rescan begins and ends, so a long rescan does not show old times.
    pub(super) fn show_shares(&self) {
        let every = match self.w.rescan_every.load(Relaxed) {
            0 => None,
            ms => Some(Duration::from_millis(ms)),
        };
        let mut out: Vec<ShareNow> = self
            .shares
            .iter()
            .map(|(t, c)| ShareNow {
                path: t.clone(),
                offline: self.rewatch.contains_key(t),
                rescanned: Some(c.rescanned),
                behind: c.behind,
                start: self.w.checks.start_of(t).0,
                used: c.used,
                full: c.full.filter(|_| !self.w.checks.unfinished(t)),
                every,
                not_shared: self.others.failed.get(t).cloned(),
            })
            .collect();
        for r in self.rewatch.keys() {
            if !self.shares.contains_key(r) {
                out.push(ShareNow {
                    path: r.clone(),
                    offline: true,
                    ..ShareNow::default()
                });
            }
        }
        out.sort_by(|a, b| a.path.cmp(&b.path));
        let mut shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
        if *shown != out {
            *shown = out;
        }
    }

    /// Walk every share again now, due or not.
    #[cfg(test)]
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn rescan_shares(&mut self) -> Result<(), Closed> {
        self.refresh_shares();
        let all: Vec<PathBuf> = self.shares.keys().cloned().collect();
        for t in all {
            self.rescan_share(&t);
            self.settle()?;
        }
        Ok(())
    }

    /// Walk the share at `t` again. Every `full_rescan_every`-th rescan of it lists every
    /// folder; the others skip folders that did not change since they were last listed, as the
    /// index keeps it (see `walk::Seen`). A long walk: `rescanned` takes what it found.
    pub(super) fn rescan_share(&mut self, t: &Path) {
        let Some(c) = self.shares.get_mut(t) else {
            return;
        };
        c.walked(Instant::now());
        if self.w.roots.iter().any(|r| r == t) && self.rewatch.contains_key(t) {
            // Offline: the walk once it is watched again covers it.
            return;
        }
        let n = u64::from(self.w.opt.full_rescan_every.max(1));
        // Every n-th, and whenever the index's last full listing is too old and this share
        // was not listed in full since it (one made before a restart counts: the catch-up
        // after it skips too).
        let behind = c
            .full
            .is_none_or(|b| self.w.full_listing.is_none_or(|f| b <= f.began));
        let full = c.done % n == n - 1 || (self.w.full_listing_stale() && behind);
        c.done += 1;
        self.show_shares();
        self.w.stats.share_rescans.fetch_add(1, Relaxed);
        let began = oskit::now();
        self.walk_aside(
            t.to_path_buf(),
            Why::Rescan { full, began },
            Gone::default(),
        );
    }

    /// What a rescan of the share at `t` found is sent.
    pub(super) fn rescanned(
        &mut self,
        t: &Path,
        full: bool,
        began: i64,
        whole: bool,
    ) -> Result<(), Closed> {
        if full && whole {
            if let Some(c) = self.shares.get_mut(t) {
                c.full = Some(began);
            }
            self.record_full_listing()?;
        }
        self.show_shares();
        Ok(())
    }

    /// Once every share was listed in full, the oldest of those listings is the index's new
    /// full listing (`FullListing`), when it is newer than the one the index keeps. Recorded
    /// only when the index has a share, and sent after the walks, so the index keeps it with
    /// them.
    fn record_full_listing(&mut self) -> Result<(), Closed> {
        if !self.w.roots.iter().any(|r| self.w.rules.net.any_under(r)) {
            return Ok(());
        }
        // `None` sorts first: a share not yet listed in full leaves no full listing. Nor does
        // one whose listing is in the future, from before the clock was set back.
        let now = oskit::now();
        let Some(began) = self
            .shares
            .values()
            .map(|c| c.full.filter(|&b| b <= now))
            .min()
            .flatten()
        else {
            return Ok(());
        };
        // Kept unless older, or in the future (the clock was set back since).
        if self
            .w
            .full_listing
            .is_some_and(|f| f.began >= began && f.began <= now)
        {
            return Ok(());
        }
        let full = FullListing {
            began,
            settings: self.w.settings_key,
        };
        self.w.send_full_listing(&self.sink, full)
    }
}

#[cfg(test)]
// Some tests are only for Linux.
#[cfg_attr(not(target_os = "linux"), allow(unused_imports))]
mod tests {
    use super::*;
    use crate::apply::send_walk;
    use crate::watch::run::Run;
    use crate::watch::testing::*;
    use crate::watch::{WatchOptions, Watcher};
    use index_core::{Attrs, BuildOptions, Writer, WriterOptions};
    use notify::{Event, EventKind};
    use std::io;
    use std::sync::{Arc, Mutex};
    use std::time::SystemTime;

    /// A re-walk of a share skips leaf folders whose modified time is the one they had when
    /// they were last listed, lists the ones whose time moved and every folder that holds
    /// folders, and keeps what the index has for the skipped ones. The time that counts is the
    /// folder's own listing's, not one its parent's listing wrote into the index.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_rewalk_skips_share_folders_unchanged_since_listed() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let nas = root.join("nas");
        for f in ["same/x", "moved/y", "sub/inner/z"] {
            let p = nas.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"1").unwrap();
        }
        for f in ["same", "moved", "sub", "sub/inner"] {
            age(&nas.join(f), 0);
        }
        let mut watcher =
            Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        mount_nas(&mut watcher, &nas);
        let ix = live(&watcher.walk());

        // In place: the folder's time does not move. Added: it does.
        std::fs::write(nas.join("same/x"), b"22").unwrap();
        std::fs::write(nas.join("sub/inner/z"), b"22").unwrap();
        std::fs::write(nas.join("moved/new"), b"333").unwrap();
        age(&nas.join("same"), 0);
        age(&nas.join("sub/inner"), 0);
        age(&nas.join("moved"), 50);

        let walked = Arc::new(watcher.walk_skipping_unchanged(&ix));
        send_walk(&ix, &walked).unwrap();
        assert_eq!(watcher.stats.unchanged_skipped.load(Relaxed), 2);
        // Not a whole picture of the roots: what an index built from it alone would lose.
        assert_eq!(walked.skipped_unchanged(), 2);
        assert_eq!(ix.find(&nas.join("moved/new")).map(|f| f.size), Some(3));
        // Skipped: what the index held stays, sizes included.
        assert_eq!(ix.find(&nas.join("same/x")).map(|f| f.size), Some(1));
        assert_eq!(ix.find(&nas.join("sub/inner/z")).map(|f| f.size), Some(1));
        // Kept for leaves only.
        assert_eq!(ix.kept(&nas.join("moved")), Some(1_700_000_050));
        assert_eq!(ix.kept(&nas.join("sub")), None);

        // A change the watcher missed, then a relist of the parent only: the index now holds
        // the folder's new time (from the parent's listing) but not its new file. The next
        // skipping walk must still list the folder.
        let mut run = Run::new(watcher, Live(ix.0.clone()));
        std::fs::write(nas.join("same/missed"), b"4444").unwrap();
        age(&nas.join("same"), 10);
        run.relist(&nas).unwrap();
        assert_eq!(
            ix.find(&nas.join("same")).map(|f| f.modified),
            Some(1_700_000_010)
        );
        assert!(ix.find(&nas.join("same/missed")).is_none());
        let walked = Arc::new(run.w.walk_skipping_unchanged(&ix));
        send_walk(&ix, &walked).unwrap();
        assert_eq!(ix.find(&nas.join("same/missed")).map(|f| f.size), Some(4));
        assert_eq!(ix.find(&nas.join("same/x")).map(|f| f.size), Some(2));

        // A full walk lists them all.
        let walked = Arc::new(run.w.walk());
        send_walk(&ix, &walked).unwrap();
        assert_eq!(ix.find(&nas.join("sub/inner/z")).map(|f| f.size), Some(2));

        // Local folders are never skipped.
        std::fs::create_dir_all(root.join("local")).unwrap();
        std::fs::write(root.join("local/l"), b"1").unwrap();
        age(&root.join("local"), 0);
        send_walk(&ix, &Arc::new(run.w.walk())).unwrap();
        let before = run.w.stats.unchanged_skipped.load(Relaxed);
        let _ = run.w.walk_skipping_unchanged(&ix);
        // `same`, `moved` and `sub/inner`, nothing local.
        assert_eq!(run.w.stats.unchanged_skipped.load(Relaxed), before + 3);
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);
    }

    /// The rescan interval can be changed while the watcher runs: off stays off, and a new
    /// interval counts from the last rescan.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_share_rescan_interval_changes_while_running() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let nas = root.join("nas");
        std::fs::create_dir_all(&nas).unwrap();
        let opt = WatchOptions {
            share_rescan: None,
            ..WatchOptions::default()
        };
        let mut watcher = Watcher::new(std::slice::from_ref(&root), &opt).unwrap();
        mount_nas(&mut watcher, &nas);
        let _ = watcher.walk();
        let items = Arc::new(Mutex::new(Vec::new()));
        let h = watcher.attach(Collect(items));
        let rescans = || h.stats().share_rescans.load(Relaxed);
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(rescans(), 0);
        // Due at once, and with nothing using the share, run at twice that from the start.
        h.set_share_rescan(Some(Duration::from_millis(200)));
        let began = Instant::now();
        while rescans() < 2 && began.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(rescans() >= 2);
        h.set_share_rescan(None);
        std::thread::sleep(Duration::from_millis(300));
        let off = rescans();
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(rescans(), off);
        h.stop();
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);
    }

    /// A share that is back shows so at once, though the watcher looked at the shares only just
    /// before and has nothing else to do.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_share_that_is_back_shows_at_once() {
        let d = testkit::TempDir::new();
        let nas = crate::path::normalise(d.path()).unwrap();
        let mut watcher =
            Watcher::new(std::slice::from_ref(&nas), &WatchOptions::default()).unwrap();
        mount_nas(&mut watcher, &nas);
        let ix = live(&watcher.walk());
        let mut run = Run::new(watcher, Live(ix.0.clone()));
        let (shown, stop, wake) = (run.shown.clone(), run.stop.clone(), run.w.wake.clone());
        let offline = || shown.lock().unwrap().iter().any(|s| s.offline);
        run.rewatch
            .insert(nas.clone(), (Instant::now(), Duration::from_secs(2)));
        // As on Windows, where no folder is polled: that would wake the watcher too.
        run.woke = Some((Arc::default(), Arc::new(|| {})));
        run.share_tick(Instant::now()).unwrap();
        assert!(offline());
        let thread = std::thread::spawn(move || run.run());
        let began = Instant::now();
        while offline() {
            assert!(began.elapsed() < Duration::from_secs(20), "still offline");
            std::thread::sleep(Duration::from_millis(10));
        }
        stop.store(true, Relaxed);
        wake.send(crate::watch::handle::wake_event());
        let _ = thread.join().unwrap();
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);
    }

    /// A due rescan waits for the share to be in use, for at most as long again.
    #[test]
    fn a_due_share_rescan_waits_for_use_until_twice_the_interval() {
        let t0 = Instant::now();
        let h = Duration::from_secs(3600);
        let min = Duration::from_secs(60);
        let c = |used: Option<Instant>| ShareClock {
            behind: Duration::ZERO,
            rescanned: t0,
            used,
            done: 0,
            full: None,
        };
        // Not due yet, even in use.
        assert!(!share_due(&c(Some(t0 + 50 * min)), h, t0 + 50 * min));
        // Due, but not in use: waits.
        assert!(!share_due(&c(None), h, t0 + 61 * min));
        // Used, but too long ago for its disks to still spin.
        assert!(!share_due(&c(Some(t0 + 50 * min)), h, t0 + 61 * min));
        // In use: now.
        assert!(share_due(&c(Some(t0 + 58 * min)), h, t0 + 61 * min));
        assert!(share_due(&c(Some(t0 + 61 * min)), h, t0 + 61 * min));
        // Never used: at twice the interval.
        assert!(!share_due(&c(None), h, t0 + 119 * min));
        assert!(share_due(&c(None), h, t0 + 120 * min));
        // A clock in the future (rescanned after `now` was read) is not due.
        assert!(!share_due(&c(None), h, t0 - min.min(t0.elapsed())));
    }

    /// The watcher rescans a due share once a change on it, or the user opening something
    /// there, shows it is in use, and otherwise at twice the interval. A walk of the share
    /// for another reason counts as a rescan.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_share_rescan_runs_when_the_share_is_in_use() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let nas = root.join("nas");
        std::fs::create_dir_all(nas.join("a")).unwrap();
        std::fs::create_dir_all(root.join("local")).unwrap();
        let min = Duration::from_secs(60);
        let opt = WatchOptions {
            share_rescan: Some(4 * min),
            ..WatchOptions::default()
        };
        let mut watcher = Watcher::new(std::slice::from_ref(&root), &opt).unwrap();
        mount_nas(&mut watcher, &nas);
        let ix = live(&watcher.walk());
        let mut run = Run::new(watcher, Live(ix.0.clone()));
        let t0 = run.started;
        let rescans = |run: &Run<Live>| run.w.stats.share_rescans.load(Relaxed);
        let create = |p: PathBuf| {
            Ok(Event::new(EventKind::Create(notify::event::CreateKind::File)).add_path(p))
        };

        // Due, nothing in use: waits.
        run.share_tick(t0 + 4 * min + min / 2).unwrap();
        run.settle().unwrap();
        assert_eq!(rescans(&run), 0);
        assert_eq!(run.shares.keys().collect::<Vec<_>>(), [&nas]);
        // A change on a local folder says nothing about the share.
        run.note(create(root.join("local/x")));
        run.share_tick(t0 + 4 * min + min / 2).unwrap();
        run.settle().unwrap();
        assert_eq!(rescans(&run), 0);
        // A change on the share: its disks are awake.
        run.note(create(nas.join("a/x")));
        run.share_tick(t0 + 4 * min + min / 2).unwrap();
        run.settle().unwrap();
        assert_eq!(rescans(&run), 1);
        let t1 = run.shares[&nas].rescanned;

        // Next due 4 minutes on; the change is too old by then, so it waits...
        run.share_tick(t1 + 6 * min).unwrap();
        run.settle().unwrap();
        assert_eq!(rescans(&run), 1);
        // ...until the user opens something on the share,
        run.w.used.lock().unwrap().push(root.join("local/y"));
        run.share_tick(t1 + 6 * min).unwrap();
        run.settle().unwrap();
        assert_eq!(rescans(&run), 1);
        run.w.used.lock().unwrap().push(nas.join("a/x"));
        run.share_tick(t1 + 6 * min).unwrap();
        run.settle().unwrap();
        assert_eq!(rescans(&run), 2);
        // ...or, with no use, twice the interval has passed.
        let t2 = run.shares[&nas].rescanned;
        run.shares.get_mut(&nas).unwrap().used = None;
        run.share_tick(t2 + 7 * min).unwrap();
        run.settle().unwrap();
        assert_eq!(rescans(&run), 2);
        run.share_tick(t2 + 8 * min).unwrap();
        run.settle().unwrap();
        assert_eq!(rescans(&run), 3);

        // Walked whole for another reason (back online, a lost watch): the clock restarts.
        let t3 = run.shares[&nas].rescanned;
        run.trees.insert(nas.clone());
        run.flush().unwrap();
        run.settle().unwrap();
        assert!(run.shares[&nas].rescanned > t3);
        // Off: nothing runs, and uses reported meanwhile are dropped.
        run.w.rescan_every.store(0, Relaxed);
        run.w.used.lock().unwrap().push(nas.join("a/x"));
        run.share_tick(t3 + 60 * min).unwrap();
        run.settle().unwrap();
        assert_eq!(rescans(&run), 3);
        assert!(run.w.used.lock().unwrap().is_empty());
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);
    }

    /// Share rescans walk only the shares, skip unchanged folders, and list every folder on
    /// every `full_rescan_every`-th one.
    #[cfg(target_os = "linux")]
    #[test]
    fn share_rescans_skip_unchanged_folders_and_are_full_now_and_then() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let nas = root.join("nas");
        std::fs::create_dir_all(nas.join("a")).unwrap();
        std::fs::write(nas.join("a/x"), b"1").unwrap();
        age(&nas.join("a"), 0);
        let opt = WatchOptions {
            full_rescan_every: 2,
            ..WatchOptions::default()
        };
        let mut watcher = Watcher::new(std::slice::from_ref(&root), &opt).unwrap();
        mount_nas(&mut watcher, &nas);
        let ix = live(&watcher.walk());
        std::fs::write(nas.join("a/x"), b"22").unwrap();
        age(&nas.join("a"), 0);

        let mut run = Run::new(watcher, Live(ix.0.clone()));
        run.rescan_shares().unwrap();
        assert_eq!(run.w.stats.share_rescans.load(Relaxed), 1);
        assert_eq!(run.w.stats.unchanged_skipped.load(Relaxed), 1);
        assert_eq!(ix.find(&nas.join("a/x")).map(|f| f.size), Some(1));
        // The rescan itself publishes the share's clock, between the watcher's ticks.
        let shown = run.shown.lock().unwrap().clone();
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].path, nas);
        assert_eq!(shown[0].full, None, "the first rescan skips");
        assert!(shown[0].every.is_some());
        // The second is full.
        run.rescan_shares().unwrap();
        assert_eq!(run.w.stats.unchanged_skipped.load(Relaxed), 1);
        assert_eq!(ix.find(&nas.join("a/x")).map(|f| f.size), Some(2));
        let shown = run.shown.lock().unwrap().clone();
        assert!(shown[0].full.is_some(), "the full one shows as it ends");
        // Only the share was walked, not the local root around it.
        assert_eq!(run.w.stats.tree_walks.load(Relaxed), 2);
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);
    }

    /// The catch-up after a restart skips share folders that did not change since the saved
    /// index listed them, while the index's last full listing is recent and of the same
    /// settings; otherwise it lists everything and that becomes the full listing. A rescan
    /// lists everything once the full listing is too old, whatever its count says.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_restart_skips_unchanged_share_folders_while_the_full_listing_is_recent() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let nas = root.join("nas");
        for f in ["same/x", "moved/y"] {
            let p = nas.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"1").unwrap();
        }
        std::fs::create_dir_all(root.join("local")).unwrap();
        std::fs::write(root.join("local/l"), b"1").unwrap();
        for f in ["nas/same", "nas/moved", "local"] {
            age(&root.join(f), 0);
        }
        let opt = WatchOptions::default();
        let restart = || {
            let mut w = Watcher::new(std::slice::from_ref(&root), &opt).unwrap();
            mount_nas(&mut w, &nas);
            w
        };
        let watcher = restart();
        let ix = live(&watcher.walk());
        let full = || ix.0.lock().unwrap().full_listing();
        assert_eq!(full(), None, "a first index records none");

        // No full listing known: the catch-up lists everything, and records one.
        let mut w = restart();
        w.set_full_listing(full());
        let before = oskit::now();
        let c = w.catch_up_skipping(None, Some(&ix));
        assert_eq!(c.skipped_unchanged, 0);
        let (w, sent) = w.send_catch_up(c, &ix);
        sent.unwrap();
        let f = full().expect("a full listing recorded");
        assert!(f.began >= before && f.began <= oskit::now());
        assert_eq!(w.full_listing(), Some(f));
        assert_eq!(ix.kept(&nas.join("same")), Some(1_700_000_000));

        // While the app was closed: a file changed in place, and one added.
        std::fs::write(nas.join("same/x"), b"22").unwrap();
        age(&nas.join("same"), 0);
        std::fs::write(nas.join("moved/new"), b"333").unwrap();
        age(&nas.join("moved"), 50);
        std::fs::write(root.join("local/l"), b"22").unwrap();
        age(&root.join("local"), 0);

        // Recent and of these settings: the unchanged share leaf is skipped, nothing local is.
        let mut w = restart();
        w.set_full_listing(full());
        let c = w.catch_up_skipping(None, Some(&ix));
        assert_eq!(c.skipped_unchanged, 1);
        let (_, sent) = w.send_catch_up(c, &ix);
        sent.unwrap();
        assert_eq!(full(), Some(f), "a skipping catch-up is no full listing");
        assert_eq!(ix.find(&nas.join("moved/new")).map(|f| f.size), Some(3));
        assert_eq!(ix.find(&nas.join("same/x")).map(|f| f.size), Some(1));
        assert_eq!(ix.find(&root.join("local/l")).map(|f| f.size), Some(2));

        // Without an index to ask, or under other settings, nothing is skipped.
        let mut w = restart();
        w.set_full_listing(full());
        assert_eq!(w.catch_up_skipping(None, None).skipped_unchanged, 0);
        let mut w = restart();
        w.set_full_listing(Some(FullListing {
            settings: f.settings ^ 1,
            ..f
        }));
        assert_eq!(w.full_listing(), None);
        assert_eq!(w.catch_up_skipping(None, Some(&ix)).skipped_unchanged, 0);

        // Past 7 daily intervals but within 7 idle ones (twice the interval): still recent, so
        // an idle share's own count, not the age, decides its next full rescan.
        let mut w = restart();
        w.set_full_listing(Some(FullListing {
            began: oskit::now() - 8 * 24 * 3600,
            ..f
        }));
        assert!(w.may_skip());

        // Too old (7 idle rescans of a day each, so two weeks): everything is listed, and the
        // full listing is new.
        let old = FullListing {
            began: oskit::now() - 14 * 24 * 3600 - 1,
            ..f
        };
        ix.0.lock().unwrap().set_full_listing(Some(old));
        let mut w = restart();
        w.set_full_listing(full());
        let c = w.catch_up_skipping(None, Some(&ix));
        assert_eq!(c.skipped_unchanged, 0);
        let (_, sent) = w.send_catch_up(c, &ix);
        sent.unwrap();
        assert_eq!(ix.find(&nas.join("same/x")).map(|f| f.size), Some(2));
        assert!(full().unwrap().began > old.began);
        // So is one in the future: the clock was set back.
        let ahead = FullListing {
            began: oskit::now() + 3600,
            ..f
        };
        let mut w = restart();
        w.set_full_listing(Some(ahead));
        assert_eq!(w.catch_up_skipping(None, Some(&ix)).skipped_unchanged, 0);

        // A rescan that its count would let skip lists everything once the full listing is
        // too old, and records a new one; with a recent one it skips.
        ix.0.lock().unwrap().set_full_listing(Some(old));
        let mut w = restart();
        w.set_full_listing(Some(old));
        let mut run = Run::new(w, Live(ix.0.clone()));
        run.rescan_shares().unwrap();
        assert_eq!(run.w.stats.unchanged_skipped.load(Relaxed), 0);
        let renewed = full().unwrap();
        assert!(renewed.began > old.began);
        assert_eq!(run.w.full_listing(), Some(renewed));
        run.rescan_shares().unwrap();
        assert_eq!(run.w.stats.unchanged_skipped.load(Relaxed), 2);
        assert_eq!(full(), Some(renewed), "a skipping rescan keeps it");
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);
    }

    /// A share rescan that skips unchanged folders still reads the attributes the settings
    /// ask for in what it lists, and a skipped folder keeps its own values (from its parent's
    /// listing) and its children's (from the index).
    #[cfg(target_os = "linux")]
    #[test]
    fn a_share_rescan_keeps_attributes_listed_or_skipped() {
        use std::os::unix::fs::MetadataExt;
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let nas = root.join("nas");
        for f in ["same/x", "moved/y"] {
            let p = nas.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"1").unwrap();
        }
        for f in ["same", "moved"] {
            age(&nas.join(f), 0);
        }
        let uid = std::fs::metadata(&nas).unwrap().uid();
        let mut opt = WatchOptions::default();
        opt.walk.settings.attributes = crate::settings::Attributes {
            owner: true,
            flags: true,
            ..Default::default()
        };
        let mut watcher = Watcher::new(std::slice::from_ref(&root), &opt).unwrap();
        mount_nas(&mut watcher, &nas);
        let ix = live(&watcher.walk());
        let before = ix.find(&nas.join("same")).unwrap().extra;
        assert_eq!(before.owner, uid);

        std::fs::write(nas.join("moved/.new"), b"22").unwrap();
        age(&nas.join("moved"), 50);
        let mut run = Run::new(watcher, Live(ix.0.clone()));
        run.rescan_shares().unwrap();
        assert_eq!(run.w.stats.unchanged_skipped.load(Relaxed), 1);
        let new = ix.find(&nas.join("moved/.new")).unwrap();
        assert_eq!((new.extra.owner, new.extra.flags), (uid, Attrs::HIDDEN));
        assert_eq!(ix.find(&nas.join("same")).unwrap().extra, before);
        assert_eq!(ix.find(&nas.join("same/x")).unwrap().extra.owner, uid);
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);
    }

    /// A folder that left the index, because a listing of its parent no longer had it or its
    /// root was gone, is listed when it comes back, even with the time it had when it was
    /// last listed: a rename there and back, or a restore that keeps times (`rsync -a`), with
    /// the change notifications missed. What its old listing found is no longer in the index.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_back_with_its_old_time_is_listed() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let nas = root.join("nas");
        std::fs::create_dir_all(nas.join("f")).unwrap();
        std::fs::write(nas.join("f/x"), b"1").unwrap();
        age(&nas.join("f"), 0);
        let mut watcher =
            Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        mount_nas(&mut watcher, &nas);
        let ix = live(&watcher.walk());
        assert_eq!(ix.kept(&nas.join("f")), Some(1_700_000_000));
        let mut run = Run::new(watcher, Live(ix.0.clone()));

        // Renamed and back, a rescan between: the rescan's listing of `nas` removed `f`.
        std::fs::rename(nas.join("f"), nas.join("g")).unwrap();
        run.rescan_shares().unwrap();
        assert!(ix.find(&nas.join("f")).is_none());
        assert_eq!(ix.find(&nas.join("g/x")).map(|f| f.size), Some(1));
        std::fs::rename(nas.join("g"), nas.join("f")).unwrap();
        run.rescan_shares().unwrap();
        assert_eq!(ix.find(&nas.join("f/x")).map(|f| f.size), Some(1));

        // The same, with an event's listing of `nas` removing it.
        std::fs::rename(nas.join("f"), nas.join("g")).unwrap();
        run.relist(&nas).unwrap();
        assert!(ix.find(&nas.join("f")).is_none());
        std::fs::rename(nas.join("g"), nas.join("f")).unwrap();
        run.rescan_shares().unwrap();
        assert_eq!(ix.find(&nas.join("f/x")).map(|f| f.size), Some(1));
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);

        // A share root found gone by a rescan, then restored with its times.
        let share = root.join("share");
        std::fs::create_dir_all(share.join("f")).unwrap();
        std::fs::write(share.join("f/x"), b"1").unwrap();
        age(&share.join("f"), 0);
        let mut watcher =
            Watcher::new(std::slice::from_ref(&share), &WatchOptions::default()).unwrap();
        mount_nas(&mut watcher, &share);
        let ix = live(&watcher.walk());
        let mut run = Run::new(watcher, Live(ix.0.clone()));
        std::fs::rename(&share, root.join("saved")).unwrap();
        run.rescan_shares().unwrap();
        assert!(ix.find(&share).is_none());
        std::fs::rename(root.join("saved"), &share).unwrap();
        run.rescan_shares().unwrap();
        assert_eq!(ix.find(&share.join("f/x")).map(|f| f.size), Some(1));
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &share);
    }

    /// A folder whose time is within `SETTLE` of its listing is not kept, by the walk or by an
    /// event's listing: a second change in the same second would leave its time as it was, and
    /// every later rescan would skip it. One kept before is dropped.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_changed_as_it_is_listed_is_not_kept() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let nas = root.join("nas");
        for f in ["old/x", "fresh/y"] {
            let p = nas.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"1").unwrap();
        }
        age(&nas.join("old"), 0);
        let now = |p: &Path| {
            std::fs::File::open(p)
                .unwrap()
                .set_modified(SystemTime::now())
                .unwrap()
        };
        now(&nas.join("fresh"));
        let mut watcher =
            Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        mount_nas(&mut watcher, &nas);
        let ix = live(&watcher.walk());
        assert_eq!(ix.kept(&nas.join("old")), Some(1_700_000_000));
        assert_eq!(ix.kept(&nas.join("fresh")), None);

        let mut run = Run::new(watcher, Live(ix.0.clone()));
        run.relist(&nas.join("fresh")).unwrap();
        assert_eq!(ix.kept(&nas.join("fresh")), None);
        now(&nas.join("old"));
        run.relist(&nas.join("old")).unwrap();
        assert_eq!(ix.kept(&nas.join("old")), None);
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);
    }

    /// A staged first index keeps the times its walk listed share folders at, and a share
    /// folder whose listing fails, listed again or in a walk, forgets its kept time but keeps
    /// its entries.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_staged_walk_keeps_listed_times_and_a_failed_listing_forgets() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let nas = root.join("nas");
        for f in ["a/x", "b/y"] {
            let p = nas.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, b"1").unwrap();
        }
        age(&nas.join("a"), 0);
        age(&nas.join("b"), 0);
        let mut watcher =
            Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        mount_nas(&mut watcher, &nas);
        let first = watcher
            .walk_staged(&BuildOptions::default(), &mut |_| {})
            .unwrap();
        let ix = Live(Arc::new(Mutex::new(Writer::new(
            &first,
            WriterOptions::default(),
        ))));
        assert_eq!(ix.kept(&nas.join("a")), Some(1_700_000_000));
        assert_eq!(ix.kept(&nas.join("b")), Some(1_700_000_000));
        assert_eq!(ix.kept(&nas), None, "it holds folders");
        assert_eq!(ix.kept(&root), None, "not on a share");

        // A child that cannot be read fails its folder's listing.
        let fail = |p: PathBuf| {
            crate::net::FAULTS
                .lock()
                .unwrap()
                .push((p, io::ErrorKind::NotConnected))
        };
        let (ax, by) = (nas.join("a/x"), nas.join("b/y"));
        fail(ax.clone());
        let mut run = Run::new(watcher, Live(ix.0.clone()));
        run.relist(&nas.join("a")).unwrap();
        assert_eq!(ix.kept(&nas.join("a")), None);
        fail(by.clone());
        send_walk(&ix, &Arc::new(run.w.walk())).unwrap();
        crate::net::FAULTS
            .lock()
            .unwrap()
            .retain(|(p, _)| p != &ax && p != &by);
        assert_eq!(ix.kept(&nas.join("b")), None);
        assert_eq!(ix.find(&by).map(|f| f.size), Some(1));
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);
    }
}
