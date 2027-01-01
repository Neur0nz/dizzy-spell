//! Long walks, of a whole root or share, beside the watcher's thread.

use super::catch_up::send_found;
use super::checks::{Check, CheckNow};
use super::gone::Gone;
use super::handle::wake_event;
use super::run::Run;
use super::watches::{add_watches, Watches, PER_FOLDER};
use super::WatchStats;
use crate::apply::{send_walk, Closed, Sink};
use crate::list::Rules;
use crate::shared::hash_of;
use crate::walk::{
    walk_normalised, walk_parts, Baseline, Hook, Seen, ToWatch, WalkOptions, Walked,
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

impl<S: Sink + Send + Sync + 'static> Run<S> {
    /// Walk each of `trees` whole and send it (`Watcher::walk_trees`).
    pub(super) fn walk_trees(&mut self, trees: &[PathBuf]) -> Result<(), Closed> {
        self.w.undefer(trees);
        self.walked_whole(trees);
        let (sink, stop, dirty) = (&self.sink, &self.stop, &mut self.marks.dirty);
        self.w.walk_trees(trees, &mut |f| {
            // Cut short by `stop`: what it found is not all there is.
            if stop.load(Relaxed) {
                return Err(Closed);
            }
            dirty.get_or_insert_with(Instant::now);
            send_found(sink, &f)
        })
    }

    /// Run `work` on a thread of its own and wake the watcher when its answer is there.
    pub(super) fn on_the_side<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Receiver<T> {
        self.many_on_the_side(move |answer| answer(work()))
    }

    /// As `on_the_side`, for work that answers a piece at a time.
    fn many_on_the_side<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut dyn FnMut(T)) + Send + 'static,
    ) -> Receiver<T> {
        let (tx, rx) = channel();
        let wake = self.w.wake.clone();
        std::thread::Builder::new()
            .name("dizzy-watch-walk".into())
            .spawn(move || {
                work(&mut |x| {
                    let _ = tx.send(x);
                    wake.send(wake_event());
                });
            })
            .expect("spawning a thread");
        rx
    }

    /// Walk `tree` on a thread of its own; `aside_tick` sends what it finds, a share's as it
    /// goes. `gone`: see `Aside::gone`.
    pub(super) fn walk_aside(&mut self, tree: PathBuf, why: Why, gone: Gone) {
        debug_assert!(self.aside.is_none(), "one long walk at a time");
        self.w.stats.tree_walks.fetch_add(1, Relaxed);
        let cancel = Arc::new(AtomicBool::new(false));
        let opt = WalkOptions {
            cancel: Some(cancel.clone()),
            ..self.w.opt.walk.clone()
        };
        let (rules, sink, t) = (self.w.rules.clone(), self.sink.clone(), tree.clone());
        let (watches, stats) = (self.w.watches.clone(), self.w.stats.clone());
        let (skips, baseline) = match why {
            Why::Tree { lost } => (lost, None),
            Why::Rescan { full, .. } => (!full, None),
            Why::Check { .. } => (self.w.checks.skips, self.w.checks.baseline.clone()),
        };
        let asker = self.shares.contains_key(&tree).then(|| self.w.asker(&tree));
        let asker = asker.flatten();
        let copied = Arc::new(OnceLock::new());
        let (taken, asks) = (copied.clone(), cancel.clone());
        let part = rules.net.any_under(&tree).then_some(self.part);
        let walked = self.many_on_the_side(move |answer| {
            let (mut opt, mut skips) = (opt, skips);
            if let Some(t) = asker.and_then(|a| a.fresh(&t, &asks)) {
                // Every folder's listing is at hand: none is skipped for its time.
                (opt.tables, skips) = (t.tables, false);
                let _ = taken.set(Copied::since(t.now.full));
            }
            let index: Option<&(dyn Sink + Sync)> = if skips { Some(&sink) } else { None };
            let mut seen = Seen::new(index);
            seen.baseline = baseline.as_deref().map(|b| b as &dyn Baseline);
            let Some(part) = part else {
                let w = walk_watched(vec![t], &rules, &opt, &watches, &stats, &seen);
                return answer((Arc::new(w), true));
            };
            let watch = |batch: &[ToWatch<'_>]| {
                if let Some(c) = taken.get() {
                    c.saw(batch);
                }
                add_watches(&watches, batch, &stats);
            };
            let hook: Option<Hook<'_>> = if PER_FOLDER { Some(&watch) } else { None };
            let seen = Some(&seen);
            walk_parts(vec![t], &rules, &opt, hook, seen, part, &mut |w, last| {
                let skipped = w.skipped_unchanged();
                stats.unchanged_skipped.fetch_add(skipped, Relaxed);
                answer((w, last));
            });
        });
        self.aside = Some(Aside {
            tree,
            why,
            walked,
            cancel,
            copied,
            full_since: (!skips).then(oskit::now),
            reached: true,
            whole: true,
            again: false,
            gone,
        });
    }

    /// Whether `p` is in the tree of the long walk under way.
    pub(super) fn walked_aside(&self, p: &Path) -> bool {
        self.aside.as_ref().is_some_and(|a| p.starts_with(&a.tree))
    }

    /// Of `trees`, the ones to walk now. A root or a share is walked aside, one at a time; the
    /// others of those wait in `self.held`, as does what overlaps the long walk under way.
    pub(super) fn set_aside(&mut self, trees: Vec<PathBuf>) -> Vec<PathBuf> {
        let mut now = Vec::new();
        for t in trees {
            if self.w.roots.contains(&t) || self.shares.contains_key(&t) {
                if self.aside.is_some() {
                    self.held.trees.insert(t);
                    continue;
                }
                let one = std::slice::from_ref(&t);
                self.w.undefer(one);
                self.walked_whole(one);
                let lost = self.lost_roots.remove(&t);
                // The walk reads what these heard of before it, but after a loss not the share
                // folders whose own time stands.
                let net = &self.w.rules.net;
                self.lists
                    .retain(|d| !d.starts_with(&t) || (lost && net.is_remote(d)));
                self.walk_aside(t, Why::Tree { lost }, Gone::default());
            } else {
                now.push(t);
            }
        }
        if let Some(a) = &self.aside {
            let overlaps = |t: &PathBuf| t.starts_with(&a.tree) || a.tree.starts_with(t);
            let (held, free) = now.into_iter().partition(overlaps);
            self.held.trees.extend::<Vec<PathBuf>>(held);
            now = free;
        }
        now
    }

    /// Send what the long walk found, once it is done, and then what waited for it.
    pub(super) fn aside_tick(&mut self) -> Result<(), Closed> {
        loop {
            let Some(a) = &mut self.aside else {
                return Ok(());
            };
            let Some((walked, last)) = arrived(&a.walked) else {
                return Ok(());
            };
            a.reached &= walked.unreachable_roots().is_empty();
            a.whole &= a.reached && walked.cut_short() == 0;
            let share = self.w.rules.net.any_under(&a.tree);
            send_walk(&self.sink, &walked)?;
            if share {
                self.keep_listed()?;
            }
            if last {
                break;
            }
        }
        let Some(Aside {
            tree,
            why,
            reached,
            whole,
            again,
            copied,
            full_since,
            mut gone,
            ..
        }) = self.aside.take()
        else {
            return Ok(());
        };
        self.let_go();
        if whole && !again {
            self.w.checks.read_whole(&tree);
        }
        if again {
            // What was sent since it began is no longer as the baseline holds it.
            self.w.checks.baseline = None;
            let (tree, gone) = (tree.clone(), std::mem::take(&mut gone));
            self.w.checks.wait(Check { tree, gone }, true);
        }
        self.gone_again(gone);
        // The walk put the folders above its tree too, as they were when it began.
        let above = tree.ancestors().skip(1);
        let above = above.take_while(|a| self.w.under_roots(a));
        self.lists.extend(above.map(Path::to_path_buf));
        let copied = copied.get().map(|c| {
            if reached && !again {
                self.forget_not_seen(&tree, &c.saw.lock().unwrap());
            }
            c.full
        });
        if let Why::Check { .. } = why {
            if !again {
                let now = if whole {
                    CheckNow::Done
                } else {
                    CheckNow::Partly
                };
                self.w.checks.set(&tree, now);
            }
        }
        if let Some(began) = copied.filter(|_| !again) {
            self.walked_from_copy(&tree, began, whole)?;
        }
        match why {
            _ if copied.is_some() => {}
            Why::Tree { .. } => {}
            Why::Rescan { full, began } => self.rescanned(&tree, full, began, whole)?,
            Why::Check { began } if !again => {
                // Where the index keeps when folders were listed, its full listing began before.
                self.rescanned(&tree, !self.w.checks.skips, began, whole)?;
            }
            Why::Check { .. } => {}
        }
        if copied.is_none() && whole && !again {
            self.owe_listing(&tree, full_since);
        }
        if !self.trees.is_empty() || !self.lists.is_empty() {
            self.flush()?;
        }
        Ok(())
    }

    /// Of the folders polled in `tree`, which was walked from another computer's listing, those
    /// that it did not go through went from the index: one that is there after all is then new
    /// again to whoever finds it. But for what is in folders that failed, which the index keeps;
    /// past those that the log keeps, it is walked once the folder can be read.
    fn forget_not_seen(&self, tree: &Path, saw: &HashSet<u64>) {
        let failed = self.w.rules.learnt.failures.snapshot();
        let failed: HashSet<&Path> = failed.folders.iter().map(|f| f.path.as_path()).collect();
        let keep = |p: &Path| {
            let in_tree = || p.ancestors().take_while(|a| a.starts_with(tree));
            saw.contains(&hash_of(p)) || in_tree().any(|a| failed.contains(a))
        };
        let mut w = self.w.watches.lock().unwrap();
        w.keep_polled(tree, &keep, &self.w.stats);
    }

    /// Wait for the threads of the watcher, and take what they found.
    #[cfg(test)]
    pub(super) fn settle(&mut self) -> Result<(), Closed> {
        while self.aside.is_some() || self.probe.is_some() {
            std::thread::sleep(std::time::Duration::from_millis(1));
            self.aside_tick()?;
            if self.probe.is_some() {
                self.rewatch_tick()?;
            }
        }
        Ok(())
    }
}

/// The roots looked at (`Run::rewatch_tick`), each with its real name if it is there.
pub(super) type Probed = Vec<(PathBuf, Option<PathBuf>)>;

/// Of a walk whose listings came from another computer.
struct Copied {
    /// When that one's last full listing began.
    full: i64,
    /// The folders it went through, by `hash_of` their paths.
    saw: Mutex<HashSet<u64>>,
}

impl Copied {
    fn since(full: i64) -> Copied {
        Copied {
            full,
            saw: Mutex::default(),
        }
    }

    fn saw(&self, batch: &[ToWatch<'_>]) {
        let hashes = batch.iter().map(|(p, _)| hash_of(p));
        self.saw.lock().unwrap().extend(hashes);
    }
}

/// A long walk on a thread of its own: a root or a share, which can take minutes. The watcher
/// goes on following everything else meanwhile, and what it hears of the walked tree waits
/// for the walk to be sent, which would otherwise put older listings over newer ones.
pub(super) struct Aside {
    pub(super) tree: PathBuf,
    pub(super) why: Why,
    /// What it found, in parts; true with the last.
    walked: Receiver<(Arc<Walked>, bool)>,
    /// Ends the walk early, when the watcher stops.
    pub(super) cancel: Arc<AtomicBool>,
    /// Set when its listings came from another computer.
    copied: Arc<OnceLock<Copied>>,
    /// When it began (Unix seconds), if it lists every folder itself.
    full_since: Option<i64>,
    /// The tree was there to be walked, in the parts so far.
    reached: bool,
    /// Everything was reached and listed, in the parts so far.
    whole: bool,
    /// A check that was cancelled, to go on later.
    pub(super) again: bool,
    /// What went from the tree meanwhile. The walk may have watched it just after it was
    /// forgotten, so it is taken to be gone again when the walk ends.
    pub(super) gone: Gone,
}

/// What a long walk is for.
#[derive(Clone, Copy)]
pub(super) enum Why {
    /// The tree is to be walked whole (`Run::trees`). `lost`: only for events lost elsewhere
    /// than on its shares (`Run::lost_roots`).
    Tree { lost: bool },
    /// The rescan of a share, begun at a time (Unix seconds): listing every folder, or only
    /// what changed.
    Rescan { full: bool, began: i64 },
    /// The check of a share after a start (`checks`).
    Check { began: i64 },
}

/// How long a long walk of a share goes on before what it found is sent: the most that is lost
/// when the app is closed.
pub(super) const PART: Duration = Duration::from_secs(20);

/// What a thread of `Run::on_the_side` answered, once it has.
pub(super) fn arrived<T>(from: &Receiver<T>) -> Option<T> {
    match from.try_recv() {
        Ok(x) => Some(x),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => panic!("a thread of the watcher panicked"),
    }
}

impl<S: Sink> Drop for Run<S> {
    /// The watcher stops, or its writer ended: a long walk ends at its next folder, and is
    /// waited for, so that nothing asks the index after this.
    fn drop(&mut self) {
        if let Some(a) = self.aside.take() {
            a.cancel.store(true, Relaxed);
            while a.walked.recv().is_ok() {}
        }
    }
}

/// Walk `paths`, watching each folder before it is listed (where folders are watched one at a
/// time): what `Watcher` does, also on a thread that has only parts of one.
pub(super) fn walk_watched(
    paths: Vec<PathBuf>,
    rules: &Rules,
    opt: &WalkOptions,
    watches: &Mutex<Watches>,
    stats: &WatchStats,
    seen: &Seen<'_>,
) -> Walked {
    let watch = |batch: &[ToWatch<'_>]| add_watches(watches, batch, stats);
    let hook: Option<Hook<'_>> = if PER_FOLDER { Some(&watch) } else { None };
    let walked = walk_normalised(paths, rules, opt, hook, Some(seen));
    stats
        .unchanged_skipped
        .fetch_add(walked.skipped_unchanged(), Relaxed);
    walked
}

#[cfg(test)]
// Some tests are only for Linux.
#[cfg_attr(not(target_os = "linux"), allow(unused_imports))]
mod tests {
    use super::*;
    use crate::watch::marks::MARK_SETTLE;
    use crate::watch::run::Run;
    use crate::watch::testing::*;
    use crate::watch::{WatchOptions, Watcher};
    use std::time::Duration;

    /// While a share is rescanned, which can take minutes, changes elsewhere land at once.
    /// Those on the share wait for the rescan, which may have listed their folders before
    /// them, and land after it.
    #[cfg(target_os = "linux")]
    #[test]
    fn changes_land_while_a_share_is_rescanned() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let nas = root.join("nas");
        for n in ["local", "nas/a", "nas/slow"] {
            std::fs::create_dir_all(root.join(n)).unwrap();
        }
        std::fs::write(nas.join("a/old"), b"1").unwrap();
        let mut watcher =
            Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        mount_nas(&mut watcher, &nas);
        let fake = media_of(&root);
        with_media(&mut watcher, &fake, 5);
        let ix = live(&watcher.walk());
        let mut run = Run::new(watcher, Live(ix.0.clone()));
        run.refresh_shares();

        let slow = crate::net::Held::new(&nas.join("slow"));
        run.rescan_share(&nas);
        assert!(run.aside.is_some());

        std::fs::write(root.join("top"), b"1").unwrap();
        std::fs::create_dir(root.join("local/new")).unwrap();
        std::fs::write(root.join("local/new/f"), b"22").unwrap();
        std::fs::remove_file(nas.join("a/old")).unwrap();
        std::fs::write(nas.join("a/new"), b"333").unwrap();
        run.touched(&root.join("top"), false, true);
        run.touched(&root.join("local/new"), false, true);
        run.touched(&nas.join("a/old"), true, false);
        run.touched(&nas.join("a/new"), false, true);
        run.flush().unwrap();
        run.aside_tick().unwrap();
        assert!(run.aside.is_some(), "still walking");
        assert!(ix.find(&root.join("top")).is_some());
        assert!(ix.find(&root.join("local/new/f")).is_some());
        assert!(ix.find(&nas.join("a/old")).is_some(), "waits");
        assert!(!run.held.lists.is_empty());
        // A journal mark taken since would claim what waits: none is sent.
        let mark = run.w.start_mark.clone().unwrap();
        let taken = Instant::now();
        run.marks.dirty = Some(taken);
        run.marks.samples.push_back((taken, mark));
        std::thread::sleep(MARK_SETTLE);
        run.mark_tick().unwrap();
        assert_eq!(run.w.stats.marks.load(Relaxed), 0);

        drop(slow);
        run.settle().unwrap();
        assert!(ix.find(&nas.join("a/old")).is_none());
        assert_eq!(ix.find(&nas.join("a/new")).map(|f| f.size), Some(3));
        assert!(ix.find(&root.join("local/new/f")).is_some());
        assert!(run.lists.is_empty() && run.trees.is_empty());
        run.mark_tick().unwrap();
        assert_eq!(run.w.stats.marks.load(Relaxed), 1);
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);
    }

    /// The system's record of changes moves on for a deletion too, without naming it: one in
    /// a folder a long walk has read is found when the walk is done.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_wake_during_a_long_walk_is_answered_after_it() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        for n in ["a", "slow"] {
            std::fs::create_dir_all(root.join(n)).unwrap();
        }
        let old = root.join("a/old");
        std::fs::write(&old, b"1").unwrap();
        age(&root.join("a"), 100);
        let opt = WatchOptions {
            max_watches: Some(0),
            ..WatchOptions::default()
        };
        let watcher = Watcher::new(std::slice::from_ref(&root), &opt).unwrap();
        let ix = live(&watcher.walk());
        let mut run = Run::new(watcher, Live(ix.0.clone()));
        let flag = Arc::new(AtomicBool::new(false));
        run.woke = Some((flag.clone(), Arc::new(|| {})));

        let slow = crate::net::Held::new(&root.join("slow"));
        run.trees.insert(root.clone());
        run.flush().unwrap();
        // Long enough for the walk to have read `a`; were it not, the walk would find it.
        std::thread::sleep(Duration::from_millis(50));
        std::fs::remove_file(&old).unwrap();
        flag.store(true, Relaxed);
        run.polled_tick().unwrap();
        drop(slow);
        run.settle().unwrap();
        run.polled_tick().unwrap();
        // One tick's time may end before it has looked at every folder.
        while run.poll.cursor.is_some() {
            run.polled_tick().unwrap();
        }
        assert!(ix.find(&old).is_none());
    }

    /// Whole roots are walked one after the other, and what is asked for meanwhile is not
    /// forgotten. Stopping ends the walk under way.
    #[test]
    fn long_walks_take_turns_and_end_with_the_watcher() {
        let d = testkit::TempDir::new();
        let top = crate::path::normalise(d.path()).unwrap();
        let roots = [top.join("a"), top.join("b")];
        for r in &roots {
            std::fs::create_dir_all(r.join("sub")).unwrap();
        }
        let watcher = Watcher::new(&roots, &WatchOptions::default()).unwrap();
        let ix = live(&watcher.walk());
        for r in &roots {
            std::fs::write(r.join("sub/f"), b"1").unwrap();
        }
        let mut run = Run::new(watcher, Live(ix.0.clone()));
        let slow = crate::net::Held::new(&roots[0].join("sub"));
        run.rescan = true;
        run.flush().unwrap();
        assert_eq!(run.held.trees.iter().collect::<Vec<_>>(), [&roots[1]]);
        // A folder in the root walked now, and that root again: both wait.
        let sub = roots[0].join("sub");
        run.trees.insert(sub.clone());
        run.flush().unwrap();
        assert!(run.held.trees.contains(&sub));
        run.trees.insert(roots[0].clone());
        run.flush().unwrap();
        assert_eq!(
            run.held.trees.iter().collect::<Vec<_>>(),
            [&roots[0], &sub, &roots[1]]
        );
        drop(slow);
        run.settle().unwrap();
        for r in &roots {
            assert!(ix.find(&r.join("sub/f")).is_some());
        }
        assert_eq!(run.w.stats.tree_walks.load(Relaxed), 3);

        run.rescan = true;
        run.flush().unwrap();
        let cancel = run.aside.as_ref().unwrap().cancel.clone();
        drop(run);
        assert!(cancel.load(Relaxed));
        assert_eq!(
            Arc::strong_count(&ix.0),
            1,
            "nothing asks the index any more"
        );
    }
}
