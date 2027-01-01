//! Checking the shares after a start: once the watcher follows changes, one after another, so
//! that nothing else waits for them, and not at all after a short break.
//!
//! A share has no record of what changed on it while the app was closed, so its folders are
//! looked at after a start. That takes a round trip or more for each folder, minutes for a large
//! share, while the local drives are up to date in a moment. Unlike what a rescan reads, each
//! folder listed is kept at once (`walk_parts`): a check cut short by closing the app again goes
//! on at the next start, with the folders it did not get to.

use super::aside::Why;
use super::catch_up::{send_found, Found};
use super::gone::Gone;
use super::run::Run;
use super::Watcher;
use crate::apply::{send_retry, Closed, Sink};
use crate::path::components;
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
    /// What another computer found, which answered for the share (`WatchOptions::sharing`).
    Copied,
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
    /// Done, but a folder failed or the share stopped answering: the rest is still to be read.
    Partly,
}

/// The longest break after which the shares are not checked. A change made on a share in that
/// time stays unknown until the share's next rescan.
pub const SHORT_BREAK: Duration = Duration::from_secs(5 * 60);

/// The most folders of one share to list again after a short break, which the watcher does
/// before it looks at anything else. With more, the share is checked instead.
const MOST_AGAIN: usize = 100;

/// The most folders of one share a `LeftOff` names. With more, every folder is listed.
const MOST_NAMED: usize = 10_000;

/// How long events are taken in for as the watcher stops. The engine waits 2 s for all of it.
const LAST_EVENTS: Duration = Duration::from_millis(500);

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
    /// Shares not read whole since the start: a full listing begun then or before may not be over
    /// for them.
    unfinished: BTreeSet<PathBuf>,
    /// How each share was treated, and how long before the start it was last walked when it was
    /// not walked since.
    starts: BTreeMap<PathBuf, (StartCheck, Duration)>,
    /// How the last run left the shares, and how long ago (`set_left_off`).
    pub(super) left_off: Option<(LeftOff, Duration)>,
    /// Folders the last run had still to list, on shares that are not checked.
    pub(super) again: BTreeSet<PathBuf>,
}

/// A share that waits to be checked.
pub(super) struct Check {
    pub(super) tree: PathBuf,
    /// See `Aside::gone`.
    pub(super) gone: Gone,
}

impl Checks {
    /// Whether no share waits to be checked.
    pub(super) fn none_waits(&self) -> bool {
        self.waiting.is_empty()
    }

    /// Whether a check that waits will read `p`.
    pub(super) fn waits(&self, p: &Path) -> bool {
        self.waiting.iter().any(|c| p.starts_with(&c.tree))
    }

    /// The check that waits for the share `p` is on.
    pub(super) fn waiting_for(&mut self, p: &Path) -> Option<&mut Check> {
        self.waiting.iter_mut().find(|c| p.starts_with(&c.tree))
    }

    pub(super) fn wait(&mut self, c: Check, next: bool) {
        let how = self.how.unwrap_or(CheckHow::Changes);
        let now = CheckNow::Waiting;
        let start = (StartCheck { how, now }, Duration::ZERO);
        self.starts.insert(c.tree.clone(), start);
        self.unfinished.insert(c.tree.clone());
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
        if self.waiting.is_empty() && matches!(now, CheckNow::Done | CheckNow::Partly) {
            self.baseline = None;
        }
    }

    /// The share at `tree` was brought up to date so after the start, if it was checked.
    pub(super) fn set_how(&mut self, tree: &Path, how: CheckHow) {
        if let Some((s, _)) = self.starts.get_mut(tree) {
            s.how = how;
        }
    }

    /// How the share at `t` was treated at the start, and how long before it the share was last
    /// walked.
    pub(super) fn start_of(&self, t: &Path) -> (Option<StartCheck>, Duration) {
        self.starts
            .get(t)
            .map_or((None, Duration::ZERO), |(s, behind)| (Some(*s), *behind))
    }

    /// Whether the index's full listing may not be over for the share at `t`.
    pub(super) fn unfinished(&self, t: &Path) -> bool {
        let across = |o: &PathBuf| t.starts_with(o) || o.starts_with(t);
        self.unfinished.iter().any(across)
    }

    /// Everything in `tree` that the index had no time for was listed.
    pub(super) fn read_whole(&mut self, tree: &Path) {
        self.unfinished.retain(|t| !t.starts_with(tree));
    }

    /// Of the shares, only those that `keep` holds for are still to be checked.
    pub(super) fn keep(&mut self, mut keep: impl FnMut(&Path) -> bool) {
        self.waiting.retain(|c| keep(&c.tree));
        self.owed.retain(|t| keep(t));
        self.starts.retain(|t, _| keep(t));
        if self.waiting.is_empty() {
            self.baseline = None;
        }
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
    /// stopped, `ago`. What that run knew to have changed is listed. With `check_shares_later`,
    /// the shares it left up to date are not checked after a short break (`SHORT_BREAK`); they
    /// are where each folder is watched by itself (Linux), since a walk is what sets the watches
    /// up there.
    pub fn set_left_off(&mut self, left: LeftOff, ago: Duration) {
        let good = left.settings == self.settings_key;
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
    /// attached watcher that it can check, and return them (`check_shares_later`). `left`: how
    /// the last run left the shares, and how long ago.
    pub(super) fn put_off_shares(
        &mut self,
        roots: &[PathBuf],
        left: Option<&(LeftOff, Duration)>,
    ) -> Vec<PathBuf> {
        if !self.checks.later {
            return Vec::new();
        }
        let (away, there): (Vec<PathBuf>, Vec<PathBuf>) = roots
            .iter()
            .cloned()
            .partition(|r| self.rules.unresolved.contains(r));
        let mut shares = self.shares_of(&there);
        // One that is there and cannot be watched (its server tells of no changes) is not
        // checked by the watcher, which waits until it can.
        shares.retain(|t| !self.rewatch.iter().any(|r| t.starts_with(r)));
        let short = left.filter(|(_, ago)| *ago < SHORT_BREAK && !self.per_folder);
        for t in &shares {
            let kept = short.and_then(|(l, closed)| {
                let l = l.shares.iter().find(|l| l.path == *t)?;
                Some((l, l.walked_ago?, *closed))
            });
            let Some((l, walked_ago, closed)) = kept else {
                let (tree, gone) = (t.clone(), Gone::default());
                self.checks.wait(Check { tree, gone }, false);
                continue;
            };
            let start = StartCheck {
                how: CheckHow::Skipped { closed },
                now: CheckNow::Done,
            };
            let behind = walked_ago.saturating_add(closed);
            self.checks.starts.insert(t.clone(), (start, behind));
            self.checks.again.extend(l.again.iter().cloned());
        }
        self.checks.unfinished.extend(away.iter().cloned());
        self.checks.owed = away;
        shares
    }

    /// Have the index forget when it last listed the folders the last run had still to list: a
    /// file written in place does not change its folder's time, which would then be skipped, now
    /// or, if this start is cut short, at the next.
    pub(super) fn forget_unlisted(
        &self,
        left: &LeftOff,
        index: &(dyn Sink + Sync),
    ) -> Result<(), Closed> {
        for s in left.shares.iter().filter(|s| self.under_roots(&s.path)) {
            if s.lost {
                send_found(index, &Found::AllUnlisted(components(&s.path)))?;
            }
            for d in &s.again {
                send_found(index, &Found::Unlisted(components(d)))?;
            }
        }
        publish_listed(index)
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
        self.w.checks.set(&tree, CheckNow::Running);
        self.refresh_shares();
        let at = std::slice::from_ref(&tree);
        self.walked_now(at);
        self.show_shares();
        let began = oskit::now();
        self.walk_aside(tree, Why::Check { began }, gone);
    }

    /// Events of `paths` were lost: what changed on the shares they concern is not known, nor
    /// told by the times of the folders. Without a path of ours, that is every share, but none
    /// where folders are watched one at a time: those of a share are polled, and have no events.
    pub(super) fn missed_events(&mut self, paths: &[PathBuf]) {
        let all = !paths.iter().any(|p| self.w.under_roots(p));
        if all && self.w.per_folder {
            return;
        }
        let hit = |t: &&PathBuf| all || paths.iter().any(|p| p.starts_with(t) || t.starts_with(p));
        let hit: Vec<PathBuf> = self.shares.keys().filter(hit).cloned().collect();
        self.missed.extend(hit);
    }

    /// Have the index forget when it listed the folders of the shares whose events were lost, so
    /// that each is listed again, at the next start if the app is closed before that. Those of a
    /// walk under way are forgotten after it, as what it still sends brings times with it.
    pub(super) fn forget_missed(&mut self) -> Result<(), Closed> {
        let missed = self.missed.iter().filter(|t| !self.walked_aside(t));
        let missed: Vec<PathBuf> = missed.cloned().collect();
        for t in &missed {
            send_found(&*self.sink, &Found::AllUnlisted(components(t)))?;
        }
        if !missed.is_empty() {
            self.keep_listed()?;
        }
        self.missed.retain(|t| !missed.contains(t));
        Ok(())
    }

    /// Leave what is to be read on the shares that wait for their check to that: it lists the
    /// folders it has no time for.
    pub(super) fn leave_to_checks(&mut self) -> Result<(), Closed> {
        let both = self.trees.iter().chain(&self.lists);
        let read: Vec<PathBuf> = both.filter(|p| self.w.checks.waits(p)).cloned().collect();
        if self.w.checks.skips && !read.is_empty() {
            for p in &read {
                send_found(&*self.sink, &Found::Unlisted(components(p)))?;
            }
            self.keep_listed()?;
        }
        for p in &read {
            self.lists.remove(p);
            self.trees.remove(p);
        }
        Ok(())
    }

    /// `p` went, on a share that is being walked or waits to be checked: the walk may find it
    /// still there, or have a baseline that holds it, so its folder is listed again after it.
    pub(super) fn went(&mut self, p: &Path) {
        if let Some(a) = self.aside.as_mut().filter(|a| p.starts_with(&a.tree)) {
            a.gone.insert(p);
        } else if let Some(c) = self.w.checks.waiting_for(p) {
            c.gone.insert(p);
        }
    }

    /// How the shares are left as the watcher stops, for the next start (`set_left_off`): which
    /// were followed until now with nothing owed but a few folders to list, and what was still
    /// to be listed on the others. `sent`: the writer took everything it was sent. `None` when
    /// there is nothing to say that a start needs.
    pub(super) fn left_off(&mut self, sent: bool) -> Option<LeftOff> {
        let began = Instant::now();
        while let Some(ev) = self.w.rx.try_recv() {
            if began.elapsed() >= LAST_EVENTS {
                self.missed_events(&[]);
                break;
            }
            self.note(ev);
        }
        // What this program took off the disk and the watcher did not take out yet.
        for p in std::mem::take(&mut *self.w.gone.lock().unwrap()) {
            self.lists.extend(p.parent().map(Path::to_path_buf));
        }
        if self.w.places.lock().unwrap().is_some() {
            return None;
        }
        self.let_go();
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
            let again = self.lists.iter().chain(&self.trees);
            let again = again.filter(|d| d.starts_with(t)).take(MOST_NAMED + 1);
            let mut again: Vec<PathBuf> = again.cloned().collect();
            let lost = self.missed.contains(t) || again.len() > MOST_NAMED;
            if lost {
                again.clear();
            }
            let good = sent && !lost && !busy && again.len() <= MOST_AGAIN;
            if good || lost || !again.is_empty() {
                let ago = Duration::from_secs(c.since(now).as_secs());
                shares.push(LeftShare {
                    path: t.clone(),
                    walked_ago: good.then_some(ago),
                    lost,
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
/// to check them after a short break, and not to miss what this one had heard of
/// (`Watcher::set_left_off`). For the index as it was then, with everything the watcher sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeftOff {
    settings: u64,
    shares: Vec<LeftShare>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct LeftShare {
    path: PathBuf,
    /// How long ago it was last walked, which its next rescan is due by. `None` when it was not
    /// up to date: it is checked whatever the break.
    walked_ago: Option<Duration>,
    /// What changed is not known: every folder is listed.
    lost: bool,
    /// Folders with changes that the index does not have.
    again: Vec<PathBuf>,
}

impl LeftOff {
    /// The shares it says something of.
    pub fn shares(&self) -> impl Iterator<Item = &Path> {
        self.shares.iter().map(|s| s.path.as_path())
    }

    /// The index will not have what changed in `folders`, on these shares: they are listed again
    /// at the next start. `None`: too many to say. For an index that keeps no time of its
    /// folders, whose shares are read in full where they are not left alone.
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
            let ago = s.walked_ago.map_or(u64::MAX, |d| d.as_secs());
            out.extend_from_slice(&ago.to_le_bytes());
            out.push(u8::from(s.lost));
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
            let ago = long(rest)?;
            let walked_ago = (ago != u64::MAX).then(|| Duration::from_secs(ago));
            let lost = take(rest, 1)? != [0];
            let n = number(rest)?;
            let again = (0..n).map(|_| path(rest)).collect::<Option<_>>()?;
            shares.push(LeftShare {
                path: at,
                walked_ago,
                lost,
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

    /// The system's queue of events ran over, where a share's events come by it (Windows).
    #[cfg(target_os = "linux")]
    fn lose_events(run: &mut Run<Live>) {
        run.w.per_folder = false;
        let lost = notify::Event::new(notify::EventKind::Other);
        run.note(Ok(lost.set_flag(notify::event::Flag::Rescan)));
    }

    /// Write `f` in place, which leaves its folder's time as it is.
    #[cfg(target_os = "linux")]
    fn write_in_place(f: &Path) {
        std::fs::write(f, b"4444").unwrap();
    }

    /// The check skips folders by their own time, which a file written in place does not change:
    /// one written while its share waits for the check, or as events were lost, is read still,
    /// also when the app is closed before the check.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_written_in_place_on_a_share_that_waits_is_read() {
        let p = Place::new(&["a/x", "b/y"]);
        let ix = p.first();
        let size = |f: &str| ix.find(&p.nas.join(f)).unwrap().size;
        let (mut run, _) = p.start(&ix, None);
        write_in_place(&p.nas.join("a/x"));
        run.touched(&p.nas.join("a/x"), false, false);
        run.flush().unwrap();
        drop(run);
        let (mut run, _) = p.start(&ix, None);
        check_all(&mut run);
        assert_eq!((size("a/x"), size("b/y"), skipped(&run)), (4, 1, 1));

        let (mut run, _) = p.start(&ix, None);
        write_in_place(&p.nas.join("b/y"));
        lose_events(&mut run);
        run.flush().unwrap();
        // The local root's own walk.
        run.settle().unwrap();
        assert!(run.trees.is_empty() && run.aside.is_none(), "one reading");
        check_all(&mut run);
        assert_eq!((size("b/y"), skipped(&run)), (4, 0));

        // Closed before the check, or before the walk of a share that did not wait is over; the
        // times of the folders are gone at once, whatever the note says.
        for checked in [false, true] {
            let (mut run, _) = p.start(&ix, None);
            if checked {
                check_all(&mut run);
            }
            let f = p.nas.join("b/y");
            let was = size("b/y") as usize;
            std::fs::write(&f, vec![b'5'; was + 1]).unwrap();
            let held = crate::net::Held::new(&p.nas.join("b"));
            lose_events(&mut run);
            run.flush().unwrap();
            if let Some(a) = &run.aside {
                a.cancel.store(true, Relaxed);
            }
            drop(held);
            drop(run);
            assert_eq!(ix.kept(&p.nas.join("b")), None, "{checked}");
            let (mut run, _) = p.start(&ix, None);
            check_all(&mut run);
            assert_eq!(size("b/y") as usize, was + 1, "{checked}");
        }
        p.end();
    }

    /// Events lost as the watcher stops: the note has every folder listed at the next start.
    #[cfg(target_os = "linux")]
    #[test]
    fn events_lost_at_the_end_have_every_folder_listed() {
        let p = Place::new(&["a/x", "b/y"]);
        let ix = p.first();
        let (mut run, _) = p.start(&ix, None);
        check_all(&mut run);
        lose_events(&mut run);
        let left = run.left_off(true).unwrap();
        assert_eq!(LeftOff::decode(&left.encode()), Some(left.clone()));
        drop(run);
        write_in_place(&p.nas.join("b/y"));
        let (mut run, _) = p.start(&ix, Some(left));
        assert!(run.w.checks_wait(), "whatever the break");
        check_all(&mut run);
        assert_eq!(ix.find(&p.nas.join("b/y")).unwrap().size, 4);
        assert_eq!(skipped(&run), 0);
        p.end();
    }

    /// The time of a full listing is not told of a share it may not be over for: one whose check
    /// waits, met a folder that failed, or that is out of reach.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_full_listing_is_told_once_it_is_over() {
        let p = Place::new(&["a/x"]);
        let ix = p.first();
        let full = |run: &Run<Live>| {
            run.show_shares();
            run.shown.lock().unwrap()[0].full
        };
        let bad = p.nas.join("a/x");
        for fails in [false, true] {
            let fault = (bad.clone(), ErrorKind::InvalidData);
            if fails {
                write_in_place(&bad);
                age(&p.nas.join("a"), 70);
                crate::net::FAULTS.lock().unwrap().push(fault);
            }
            let (mut run, _) = p.start(&ix, None);
            assert_eq!(full(&run), None, "waits");
            check_all(&mut run);
            assert_eq!(full(&run).is_some(), !fails);
            let now = started(&run, &p.nas).unwrap().now;
            assert_eq!(now == CheckNow::Partly, fails);
            if !fails {
                continue;
            }
            // Nor while it is walked whole, until a walk reads everything.
            run.trees.insert(p.nas.clone());
            run.flush().unwrap();
            assert_eq!(full(&run), None, "being walked");
            run.settle().unwrap();
            assert_eq!(full(&run), None, "fails still");
            crate::net::FAULTS
                .lock()
                .unwrap()
                .retain(|(f, _)| *f != bad);
            run.rescan_share(&p.nas);
            run.settle().unwrap();
            assert!(full(&run).is_some());
            run.w.checks.unfinished.insert(p.nas.clone());
            assert_eq!(full(&run), None, "out of reach at the start");
        }
        p.end();
    }

    /// A share that goes out of reach and is walked in vain has no events lost: the next start
    /// reads only what changed.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_share_out_of_reach_is_not_read_in_full_at_the_next_start() {
        let p = Place::new(&["a/x", "b/y"]);
        let ix = p.first();
        let (mut run, _) = p.start(&ix, None);
        check_all(&mut run);
        run.trees.insert(p.nas.clone());
        let left = run.left_off(true).unwrap();
        assert!(!left.shares[0].lost && left.shares[0].walked_ago.is_none());
        let held = crate::net::Held::new(&p.nas);
        run.flush().unwrap();
        run.aside.as_ref().unwrap().cancel.store(true, Relaxed);
        drop(held);
        drop(run);
        let (mut run, _) = p.start(&ix, Some(left));
        check_all(&mut run);
        assert_eq!(skipped(&run), 2);
        p.end();
    }

    /// What the last run had heard of and not listed is read at the next start, whatever the
    /// break, and where each folder is watched by itself.
    #[cfg(target_os = "linux")]
    #[test]
    fn what_was_still_to_list_at_the_end_is_read_after_any_break() {
        for (per_folder, ago) in [(true, 40), (false, 40), (false, 9999)] {
            let p = Place::new(&["a/x", "b/y"]);
            let ix = p.first();
            let (mut run, _) = p.start(&ix, None);
            check_all(&mut run);
            write_in_place(&p.nas.join("a/x"));
            run.touched(&p.nas.join("a/x"), false, false);
            let left = run.left_off(true).unwrap();
            drop(run);
            let mut w = p.watcher();
            w.per_folder = per_folder;
            w.check_shares_later();
            w.set_full_listing(ix.0.lock().unwrap().full_listing());
            w.set_left_off(left, Duration::from_secs(ago));
            let c = w.catch_up_skipping(None, Some(&ix));
            // Kept should this start end here.
            assert_eq!(ix.kept(&p.nas.join("a")), None);
            let (w, sent) = w.send_catch_up(c, &ix);
            sent.unwrap();
            let mut run = Run::new(w, Live(ix.0.clone()));
            assert_eq!(run.w.checks_wait(), per_folder || ago == 9999);
            check_all(&mut run);
            run.stop.store(true, Relaxed);
            run.run().unwrap();
            let size = ix.find(&p.nas.join("a/x")).unwrap().size;
            assert_eq!(size, 4, "{per_folder} {ago}");
            p.end();
        }
    }

    /// A share that is there but tells of no changes is walked with the rest, since the watcher
    /// waits with one until it can be watched.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_share_that_cannot_be_watched_is_not_put_off() {
        let p = Place::new(&["a/x"]);
        let ix = p.first();
        std::fs::write(p.nas.join("a/new"), b"22").unwrap();
        let mut w = p.watcher();
        w.rewatch.push(p.nas.clone());
        w.check_shares_later();
        let c = w.catch_up_skipping(None, Some(&ix));
        assert!(c.put_off.is_empty());
        w.send_catch_up(c, &ix).1.unwrap();
        assert!(ix.find(&p.nas.join("a/new")).is_some());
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
        std::fs::write(p.nas.join("a/told"), b"22").unwrap();
        run.touched(&p.nas.join("a/told"), false, true);
        run.shares.get_mut(&p.nas).unwrap().set_behind(100);
        let left = run.left_off(true).unwrap();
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
        let again = run.left_off(true).unwrap();
        assert!(again.shares[0].walked_ago >= Some(Duration::from_secs(140)));
        // A walk of it starts the count over, and it is no longer one that was skipped.
        run.trees.insert(p.nas.clone());
        run.flush().unwrap();
        run.settle().unwrap();
        assert!(ix.find(&p.nas.join("b/untold")).is_some());
        assert_eq!(started(&run, &p.nas), None);
        assert!(run.left_off(true).unwrap().shares[0].walked_ago < Some(Duration::from_secs(60)));

        // Not after a longer break, nor for other settings, nor one that says too much changed.
        let mut w = p.watcher();
        w.per_folder = false;
        w.check_shares_later();
        let long = (left.clone(), SHORT_BREAK);
        w.put_off_shares(std::slice::from_ref(&p.nas), Some(&long));
        assert!(w.checks_wait());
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
        assert_eq!(run.left_off(true), None, "waits");
        let slow = crate::net::Held::new(&p.nas.join("a"));
        run.check_tick();
        assert_eq!(run.left_off(true), None, "being checked");
        drop(slow);
        check_all(&mut run);
        assert!(run.left_off(true).is_some());
        assert_eq!(run.left_off(false), None, "the writer ended first");
        let at = Instant::now() + Duration::from_secs(60);
        run.rewatch.insert(p.nas.clone(), (at, Duration::ZERO));
        assert_eq!(run.left_off(true), None, "out of reach");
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
