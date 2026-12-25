//! The writer thread: a loop around the writer, with a bounded queue in front.
//!
//! The loop does not wait when idle: an item that arrives while the writer is idle is applied
//! and published at once. While the writer is busy items queue, and when it comes back it
//! drains what is there, up to a cap, and publishes once. After a publish it keeps applying but
//! does not publish again for a short interval, because every publish makes the interface run
//! its query again. A producer that finds the queue full is told so at once. Publish points fall
//! between items, never inside one, so a listing applied as one item is seen whole. An item
//! that panics costs the changes applied since the last publish, not the thread.

use crate::base::Base;
use crate::cell::Publisher;
use crate::snapshot::Snapshot;
use crate::store::{Saving, Store};
use crate::writer::{Change, Writer};
use queue::{sync_channel, Receiver, SyncSender};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc::{RecvTimeoutError, TryRecvError, TrySendError};
use std::sync::{Arc, Mutex, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// One item of the queue: a function that applies changes to the writer. Ingest supplies one
/// per observation; tests and the benchmark send closures.
pub type Item = Box<dyn FnOnce(&mut Writer) + Send>;

/// The loop's timing and sizes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ThreadOptions {
    /// The least time between two publishes.
    pub interval: Duration,
    /// The most items applied in one batch.
    pub cap: usize,
    /// The queue's capacity: the flood limit.
    pub capacity: usize,
    /// The longest a part of a merge waits for readers to let go of what the part before
    /// replaced. A window searches again within a second or so of a change, and then reads the
    /// new index; a search inside files keeps the index it began with for as long as it takes.
    pub merge_wait: Duration,
}

impl Default for ThreadOptions {
    fn default() -> ThreadOptions {
        ThreadOptions {
            interval: Duration::from_millis(50),
            cap: 65_536,
            capacity: 65_536,
            merge_wait: Duration::from_secs(2),
        }
    }
}

/// While a merge waits for readers (`Replaced`), how often it looks whether they are done.
const LOOK_AGAIN: Duration = Duration::from_millis(20);

/// A merge does not wait for readers while the changes since it began come to this many times
/// what makes a merge due: a flood must be merged as it comes.
const FLOOD: usize = 10;

/// Why an item was not queued.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendError {
    /// The queue is full: a flood. The item was not taken.
    Full,
    /// The writer thread has ended.
    Closed,
}

/// What the writer thread reports.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Status {
    /// How many times an item panicked and the writer started again.
    pub restarts: u64,
    /// The version the writer last started again from. Every item sent before that restart and
    /// not covered by a published version after `restarted_from` was lost. Nothing sends them
    /// again while running; the writer refuses marks from then on (`Writer::restart`), so the
    /// next start catches up from before them.
    pub restarted_from: u64,
    /// What has been saved to disk, for a writer started with `spawn_saved`.
    pub saving: Option<Saving>,
    /// Why the last dictionary rewrite failed, if it did. The index is whole without it, only
    /// slower to search: its new names stay beside the dictionary, and merges go on.
    pub rewrite_error: Option<String>,
}

/// The producers' end of the queue.
#[derive(Clone)]
pub struct Feed {
    tx: SyncSender<Item>,
    status: Arc<Mutex<Status>>,
}

impl Feed {
    /// What the writer thread has reported so far.
    pub fn status(&self) -> Status {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Queue an item without waiting.
    pub fn send(&self, item: Item) -> Result<(), SendError> {
        self.tx.try_send(item).map_err(|e| match e {
            TrySendError::Full(_) => SendError::Full,
            TrySendError::Disconnected(_) => SendError::Closed,
        })
    }
}

/// Start the writer thread. It ends when every `Feed` is dropped, after applying and
/// publishing what is queued, and hands the writer back.
pub fn spawn(
    writer: Writer,
    publisher: Publisher<Snapshot>,
    opt: ThreadOptions,
) -> (Feed, JoinHandle<Writer>) {
    let (feed, rx, status) = queue(None, opt);
    let handle = start(move || run(writer, publisher, None, rx, status, opt).0);
    (feed, handle)
}

/// Start the writer thread with a store: every batch is saved, in the log or as a checkpoint,
/// before its snapshot is published, and the log is synced when the thread is idle. It ends as
/// `spawn`'s does, and then saves a checkpoint and hands back the writer and the store.
pub fn spawn_saved(
    mut writer: Writer,
    publisher: Publisher<Snapshot>,
    store: Store,
    opt: ThreadOptions,
) -> (Feed, JoinHandle<(Writer, Store)>) {
    writer.keep_journal(true);
    let (feed, rx, status) = queue(Some(&store), opt);
    let handle = start(move || {
        let (w, store) = run(writer, publisher, Some(store), rx, status, opt);
        (w, store.expect("started with a store"))
    });
    (feed, handle)
}

fn start<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> JoinHandle<T> {
    let thread = std::thread::Builder::new().name("dizzy-writer".into());
    thread.spawn(f).expect("the writer thread starts")
}

type Queue = (Feed, Receiver<Item>, Arc<Mutex<Status>>);

fn queue(store: Option<&Store>, opt: ThreadOptions) -> Queue {
    assert!(
        opt.cap > 0 && opt.capacity > 0,
        "the cap and capacity are positive"
    );
    let (tx, rx) = sync_channel::<Item>(opt.capacity);
    let status = Arc::new(Mutex::new(Status {
        saving: store.as_ref().map(|s| s.saving().clone()),
        ..Status::default()
    }));
    (
        Feed {
            tx,
            status: status.clone(),
        },
        rx,
        status,
    )
}

fn report(status: &Mutex<Status>, f: impl FnOnce(&mut Status)) {
    f(&mut status.lock().unwrap_or_else(|e| e.into_inner()));
}

/// Apply one item. An item that panics leaves the writer in an unknown state, so the writer
/// starts again from the last snapshot published: the changes applied since are lost with it.
fn apply(w: &mut Writer, item: Item, status: &Mutex<Status>) {
    if catch_unwind(AssertUnwindSafe(|| item(w))).is_err() {
        restart(w, status);
    }
}

fn restart(w: &mut Writer, status: &Mutex<Status>) {
    *w = w.restart();
    let from = w.last().version();
    report(status, |s| {
        s.restarts += 1;
        s.restarted_from = from;
    });
}

/// After a save: the snapshot to publish, `s` or the same state with the segments the store
/// just saved moved to disk (`Store::rehome`), which the writer then goes on from.
fn rehome(st: &mut Store, w: &mut Writer, s: Arc<Snapshot>) -> Arc<Snapshot> {
    let Some(base) = st.rehome(&s) else {
        return s;
    };
    let refused = base.clone();
    match w.swap_base(base) {
        Some(next) => {
            st.held(&next);
            next
        }
        None => {
            st.rehome_refused(&refused, &s);
            s
        }
    }
}

/// What made the snapshot being saved from the one before it.
enum Made {
    /// These changes.
    By(Vec<Change>),
    /// A part of a merge, with more to come.
    ByPart,
    /// The last part of a merge, or a dictionary rewrite.
    ByMerge,
}

/// Save `s`, made as `made` says.
fn save(st: &mut Store, s: &Arc<Snapshot>, made: Made, status: &Mutex<Status>) {
    match made {
        Made::By(changes) => st.save(s, &changes),
        Made::ByPart => st.save_part(s),
        // Never logged: its base differs, so the store saves a checkpoint.
        Made::ByMerge => st.save(s, &[]),
    }
    let saving = st.saving().clone();
    report(status, |x| x.saving = Some(saving));
}

/// `save`, and then publish it.
fn save_and_publish(
    w: &mut Writer,
    store: Option<&mut Store>,
    publisher: &mut Publisher<Snapshot>,
    mut s: Arc<Snapshot>,
    made: Made,
    status: &Mutex<Status>,
) {
    if let Some(st) = store {
        save(st, &s, made, status);
        s = rehome(st, w, s);
    }
    let version = s.version;
    publisher.publish(s, version);
}

/// Sync the log, and tell of it.
fn sync(st: &mut Store, status: &Mutex<Status>) {
    st.sync();
    let saving = st.saving().clone();
    report(status, |x| x.saving = Some(saving));
}

/// What is due once the changes are out: a dictionary rewrite, which merges the segments too, or
/// the next part of a merge of the segments alone.
fn merge_due(w: &mut Writer, status: &Mutex<Status>) -> Option<Arc<Snapshot>> {
    if w.rewrite_due() {
        let done = w.rewrite_dictionary();
        let error = done.as_ref().err().map(ToString::to_string);
        report(status, |x| x.rewrite_error = error);
        if let Ok(s) = done {
            return Some(s);
        }
    }
    if w.merging() || w.merge_due() {
        return w.merge_part();
    }
    None
}

/// The base a part of a merge replaced, and when. While a reader holds it, the segments it
/// alone has are held beside the new ones, and the next part would add its own: so that part
/// waits for them to go, for a while, with changes applied and published meanwhile.
struct Replaced {
    base: Weak<Base>,
    since: Instant,
}

/// Whether the merge under way waits for readers of what its last part `replaced`.
fn waits(w: &Writer, replaced: &Option<Replaced>, wait: Duration) -> bool {
    let held = |r: &Replaced| r.base.strong_count() > 0 && r.since.elapsed() < wait;
    w.merging() && !w.is_flooded(FLOOD) && replaced.as_ref().is_some_and(held)
}

/// The next step of a merge or a dictionary rewrite, when one is due or under way: right after
/// a publish, when the delta has grown past their limits, or once the last step's readers are
/// done. Queries keep reading the last snapshot meanwhile; the merged one is published as the
/// next version, with the same entries. A merge that writes many segments does so a few at a
/// time, a version each, and what was queued meanwhile goes in between. Returns when the
/// version was published, if there was one.
fn merge(
    w: &mut Writer,
    store: Option<&mut Store>,
    publisher: &mut Publisher<Snapshot>,
    replaced: &mut Option<Replaced>,
    status: &Mutex<Status>,
    wait: Duration,
) -> Option<Instant> {
    if waits(w, replaced, wait) {
        return None;
    }
    let merging = w.merging();
    let base = Arc::downgrade(&w.last().base);
    match catch_unwind(AssertUnwindSafe(|| merge_due(w, status))) {
        Ok(Some(s)) => {
            let made = match w.merging() {
                true => Made::ByPart,
                false => Made::ByMerge,
            };
            save_and_publish(w, store, publisher, s, made, status);
        }
        Ok(None) => {
            // Changes since the last part took away what the merge had left to write: it ends
            // here, and what its parts wrote is saved now.
            if let Some(st) = store.filter(|_| merging) {
                save(st, &w.last().clone(), Made::ByMerge, status);
            }
            return None;
        }
        Err(_) => {
            restart(w, status);
            return None;
        }
    }
    let now = Instant::now();
    *replaced = Some(Replaced { base, since: now });
    Some(now)
}

/// Apply `first` and what is queued behind it, as one batch: until the queue is empty and the
/// interval since the `last` publish has passed. Returns whether the queue has closed.
fn apply_batch(
    w: &mut Writer,
    first: Item,
    rx: &Receiver<Item>,
    last: Option<Instant>,
    status: &Mutex<Status>,
    opt: &ThreadOptions,
) -> bool {
    let began = Instant::now();
    apply(w, first, status);
    let mut applied = 1usize;
    loop {
        // Drain what is queued, up to the cap and for at most one interval, so that a
        // steady stream of items cannot hold a publish back.
        while applied < opt.cap && (!applied.is_multiple_of(64) || began.elapsed() < opt.interval) {
            match rx.try_recv() {
                Ok(item) => {
                    apply(w, item, status);
                    applied += 1;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return true,
            }
        }
        let since = last.map_or(opt.interval, |t| t.elapsed());
        if since >= opt.interval {
            return false;
        }
        let wait = opt.interval - since;
        if applied >= opt.cap {
            // A full batch, but too soon after the last publish: the interval holds.
            std::thread::sleep(wait);
            return false;
        }
        // Too soon after the last publish: keep applying until the interval has passed.
        match rx.recv_timeout(wait) {
            Ok(item) => {
                apply(w, item, status);
                applied += 1;
            }
            Err(RecvTimeoutError::Timeout) => return false,
            Err(RecvTimeoutError::Disconnected) => return true,
        }
    }
}

fn run(
    mut w: Writer,
    mut publisher: Publisher<Snapshot>,
    mut store: Option<Store>,
    rx: Receiver<Item>,
    status: Arc<Mutex<Status>>,
    opt: ThreadOptions,
) -> (Writer, Option<Store>) {
    // The time of the last publish; none at the start, so the first batch is not held.
    let mut last: Option<Instant> = None;
    let mut replaced: Option<Replaced> = None;
    let status = &*status;
    loop {
        // Idle: let go of the snapshots replaced, which a reader may have been taking when the
        // next was published, and wait for an item: only until the merge under way may go on,
        // when one is, or else syncing the log first if it waits on that.
        publisher.release();
        let unsynced = store.as_mut().filter(|s| s.unsynced());
        let first = if w.merging() {
            let held = waits(&w, &replaced, opt.merge_wait);
            match rx.recv_timeout(if held { LOOK_AGAIN } else { Duration::ZERO }) {
                Ok(item) => Some(item),
                Err(RecvTimeoutError::Timeout) => {
                    let idle = last.map_or(Duration::MAX, |t| t.elapsed());
                    if let Some(st) = unsynced.filter(|s| held && idle >= s.sync_interval()) {
                        sync(st, status);
                    }
                    None
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else if let Some(st) = unsynced {
            match rx.recv_timeout(st.sync_interval()) {
                Ok(item) => Some(item),
                Err(RecvTimeoutError::Timeout) => {
                    sync(st, status);
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match rx.recv() {
                Ok(item) => Some(item),
                Err(_) => break,
            }
        };
        let mut closed = false;
        if let Some(first) = first {
            closed = apply_batch(&mut w, first, &rx, last, status, &opt);
            match catch_unwind(AssertUnwindSafe(|| w.publish())) {
                Ok(Some(s)) => {
                    let made = Made::By(w.take_journal());
                    save_and_publish(&mut w, store.as_mut(), &mut publisher, s, made, status);
                    last = Some(Instant::now());
                }
                Ok(None) => {}
                Err(_) => restart(&mut w, status),
            }
        }
        let merged = merge(
            &mut w,
            store.as_mut(),
            &mut publisher,
            &mut replaced,
            status,
            opt.merge_wait,
        );
        last = merged.or(last);
        if closed {
            break;
        }
    }
    if let Some(st) = store.as_mut() {
        let s = w.last().clone();
        if let Err(e) = st.finish(&s) {
            report(status, |x| {
                if let Some(saving) = &mut x.saving {
                    saving.error = Some(e.to_string());
                }
            });
        }
    }
    (w, store)
}

#[cfg(all(test, not(shuttle)))]
mod tests {
    use super::*;
    use crate::base::{Base, BuildOptions, EntryInput, NO_PARENT, ROOT};
    use crate::cell::{Cell, CellKind};
    use crate::writer::WriterOptions;

    /// A writer of an empty index that merges after every batch, and rewrites the dictionary
    /// at the first new name.
    fn eager() -> (Writer, Publisher<Snapshot>, Arc<Cell<Snapshot>>) {
        let base = Base::build(&[], &BuildOptions::default()).unwrap();
        let first = Snapshot::new(Arc::new(base));
        let opt = WriterOptions {
            merge_rows: 1,
            rewrite_names: 1,
            ..WriterOptions::default()
        };
        let w = Writer::new(&first, opt);
        let (publisher, cell) = Cell::new(w.last().clone(), 0, 2, CellKind::LockFree);
        (w, publisher, cell)
    }

    fn put(i: usize) -> Item {
        Box::new(move |w| {
            w.put_file(ROOT, format!("f{i}").as_bytes(), 1, 1).unwrap();
        })
    }

    /// Wait until the file `i` is published.
    fn seen(cell: &Arc<Cell<Snapshot>>, i: usize) {
        let reader = Cell::reader(cell).unwrap();
        let began = Instant::now();
        while reader
            .pin()
            .lookup(ROOT, format!("f{i}").as_bytes())
            .is_none()
        {
            assert!(began.elapsed() < Duration::from_secs(30));
            std::thread::yield_now();
        }
    }

    #[test]
    fn a_failed_rewrite_is_told_and_tried_again_later_and_merges_go_on() {
        let (mut w, publisher, cell) = eager();
        w.fail_rewrites = true;
        let opt = ThreadOptions {
            interval: Duration::ZERO,
            ..ThreadOptions::default()
        };
        let (feed, handle) = spawn(w, publisher, opt);
        for i in 0..5 {
            feed.send(put(i)).unwrap();
            seen(&cell, i);
        }
        let status = feed.status();
        drop(feed);
        let w = handle.join().unwrap();
        assert!(status.rewrite_error.is_some());
        assert_eq!(status.restarts, 0);
        // One name a batch: tried at 1, 2 and 4 of them.
        assert_eq!(w.rewrites_tried, 3);
        assert_eq!(w.merges(), 5);
        assert_eq!(w.last().rows(), 5);
    }

    /// A merge's snapshot makes the window run its query again too: the next batch waits for
    /// the interval after it.
    #[test]
    fn a_batch_after_a_merge_waits_for_the_interval() {
        let (w, publisher, cell) = eager();
        let times = Arc::new(Mutex::new(Vec::new()));
        let log = times.clone();
        cell.on_publish(Arc::new(move || log.lock().unwrap().push(Instant::now())));
        let opt = ThreadOptions::default();
        let (feed, handle) = spawn(w, publisher, opt);
        for i in 0..3 {
            feed.send(put(i)).unwrap();
            seen(&cell, i);
        }
        drop(feed);
        handle.join().unwrap();
        // Each batch publishes its changes and then its merge.
        let times = times.lock().unwrap();
        assert_eq!(times.len(), 6);
        for k in [2, 4] {
            let gap = times[k] - times[k - 1];
            assert!(gap >= opt.interval, "{gap:?}");
        }
    }

    /// The folders of `in_parts`, each a segment of its own.
    const FOLDERS: usize = 6;

    /// A writer thread whose merges write one segment a part, over an index of a segment for
    /// each folder, and the queue, cell and handle to it.
    fn in_parts(wait: Duration) -> (Feed, JoinHandle<Writer>, Arc<Cell<Snapshot>>) {
        let names: Vec<String> = (0..FOLDERS).map(|i| format!("d{i}")).collect();
        let folder = |i: usize| EntryInput {
            parent: NO_PARENT,
            name: names[i].as_bytes(),
            is_dir: true,
            size: 0,
            modified: 0,
        };
        let file = |parent: usize, name: &'static [u8]| EntryInput {
            parent: parent as u32,
            name,
            is_dir: false,
            ..folder(parent)
        };
        let mut entries: Vec<EntryInput<'_>> = (0..FOLDERS).map(folder).collect();
        for i in 0..FOLDERS {
            entries.extend([file(i, b"a"), file(i, b"b"), file(i, b"c")]);
        }
        let cut = BuildOptions {
            segment_rows: 3,
            ..BuildOptions::default()
        };
        let base = Base::build(&entries, &cut).unwrap();
        assert!(base.segments() >= FOLDERS);
        let first = Snapshot::new(Arc::new(base));
        let opt = WriterOptions {
            merge_rows: FOLDERS,
            merge_segments: 1,
            ..WriterOptions::default()
        };
        let w = Writer::new(&first, opt);
        let (publisher, cell) = Cell::new(w.last().clone(), 0, 2, CellKind::LockFree);
        let opt = ThreadOptions {
            interval: Duration::ZERO,
            merge_wait: wait,
            ..ThreadOptions::default()
        };
        let (feed, handle) = spawn(w, publisher, opt);
        (feed, handle, cell)
    }

    /// A change in every folder, as one batch: a merge of every segment is due.
    fn touch_all() -> Item {
        Box::new(|w| {
            for i in 0..FOLDERS {
                let name = format!("d{i}");
                let id = w.resolve(&[name.as_bytes()]).unwrap();
                w.put_file(id, b"new", 1, 1).unwrap();
            }
        })
    }

    fn until(what: &str, done: impl Fn() -> bool) {
        let began = Instant::now();
        while !done() {
            assert!(began.elapsed() < Duration::from_secs(30), "{what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// The rows a snapshot holds over its base: none once a merge is done.
    fn delta(cell: &Arc<Cell<Snapshot>>) -> u64 {
        Cell::reader(cell).unwrap().pin().stats().run_rows
    }

    const HOUR: Duration = Duration::from_secs(3600);

    /// While a reader holds what a part of a merge replaced, the next part waits and changes
    /// go on being published; once it lets go, the merge goes on to its end by itself.
    #[test]
    fn a_merge_waits_for_a_reader_and_changes_do_not() {
        let (feed, handle, cell) = in_parts(HOUR);
        let held = Cell::reader(&cell).unwrap().pin();
        feed.send(touch_all()).unwrap();
        // The changes, and the first part: its base takes the place of the one held.
        until("the first part", || cell.version() == 2);
        for i in 0..3 {
            feed.send(put(i)).unwrap();
            seen(&cell, i);
        }
        std::thread::sleep(3 * LOOK_AGAIN);
        assert_eq!(cell.version(), 5, "no part while the reader holds the base");
        assert!(delta(&cell) > 0);
        assert_eq!(held.version(), 0);
        drop(held);
        // Nothing is sent now, and the merge comes to the root's segment, which the changes
        // since are in, too.
        until("the last part", || delta(&cell) == 0);
        drop(feed);
        let w = handle.join().unwrap();
        assert_eq!(w.merges(), 1);
        assert!(!w.merging());
        assert_eq!(w.last().rows(), (5 * FOLDERS + 3) as u64);
    }

    /// What is sent while a part of a merge is written goes in before the next part, though
    /// no reader makes that one wait.
    #[test]
    fn a_change_goes_in_between_the_parts_of_a_merge() {
        let (feed, handle, cell) = in_parts(HOUR);
        let late = Mutex::new(Some(feed.clone()));
        let with_it = Arc::new(Mutex::new(Vec::new()));
        let (reader, log) = (Mutex::new(Cell::reader(&cell).unwrap()), with_it.clone());
        cell.on_publish(Arc::new(move || {
            // On the writer thread, right after each version.
            let s = reader.lock().unwrap().pin();
            if s.version() == 2 {
                let feed = late.lock().unwrap().take().unwrap();
                feed.send(put(7)).unwrap();
            }
            if s.lookup(ROOT, b"f7").is_some() {
                log.lock().unwrap().push(s.version());
            }
        }));
        feed.send(touch_all()).unwrap();
        until("the last part", || cell.version() > 3 && delta(&cell) == 0);
        drop(feed);
        assert_eq!(handle.join().unwrap().merges(), 1);
        assert_eq!(with_it.lock().unwrap()[0], 3, "in the next version");
    }

    /// A reader that never lets go holds a merge up only so long.
    #[test]
    fn a_merge_goes_on_past_a_reader_that_stays() {
        let (feed, handle, cell) = in_parts(Duration::from_millis(5));
        let held = Cell::reader(&cell).unwrap().pin();
        feed.send(touch_all()).unwrap();
        until("the last part", || cell.version() > 2 && delta(&cell) == 0);
        assert_eq!(held.version(), 0);
        drop(feed);
        assert_eq!(handle.join().unwrap().merges(), 1);
    }

    /// Changes that come faster than readers let go are merged as they come.
    #[test]
    fn a_merge_does_not_wait_in_a_flood() {
        let (feed, handle, cell) = in_parts(HOUR);
        let held = Cell::reader(&cell).unwrap().pin();
        feed.send(touch_all()).unwrap();
        until("the first part", || cell.version() == 2);
        feed.send(Box::new(|w| {
            for i in 0..FOLDERS * FLOOD {
                w.put_file(ROOT, format!("f{i}").as_bytes(), 1, 1).unwrap();
            }
        }))
        .unwrap();
        until("the next part", || cell.version() >= 4);
        assert_eq!(held.version(), 0);
        drop(feed);
        handle.join().unwrap();
    }
}

/// The queue in front of the writer: bounded like `std::sync::mpsc::sync_channel`, whose
/// buffer is allocated whole at its capacity (65,536 slots of 24 bytes: 1.5 MiB held for the
/// app's life, though the queue is almost always empty). This one holds what is queued: a
/// flood grows it, and it gives the memory back once drained.
mod queue {
    use std::collections::VecDeque;
    // Under `--cfg shuttle` the tests run on shuttle's locks, which choose the schedule
    // (`shuttle_tests`).
    #[cfg(all(test, shuttle))]
    use shuttle::sync::{Condvar, Mutex, MutexGuard};
    use std::sync::mpsc::{RecvError, RecvTimeoutError, TryRecvError, TrySendError};
    use std::sync::Arc;
    #[cfg(not(all(test, shuttle)))]
    use std::sync::{Condvar, Mutex, MutexGuard};
    use std::time::{Duration, Instant};

    /// Capacity kept once the queue drains: what a few batches of a busy walk need.
    const KEEP: usize = 1024;

    struct State<T> {
        items: VecDeque<T>,
        senders: usize,
        receiver: bool,
    }

    struct Shared<T> {
        state: Mutex<State<T>>,
        ready: Condvar,
        cap: usize,
    }

    impl<T> Shared<T> {
        fn lock(&self) -> MutexGuard<'_, State<T>> {
            self.state.lock().unwrap_or_else(|e| e.into_inner())
        }
    }

    pub(super) struct SyncSender<T>(Arc<Shared<T>>);

    pub(super) struct Receiver<T>(Arc<Shared<T>>);

    pub(super) fn sync_channel<T>(cap: usize) -> (SyncSender<T>, Receiver<T>) {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                items: VecDeque::new(),
                senders: 1,
                receiver: true,
            }),
            ready: Condvar::new(),
            cap,
        });
        (SyncSender(shared.clone()), Receiver(shared))
    }

    impl<T> Clone for SyncSender<T> {
        fn clone(&self) -> Self {
            self.0.lock().senders += 1;
            SyncSender(self.0.clone())
        }
    }

    impl<T> Drop for SyncSender<T> {
        fn drop(&mut self) {
            let last = {
                let mut s = self.0.lock();
                s.senders -= 1;
                s.senders == 0
            };
            if last {
                self.0.ready.notify_all();
            }
        }
    }

    impl<T> SyncSender<T> {
        pub(super) fn try_send(&self, t: T) -> Result<(), TrySendError<T>> {
            {
                let mut s = self.0.lock();
                if !s.receiver {
                    return Err(TrySendError::Disconnected(t));
                }
                if s.items.len() >= self.0.cap {
                    return Err(TrySendError::Full(t));
                }
                s.items.push_back(t);
            }
            self.0.ready.notify_one();
            Ok(())
        }
    }

    impl<T> Drop for Receiver<T> {
        fn drop(&mut self) {
            let mut s = self.0.lock();
            s.receiver = false;
            // What was queued goes now, not with the last sender.
            let items = std::mem::take(&mut s.items);
            drop(s);
            drop(items);
        }
    }

    impl<T> Receiver<T> {
        fn take(s: &mut State<T>) -> Option<T> {
            let t = s.items.pop_front()?;
            if s.items.is_empty() && s.items.capacity() > KEEP {
                s.items.shrink_to(KEEP);
            }
            Some(t)
        }

        pub(super) fn try_recv(&self) -> Result<T, TryRecvError> {
            let mut s = self.0.lock();
            match Self::take(&mut s) {
                Some(t) => Ok(t),
                None if s.senders == 0 => Err(TryRecvError::Disconnected),
                None => Err(TryRecvError::Empty),
            }
        }

        pub(super) fn recv(&self) -> Result<T, RecvError> {
            let mut s = self.0.lock();
            loop {
                if let Some(t) = Self::take(&mut s) {
                    return Ok(t);
                }
                if s.senders == 0 {
                    return Err(RecvError);
                }
                s = self.0.ready.wait(s).unwrap_or_else(|e| e.into_inner());
            }
        }

        pub(super) fn recv_timeout(&self, wait: Duration) -> Result<T, RecvTimeoutError> {
            let until = Instant::now() + wait;
            let mut s = self.0.lock();
            loop {
                if let Some(t) = Self::take(&mut s) {
                    return Ok(t);
                }
                if s.senders == 0 {
                    return Err(RecvTimeoutError::Disconnected);
                }
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Err(RecvTimeoutError::Timeout);
                }
                s = self
                    .0
                    .ready
                    .wait_timeout(s, left)
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn bounded_ordered_and_closes_with_the_last_sender() {
            let (tx, rx) = sync_channel::<u32>(2);
            assert!(tx.try_send(1).is_ok());
            let tx2 = tx.clone();
            assert!(tx2.try_send(2).is_ok());
            assert!(matches!(tx.try_send(3), Err(TrySendError::Full(3))));
            assert_eq!(rx.try_recv(), Ok(1));
            assert_eq!(rx.recv_timeout(Duration::from_millis(1)), Ok(2));
            assert_eq!(rx.try_recv(), Err(TryRecvError::Empty));
            assert_eq!(
                rx.recv_timeout(Duration::from_millis(5)),
                Err(RecvTimeoutError::Timeout)
            );
            drop(tx);
            let t = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(20));
                tx2.try_send(4).unwrap();
            });
            assert_eq!(rx.recv(), Ok(4));
            t.join().unwrap();
            assert_eq!(rx.recv(), Err(RecvError));
            assert_eq!(rx.try_recv(), Err(TryRecvError::Disconnected));
        }

        #[test]
        fn holds_only_what_is_queued() {
            let (tx, rx) = sync_channel::<u64>(1 << 16);
            assert_eq!(rx.0.lock().items.capacity(), 0);
            for i in 0..10_000 {
                tx.try_send(i).unwrap();
            }
            for i in 0..10_000 {
                assert_eq!(rx.try_recv(), Ok(i));
            }
            assert!(rx.0.lock().items.capacity() <= KEEP);
            drop(rx);
            assert!(matches!(tx.try_send(1), Err(TrySendError::Disconnected(1))));
        }
    }

    /// The queue on random thread schedules (the gate's `shuttle` step): a missed wake-up
    /// leaves every thread waiting, which shuttle reports.
    #[cfg(all(test, shuttle))]
    mod shuttle_tests {
        use super::*;
        use shuttle::thread;

        #[test]
        fn every_item_arrives_in_each_senders_order_and_the_end_is_seen() {
            testkit::shuttle::check(|| {
                let (tx, rx) = sync_channel::<(usize, u8)>(2);
                let senders: Vec<_> = (0..3)
                    .map(|p| {
                        let tx = tx.clone();
                        thread::spawn(move || {
                            for i in 0..3 {
                                while tx.try_send((p, i)).is_err() {
                                    thread::yield_now();
                                }
                            }
                        })
                    })
                    .collect();
                drop(tx);
                let mut next = [0u8; 3];
                while let Ok((p, i)) = rx.recv() {
                    assert_eq!(next[p], i);
                    next[p] += 1;
                }
                assert_eq!(next, [3; 3]);
                senders.into_iter().for_each(|t| t.join().unwrap());
            });
        }

        #[test]
        fn senders_learn_that_the_receiver_is_gone() {
            testkit::shuttle::check(|| {
                let (tx, rx) = sync_channel::<Arc<()>>(4);
                let item = Arc::new(());
                let sent = item.clone();
                let sender = thread::spawn(move || {
                    while tx.try_send(sent.clone()).is_ok() {
                        thread::yield_now();
                    }
                });
                let _ = rx.recv();
                drop(rx);
                sender.join().unwrap();
                assert_eq!(Arc::strong_count(&item), 1, "nothing left in the queue");
            });
        }
    }
}
