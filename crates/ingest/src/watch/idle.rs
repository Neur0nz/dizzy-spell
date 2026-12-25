//! Roots on a hard drive, whose first walk waits until the PC is idle.

use super::run::Run;
use super::Watcher;
use crate::apply::{Closed, Sink};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Roots whose walk waits until the PC is idle.
pub(super) struct Deferred {
    pub(super) roots: Vec<PathBuf>,
    /// Cleared, the roots are walked at the next check.
    enabled: Arc<AtomicBool>,
    after: Duration,
    idle: crate::polite::Idle,
    last_check: Option<Instant>,
    /// When the roots were set aside.
    since: Instant,
}

/// The longest roots wait for an idle PC. Until walked, a root's part of the index stays as
/// saved, and on Linux nothing in it is watched; a PC never idle that long gets the walk
/// anyway, still at low priority.
const MAX_IDLE_WAIT: Duration = Duration::from_secs(3600);

/// How often the watcher thread asks whether the PC is idle, while roots wait for it.
pub(super) const IDLE_CHECK: Duration = Duration::from_secs(5);

impl Watcher {
    /// Set aside the roots on hard drives: `walk` leaves them out, and once attached, the
    /// watcher walks them when the PC has been idle for `after` (see `polite::Idle`), or at
    /// once if `enabled` is cleared. Their part of the index stays as it was until then: for
    /// catching up after a restart, which would otherwise read every folder of the disk while
    /// the person works. Roots on a network, or with one mounted below, are not set aside;
    /// their disk is elsewhere. Returns the roots set aside.
    pub fn walk_when_idle(&mut self, enabled: Arc<AtomicBool>, after: Duration) -> Vec<PathBuf> {
        if !enabled.load(Relaxed) {
            return Vec::new();
        }
        let roots: Vec<PathBuf> = self
            .roots
            .iter()
            .filter(|r| !self.rules.net.any_under(r))
            .filter(|r| crate::polite::spinning(r) == Some(true))
            .cloned()
            .collect();
        if roots.is_empty() {
            return roots;
        }
        self.stats
            .waiting_for_idle
            .store(roots.len() as u64, Relaxed);
        self.stats.set_waiting(&roots);
        self.deferred = Some(Deferred {
            idle: crate::polite::Idle::new(&roots),
            roots: roots.clone(),
            enabled,
            after,
            last_check: None,
            since: Instant::now(),
        });
        roots
    }

    /// Roots still waiting for the PC to be idle at or below `done`, which were walked (or
    /// caught up from the journal) already, wait no more.
    pub(super) fn undefer(&mut self, done: &[PathBuf]) {
        self.keep_deferred(|r| !done.iter().any(|t| r.starts_with(t)));
    }

    /// Only the roots that `keep` holds for still wait for the PC to be idle.
    pub(super) fn keep_deferred(&mut self, keep: impl Fn(&PathBuf) -> bool) {
        if let Some(d) = &mut self.deferred {
            let before = d.roots.len();
            d.roots.retain(keep);
            let gone = (before - d.roots.len()) as u64;
            self.stats.waiting_for_idle.fetch_sub(gone, Relaxed);
            self.stats.set_waiting(&d.roots);
            if d.roots.is_empty() {
                self.deferred = None;
            }
        }
    }
}

impl<S: Sink + Send + Sync + 'static> Run<S> {
    /// Walk the roots set aside by `walk_when_idle` once the PC is idle, or once waiting is
    /// turned off. Checks every `IDLE_CHECK`.
    pub(super) fn idle_tick(&mut self) -> Result<(), Closed> {
        let Some(d) = &mut self.w.deferred else {
            return Ok(());
        };
        let now = Instant::now();
        if d.last_check
            .is_some_and(|t| now.duration_since(t) < IDLE_CHECK)
        {
            return Ok(());
        }
        d.last_check = Some(now);
        let waited = d.since.elapsed() >= MAX_IDLE_WAIT;
        if d.enabled.load(Relaxed) && !waited && d.idle.idle_for() < d.after {
            return Ok(());
        }
        let roots = d.roots.clone();
        for r in &roots {
            // The walk finds what still fails beneath it.
            self.w.rules.learnt.failures.forget_under(r);
        }
        self.w.undefer(&roots);
        self.trees.extend(roots);
        self.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apply::send_walk;
    use crate::journal::Journal;
    use crate::walk::WalkOptions;
    use crate::watch::run::Run;
    use crate::watch::testing::*;
    use crate::watch::{WatchOptions, Watcher};
    use index_core::{BuildOptions, Snapshot, Writer, WriterOptions};
    use notify::event::Flag;
    use notify::{Event, EventKind};
    use std::sync::Mutex;

    /// Roots set aside until the PC is idle: one the journal answers for waits no more; one
    /// it cannot is neither walked now nor named in a mark, so the next start walks it.
    #[test]
    fn roots_waiting_for_idle_and_the_journal() {
        use crate::journal::tests::Fake;
        use crate::journal::{Mark, RootPos};
        let d = testkit::TempDir::new();
        let base = crate::path::normalise(d.path()).unwrap();
        let (a, b) = (base.join("a"), base.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let fake = Arc::new(Fake::default());
        let pos = |root_id, next| RootPos {
            volume: 1,
            root_id,
            journal: 3,
            first: 0,
            next,
            size: 0,
        };
        fake.pos.lock().unwrap().insert(a.clone(), pos(10, 100));
        fake.pos.lock().unwrap().insert(b.clone(), pos(11, 100));
        let roots = vec![a.clone(), b.clone()];
        let mut watcher = Watcher::new(&roots, &WatchOptions::default()).unwrap();
        watcher.journal = Some(Box::new(Journal::new(fake.clone(), 5, &roots)));
        watcher.start_mark = watcher.journal.as_ref().unwrap().sample().map(|(_, m)| m);
        watcher.deferred = Some(Deferred {
            roots: roots.clone(),
            enabled: Arc::new(AtomicBool::new(true)),
            after: Duration::from_secs(3600),
            idle: crate::polite::Idle::fake(Arc::new(AtomicBool::new(false))),
            last_check: None,
            since: Instant::now(),
        });
        watcher.stats.waiting_for_idle.store(2, Relaxed);
        // Saved with a mark for `a` only.
        let saved = Mark {
            settings: 5,
            roots: vec![(a.clone(), pos(10, 50))],
        }
        .encode();
        let c = watcher.catch_up(Some(&saved));
        assert_eq!(c.answered_roots, vec![a.clone()]);
        assert_eq!(c.walked_roots, Vec::<PathBuf>::new(), "b waits to be idle");
        assert_eq!(watcher.deferred.as_ref().unwrap().roots, vec![b.clone()]);
        assert_eq!(watcher.stats.waiting_for_idle.load(Relaxed), 1);
        assert_eq!(watcher.stats.waiting_roots(), vec![b.clone()]);

        let items = Arc::new(Mutex::new(Vec::new()));
        let mut run = Run::new(watcher, Collect(items.clone()));
        let start = run.w.start_mark.take().unwrap();
        run.send_mark(start).unwrap();
        let first = Snapshot::new(Arc::new(
            crate::walk::walk(&roots, &WalkOptions::default())
                .unwrap()
                .build(&BuildOptions::default())
                .unwrap(),
        ));
        let mut w = Writer::new(&first, WriterOptions::default());
        apply(&items, &mut w);
        let s = w.publish().unwrap();
        let sent = Mark::decode(s.mark().unwrap()).unwrap();
        let named: Vec<&PathBuf> = sent.roots.iter().map(|(r, _)| r).collect();
        assert_eq!(named, vec![&a], "the root still waiting is left out");
    }

    /// A root on a hard drive set aside at a restart is not walked until the PC is idle; the
    /// others are walked at once.
    #[test]
    fn a_root_on_a_hard_drive_waits_until_the_pc_is_idle() {
        let d = testkit::TempDir::new();
        let base = crate::path::normalise(d.path()).unwrap();
        let (ssd, hdd) = (base.join("ssd"), base.join("hdd"));
        std::fs::create_dir_all(ssd.join("a")).unwrap();
        std::fs::create_dir_all(hdd.join("b")).unwrap();
        std::fs::write(ssd.join("a/fast"), b"1").unwrap();
        std::fs::write(hdd.join("b/slow"), b"22").unwrap();
        crate::polite::pretend_spinning(&hdd);
        let roots = vec![ssd.clone(), hdd.clone()];

        // Waiting turned off: nothing is set aside.
        let mut watcher = Watcher::new(&roots, &WatchOptions::default()).unwrap();
        let off = Arc::new(AtomicBool::new(false));
        assert!(watcher
            .walk_when_idle(off, Duration::from_secs(60))
            .is_empty());
        assert_eq!(watcher.walk().roots().len(), 2);

        let mut watcher = Watcher::new(&roots, &WatchOptions::default()).unwrap();
        let on = Arc::new(AtomicBool::new(true));
        let set_aside = watcher.walk_when_idle(on.clone(), Duration::from_secs(60));
        assert_eq!(set_aside, vec![hdd.clone()]);
        let idle = Arc::new(AtomicBool::new(false));
        watcher.deferred.as_mut().unwrap().idle = crate::polite::Idle::fake(idle.clone());
        let walked = watcher.walk();
        assert_eq!(walked.roots(), std::slice::from_ref(&ssd));
        // The first index: the hard drive's part is what a saved index would hold; here, its
        // chain only.
        let first = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
        let mut w = Writer::new(&first, WriterOptions::default());
        assert!(find(&w, &ssd.join("a/fast")).is_some());
        assert!(find(&w, &hdd.join("b/slow")).is_none());
        assert_eq!(watcher.stats.waiting_for_idle.load(Relaxed), 1);

        let items = Arc::new(Mutex::new(Vec::new()));
        let mut run = Run::new(watcher, Collect(items.clone()));
        // Busy: nothing is walked, and a loss signal's rescan leaves the waiting root alone.
        run.idle_tick().unwrap();
        run.settle().unwrap();
        run.note(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
        run.flush().unwrap();
        run.settle().unwrap();
        apply(&items, &mut w);
        assert!(find(&w, &hdd.join("b/slow")).is_none());
        assert_eq!(run.w.stats.tree_walks.load(Relaxed), 1);

        // Idle, but checked again too soon: still waiting.
        idle.store(true, Relaxed);
        run.idle_tick().unwrap();
        run.settle().unwrap();
        assert!(run.w.deferred.is_some());

        run.w.deferred.as_mut().unwrap().last_check = None;
        run.idle_tick().unwrap();
        run.settle().unwrap();
        apply(&items, &mut w);
        assert_eq!(find(&w, &hdd.join("b/slow")).map(|f| f.size), Some(2));
        assert!(run.w.deferred.is_none());
        assert_eq!(run.w.stats.waiting_for_idle.load(Relaxed), 0);
        assert_eq!(run.w.stats.tree_walks.load(Relaxed), 2);
    }

    /// Stopping the watcher cuts a walk short and sends nothing of it; a root walked for
    /// another reason is taken off the waiting list.
    #[test]
    fn stop_cuts_a_walk_short_and_a_walked_root_waits_no_more() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        for i in 0..50 {
            std::fs::create_dir_all(root.join(format!("d{i}/e"))).unwrap();
        }
        crate::polite::pretend_spinning(&root);
        let mut watcher =
            Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        let on = Arc::new(AtomicBool::new(true));
        assert_eq!(watcher.walk_when_idle(on, Duration::from_secs(60)).len(), 1);
        watcher.deferred.as_mut().unwrap().idle =
            crate::polite::Idle::fake(Arc::new(AtomicBool::new(false)));
        let stop = Arc::new(AtomicBool::new(false));
        watcher.opt.walk.cancel = Some(stop.clone());
        let items = Arc::new(Mutex::new(Vec::new()));
        let mut run = Run::new(watcher, Collect(items.clone()));
        run.stop = stop.clone();
        stop.store(true, Relaxed);
        assert!(run.walk_trees(&[root]).is_err());
        assert!(
            items.lock().unwrap().is_empty(),
            "nothing of a cut walk is sent"
        );
        assert!(run.w.deferred.is_none());
        assert_eq!(run.w.stats.waiting_for_idle.load(Relaxed), 0);
    }

    /// Turning waiting off walks the roots set aside at the next check, idle or not.
    #[test]
    fn turning_waiting_off_walks_the_roots_set_aside() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        std::fs::write(root.join("f"), b"1").unwrap();
        crate::polite::pretend_spinning(&root);
        let mut watcher =
            Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        let on = Arc::new(AtomicBool::new(true));
        assert_eq!(
            watcher
                .walk_when_idle(on.clone(), Duration::from_secs(60))
                .len(),
            1
        );
        watcher.deferred.as_mut().unwrap().idle =
            crate::polite::Idle::fake(Arc::new(AtomicBool::new(false)));
        // As at a restart: the saved index holds the root, and sending the walk, which left
        // the root out, keeps it.
        std::fs::write(root.join("g"), b"22").unwrap();
        let saved = Watcher::new(std::slice::from_ref(&root), &WatchOptions::default())
            .unwrap()
            .walk();
        let first = Snapshot::new(Arc::new(saved.build(&BuildOptions::default()).unwrap()));
        let mut w = Writer::new(&first, WriterOptions::default());
        std::fs::remove_file(root.join("g")).unwrap();
        let walked = watcher.walk();
        assert_eq!(walked.entries(), 0);
        let items = Arc::new(Mutex::new(Vec::new()));
        send_walk(&Collect(items.clone()), &Arc::new(walked)).unwrap();
        apply(&items, &mut w);
        assert_eq!(find(&w, &root.join("f")).map(|f| f.size), Some(1));
        assert!(find(&w, &root.join("g")).is_some(), "not walked yet");
        let mut run = Run::new(watcher, Collect(items.clone()));
        run.idle_tick().unwrap();
        run.settle().unwrap();
        assert!(run.w.deferred.is_some());
        on.store(false, Relaxed);
        run.w.deferred.as_mut().unwrap().last_check = None;
        run.idle_tick().unwrap();
        run.settle().unwrap();
        apply(&items, &mut w);
        assert_eq!(find(&w, &root.join("f")).map(|f| f.size), Some(1));
        assert!(find(&w, &root.join("g")).is_none(), "walked now");
    }
}
