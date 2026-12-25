//! A counting global allocator, for tests that state how much memory some work may allocate:
//! "a query on a 1M-entry index allocates at most N bytes at its peak and holds nothing once
//! it returns". See `docs/perf/memory.md`.
//!
//! It wraps the system allocator and keeps process-wide atomic counters, so it sees every
//! thread's allocations, worker threads included. A test binary installs it as its global
//! allocator:
//!
//! ```no_run
//! #[global_allocator]
//! static ALLOC: testkit::alloc::Counting = testkit::alloc::Counting::new();
//!
//! fn main() {
//!     let _one_at_a_time = testkit::alloc::exclusive();
//!     let (n, used) = ALLOC.measure(|| (0..1000u64).map(|i| vec![i; 10].len()).sum::<usize>());
//!     assert_eq!(n, 10_000);
//!     // One 80-byte vector at a time, each freed before the next.
//!     assert!(used.peak <= 80 && used.held == 0);
//! }
//! ```
//!
//! The counters are the process's, so keep each such test binary to itself (one integration
//! test file per crate, `tests/alloc_budget.rs`), hold `exclusive()` in each test so that the
//! test harness's threads do not measure each other, and leave background threads quiet while
//! measuring. The harness's main thread records each finished test's result (about 10 KB)
//! while the next test may already be measuring: allow that much slack, do some unmeasured
//! work first, or keep a binary to one test function. Not under Miri or loom: index-core's loom test installs an allocator of its
//! own in its library test binary, which is a different process from an integration test.
//!
//! Counted bytes are what callers asked for (`Layout::size`), not what the allocator keeps
//! for them: glibc's chunk headers, rounding and freed memory it keeps are not in them. Those
//! are `testkit::bench::heap`.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, MutexGuard};

/// The system allocator with counters. `const`, so it can be a `static`.
pub struct Counting {
    current: AtomicUsize,
    peak: AtomicUsize,
    allocations: AtomicU64,
    frees: AtomicU64,
    allocated: AtomicU64,
}

/// The counters at one moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Bytes handed out and not yet freed.
    pub current: usize,
    /// The highest `current` since the process started or the last `reset`.
    pub peak: usize,
    /// Allocations (a `realloc` counts as one) since the last `reset`.
    pub allocations: u64,
    /// Frees since the last `reset`.
    pub frees: u64,
    /// Bytes handed out since the last `reset`, freed or not (a `realloc` that grows counts
    /// its growth).
    pub allocated: u64,
}

/// What one piece of work allocated, from `Counting::measure`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// The highest the process's allocated bytes rose above where they were when the work
    /// started: its scratch at its peak, everything it still holds included.
    pub peak: usize,
    /// Bytes allocated when the work returned minus those when it started: what it left
    /// behind (its result, caches it filled). Negative when it freed more than it took.
    pub held: isize,
    /// Allocations it made.
    pub allocations: u64,
    /// Bytes it allocated in all, freed or not: the allocator traffic.
    pub allocated: u64,
}

impl Counting {
    pub const fn new() -> Counting {
        Counting {
            current: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            allocations: AtomicU64::new(0),
            frees: AtomicU64::new(0),
            allocated: AtomicU64::new(0),
        }
    }

    pub fn counts(&self) -> Counts {
        Counts {
            current: self.current.load(Relaxed),
            peak: self.peak.load(Relaxed),
            allocations: self.allocations.load(Relaxed),
            frees: self.frees.load(Relaxed),
            allocated: self.allocated.load(Relaxed),
        }
    }

    /// Start the peak again from the current bytes, and the other counts from zero.
    pub fn reset(&self) {
        self.peak.store(self.current.load(Relaxed), Relaxed);
        self.allocations.store(0, Relaxed);
        self.frees.store(0, Relaxed);
        self.allocated.store(0, Relaxed);
    }

    /// Run `f` and say what it allocated. Resets the counters first.
    pub fn measure<R>(&self, f: impl FnOnce() -> R) -> (R, Usage) {
        self.reset();
        let start = self.current.load(Relaxed);
        let r = f();
        let c = self.counts();
        let usage = Usage {
            peak: c.peak - start.min(c.peak),
            held: c.current as isize - start as isize,
            allocations: c.allocations,
            allocated: c.allocated,
        };
        (r, usage)
    }

    fn grew(&self, n: usize) {
        let now = self.current.fetch_add(n, Relaxed) + n;
        self.peak.fetch_max(now, Relaxed);
        self.allocated.fetch_add(n as u64, Relaxed);
    }
}

impl Default for Counting {
    fn default() -> Counting {
        Counting::new()
    }
}

// SAFETY: every call is passed to `System` unchanged, and its result returned unchanged; the
// counters are only atomics, which allocate nothing.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = System.alloc(layout);
        if !p.is_null() {
            self.allocations.fetch_add(1, Relaxed);
            self.grew(layout.size());
        }
        p
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = System.alloc_zeroed(layout);
        if !p.is_null() {
            self.allocations.fetch_add(1, Relaxed);
            self.grew(layout.size());
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout);
        self.frees.fetch_add(1, Relaxed);
        self.current.fetch_sub(layout.size(), Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let p = System.realloc(ptr, layout, new_size);
        if !p.is_null() {
            self.allocations.fetch_add(1, Relaxed);
            if new_size >= layout.size() {
                self.grew(new_size - layout.size());
            } else {
                self.current.fetch_sub(layout.size() - new_size, Relaxed);
            }
        }
        p
    }
}

/// Hold this while measuring, so that two tests of one binary, which the test harness runs on
/// threads side by side, do not count each other's allocations.
pub fn exclusive() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    // A test that failed while holding it leaves nothing half done: carry on.
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A budget in bytes that grows with the input: `per_entry` bytes for each of `entries`,
/// plus `fixed`. Query scratch is mostly per-entry (a bit or a row number per match), with a
/// fixed part for small tables.
pub fn budget(entries: usize, per_entry: f64, fixed: usize) -> usize {
    (entries as f64 * per_entry) as usize + fixed
}
