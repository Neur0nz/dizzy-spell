//! Marks: up to where in the system's record of changes the index is known to be right.

use super::run::Run;
use crate::apply::{send_retry, Closed, Sink};
use index_core::Target;
use std::collections::VecDeque;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Journal positions taken while following changes, waiting until they are safe to save.
#[derive(Default)]
pub(super) struct Marks {
    /// Those that are not safe to send yet, oldest first. A folder's change waits a minute at
    /// most, so they are few (`mark_tick`).
    pub(super) samples: VecDeque<(Instant, Vec<u8>)>,
    last_sample: Option<Instant>,
    sent_at: Option<Instant>,
    /// When changes were first sent since the last mark that covers them.
    pub(super) dirty: Option<Instant>,
    /// The last mark sent: after a loss of events, what changed since it is read from the
    /// system's record instead of walking the roots whole.
    pub(super) last_sent: Option<Arc<[u8]>>,
}

/// The least time between two journal positions; how long after one was taken every event of a
/// change before it has surely arrived; and how old the saved mark may grow while nothing under
/// the roots changes (others' changes still move the journal on, and it wraps).
const MARK_SAMPLE: Duration = Duration::from_secs(5);

pub(super) const MARK_SETTLE: Duration = Duration::from_secs(2);

const MARK_REFRESH: Duration = Duration::from_secs(600);

impl Marks {
    /// Whether the last mark is old enough to send another though nothing changed.
    fn old(&self, now: Instant) -> bool {
        self.sent_at.is_none_or(|s| now - s >= MARK_REFRESH)
    }
}

impl<S: Sink + Send + Sync + 'static> Run<S> {
    /// Called when no event is left, so that every one received has been sent or waits: take a
    /// journal position now and then, and send the newest that is safe when it covers changes
    /// sent since the last mark, or the last mark is old. Safe is one taken at least
    /// `MARK_SETTLE` ago (every event of a change before it has arrived since), and as long
    /// before the first change that still waits (`waits_since`).
    pub(super) fn mark_tick(&mut self) -> Result<(), Closed> {
        let Some(j) = &self.w.journal else {
            return Ok(());
        };
        let now = Instant::now();
        let held = self.marks_held();
        let safe = self.waits_since().map_or(now, |t| t.min(now));
        let m = &mut self.marks;
        if m.last_sample.is_none_or(|t| now - t >= MARK_SAMPLE) {
            m.last_sample = Some(now);
            let taken = j.sample();
            if let Some((t, s)) = taken.filter(|_| m.dirty.is_some() || m.old(now)) {
                if held {
                    // Only the newest is of use once the walk is done, which can take an hour.
                    m.samples.clear();
                }
                // A source may give the same mark again (MediaStore's, until its next census):
                // keep it once, as of when it was taken.
                if m.samples.back().is_none_or(|(_, b)| *b != s) {
                    m.samples.push_back((t, s));
                }
            }
            *self.journals.lock().unwrap_or_else(|e| e.into_inner()) = j.fill();
        }
        if held {
            return Ok(());
        }
        let mut settled = None;
        while m
            .samples
            .front()
            .is_some_and(|(t, _)| *t + MARK_SETTLE <= safe)
        {
            settled = m.samples.pop_front();
        }
        let Some((t, mark)) = settled else {
            return Ok(());
        };
        let covers = m.dirty.is_some_and(|d| t >= d);
        if covers || m.old(now) {
            if covers {
                m.dirty = None;
            }
            self.send_mark(mark)?;
        }
        Ok(())
    }

    /// Whether no mark may be sent, whenever it was taken: changes wait for a long walk, and a
    /// mark would claim them.
    fn marks_held(&self) -> bool {
        self.aside.is_some() || !self.trees.is_empty() || !self.lists.is_empty()
    }

    /// Every change that came before this is in the index; one after it may still wait, for its
    /// folder's next listing or for a look at the polled folders. `None` when none waits.
    fn waits_since(&self) -> Option<Instant> {
        let listing = self.w.paces.lock().unwrap().waits_since();
        listing.into_iter().chain(self.poll.asked_since()).min()
    }

    /// When `mark_tick` next has something to do that cannot wait as long as the watcher may
    /// sleep: to take the position that covers what changed, and to send one once it is safe.
    pub(super) fn next_mark_look(&self, now: Instant) -> Option<Instant> {
        if self.w.journal.is_none() || self.marks_held() {
            return None;
        }
        let m = &self.marks;
        // Only the first one after a change: if that does not cover it (there was none, or
        // MediaStore gave one from before), another is taken as the watcher wakes anyway.
        let uncovered = m.dirty.is_some_and(|d| m.last_sample.is_none_or(|t| t < d));
        let take = uncovered.then(|| m.last_sample.map_or(now, |t| t + MARK_SAMPLE));
        // One that a waiting change holds up is looked at once that is listed.
        let waits = self.waits_since();
        let settled = m.samples.front().map(|(t, _)| *t + MARK_SETTLE);
        let settled = settled.filter(|&at| waits.is_none_or(|w| at <= w));
        take.into_iter().chain(settled).min()
    }

    pub(super) fn send_mark(&mut self, mark: Vec<u8>) -> Result<(), Closed> {
        // A root still waiting for the PC to be idle holds what the last save held, not what
        // the journal says now: leave it out, so that the next start walks it.
        let mark = match (&self.w.deferred, &self.w.journal) {
            (Some(d), Some(j)) => match j.without(&mark, &d.roots) {
                Some(m) => m,
                None => return Ok(()),
            },
            _ => mark,
        };
        let mark: Arc<[u8]> = mark.into();
        self.marks.last_sent = Some(mark.clone());
        send_retry(&self.sink, || {
            let m = mark.clone();
            Box::new(move |w: &mut dyn Target| {
                w.set_mark(&m);
            })
        })?;
        self.marks.sent_at = Some(Instant::now());
        self.w.stats.marks.fetch_add(1, Relaxed);
        Ok(())
    }

    /// After an overflow: list again what the system's record says changed since the last
    /// mark sent, and walk what it cannot answer for, instead of walking every root.
    pub(super) fn catch_up_since_mark(&mut self) {
        let (Some(j), Some(mark)) = (&self.w.journal, &self.marks.last_sent) else {
            self.rescan = true;
            return;
        };
        let plan = j.plan_fresh(Some(mark));
        self.w.stats.caught_up.fetch_add(1, Relaxed);
        let waiting = self.w.deferred.as_ref().map_or(&[][..], |d| &d.roots[..]);
        self.trees
            .extend(plan.walk.into_iter().filter(|r| !waiting.contains(r)));
        self.trees.extend(plan.trees);
        self.lists.extend(plan.lists);
    }
}

#[cfg(test)]
// Some tests are only for Linux.
#[cfg_attr(not(target_os = "linux"), allow(unused_imports))]
mod tests {
    use super::*;
    use crate::journal::tests::Fake;
    use crate::journal::{Journal, RootPos};
    use crate::watch::run::Run;
    use crate::watch::testing::*;
    use crate::watch::{WatchOptions, Watcher};
    use index_core::{BuildOptions, Snapshot, Writer, WriterOptions};
    use notify::event::Flag;
    use notify::{Event, EventKind};
    use std::path::Path;
    use std::sync::Mutex;

    /// A watcher of `root` with a journal that stands at 100 there.
    fn journaled(root: &Path) -> (Watcher, Arc<Fake>) {
        let fake = Arc::new(Fake::default());
        fake.pos.lock().unwrap().insert(root.to_path_buf(), at(100));
        let roots = [root.to_path_buf()];
        let mut watcher = Watcher::new(&roots, &WatchOptions::default()).unwrap();
        watcher.journal = Some(Box::new(Journal::new(fake.clone(), 5, &roots)));
        watcher.start_mark = None;
        (watcher, fake)
    }

    fn at(next: i64) -> RootPos {
        RootPos {
            volume: 1,
            root_id: 10,
            journal: 3,
            first: 0,
            next,
            size: 0,
        }
    }

    /// Marks are sent while events come all the time, here of a folder that is left out: no
    /// wait for an event runs out meanwhile.
    #[test]
    fn marks_are_sent_while_events_never_stop() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let (watcher, _) = journaled(&root);
        let more = watcher.wake.clone();
        let handle = watcher.attach(Collect(Arc::default()));
        let began = Instant::now();
        while handle.stats().marks.load(Relaxed) == 0 {
            assert!(began.elapsed() < Duration::from_secs(20), "no mark");
            let left_out = root.join("node_modules/x");
            let made = EventKind::Create(notify::event::CreateKind::File);
            let _ = more.send(Ok(Event::new(made).add_path(left_out)));
            std::thread::sleep(Duration::from_millis(50));
        }
        handle.stop();
    }

    /// The watcher wakes for a mark only while one is to be taken or sent, and a long walk does
    /// not leave a position behind for every few seconds that it took.
    #[test]
    fn positions_are_taken_for_changes_and_do_not_pile_up() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let (watcher, fake) = journaled(&root);
        let mut run = Run::new(watcher, Collect(Arc::default()));
        let now = Instant::now();
        run.send_mark(vec![1]).unwrap();
        run.mark_tick().unwrap();
        assert!(run.marks.last_sample.is_some(), "how fast it fills is read");
        assert!(run.marks.samples.is_empty());
        assert_eq!(run.next_mark_look(now), None, "nothing changed");

        run.marks.dirty = Some(Instant::now());
        let taken = run.marks.last_sample.unwrap();
        assert_eq!(run.next_mark_look(now), Some(taken + MARK_SAMPLE));
        run.trees.insert(root.clone());
        for i in 0..5 {
            fake.pos.lock().unwrap().insert(root.clone(), at(200 + i));
            run.marks.last_sample = None;
            run.mark_tick().unwrap();
            assert_eq!(run.marks.samples.len(), 1);
            assert_eq!(run.next_mark_look(now), None, "the walk's end wakes it");
        }
        run.trees.clear();
        let (taken, newest) = run.marks.samples[0].clone();
        assert_eq!(run.next_mark_look(now), Some(taken + MARK_SETTLE));
        std::thread::sleep(MARK_SETTLE);
        run.mark_tick().unwrap();
        assert_eq!(run.marks.last_sent.as_deref(), Some(&newest[..]));
        assert_eq!(run.next_mark_look(now), None);
    }

    /// After an overflow (the queue filled while the system froze the app) the watcher reads
    /// what changed since its last mark from MediaStore, instead of walking every root.
    #[cfg(unix)]
    #[test]
    fn an_overflow_catches_up_from_the_last_mark() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::create_dir_all(root.join("quiet")).unwrap();
        std::fs::write(root.join("a/b/old"), b"1").unwrap();
        let fake = media_of(&root);
        let mut watcher =
            Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        with_media(&mut watcher, &fake, 5);
        let walked = watcher.walk();
        let first = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
        let mut w = Writer::new(&first, WriterOptions::default());
        let items = Arc::new(Mutex::new(Vec::new()));
        let mut run = Run::new(watcher, Collect(items.clone()));
        let m = run.w.start_mark.take().unwrap();
        run.send_mark(m).unwrap();

        std::fs::remove_file(root.join("a/b/old")).unwrap();
        fake.delete(&root.join("a/b/old"));
        std::fs::create_dir_all(root.join("a/c/d")).unwrap();
        std::fs::write(root.join("a/c/d/new"), b"22").unwrap();
        for p in ["a/c", "a/c/d"] {
            fake.put(&root.join(p), true);
        }
        fake.put(&root.join("a/c/d/new"), false);
        std::fs::write(root.join("quiet/unseen"), b"1").unwrap();

        // The queued events are never read: only the loss signal drives this.
        run.note(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
        run.flush().unwrap();
        run.settle().unwrap();
        apply(&items, &mut w);
        assert!(find(&w, &root.join("a/b/old")).is_none());
        assert_eq!(find(&w, &root.join("a/c/d/new")).map(|f| f.size), Some(2));
        assert!(
            find(&w, &root.join("quiet/unseen")).is_none(),
            "the root was not walked"
        );
        assert_eq!(run.w.stats.rescans.load(Relaxed), 1);
        assert_eq!(run.w.stats.caught_up.load(Relaxed), 1);

        // Without a mark sent yet, a loss walks the roots, as before.
        let mut watcher =
            Watcher::new(std::slice::from_ref(&root), &WatchOptions::default()).unwrap();
        with_media(&mut watcher, &fake, 5);
        let mut run = Run::new(watcher, Collect(items.clone()));
        run.note(Ok(Event::new(EventKind::Other).set_flag(Flag::Rescan)));
        run.flush().unwrap();
        run.settle().unwrap();
        apply(&items, &mut w);
        assert_eq!(
            find(&w, &root.join("quiet/unseen")).map(|f| f.size),
            Some(1)
        );
        assert_eq!(run.w.stats.caught_up.load(Relaxed), 0);
    }
}
