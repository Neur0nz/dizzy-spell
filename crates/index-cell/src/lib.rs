//! The cell that hands snapshots to readers.
//!
//! The cell holds the current snapshot, one slot per registered reader, and the snapshots the
//! publisher has replaced but not yet let go. To pin, a reader writes the current pointer into
//! its slot, reads the current pointer again, and repeats if it changed; then it takes a counted
//! reference and clears the slot. To publish, the publisher swaps the pointer, adds the old
//! snapshot to the replaced list, and lets go of every replaced snapshot that no slot names.
//!
//! This is the hazard-pointer pattern in its smallest form: one publisher, and protection needed
//! only for the instants between reading the pointer and counting it. A mutex around a counted
//! pointer is the simple layer, behind the same interface (`CellKind::Mutex`).

#[cfg(loom)]
use loom::sync::atomic::{fence, AtomicBool, AtomicPtr, AtomicU64};
#[cfg(loom)]
use loom::sync::Arc;
#[cfg(loom)]
use loom::sync::Mutex;
#[cfg(loom)]
use loom::thread::yield_now;
use std::ptr::null_mut;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release, SeqCst};
#[cfg(not(loom))]
use std::sync::atomic::{fence, AtomicBool, AtomicPtr, AtomicU64};
#[cfg(not(loom))]
use std::sync::{Arc, Mutex};
#[cfg(not(loom))]
use std::thread::yield_now;

/// Which cell to use.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellKind {
    /// Hazard slots: a pin never waits for the publisher.
    LockFree,
    /// A mutex around a counted pointer: the simple layer.
    Mutex,
}

/// One reader's slot: whether a reader holds it, and the pointer it is about to count.
struct Slot<T> {
    claimed: AtomicBool,
    ptr: AtomicPtr<T>,
}

/// Holds the current snapshot.
pub struct Cell<T> {
    /// The current snapshot, holding one strong count. Null in the mutex cell.
    current: AtomicPtr<T>,
    /// The current snapshot, in the mutex cell.
    locked: Option<Mutex<Arc<T>>>,
    version: AtomicU64,
    slots: Box<[Slot<T>]>,
    /// Called after each publish, so that a reader can sleep until a new version comes
    /// instead of asking for it on a timer.
    waker: Mutex<Option<Waker>>,
}

/// What [`Cell::on_publish`] calls.
pub type Waker = std::sync::Arc<dyn Fn() + Send + Sync>;

// The cell shares `T` between threads through counted references.
unsafe impl<T: Send + Sync> Send for Cell<T> {}
unsafe impl<T: Send + Sync> Sync for Cell<T> {}

/// The one handle that publishes. It owns the list of replaced snapshots.
pub struct Publisher<T> {
    cell: Arc<Cell<T>>,
    /// Replaced snapshots that a slot may still name, each holding one strong count.
    retired: Vec<*mut T>,
}

// The raw pointers in `retired` are counted references the publisher owns.
unsafe impl<T: Send + Sync> Send for Publisher<T> {}

/// A reader's handle, which owns one slot. It may move to another thread but not be shared:
/// two threads pinning through one slot at once would overwrite each other's protection.
///
/// ```compile_fail
/// fn shared<T: Sync>() {}
/// shared::<index_cell::Reader<u8>>();
/// ```
pub struct Reader<T> {
    cell: Arc<Cell<T>>,
    slot: usize,
    not_shared: std::marker::PhantomData<std::cell::Cell<()>>,
}

impl<T> Cell<T> {
    /// A cell holding `first`, with room for `slots` readers at once.
    pub fn new(
        first: Arc<T>,
        version: u64,
        slots: usize,
        kind: CellKind,
    ) -> (Publisher<T>, Arc<Cell<T>>) {
        let (current, locked) = match kind {
            CellKind::LockFree => (Arc::into_raw(first) as *mut T, None),
            CellKind::Mutex => (null_mut(), Some(Mutex::new(first))),
        };
        let cell = Arc::new(Cell {
            current: AtomicPtr::new(current),
            locked,
            version: AtomicU64::new(version),
            slots: (0..slots)
                .map(|_| Slot {
                    claimed: AtomicBool::new(false),
                    ptr: AtomicPtr::new(null_mut()),
                })
                .collect(),
            waker: Mutex::new(None),
        });
        let publisher = Publisher {
            cell: cell.clone(),
            retired: Vec::new(),
        };
        (publisher, cell)
    }

    /// A reader with a slot of its own. `None` when every slot is taken.
    pub fn reader(cell: &Arc<Cell<T>>) -> Option<Reader<T>> {
        for (i, s) in cell.slots.iter().enumerate() {
            if s.claimed
                .compare_exchange(false, true, SeqCst, Relaxed)
                .is_ok()
            {
                return Some(Reader {
                    cell: cell.clone(),
                    slot: i,
                    not_shared: std::marker::PhantomData,
                });
            }
        }
        None
    }

    /// The version of the current snapshot: a plain read, so that the interface can ask once
    /// per frame whether to run its query again.
    pub fn version(&self) -> u64 {
        self.version.load(Acquire)
    }

    /// Call `waker` after every later publish, once the new version can be read. Replaces
    /// an earlier waker.
    pub fn on_publish(&self, waker: Waker) {
        *self
            .waker
            .lock()
            .expect("the waker's lock is never poisoned") = Some(waker);
    }

    /// Call the waker, if one is set.
    fn wake(&self) {
        let waker = self
            .waker
            .lock()
            .expect("the waker's lock is never poisoned")
            .clone();
        if let Some(w) = waker {
            w();
        }
    }
}

impl<T> Drop for Cell<T> {
    fn drop(&mut self) {
        // Nothing else can reach the cell now.
        let p = self.current.load(SeqCst);
        if !p.is_null() {
            // SAFETY: `current` holds one strong count, and nothing else can reach the cell now.
            unsafe { drop(Arc::from_raw(p)) };
        }
    }
}

impl<T> Reader<T> {
    /// The current snapshot, counted. Never waits for the publisher in the lock-free cell.
    pub fn pin(&self) -> Arc<T> {
        let cell = &self.cell;
        if let Some(m) = &cell.locked {
            return m.lock().expect("the cell's lock is never poisoned").clone();
        }
        let slot = &cell.slots[self.slot].ptr;
        let mut p = cell.current.load(SeqCst);
        loop {
            slot.store(p, SeqCst);
            // The slot's store must be seen before the pointer is read again: a full fence,
            // matched by the one in `publish` between the swap and the reading of the slots.
            fence(SeqCst);
            let again = cell.current.load(SeqCst);
            if again == p {
                break;
            }
            p = again;
        }
        // SAFETY: the slot names `p`, and `p` was current after the slot was written, so the
        // publisher cannot let it go until the slot is cleared: it reads every slot after it
        // swaps a pointer out. The count taken here keeps it alive after that.
        let arc = unsafe {
            Arc::increment_strong_count(p);
            Arc::from_raw(p)
        };
        slot.store(null_mut(), Release);
        arc
    }
}

impl<T> Drop for Reader<T> {
    fn drop(&mut self) {
        self.cell.slots[self.slot].claimed.store(false, Release);
    }
}

impl<T> Publisher<T> {
    /// Make `next` the current snapshot.
    pub fn publish(&mut self, next: Arc<T>, version: u64) {
        let cell = &self.cell;
        if let Some(m) = &cell.locked {
            let old = std::mem::replace(
                &mut *m.lock().expect("the cell's lock is never poisoned"),
                next,
            );
            cell.version.store(version, Release);
            cell.wake();
            // The old snapshot may be the last count: let it go after the lock is released,
            // so that no reader waits on a snapshot's teardown.
            drop(old);
            return;
        }
        let old = cell.current.swap(Arc::into_raw(next) as *mut T, SeqCst);
        cell.version.store(version, Release);
        self.retired.push(old);
        // Matched by the fence in `pin`: a reader that wrote the old pointer into its slot
        // before this fence is seen below; one that writes it after will read the new pointer.
        fence(SeqCst);
        // Readers hear of it before the old snapshot is torn down, which can take a while.
        cell.wake();
        self.release();
    }

    /// Let go of every replaced snapshot that no slot names. `publish` does this; call it again
    /// later while `retired` says some are left, or they wait for the next publish.
    pub fn release(&mut self) {
        let named: Vec<*mut T> = self.cell.slots.iter().map(|s| s.ptr.load(SeqCst)).collect();
        self.retired.retain(|&r| {
            if named.contains(&r) {
                return true;
            }
            // SAFETY: `r` holds one strong count that the publisher owns, and no slot names it,
            // so no reader is between reading it and counting it.
            unsafe { drop(Arc::from_raw(r)) };
            false
        });
    }

    /// How many replaced snapshots are not yet let go: a reader was taking them.
    pub fn retired(&self) -> usize {
        self.retired.len()
    }
}

impl<T> Drop for Publisher<T> {
    fn drop(&mut self) {
        // Readers may still be pinning; wait for every slot to clear before letting go.
        while !self.retired.is_empty() {
            self.release();
            if !self.retired.is_empty() {
                yield_now();
            }
        }
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// A value that counts its own drops.
    struct Val {
        version: u64,
        drops: Arc<AtomicUsize>,
    }

    impl Drop for Val {
        fn drop(&mut self) {
            self.drops.fetch_add(1, SeqCst);
        }
    }

    fn val(version: u64, drops: &Arc<AtomicUsize>) -> Arc<Val> {
        Arc::new(Val {
            version,
            drops: drops.clone(),
        })
    }

    /// Tearing an old value down can take a while: the readers are told of the new one first.
    #[test]
    fn the_waker_is_called_before_the_old_value_goes() {
        for kind in [CellKind::LockFree, CellKind::Mutex] {
            let drops = Arc::new(AtomicUsize::new(0));
            let (mut publisher, cell) = Cell::new(val(0, &drops), 0, 2, kind);
            let (woken, seen) = (Arc::new(AtomicUsize::new(9)), drops.clone());
            let at_wake = woken.clone();
            cell.on_publish(Arc::new(move || at_wake.store(seen.load(SeqCst), SeqCst)));
            publisher.publish(val(1, &drops), 1);
            assert_eq!((woken.load(SeqCst), drops.load(SeqCst)), (0, 1), "{kind:?}");
        }
    }

    #[test]
    fn a_pin_sees_the_latest_publish_and_old_values_are_let_go() {
        for kind in [CellKind::LockFree, CellKind::Mutex] {
            let drops = Arc::new(AtomicUsize::new(0));
            let (mut publisher, cell) = Cell::new(val(0, &drops), 0, 2, kind);
            let reader = Cell::reader(&cell).unwrap();
            assert_eq!(reader.pin().version, 0);
            let held = reader.pin();
            for v in 1..=5 {
                publisher.publish(val(v, &drops), v);
                assert_eq!(cell.version(), v);
                assert_eq!(reader.pin().version, v);
            }
            // Nothing holds versions 1 to 4, and no slot names them: they are gone. Version 0
            // is held by `held`.
            assert_eq!(drops.load(SeqCst), 4);
            assert_eq!(held.version, 0);
            assert_eq!(publisher.retired(), 0);
            drop(held);
            assert_eq!(drops.load(SeqCst), 5);
            drop(reader);
            drop(publisher);
            drop(cell);
            assert_eq!(drops.load(SeqCst), 6, "{kind:?}");
        }
    }

    #[test]
    fn slots_are_limited_and_given_back() {
        let drops = Arc::new(AtomicUsize::new(0));
        let (_publisher, cell) = Cell::new(val(0, &drops), 0, 2, CellKind::LockFree);
        let a = Cell::reader(&cell).unwrap();
        let b = Cell::reader(&cell).unwrap();
        assert!(Cell::reader(&cell).is_none());
        drop(a);
        let c = Cell::reader(&cell).unwrap();
        assert_eq!(c.pin().version, b.pin().version);
    }

    #[test]
    fn a_replaced_value_named_by_a_slot_is_kept_until_the_slot_clears() {
        let drops = Arc::new(AtomicUsize::new(0));
        let (mut publisher, cell) = Cell::new(val(0, &drops), 0, 1, CellKind::LockFree);
        // A reader stopped between reading the pointer and counting it.
        let p = cell.current.load(SeqCst);
        cell.slots[0].ptr.store(p, SeqCst);
        publisher.publish(val(1, &drops), 1);
        assert_eq!(publisher.retired(), 1);
        assert_eq!(drops.load(SeqCst), 0, "the slot keeps version 0");
        cell.slots[0].ptr.store(null_mut(), SeqCst);
        publisher.publish(val(2, &drops), 2);
        assert_eq!(publisher.retired(), 0);
        assert_eq!(drops.load(SeqCst), 2);
    }

    #[test]
    fn readers_on_threads_see_versions_that_never_go_back() {
        let iterations = if cfg!(miri) { 20 } else { 2000 };
        for kind in [CellKind::LockFree, CellKind::Mutex] {
            let drops = Arc::new(AtomicUsize::new(0));
            let (mut publisher, cell) = Cell::new(val(0, &drops), 0, 4, kind);
            let readers: Vec<_> = (0..3)
                .map(|_| {
                    let r = Cell::reader(&cell).unwrap();
                    std::thread::spawn(move || {
                        let mut last = 0;
                        for _ in 0..iterations {
                            let v = r.pin();
                            assert!(v.version >= last);
                            last = v.version;
                        }
                        last
                    })
                })
                .collect();
            for v in 1..=iterations as u64 {
                publisher.publish(val(v, &drops), v);
            }
            for h in readers {
                assert!(h.join().unwrap() <= iterations as u64);
            }
            drop(publisher);
            drop(cell);
            assert_eq!(drops.load(SeqCst), iterations + 1, "{kind:?}");
        }
    }
}

/// Run with `RUSTFLAGS="--cfg loom" cargo test -p index-cell --release --lib loom_tests`.
#[cfg(all(test, loom))]
mod loom_tests {
    use super::*;
    use loom::sync::atomic::AtomicUsize;

    struct Val {
        version: u64,
        alive: AtomicBool,
        drops: Arc<AtomicUsize>,
        /// Gives the value's allocation a size nothing else has; see `KeepVals`.
        _pad: [u8; PAD],
    }

    const PAD: usize = 3001;

    /// The cell compares pointers. If a value let go had its memory reused for a new value, a
    /// stale pointer could equal a live one in one execution and not in another, and loom
    /// requires every execution of the model to be deterministic. So the memory of a value is
    /// never given back: its `Drop` still runs, and a value read after it is still readable,
    /// which is how a pin of a value let go is seen.
    struct KeepVals;

    fn is_val(layout: std::alloc::Layout) -> bool {
        let size = std::mem::size_of::<Val>();
        layout.size() >= size && layout.size() <= size + 64
    }

    unsafe impl std::alloc::GlobalAlloc for KeepVals {
        unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
            std::alloc::System.alloc(layout)
        }

        unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
            if !is_val(layout) {
                std::alloc::System.dealloc(ptr, layout)
            }
        }
    }

    #[global_allocator]
    static KEEP: KeepVals = KeepVals;

    impl Drop for Val {
        fn drop(&mut self) {
            assert!(self.alive.swap(false, SeqCst), "a value is let go twice");
            self.drops.fetch_add(1, SeqCst);
        }
    }

    fn val(version: u64, drops: &Arc<AtomicUsize>) -> Arc<Val> {
        Arc::new(Val {
            version,
            alive: AtomicBool::new(true),
            drops: drops.clone(),
            _pad: [0; PAD],
        })
    }

    /// Two readers pinning twice each, a publisher making three publishes: no pin returns a
    /// value that was let go, every value is let go exactly once, and a pin returns the value
    /// current when it began or a later one.
    fn model(kind: CellKind) {
        let mut builder = loom::model::Builder::new();
        builder.preemption_bound = Some(3);
        builder.check(move || {
            let drops = Arc::new(AtomicUsize::new(0));
            let (mut publisher, cell) = Cell::new(val(0, &drops), 0, 2, kind);
            let readers: Vec<_> = (0..2)
                .map(|_| {
                    let r = Cell::reader(&cell).unwrap();
                    let c = cell.clone();
                    loom::thread::spawn(move || {
                        let mut last = 0;
                        for _ in 0..2 {
                            let began = c.version();
                            let v = r.pin();
                            assert!(v.alive.load(SeqCst), "a pin returned a value let go");
                            assert!(v.version >= began, "a pin went back in time");
                            assert!(v.version >= last);
                            last = v.version;
                        }
                    })
                })
                .collect();
            for v in 1..=3 {
                publisher.publish(val(v, &drops), v);
            }
            for h in readers {
                h.join().unwrap();
            }
            drop(publisher);
            drop(cell);
            assert_eq!(drops.load(SeqCst), 4, "every value is let go once");
        });
    }

    #[test]
    fn one_reader_one_pin_two_publishes() {
        loom::model(|| {
            let drops = Arc::new(AtomicUsize::new(0));
            let (mut publisher, cell) = Cell::new(val(0, &drops), 0, 1, CellKind::LockFree);
            let r = Cell::reader(&cell).unwrap();
            let t = loom::thread::spawn(move || {
                let v = r.pin();
                assert!(v.alive.load(SeqCst), "a pin returned a value let go");
            });
            for v in 1..=2 {
                publisher.publish(val(v, &drops), v);
            }
            t.join().unwrap();
            drop(publisher);
            drop(cell);
            assert_eq!(drops.load(SeqCst), 3);
        });
    }

    #[test]
    fn the_lock_free_cell_is_safe_in_every_interleaving() {
        model(CellKind::LockFree);
    }

    #[test]
    fn the_mutex_cell_is_safe_in_every_interleaving() {
        model(CellKind::Mutex);
    }
}
