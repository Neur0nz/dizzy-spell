//! Checking the shares after a start: once the watcher follows changes, one after another, so
//! that nothing else waits for them, and not at all after a short break.
//!
//! A share has no record of what changed on it while the app was closed, so its folders are
//! looked at after a start. That takes a round trip or more for each folder, minutes for a large
//! share, while the local drives are up to date in a moment. Unlike what a rescan reads, each
//! folder listed is kept at once (`walk_parts`): a check cut short by closing the app again goes
//! on at the next start, with the folders it did not get to.

use super::aside::Why;
use super::run::Run;
use super::Watcher;
use crate::apply::{send_retry, Closed, Sink};
use crate::walk::Baseline;
use index_core::{FullListing, Target};
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::sync_channel;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How a share was brought up to date after the start, for whoever wonders why it is read again
/// (`ShareNow::start`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StartCheck {
    pub how: CheckHow,
    pub now: CheckNow,
}

/// What a check of a share after a start reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckHow {
    /// Nothing: the app was closed for only this long (`SHORT_BREAK`). A change made there
    /// meanwhile is found by the next rescan.
    Skipped { closed: Duration },
    /// Only the folders that changed since they were last listed, and those that hold folders.
    Changes,
    /// Every folder, for this reason.
    Everything(EverythingWhy),
}

/// Why a check lists every folder of the shares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EverythingWhy {
    /// The index does not say when it last listed every one: none was recorded, or it is of a
    /// kind that keeps none (the tiny profile).
    NotKept,
    /// It did under other settings.
    OtherSettings,
    /// That is too long ago (`WatchOptions::full_rescan_every`), or in the future.
    Old,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckNow {
    Waiting,
    Running,
    Done,
}

/// The longest break after which the shares are not checked. A change made on a share in that
/// time stays unknown until the share's next rescan.
pub const SHORT_BREAK: Duration = Duration::from_secs(5 * 60);

/// The most folders of one share to list again after a short break. With more, the share is
/// checked instead.
const MOST_AGAIN: usize = 1000;

/// The most events taken in as the watcher stops.
const MOST_LAST_EVENTS: usize = 512;

/// The shares to check, and what is known of those checked.
#[derive(Default)]
pub(super) struct Checks {
    /// Set by `check_shares_later`.
    later: bool,
    waiting: VecDeque<Check>,
    /// The index keeps when each folder was last listed: what did not change is skipped.
    pub(super) skips: bool,
    /// What the index held when the watcher started, below the shares not checked yet.
    pub(super) baseline: Option<Arc<dyn Baseline>>,
    /// What these checks read.
    how: Option<CheckHow>,
    /// Shares that were out of reach at the start: checked, not walked whole, once they are back.
    owed: Vec<PathBuf>,
    /// How each share was treated, and how long before the start it was last walked when it was
    /// not walked since.
    starts: BTreeMap<PathBuf, (StartCheck, Duration)>,
    /// How the last run left the shares, and how long ago (`set_left_off`).
    left_off: Option<(LeftOff, Duration)>,
    /// Folders the last run had still to list.
    pub(super) again: BTreeSet<PathBuf>,
}

/// A share that waits to be checked.
pub(super) struct Check {
    pub(super) tree: PathBuf,
    /// See `Aside::gone`.
    pub(super) gone: Vec<PathBuf>,
}

impl Checks {
    /// Whether a check that waits will read `p`.
    pub(super) fn waits(&self, p: &Path) -> bool {
        self.waiting.iter().any(|c| p.starts_with(&c.tree))
    }

    pub(super) fn wait(&mut self, c: Check, next: bool) {
        let how = self.how.unwrap_or(CheckHow::Changes);
        let now = CheckNow::Waiting;
        let start = (StartCheck { how, now }, Duration::ZERO);
        self.starts.insert(c.tree.clone(), start);
        if next {
            self.waiting.push_front(c);
        } else {
            self.waiting.push_back(c);
        }
    }

    pub(super) fn set(&mut self, tree: &Path, now: CheckNow) {
        if let Some((s, _)) = self.starts.get_mut(tree) {
            s.now = now;
        }
        if self.waiting.is_empty() && now == CheckNow::Done {
            self.baseline = None;
        }
    }

    /// How the share at `t` was treated at the start, and how long before it the share was last
    /// walked.
    pub(super) fn start_of(&self, t: &Path) -> (Option<StartCheck>, Duration) {
        self.starts
            .get(t)
            .map_or((None, Duration::ZERO), |(s, behind)| (Some(*s), *behind))
    }

    /// Of the shares, only those that `keep` holds for are still to be checked.
    pub(super) fn keep(&mut self, mut keep: impl FnMut(&Path) -> bool) {
        self.waiting.retain(|c| keep(&c.tree));
        self.owed.retain(|t| keep(t));
        self.starts.retain(|t, _| keep(t));
    }

    /// Whether the share at `p`, back now, was out of reach at the start.
    pub(super) fn owes(&mut self, p: &Path) -> bool {
        let before = self.owed.len();
        self.owed.retain(|o| o != p);
        self.owed.len() < before
    }
}

impl Watcher {
    /// Have `catch_up_skipping` leave the shares to the attached watcher, which checks them one
    /// after another while it follows everything else: the local drives' changes then do not
    /// wait for them.
    pub fn check_shares_later(&mut self) {
        self.checks.later = true;
    }

    /// Tell the watcher how the last run on the index it sends to left the shares when it
    /// stopped, `ago`: with `check_shares_later`, after a short break (`SHORT_BREAK`) those are
    /// not checked. Not used where each folder is watched by itself (Linux), since a walk is
    /// what sets the watches up there.
    pub fn set_left_off(&mut self, left: LeftOff, ago: Duration) {
        let good = ago < SHORT_BREAK && left.settings == self.settings_key && !self.per_folder;
        self.checks.left_off = good.then_some((left, ago));
    }

    /// The shares at or below `roots`, outermost only, less those left out.
    pub(super) fn shares_of(&self, roots: &[PathBuf]) -> Vec<PathBuf> {
        let mut seen = HashMap::new();
        let mut shares = Vec::new();
        for r in roots {
            if self.rules.net.is_remote(r) {
                shares.push(r.clone());
            } else {
                shares.extend(self.rules.net.mounts_under(r));
            }
        }
        shares.retain(|t| !self.left_out(t, &mut seen));
        shares
    }

    /// Of the shares at or below `roots`, which a catch-up is to walk, leave those to the
    /// attached watcher that it can check, and return them (`check_shares_later`).
    pub(super) fn put_off_shares(&mut self, roots: &[PathBuf]) -> Vec<PathBuf> {
        if !self.checks.later {
            return Vec::new();
        }
        let (away, there): (Vec<PathBuf>, Vec<PathBuf>) = roots
            .iter()
            .cloned()
            .partition(|r| self.rules.unresolved.contains(r));
        let shares = self.shares_of(&there);
        let left = self.checks.left_off.take();
        let left = left.as_ref().map(|(l, ago)| (&l.shares, *ago));
        for t in &shares {
            let short =
                left.and_then(|(l, closed)| Some((l.iter().find(|l| l.path == *t)?, closed)));
            // One that cannot be watched now is looked at once it can.
            match short.filter(|_| !self.rewatch.contains(t)) {
                Some((l, closed)) => {
                    let start = StartCheck {
                        how: CheckHow::Skipped { closed },
                        now: CheckNow::Done,
                    };
                    let behind = l.walked_ago.saturating_add(closed);
                    self.checks.starts.insert(t.clone(), (start, behind));
                    self.checks.again.extend(l.again.iter().cloned());
                }
                None => {
                    let gone = Vec::new();
                    let tree = t.clone();
                    self.checks.wait(Check { tree, gone }, false);
                }
            }
        }
        self.checks.owed = away;
        shares
    }

    /// Whether shares are still to be checked, once attached.
    pub(super) fn checks_wait(&self) -> bool {
        !self.checks.waiting.is_empty()
    }

    /// Decide what the checks and the walk of a catch-up read of the shares: `index` when it
    /// says which folders did not change, `None` to list each. An index whose last full listing
    /// is not to be used starts a new one, from now on: every time it kept is forgotten, so each
    /// folder is listed once, however many starts that takes and whichever fail.
    pub(super) fn what_to_read<'a>(
        &mut self,
        index: Option<&'a (dyn Sink + Sync)>,
    ) -> Option<&'a (dyn Sink + Sync)> {
        let (index, how) = match index {
            Some(ix) if self.may_skip() => (Some(ix), CheckHow::Changes),
            _ => {
                let why = match self.full_listing {
                    Some(_) => EverythingWhy::Old,
                    None if self.listed_otherwise => EverythingWhy::OtherSettings,
                    None => EverythingWhy::NotKept,
                };
                let starts = index.filter(|ix| self.start_full_listing(*ix));
                (starts, CheckHow::Everything(why))
            }
        };
        self.checks.skips = index.is_some();
        self.checks.how = Some(how);
        for (s, _) in self.checks.starts.values_mut() {
            if s.now == CheckNow::Waiting {
                s.how = how;
            }
        }
        index
    }

    /// Start a new full listing of the shares in the index behind `sink`
    /// (`Writer::restart_full_listing`). False when it keeps none or does not answer.
    fn start_full_listing(&mut self, sink: &(dyn Sink + Sync)) -> bool {
        let full = FullListing {
            began: oskit::now(),
            settings: self.settings_key,
        };
        let (tx, rx) = sync_channel(1);
        let sent = send_retry(sink, || {
            let tx = tx.clone();
            Box::new(move |w: &mut dyn Target| {
                let _ = tx.send(w.restart_full_listing(full));
            })
        });
        drop(tx);
        let done = sent.is_ok() && rx.recv_timeout(crate::apply::ASK_WAIT) == Ok(true);
        if done {
            self.full_listing = Some(full);
        }
        done
    }
}

impl<S: Sink + Send + Sync + 'static> Run<S> {
    /// Check the next share that waits, unless a long walk is under way. One out of reach waits
    /// until it is watched again.
    pub(super) fn check_tick(&mut self) {
        if self.aside.is_some() {
            return;
        }
        let away = |c: &Check| self.rewatch.keys().any(|r| c.tree.starts_with(r));
        let waiting = &mut self.w.checks.waiting;
        let Some(next) = waiting.iter().position(|c| !away(c)) else {
            return;
        };
        let Some(Check { tree, gone }) = waiting.remove(next) else {
            return;
        };
        // The walk reads what these heard of before it.
        self.lists.retain(|d| !d.starts_with(&tree));
        self.trees.retain(|d| !d.starts_with(&tree));
        self.w.checks.set(&tree, CheckNow::Running);
        self.refresh_shares();
        let at = std::slice::from_ref(&tree);
        self.walked_now(at);
        self.show_shares();
        let began = oskit::now();
        self.walk_aside(tree, Why::Check { began }, gone);
    }

    /// `p` went, on a share that is being walked or waits to be checked: the walk may find it
    /// still there, or have a baseline that holds it, so its folder is listed again after it.
    pub(super) fn went(&mut self, p: &Path) {
        if let Some(a) = self.aside.as_mut().filter(|a| p.starts_with(&a.tree)) {
            a.gone.push(p.to_path_buf());
        } else {
            let waiting = &mut self.w.checks.waiting;
            if let Some(c) = waiting.iter_mut().find(|c| p.starts_with(&c.tree)) {
                c.gone.push(p.to_path_buf());
            }
        }
    }

    /// How the shares are left as the watcher stops, for the next start (`set_left_off`): those
    /// it followed until now with nothing owed but a few folders to list. `None` where a start
    /// checks them anyway.
    pub(super) fn left_off(&mut self) -> Option<LeftOff> {
        if self.w.per_folder {
            return None;
        }
        for n in 0.. {
            match self.w.rx.try_recv() {
                Ok(_) if n == MOST_LAST_EVENTS => return None,
                Ok(ev) => self.note(ev),
                Err(_) => break,
            }
        }
        // What this program took off the disk and the watcher did not take out yet.
        for p in std::mem::take(&mut *self.w.gone.lock().unwrap()) {
            self.lists.extend(p.parent().map(Path::to_path_buf));
        }
        if self.rescan || self.catch_up || self.w.places.lock().unwrap().is_some() {
            return None;
        }
        self.lists.extend(self.w.paces.lock().unwrap().waits());
        self.refresh_shares();
        let now = Instant::now();
        let mut shares = Vec::new();
        for (t, c) in &self.shares {
            let across = |p: &PathBuf| p.starts_with(t) || t.starts_with(p);
            let busy = self.aside.as_ref().is_some_and(|a| across(&a.tree))
                || self.trees.iter().any(across)
                || self.rewatch.keys().any(across)
                || self.w.checks.waits(t);
            let again = self.lists.iter().filter(|d| d.starts_with(t));
            let again: Vec<PathBuf> = again.take(MOST_AGAIN + 1).cloned().collect();
            if !busy && again.len() <= MOST_AGAIN {
                shares.push(LeftShare {
                    path: t.clone(),
                    walked_ago: Duration::from_secs(c.since(now).as_secs()),
                    again,
                });
            }
        }
        (!shares.is_empty()).then_some(LeftOff {
            settings: self.w.settings_key,
            shares,
        })
    }

    /// Have the index saved with the times its share folders were listed, changed or not.
    pub(super) fn keep_listed(&self) -> Result<(), Closed> {
        publish_listed(&*self.sink)
    }
}

/// See `Writer::publish_listed`.
pub(super) fn publish_listed(sink: &dyn Sink) -> Result<(), Closed> {
    send_retry(sink, || Box::new(|w: &mut dyn Target| w.publish_listed()))
}

/// How a watcher left the shares when it stopped: what the next start needs to know so as not
/// to check them after a short break (`Watcher::set_left_off`). For the index as it was then,
/// with everything the watcher sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeftOff {
    settings: u64,
    shares: Vec<LeftShare>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LeftShare {
    path: PathBuf,
    /// How long ago it was last walked, which its next rescan is due by.
    walked_ago: Duration,
    /// Folders with changes that the index does not have.
    again: Vec<PathBuf>,
}

impl LeftOff {
    /// The shares left up to date.
    pub fn shares(&self) -> impl Iterator<Item = &Path> {
        self.shares.iter().map(|s| s.path.as_path())
    }

    /// The index will not have what changed in `folders`, on these shares: they are listed again
    /// at the next start. `None`: too many to say.
    pub fn lacks(&mut self, folders: Option<Vec<PathBuf>>) {
        let Some(folders) = folders else {
            self.shares.clear();
            return;
        };
        for s in &mut self.shares {
            let own = folders.iter().filter(|f| f.starts_with(&s.path)).cloned();
            s.again.extend(own);
            s.again.sort();
            s.again.dedup();
        }
        self.shares.retain(|s| s.again.len() <= MOST_AGAIN);
    }

    /// As bytes, for `decode` in a later run on the same machine.
    pub fn encode(&self) -> Vec<u8> {
        fn put(out: &mut Vec<u8>, p: &Path) {
            let b = p.as_os_str().as_encoded_bytes();
            out.extend_from_slice(&(b.len() as u32).to_le_bytes());
            out.extend_from_slice(b);
        }
        let mut out = self.settings.to_le_bytes().to_vec();
        for s in &self.shares {
            put(&mut out, &s.path);
            out.extend_from_slice(&s.walked_ago.as_secs().to_le_bytes());
            out.extend_from_slice(&(s.again.len() as u32).to_le_bytes());
            for f in &s.again {
                put(&mut out, f);
            }
        }
        out
    }

    /// `None` for bytes that `encode` did not give, or that name a folder with no text for a
    /// name (Windows).
    pub fn decode(bytes: &[u8]) -> Option<LeftOff> {
        fn take<'a>(rest: &mut &'a [u8], n: usize) -> Option<&'a [u8]> {
            let (a, b) = rest.split_at_checked(n)?;
            *rest = b;
            Some(a)
        }
        fn number(rest: &mut &[u8]) -> Option<u32> {
            Some(u32::from_le_bytes(take(rest, 4)?.try_into().ok()?))
        }
        fn long(rest: &mut &[u8]) -> Option<u64> {
            Some(u64::from_le_bytes(take(rest, 8)?.try_into().ok()?))
        }
        fn path(rest: &mut &[u8]) -> Option<PathBuf> {
            let n = number(rest)? as usize;
            crate::journal::path_from(take(rest, n)?)
        }
        let rest = &mut &*bytes;
        let settings = long(rest)?;
        let mut shares = Vec::new();
        while !rest.is_empty() {
            let at = path(rest)?;
            let walked_ago = Duration::from_secs(long(rest)?);
            let n = number(rest)?;
            let again = (0..n).map(|_| path(rest)).collect::<Option<_>>()?;
            shares.push(LeftShare {
                path: at,
                walked_ago,
                again,
            });
        }
        Some(LeftOff { settings, shares })
    }
}

#[cfg(test)]
// Most tests are only for Linux, where a mount can be pretended.
#[cfg_attr(not(target_os = "linux"), allow(unused_imports, dead_code))]
mod tests {
    use super::*;
    use crate::watch::testing::*;
    use crate::watch::{CatchUp, WatchOptions, Watcher};
    use std::io::ErrorKind;
    use std::sync::atomic::Ordering::Relaxed;

    /// A pretend share beside a local root, both indexed. What is put in it is old, so that its
    /// times are kept.
    #[cfg(target_os = "linux")]
    struct Place {
        _dir: testkit::TempDir,
        nas: PathBuf,
        local: PathBuf,
        slice: Duration,
    }

    #[cfg(target_os = "linux")]
    impl Place {
        fn new(files: &[&str]) -> Place {
            let dir = testkit::TempDir::new();
            let base = crate::path::normalise(dir.path()).unwrap();
            let p = Place {
                nas: base.join("nas"),
                local: base.join("local"),
                slice: Duration::from_secs(60),
                _dir: dir,
            };
            std::fs::create_dir_all(&p.local).unwrap();
            for f in files {
                let f = p.nas.join(f);
                std::fs::create_dir_all(f.parent().unwrap()).unwrap();
                std::fs::write(&f, b"1").unwrap();
            }
            p.settle_times();
            p
        }

        /// Every folder of the share has the same old time.
        fn settle_times(&self) {
            let mut stack = vec![self.nas.clone()];
            while let Some(d) = stack.pop() {
                let inside = std::fs::read_dir(&d).unwrap().map(|e| e.unwrap().path());
                stack.extend(inside.filter(|p| p.is_dir()));
                age(&d, 0);
            }
        }

        fn watcher(&self) -> Watcher {
            let roots = [self.local.clone(), self.nas.clone()];
            let mut w = Watcher::new(&roots, &WatchOptions::default()).unwrap();
            mount_nas(&mut w, &self.nas);
            w
        }

        /// A first index, with what the attached watcher sends first.
        fn first(&self) -> Live {
            let w = self.watcher();
            let ix = live(&w.walk());
            let run = &mut Run::new(w, Live(ix.0.clone()));
            run.stop.store(true, Relaxed);
            run.run().unwrap();
            ix
        }

        /// The watcher of the next start on `ix`, attached, with its catch-up sent and its
        /// checks still to come.
        fn start(&self, ix: &Live, left: Option<LeftOff>) -> (Run<Live>, CatchUpSaid) {
            let mut w = self.watcher();
            w.check_shares_later();
            w.set_full_listing(ix.0.lock().unwrap().full_listing());
            if let Some(l) = left {
                w.per_folder = false;
                w.set_left_off(l, Duration::from_secs(40));
            }
            let c = w.catch_up_skipping(None, Some(ix));
            let said = CatchUpSaid::of(&c);
            let (w, sent) = w.send_catch_up(c, ix);
            sent.unwrap();
            let mut run = Run::new(w, Live(ix.0.clone()));
            run.part = self.slice;
            run.refresh_shares();
            (run, said)
        }

        fn end(self) {
            let nas = self.nas.clone();
            crate::net::MOUNTED.lock().unwrap().retain(|p| *p != nas);
        }
    }

    struct CatchUpSaid {
        walked: Vec<PathBuf>,
        put_off: Vec<PathBuf>,
    }

    impl CatchUpSaid {
        fn of(c: &CatchUp) -> CatchUpSaid {
            CatchUpSaid {
                walked: c.walked_roots.clone(),
                put_off: c.put_off.clone(),
            }
        }
    }

    /// Run the checks that wait, to their end.
    #[cfg(target_os = "linux")]
    fn check_all(run: &mut Run<Live>) {
        while run.w.checks_wait() || run.aside.is_some() {
            run.check_tick();
            run.settle().unwrap();
        }
    }

    #[cfg(target_os = "linux")]
    fn skipped(run: &Run<Live>) -> u64 {
        run.w.stats.unchanged_skipped.load(Relaxed)
    }

    fn started(run: &Run<Live>, t: &Path) -> Option<StartCheck> {
        run.w.checks.start_of(t).0
    }

    /// After a first index, the next start reads only what changed on the share, and the local
    /// folders are up to date before the share is looked at at all.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_share_is_checked_after_the_local_folders_and_only_what_changed() {
        let p = Place::new(&["same/x", "also/y", "moved/z"]);
        let ix = p.first();
        assert!(ix.0.lock().unwrap().full_listing().is_some());

        std::fs::write(p.local.join("new"), b"22").unwrap();
        std::fs::write(p.nas.join("moved/new"), b"333").unwrap();
        age(&p.nas.join("moved"), 50);
        let held = crate::net::Held::new(&p.nas);
        let (mut run, said) = p.start(&ix, None);
        assert_eq!(said.walked, std::slice::from_ref(&p.local));
        assert_eq!(said.put_off, std::slice::from_ref(&p.nas));
        assert!(ix.find(&p.local.join("new")).is_some());
        let waiting = StartCheck {
            how: CheckHow::Changes,
            now: CheckNow::Waiting,
        };
        assert_eq!(started(&run, &p.nas), Some(waiting));
        run.check_tick();
        assert_eq!(started(&run, &p.nas).unwrap().now, CheckNow::Running);
        assert!(ix.find(&p.nas.join("moved/new")).is_none());
        drop(held);
        check_all(&mut run);
        assert_eq!(started(&run, &p.nas).unwrap().now, CheckNow::Done);
        assert_eq!(ix.find(&p.nas.join("moved/new")).map(|f| f.size), Some(3));
        assert_eq!(skipped(&run), 2);
        p.end();
    }

    /// A folder that cannot be read is listed again at each start; the others are not.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_that_fails_does_not_have_the_others_listed_again() {
        let p = Place::new(&["a/x", "b/y", "c/z"]);
        let bad = p.nas.join("b/y");
        crate::net::FAULTS
            .lock()
            .unwrap()
            .push((bad.clone(), ErrorKind::InvalidData));
        // An index from before a full listing was kept.
        let w = p.watcher();
        let ix = live(&w.walk());
        for skips in [0, 2, 2] {
            let (mut run, _) = p.start(&ix, None);
            check_all(&mut run);
            assert_eq!(skipped(&run), skips);
            let how = started(&run, &p.nas).unwrap().how;
            let all = CheckHow::Everything(EverythingWhy::NotKept);
            let expect = if skips == 0 { all } else { CheckHow::Changes };
            assert_eq!(how, expect);
        }
        crate::net::FAULTS
            .lock()
            .unwrap()
            .retain(|(f, _)| *f != bad);
        let (mut run, _) = p.start(&ix, None);
        check_all(&mut run);
        assert_eq!(skipped(&run), 2);
        assert!(ix.kept(&p.nas.join("b")).is_some());
        p.end();
    }

    /// A check cut short by closing the app goes on at the next start with what it had not read.
    #[cfg(target_os = "linux")]
    #[test]
    fn what_an_interrupted_check_found_is_kept() {
        let mut p = Place::new(&["a/x", "b/y", "c/z", "slow/s", "d/e/f"]);
        p.slice = Duration::ZERO;
        let w = p.watcher();
        let ix = live(&w.walk());
        // Full, since none is recorded; closed while one folder does not answer.
        let slow = crate::net::Held::new(&p.nas.join("slow"));
        let (mut run, _) = p.start(&ix, None);
        run.check_tick();
        let t = Instant::now();
        let kept = || {
            let times = ["a", "b", "c", "d/e"].map(|f| ix.kept(&p.nas.join(f)).is_some());
            times.iter().filter(|k| **k).count()
        };
        // The part with `slow` in it is not over; those before it are sent.
        while kept() == 0 && t.elapsed() < Duration::from_secs(5) {
            run.aside_tick().unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
        let cancel = run.aside.as_ref().unwrap().cancel.clone();
        cancel.store(true, Relaxed);
        drop(slow);
        drop(run);
        let before = kept();
        let (mut run, _) = p.start(&ix, None);
        assert_eq!(started(&run, &p.nas).unwrap().how, CheckHow::Changes);
        check_all(&mut run);
        assert_eq!(skipped(&run), before as u64);
        assert_eq!(kept(), 4);
        p.end();
    }

    /// A share walked in many parts, with changes everywhere in it, ends as a whole walk of it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_share_checked_in_parts_ends_as_it_is() {
        let files: Vec<String> = (0..60)
            .map(|i| format!("d{}/e{}/f{}/x{i}", i % 3, i % 5, i % 7))
            .collect();
        let refs: Vec<&str> = files.iter().map(String::as_str).collect();
        let mut p = Place::new(&refs);
        p.slice = Duration::ZERO;
        let ix = p.first();
        std::fs::remove_dir_all(p.nas.join("d1/e2")).unwrap();
        for f in ["d0/new", "d2/e1/f1/new", "n1/n2/n3/new"] {
            let f = p.nas.join(f);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, b"22").unwrap();
        }
        let (mut run, _) = p.start(&ix, None);
        check_all(&mut run);
        let mut fresh = p.watcher();
        fresh.roots.retain(|r| *r == p.nas);
        let whole = live(&fresh.walk());
        let dump = |l: &Live| dump_under(&l.0.lock().unwrap(), &p.nas);
        assert_eq!(dump(&ix), dump(&whole));
        assert!(skipped(&run) > 0);
        p.end();
    }

    /// What changes on a share that waits for its check is read by it, and what went is gone.
    #[cfg(target_os = "linux")]
    #[test]
    fn changes_on_a_share_that_waits_are_in_its_check() {
        let p = Place::new(&["a/x", "a/y"]);
        let ix = p.first();
        let (mut run, _) = p.start(&ix, None);
        std::fs::remove_file(p.nas.join("a/x")).unwrap();
        std::fs::write(p.nas.join("a/new"), b"22").unwrap();
        run.touched(&p.nas.join("a/x"), true, false);
        run.touched(&p.nas.join("a/new"), false, true);
        run.flush().unwrap();
        assert!(ix.find(&p.nas.join("a/new")).is_none(), "waits");
        assert!(run.lists.is_empty(), "nor does it hold anything else up");
        check_all(&mut run);
        assert!(ix.find(&p.nas.join("a/new")).is_some());
        assert!(ix.find(&p.nas.join("a/x")).is_none());
        p.end();
    }

    /// A network mount inside a local root is left out of the root's walk, keeps its entries
    /// meanwhile, and is checked after it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_mount_inside_a_local_root_is_checked_after_it() {
        let p = Place::new(&["a/x", "b/y"]);
        let root = p.nas.parent().unwrap().to_path_buf();
        let watcher = || {
            let mut w =
                Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
            mount_nas(&mut w, &p.nas);
            w
        };
        let ix = live(&watcher().walk());
        std::fs::write(p.local.join("l"), b"1").unwrap();
        std::fs::write(p.nas.join("a/new"), b"22").unwrap();
        let mut w = watcher();
        w.check_shares_later();
        let c = w.catch_up_skipping(None, Some(&ix));
        assert_eq!(c.walked_roots, [root]);
        assert_eq!(c.put_off, std::slice::from_ref(&p.nas));
        let (w, sent) = w.send_catch_up(c, &ix);
        sent.unwrap();
        assert!(ix.find(&p.local.join("l")).is_some());
        assert!(ix.find(&p.nas.join("a/x")).is_some());
        assert!(ix.find(&p.nas.join("a/new")).is_none());
        let mut run = Run::new(w, Live(ix.0.clone()));
        check_all(&mut run);
        assert!(ix.find(&p.nas.join("a/new")).is_some());
        p.end();
    }

    /// After a short break a share is not looked at, except for the folders left to list; its
    /// next rescan is due by when it was last walked, over several short breaks too.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_short_break_leaves_a_share_alone() {
        let p = Place::new(&["a/x", "b/y"]);
        let ix = p.first();
        let (mut run, _) = p.start(&ix, None);
        check_all(&mut run);
        assert_eq!(run.left_off(), None, "each folder must be watched first");
        run.w.per_folder = false;
        std::fs::write(p.nas.join("a/told"), b"22").unwrap();
        run.touched(&p.nas.join("a/told"), false, true);
        run.shares.get_mut(&p.nas).unwrap().set_behind(100);
        let left = run.left_off().unwrap();
        assert_eq!(left.shares().collect::<Vec<_>>(), [&p.nas]);
        assert_eq!(LeftOff::decode(&left.encode()), Some(left.clone()));
        assert_eq!(LeftOff::decode(&left.encode()[..20]), None);
        drop(run);

        std::fs::write(p.nas.join("b/untold"), b"22").unwrap();
        let (mut run, said) = p.start(&ix, Some(left.clone()));
        assert_eq!(said.walked, std::slice::from_ref(&p.local));
        assert!(!run.w.checks_wait());
        let closed = Duration::from_secs(40);
        let how = CheckHow::Skipped { closed };
        let now = CheckNow::Done;
        assert_eq!(started(&run, &p.nas), Some(StartCheck { how, now }));
        run.stop.store(true, Relaxed);
        run.run().unwrap();
        assert!(ix.find(&p.nas.join("a/told")).is_some());
        assert!(ix.find(&p.nas.join("b/untold")).is_none());
        assert_eq!(run.w.stats.tree_walks.load(Relaxed), 0);
        let again = run.left_off().unwrap();
        assert!(again.shares[0].walked_ago >= Duration::from_secs(140));
        // A walk of it starts the count over, and it is no longer one that was skipped.
        run.trees.insert(p.nas.clone());
        run.flush().unwrap();
        run.settle().unwrap();
        assert!(ix.find(&p.nas.join("b/untold")).is_some());
        assert_eq!(started(&run, &p.nas), None);
        assert!(run.left_off().unwrap().shares[0].walked_ago < Duration::from_secs(60));

        // Not after a longer break, nor for other settings, nor one that says too much changed.
        let mut w = p.watcher();
        w.per_folder = false;
        w.set_left_off(left.clone(), SHORT_BREAK);
        assert!(w.checks.left_off.is_none());
        let other = LeftOff {
            settings: left.settings ^ 1,
            ..left.clone()
        };
        w.set_left_off(other, closed);
        assert!(w.checks.left_off.is_none());
        let mut lacks = left.clone();
        lacks.lacks(Some(vec![p.nas.join("b"), p.local.clone()]));
        assert_eq!(lacks.shares[0].again, [p.nas.join("a"), p.nas.join("b")]);
        lacks.lacks(None);
        assert_eq!(lacks.shares().count(), 0);
        p.end();
    }

    /// A share that is not up to date as the watcher stops is checked at the next start: one
    /// that still waits, is being checked, or is out of reach.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_share_not_up_to_date_is_not_left_off() {
        let p = Place::new(&["a/x"]);
        let ix = p.first();
        let (mut run, _) = p.start(&ix, None);
        run.w.per_folder = false;
        assert_eq!(run.left_off(), None, "waits");
        let slow = crate::net::Held::new(&p.nas.join("a"));
        run.check_tick();
        assert_eq!(run.left_off(), None, "being checked");
        drop(slow);
        check_all(&mut run);
        assert!(run.left_off().is_some());
        let at = Instant::now() + Duration::from_secs(60);
        run.rewatch.insert(p.nas.clone(), (at, Duration::ZERO));
        assert_eq!(run.left_off(), None, "out of reach");
        p.end();
    }

    /// A change of places does not wait for a long check: it stops, and goes on after it.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_change_of_places_does_not_wait_for_a_check() {
        let p = Place::new(&["a/x", "slow/y"]);
        let ix = p.first();
        std::fs::write(p.nas.join("slow/new"), b"22").unwrap();
        let (mut run, _) = p.start(&ix, None);
        let slow = crate::net::Held::new(&p.nas.join("slow"));
        run.check_tick();
        let (done, answer) = std::sync::mpsc::channel();
        *run.w.places.lock().unwrap() = Some(crate::watch::handle::PlacesRequest {
            roots: run.w.roots.clone(),
            settings: run.w.opt.walk.settings.clone(),
            admin: None,
            listed: Default::default(),
            done,
        });
        run.places_tick().unwrap();
        assert!(run.aside.as_ref().unwrap().cancel.load(Relaxed));
        drop(slow);
        run.settle().unwrap();
        assert!(run.w.checks_wait(), "to go on");
        run.places_tick().unwrap();
        assert!(answer.try_recv().unwrap().is_ok());
        assert!(run.w.checks_wait());
        check_all(&mut run);
        assert!(ix.find(&p.nas.join("slow/new")).is_some());
        p.end();
    }

    /// An index that keeps no full listing (the tiny profile) has every folder listed at each
    /// start, and says so.
    #[cfg(target_os = "linux")]
    #[test]
    fn an_index_that_keeps_no_full_listing_lists_everything() {
        let p = Place::new(&["a/x", "b/y"]);
        let ix = p.first();
        let mut w = p.watcher();
        w.check_shares_later();
        // One that does not answer, as the live layer's writer.
        struct Closes;
        impl Sink for Closes {
            fn send(&self, _: index_core::Change) -> Result<(), index_core::SendError> {
                Err(index_core::SendError::Closed)
            }
        }
        let c = w.catch_up_skipping(None, Some(&Closes));
        let (w, _) = w.send_catch_up(c, &ix);
        let mut run = Run::new(w, Live(ix.0.clone()));
        check_all(&mut run);
        assert_eq!(skipped(&run), 0);
        let how = started(&run, &p.nas).unwrap().how;
        assert_eq!(how, CheckHow::Everything(EverythingWhy::NotKept));
        assert!(run.w.full_listing.is_some(), "listed whole just now");
        p.end();
    }
}
