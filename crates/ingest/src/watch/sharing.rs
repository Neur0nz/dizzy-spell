//! Reading a share once for several computers: taking another one's listing of it in place of a
//! walk, and answering those who ask for this one's (`crate::shared`).
//!
//! Every long walk of a share asks first (`Run::walk_aside`). What comes in answer is the share as
//! it is now, so the walk takes its listings from there and the share counts as walked. With no
//! answer the share is read, and then written for the others. A first index does not wait for an
//! answer: it takes the last listing as it is, and the watcher checks the share once it runs, as
//! after a start.

use super::checks::{Check, CheckHow};
use super::gone::Gone;
use super::run::Run;
use super::Watcher;
use crate::apply::{Closed, Sink};
use crate::shared::{key, Listing, Now, Patience, Sharing, Spot, FOLDER};
use crate::table::Tables;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

/// How often questions are looked for where nothing tells of them: what others change on a share
/// is not heard on Linux. Shorter than they wait for an answer (`Patience::heard`).
const LOOK: Duration = Duration::from_secs(10);

/// What a watcher does for the other computers.
#[derive(Default)]
pub(super) struct Others {
    /// Questions heard of, by share: not known yet to be for this computer.
    asked: BTreeMap<PathBuf, BTreeSet<u64>>,
    /// Shares whose listing is to be written once they are up to date, with the questions that
    /// answers.
    owed: BTreeMap<PathBuf, BTreeSet<u64>>,
    job: Option<Receiver<Vec<Did>>>,
    looked: Option<Instant>,
    /// Sharing was on at the last look.
    on: bool,
    /// Why a share's listing could not be written.
    pub(super) failed: BTreeMap<PathBuf, String>,
}

/// What came of a job beside the watcher's thread.
enum Did {
    /// The questions are for this computer, and were taken away.
    Heard(PathBuf, Vec<u64>),
    Wrote(PathBuf, Result<(), String>),
}

/// What another computer's listing was taken for a walk.
pub(super) struct Taken {
    pub(super) tables: Tables,
    pub(super) now: Now,
}

/// Asks the others for a share's listing, on the thread that is to walk it.
pub(super) struct Asker {
    sharing: Sharing,
    spots: Vec<Spot>,
    patience: Patience,
    /// How long ago the share may have been walked, and every folder of it listed.
    walked: Option<Duration>,
    full: Duration,
}

/// How far ahead of this computer's clock another's may be.
const CLOCKS: i64 = 3600;

/// Whether `t`, in Unix seconds, is at most `most` ago.
fn within(t: i64, most: Duration) -> bool {
    let ago = oskit::now().saturating_sub(t);
    ago > -CLOCKS && u64::try_from(ago).unwrap_or(0) <= most.as_secs()
}

impl Asker {
    /// A listing of `tree` as it is now, from whoever follows it.
    pub(super) fn fresh(&self, tree: &Path, cancel: &AtomicBool) -> Option<Taken> {
        self.spots.iter().find_map(|s| {
            let now = s.ask(self.sharing.me, self.patience, cancel)?;
            self.good(&now).then(|| self.read(s, now, tree))?
        })
    }

    /// The last listing of `tree`, however old, of another computer.
    fn last(&self, tree: &Path) -> Option<Taken> {
        self.spots.iter().find_map(|s| {
            let now = s.now().filter(|n| n.by != self.sharing.me)?;
            within(now.full, self.full).then(|| self.read(s, now, tree))?
        })
    }

    fn good(&self, n: &Now) -> bool {
        self.walked.is_none_or(|most| within(n.walked, most)) && within(n.full, self.full)
    }

    fn read(&self, s: &Spot, mut now: Now, tree: &Path) -> Option<Taken> {
        let room = (self.sharing.room)();
        let mut got = s.read(&now, tree, room);
        if got.is_err() {
            // Written again meanwhile, and the one before taken away.
            let later = s
                .now()
                .filter(|n| n.listing != now.listing && n.by == now.by)?;
            now = later;
            got = s.read(&now, tree, room);
        }
        Some(Taken {
            tables: got.ok()?,
            now,
        })
    }
}

impl Watcher {
    /// The name of this watcher's rules on the shares, when it shares its listings.
    fn shares_as(&self) -> Option<(&Sharing, u64)> {
        let sharing = self.opt.sharing.as_ref()?;
        let on = self.share_listings.load(Relaxed);
        Some((sharing, key(&self.opt.walk.settings).filter(|_| on)?))
    }

    /// To ask for the listing of the share `tree`: one of a folder above it will do, and the
    /// outermost is asked for first, as most computers can use that.
    pub(super) fn asker(&self, tree: &Path) -> Option<Asker> {
        let (sharing, key) = self.shares_as()?;
        let net = &self.rules.net;
        let on_share = |p: &&Path| net.is_remote(p) && net.server_of(p) == net.server_of(tree);
        let mut spots: Vec<Spot> = tree
            .ancestors()
            .take_while(on_share)
            .map(|top| Spot::new(top, key))
            .collect();
        spots.reverse();
        let every = self.rescan_every.load(Relaxed);
        Some(Asker {
            sharing: sharing.clone(),
            spots,
            patience: self.patience,
            // Its own rescans wait up to twice the interval for the share to be in use.
            walked: (every > 0).then(|| Duration::from_millis(every).saturating_mul(2)),
            full: self.full_listing_age(),
        })
    }

    /// What other computers last found of those of `roots` that are on a share, for a first
    /// walk. The shares are checked once the watcher runs (`check_copied`).
    pub(super) fn copies(&self, roots: &[PathBuf]) -> Tables {
        let mut all = Tables::default();
        let there =
            |r: &&PathBuf| self.rules.net.is_remote(r) && !self.rules.unresolved.contains(r);
        for r in roots.iter().filter(there) {
            if let Some(t) = self.asker(r).and_then(|a| a.last(r)) {
                all = all.with(t.tables);
                self.copied.lock().unwrap().insert(r.clone(), t.now.full);
            }
        }
        all
    }
}

impl<S: Sink + Send + Sync + 'static> Run<S> {
    /// Have the shares whose entries came from another computer's listing checked, as it may be
    /// old. Returns when the oldest full listing among those began.
    pub(super) fn check_copied(&mut self) -> Option<i64> {
        let copied = std::mem::take(&mut *self.w.copied.lock().unwrap());
        // With others waiting, what those read stands for these too.
        if !copied.is_empty() && self.w.checks.none_waits() {
            self.w.checks.skips = true;
        }
        for (tree, &full) in &copied {
            if let Some(c) = self.shares.get_mut(tree) {
                c.set_full(full);
            }
            let (tree, gone) = (tree.clone(), Gone::default());
            self.w.checks.wait(Check { tree, gone }, false);
        }
        copied.into_values().min()
    }

    /// The share `tree` was walked from another computer's listing, `began` being when that one
    /// last listed every folder.
    pub(super) fn walked_from_copy(
        &mut self,
        tree: &Path,
        began: i64,
        whole: bool,
    ) -> Result<(), Closed> {
        self.w.checks.set_how(tree, CheckHow::Copied);
        self.rescanned(tree, true, began, whole)
    }

    /// The share `tree` was read here: its listing is the last, for the others.
    pub(super) fn owe_listing(&mut self, tree: &Path) {
        if self.w.shares_as().is_some() && self.shares.contains_key(tree) {
            self.others.owed.entry(tree.to_path_buf()).or_default();
        }
    }

    /// Note a question if `p`, which is new, is one. Whether `p` is the folder for those, or in
    /// it: what goes on there is no change of the share, and no use of it.
    pub(super) fn is_shared_folder(&mut self, p: &Path, new: bool) -> bool {
        if p.file_name().is_some_and(|n| n == FOLDER) {
            return true;
        }
        let Some(dir) = p
            .parent()
            .filter(|d| d.file_name().is_some_and(|n| n == FOLDER))
        else {
            return false;
        };
        let Some((_, key)) = self.w.shares_as().filter(|_| new) else {
            return true;
        };
        let tree = dir.parent().filter(|t| self.shares.contains_key(*t));
        if let Some((t, q)) = tree.and_then(|t| Some((t, Spot::new(t, key).asked_by(p)?))) {
            self.others
                .asked
                .entry(t.to_path_buf())
                .or_default()
                .insert(q);
        }
        true
    }

    /// When `others_tick` has something to look for by itself.
    pub(super) fn next_look_for_others(&self) -> Option<Instant> {
        let looks = self.others.job.is_none()
            && self.w.per_folder
            && !self.shares.is_empty()
            && self.w.shares_as().is_some();
        looks.then(|| self.others.looked.map_or(self.started, |t| t + LOOK))
    }

    /// Take the next step for the other computers. What reads or writes the share runs beside
    /// this thread, one at a time.
    pub(super) fn others_tick(&mut self) -> Result<(), Closed> {
        if let Some(job) = &self.others.job {
            let Some(did) = super::aside::arrived(job) else {
                return Ok(());
            };
            self.others.job = None;
            for d in did {
                match d {
                    Did::Heard(t, q) => self.others.owed.entry(t).or_default().extend(q),
                    Did::Wrote(t, Ok(())) => drop(self.others.failed.remove(&t)),
                    Did::Wrote(t, Err(e)) => drop(self.others.failed.insert(t, e)),
                }
            }
            self.show_shares();
        }
        let Some((sharing, key)) = self.w.shares_as() else {
            if std::mem::take(&mut self.others.on) {
                self.withdraw();
            }
            return Ok(());
        };
        let me = sharing.me;
        if !std::mem::replace(&mut self.others.on, true) {
            // Turned on, or started: what the index has of a share is for the others, unless
            // they have a listing.
            let trees: Vec<PathBuf> = self.shares.keys().cloned().collect();
            self.others.job = Some(self.on_the_side(move || {
                let none = |t: &PathBuf| Spot::new(t, key).now().is_none();
                let heard = |t: PathBuf| Did::Heard(t, Vec::new());
                trees.into_iter().filter(none).map(heard).collect()
            }));
            return Ok(());
        }
        let now = Instant::now();
        if self.next_look_for_others().is_some_and(|at| at <= now) {
            self.others.looked = Some(now);
            let trees: Vec<PathBuf> = self.shares.keys().cloned().collect();
            self.others.job = Some(self.on_the_side(move || {
                let asked = |t: PathBuf| {
                    let q = Spot::new(&t, key).questions();
                    (t, q)
                };
                hear(trees.into_iter().map(asked), key, me)
            }));
            return Ok(());
        }
        if !self.others.asked.is_empty() {
            let asked = std::mem::take(&mut self.others.asked).into_iter();
            let asked = asked.map(|(t, q)| (t, q.into_iter().collect()));
            self.others.job = Some(self.on_the_side(move || hear(asked, key, me)));
            return Ok(());
        }
        self.write_listing(key)
    }

    /// Write the next listing owed of a share that is up to date.
    fn write_listing(&mut self, key: u64) -> Result<(), Closed> {
        let shares = &self.shares;
        self.others.owed.retain(|t, _| shares.contains_key(t));
        let Some(tree) = self
            .others
            .owed
            .keys()
            .find(|t| self.up_to_date(t))
            .cloned()
        else {
            return Ok(());
        };
        // Folders that change often are listed now rather than in a while.
        let waits: Vec<PathBuf> = self.w.paces.lock().unwrap().waits().collect();
        self.lists
            .extend(waits.into_iter().filter(|d| d.starts_with(&tree)));
        if !self.lists.is_empty() {
            self.flush()?;
        }
        let Some(c) = self.shares.get(&tree) else {
            return Ok(());
        };
        let Some(full) = c.full() else {
            return Ok(());
        };
        let Some(sharing) = self.w.opt.sharing.clone() else {
            return Ok(());
        };
        let walked = oskit::now().saturating_sub_unsigned(c.since(Instant::now()).as_secs());
        let answers = self.others.owed.remove(&tree).unwrap_or_default();
        let rules = &self.w.rules;
        let under = |p: &&PathBuf| p.starts_with(&tree);
        let failed = rules.learnt.failures.snapshot().folders;
        let failed = failed.into_iter().map(|f| f.path);
        let unsure: HashSet<PathBuf> = failed
            .chain(rules.way.iter().cloned())
            .filter(|p| p.starts_with(&tree))
            .collect();
        let left_out = rules.skip.iter().filter(under).cloned();
        let left_out: Vec<PathBuf> = left_out.collect();
        self.others.job = Some(self.on_the_side(move || {
            // None: the index is going away, or keeps its entries where they are not read whole.
            let Some(index) = (sharing.index)() else {
                return Vec::new();
            };
            let of = Listing {
                index: &index,
                top: &tree,
                unsure: &unsure,
                left_out: &left_out,
            };
            let spot = Spot::new(&tree, key);
            let mut now = Now {
                listing: 0,
                by: sharing.me,
                walked,
                full,
                answers: Vec::new(),
            };
            // Those who were answered just now may not have looked yet.
            let before = spot.now().filter(|n| n.by == now.by);
            now.answers
                .extend(before.into_iter().flat_map(|n| n.answers));
            now.answers.extend(answers);
            let wrote = spot.write(&of, now).map_err(|e| e.to_string());
            vec![Did::Wrote(tree, wrote)]
        }));
        Ok(())
    }

    /// Whether the index holds the share `tree` as it is, but for what waits for its pace.
    fn up_to_date(&self, tree: &Path) -> bool {
        let across = |p: &PathBuf| p.starts_with(tree) || tree.starts_with(p);
        let waits = self.held.lists.iter().chain(&self.held.trees);
        let busy = self.aside.as_ref().is_some_and(|a| across(&a.tree))
            || self.trees.iter().chain(waits).any(across)
            || self.rewatch.keys().any(across)
            || self.missed.contains(tree)
            || self.w.checks.waits(tree)
            || self.w.checks.unfinished(tree);
        !busy && self.shares.get(tree).is_some_and(|c| c.full().is_some())
    }

    /// Take this computer's listings off the shares: sharing was turned off.
    fn withdraw(&mut self) {
        self.others.asked.clear();
        self.others.owed.clear();
        self.others.failed.clear();
        let (Some(s), Some(key)) = (&self.w.opt.sharing, key(&self.w.opt.walk.settings)) else {
            return;
        };
        let (me, trees) = (s.me, self.shares.keys().cloned().collect::<Vec<_>>());
        self.others.job = Some(self.on_the_side(move || {
            for t in &trees {
                Spot::new(t, key).withdraw(me);
            }
            Vec::new()
        }));
        self.show_shares();
    }
}

/// Of the questions `asked` of each share, those for this computer, which are taken away.
fn hear(asked: impl Iterator<Item = (PathBuf, Vec<u64>)>, key: u64, me: u64) -> Vec<Did> {
    let mut did = Vec::new();
    for (t, q) in asked.filter(|(_, q)| !q.is_empty()) {
        let spot = Spot::new(&t, key);
        if spot.now().is_some_and(|n| n.by == me) {
            spot.hear(&q);
            did.push(Did::Heard(t, q));
        }
    }
    did
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::watch::checks::CheckNow;
    use crate::watch::testing::*;
    use crate::watch::WatchOptions;
    use index_core::{Snapshot, Writer};
    use std::sync::{Arc, Mutex};

    /// One computer, which indexes `nas`, a share, with its listings shared.
    struct Pc {
        run: Run<Live>,
        ix: Live,
    }

    fn watcher(nas: &Path, me: u64, on: bool) -> (Watcher, Arc<Mutex<Option<Live>>>) {
        let of: Arc<Mutex<Option<Live>>> = Arc::default();
        let (from, last) = (of.clone(), Mutex::new(None::<Arc<Snapshot>>));
        let index = move || {
            let writer: Arc<Mutex<Writer>> = from.lock().unwrap().as_ref()?.0.clone();
            let new = writer.lock().unwrap().publish();
            let mut last = last.lock().unwrap();
            *last = new.or(last.take());
            last.clone()
        };
        let mut opt = WatchOptions {
            sharing: Some(Sharing {
                me,
                index: Arc::new(index),
                room: Arc::new(|| 1 << 30),
            }),
            ..WatchOptions::default()
        };
        opt.walk.settings.share_listings = on;
        let mut w = Watcher::new(&[nas.to_path_buf()], &opt).unwrap();
        mount_nas(&mut w, nas);
        w.patience = Patience {
            heard: Duration::from_millis(300),
            answered: Duration::from_secs(60),
            look: Duration::from_millis(2),
        };
        (w, of)
    }

    impl Pc {
        fn new(nas: &Path, me: u64) -> Pc {
            let (w, of) = watcher(nas, me, true);
            let walked = w.walk();
            let first = walked
                .snapshot(&index_core::BuildOptions::default())
                .unwrap();
            let mut writer = Writer::new(&first, index_core::WriterOptions::default());
            // The closure above has no snapshot until something changed.
            writer.set_full_listing(None);
            let ix = Live(Arc::new(Mutex::new(writer)));
            *of.lock().unwrap() = Some(Live(ix.0.clone()));
            let mut run = Run::new(w, Live(ix.0.clone()));
            let full = index_core::FullListing {
                began: run.w.created,
                settings: run.w.settings_key,
            };
            run.w.send_full_listing(&*run.sink, full).unwrap();
            run.refresh_shares();
            run.check_copied();
            Pc { run, ix }
        }

        /// One turn of the watcher's loop, as far as it concerns the shares.
        fn turn(&mut self) {
            if self.run.others.owed.is_empty() {
                self.run.others.looked = None;
            }
            self.run.aside_tick().unwrap();
            self.run.check_tick();
            self.run.others_tick().unwrap();
        }

        fn now(&self, nas: &Path) -> Option<Now> {
            let key = key(&self.run.w.opt.walk.settings).unwrap();
            Spot::new(nas, key).now()
        }
    }

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let began = Instant::now();
        while !done() {
            assert!(began.elapsed() < Duration::from_secs(30), "{what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// A pretend share, unmounted when dropped.
    struct Nas(#[allow(dead_code)] testkit::TempDir, PathBuf);

    impl Nas {
        fn new() -> Nas {
            let d = testkit::TempDir::new();
            let nas = crate::path::normalise(d.path()).unwrap();
            for (i, n) in ["a", "a/b", "c", "empty"].iter().enumerate() {
                std::fs::create_dir(nas.join(n)).unwrap();
                std::fs::write(nas.join(n).join(format!("f{i}")), b"1").unwrap();
            }
            std::fs::remove_file(nas.join("empty/f3")).unwrap();
            for n in ["a/b", "a", "c", "empty"] {
                age(&nas.join(n), 0);
            }
            Nas(d, nas)
        }
    }

    impl Drop for Nas {
        fn drop(&mut self) {
            let mut mounted = crate::net::MOUNTED.lock().unwrap();
            mounted.retain(|p| p != &self.1);
        }
    }

    /// Put a file in the folder without its time telling.
    fn sneak(dir: &Path, name: &str) {
        std::fs::write(dir.join(name), b"1").unwrap();
        age(dir, 0);
    }

    /// The first computer writes what it read; the second takes it, at its first index, and then
    /// as the first has it by now.
    #[test]
    fn the_second_computer_takes_the_listing_of_the_first() {
        let nas = Nas::new();
        let top = &nas.1;
        let mut a = Pc::new(top, 1);
        until("A writes its listing", || {
            a.turn();
            a.now(top).is_some()
        });
        assert_eq!(a.now(top).unwrap().by, 1);
        assert!(a.ix.find(&top.join(FOLDER)).is_none(), "not indexed");

        // Something A does not know of tells whose reading the other index is.
        sneak(&top.join("c"), "unknown to A");
        let mut b = Pc::new(top, 2);
        for f in ["a/f0", "a/b/f1", "c/f2", "empty"] {
            assert!(b.ix.find(&top.join(f)).is_some(), "{f}");
        }
        assert!(b.ix.find(&top.join("c/unknown to A")).is_none());

        // It is checked at once, and A answers with what it knows now.
        std::fs::write(top.join("a/b/new"), b"22").unwrap();
        a.run.touched(&top.join("a/b/new"), false, true);
        assert!(!b.run.w.checks.none_waits());
        until("B's share is checked", || {
            a.turn();
            b.turn();
            b.run.w.checks.none_waits() && b.run.aside.is_none()
        });
        assert_eq!(b.ix.find(&top.join("a/b/new")).map(|f| f.size), Some(2));
        assert!(b.ix.find(&top.join("c/unknown to A")).is_none());
        let start = b.run.w.checks.start_of(top).0.unwrap();
        assert_eq!((start.how, start.now), (CheckHow::Copied, CheckNow::Done));
        assert_eq!(b.now(top).unwrap().by, 1, "B has no listing of its own");
        let (of_a, of_b) = (&a.run.shares[top], &b.run.shares[top]);
        assert_eq!(of_a.full(), of_b.full());
    }

    /// A change that the writer of the listing had not heard of is found by whoever took it, as the
    /// folder's time is no longer the one it was listed at.
    #[test]
    fn a_change_since_the_listing_is_noticed() {
        let nas = Nas::new();
        let top = &nas.1;
        let mut a = Pc::new(top, 1);
        until("A writes its listing", || {
            a.turn();
            a.now(top).is_some()
        });
        drop(a);
        std::fs::write(top.join("c/late"), b"1").unwrap();
        let mut b = Pc::new(top, 2);
        b.run.w.checks = Default::default();
        assert!(b.ix.find(&top.join("c/late")).is_none());
        until("B polls it", || {
            b.run.polled_tick().unwrap();
            b.ix.find(&top.join("c/late")).is_some()
        });
        assert!(b.run.w.stats.relists.load(Relaxed) <= 2, "c, and the share");
    }

    /// With the first computer gone, the second reads the share itself when it is due, and its
    /// listing is the last from then on.
    #[test]
    fn with_no_answer_the_share_is_read_and_written() {
        let nas = Nas::new();
        let top = &nas.1;
        let mut a = Pc::new(top, 1);
        until("A writes its listing", || {
            a.turn();
            a.now(top).is_some()
        });
        drop(a);
        sneak(&top.join("c"), "unknown to A");
        let mut b = Pc::new(top, 2);
        b.run.w.checks.skips = false;
        until("B writes its listing", || {
            b.turn();
            b.now(top).unwrap().by == 2
        });
        assert!(b.ix.find(&top.join("c/unknown to A")).is_some());
        let left = std::fs::read_dir(top.join(FOLDER)).unwrap();
        assert_eq!(left.count(), 2, "no question, and one listing");

        // Turned off, what it wrote goes, and nothing is asked any more.
        b.run.w.share_listings.store(false, Relaxed);
        until("B's listing goes", || {
            b.turn();
            !top.join(FOLDER).exists()
        });
        assert!(b.run.w.asker(top).is_none());
    }

    /// With the setting off nothing is written on the share, and nothing read.
    #[test]
    fn nothing_is_shared_unasked() {
        let nas = Nas::new();
        let top = &nas.1;
        let (w, _) = watcher(top, 1, false);
        let mut run = run_for(w, &Arc::default());
        run.refresh_shares();
        run.owe_listing(top);
        for _ in 0..5 {
            run.others_tick().unwrap();
        }
        assert!(run.others.job.is_none() && run.others.owed.is_empty());
        assert!(!top.join(FOLDER).exists());
    }

    /// What goes on in the folder of listings is no change of the share and no use of it.
    #[test]
    fn questions_are_told_from_changes() {
        let nas = Nas::new();
        let top = &nas.1;
        let mut a = Pc::new(top, 1);
        let key = key(&a.run.w.opt.walk.settings).unwrap();
        let dir = top.join(FOLDER);
        let ask = dir.join(format!("{key:016x}-00000000000000ab.ask"));
        for p in [&dir, &ask, &dir.join("other.ask")] {
            a.run.touched(p, false, true);
        }
        a.run.touched(&ask, true, false);
        assert!(a.run.lists.is_empty() && a.run.trees.is_empty());
        let asked = a.run.others.asked.get(top).unwrap();
        assert_eq!(asked.iter().collect::<Vec<_>>(), [&0xab]);
    }
}
