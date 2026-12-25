//! The summon prefault: when the operating system has taken much of the index out of the
//! process's working set, touch it back in on background threads as the window is summoned,
//! so that the first keystroke does not pay a page fault per page it reads.
//!
//! Measured on a Windows PC at 20M entries (2026-12-05): after
//! `EmptyWorkingSet` the first query and its 200 rows took 14-20 ms against 0.6 ms warm, and a
//! 4-thread touch of the whole heap (about 325 ms) restored 0.7 ms. This touches only the
//! index's own arrays (`Snapshot::sections`), what a query's first rows read first; the rest
//! of the heap is left to fault as it is used.
//!
//! On Linux with swap, after `MADV_PAGEOUT` of the whole heap (`perf idle`, 20M Windows-like
//! tree, 4 cores): the first query and its 200 rows took 4.2-5.9 ms against 0.9-1.1 ms warm;
//! this touched 914 MB in 74 ms and the query after it took 0.96 ms. Summoned and queried
//! 100 ms later: 0.9-1.3 ms; 50 ms later: 1.6-1.8 ms.
//!
//! That swap gave pages back about ten times faster than Windows does. A Windows run
//! (978 MB in 213 ms) found the summon path left the first
//! query at 4.7-5.6 ms. A compressed swap (zram) stands in for it: 20M entries from /usr, 609
//! MB touched in 240-380 ms, trimmed first query 12-17 ms. There, the first `con` 50, 100 and
//! 150 ms after the summon took 27, 14 and 8.6 ms for its rows and 75, 62 and 76 ms for its
//! type-tab counts (medians of five), touched segment by segment and sharing the cores with
//! the touch. Touched a kind at a time, densest first (`Snapshot::sections`), with the touch
//! making way while a search runs: 18, 8.5 and 1.9 ms for the rows, 21, 19 and 16 ms for the
//! counts.

use index_core::{Section, Snapshot};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Bytes of a section one thread takes at a time: small enough that the first sections are
/// done first even across threads and that a search waits little for the pieces in hand
/// when it starts (about half a millisecond each from Linux's compressed swap), large enough
/// that taking work costs nothing.
const PIECE: usize = 256 << 10;

/// How long each touching thread makes way for searches in all, at most: enough for the
/// first keystrokes' rows and counts, not so long that a slow count holds the rest back.
pub(crate) const YIELD_AT_MOST: Duration = Duration::from_millis(250);

/// How often a thread that makes way looks whether the searches ended.
const YIELD_POLL: Duration = Duration::from_micros(500);

/// How long after a search call the touch still makes way: a keystroke's calls (its rows,
/// then its counts) come a little apart.
pub(crate) const YIELD_GRACE: Duration = Duration::from_millis(10);

/// The most threads a prefault uses. Four restored a 20M index at about 3.8 GB/s from the
/// standby list; a pagefile on one disk gains nothing from more.
const THREADS: usize = 4;

/// Whether the working set has fallen well below what the process holds: more than half the
/// index is missing from `resident` against `private`. A warm index on Windows shows a gap
/// of about a fifth (heap committed and never touched); a trim shows nearly all of it.
pub(crate) fn trimmed(private: u64, resident: u64, index: u64) -> bool {
    index > 0 && private.saturating_sub(resident) > index / 2
}

/// Whether the system has room to take the index back: twice what is missing is
/// available. When the trim came from real memory pressure, touching it all back would only
/// push other programs (or this one's other pages) out; then queries fault in what they read.
pub(crate) fn room(private: u64, resident: u64, available: u64) -> bool {
    available / 2 >= private.saturating_sub(resident)
}

/// Touch every page of `snapshot`'s sections, in their order, on up to `THREADS` threads,
/// and wait for them. With `first_only`, only those a first screen reads. Returns the bytes
/// the touched sections span.
pub(crate) fn touch(snapshot: &Snapshot, first_only: bool) -> u64 {
    touch_yielding(snapshot, first_only, &|| false)
}

/// As `touch`, making way while `busy` (a search runs): a search's own page faults then
/// do not queue behind the touch's (on Windows, likely on the process's working-set lock)
/// and do not share the cores with it. Each thread makes way for `YIELD_AT_MOST` in all.
pub(crate) fn touch_yielding(
    snapshot: &Snapshot,
    first_only: bool,
    busy: &(dyn Fn() -> bool + Sync),
) -> u64 {
    let sections: Vec<Section<'_>> = snapshot
        .sections()
        .into_iter()
        .filter(|s| s.first() || !first_only)
        .collect();

    // Pieces in section order: (section, from, to).
    let mut pieces = Vec::new();
    for (i, s) in sections.iter().enumerate() {
        let n = s.bytes();
        let mut at = 0;
        while at < n {
            pieces.push((i, at, (at + PIECE).min(n)));
            at += PIECE;
        }
    }
    let total: u64 = sections.iter().map(|s| s.bytes() as u64).sum();
    let next = AtomicUsize::new(0);
    let work = || {
        let mut waited = Duration::ZERO;
        loop {
            if waited < YIELD_AT_MOST && busy() {
                let t = Instant::now();
                while busy() && waited + t.elapsed() < YIELD_AT_MOST {
                    std::thread::sleep(YIELD_POLL);
                }
                waited += t.elapsed();
            }
            let k = next.fetch_add(1, Ordering::Relaxed);
            let Some(&(i, from, to)) = pieces.get(k) else {
                break;
            };
            std::hint::black_box(sections[i].touch(from, to));
        }
    };
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .clamp(1, THREADS);
    std::thread::scope(|sc| {
        for _ in 1..threads {
            // If a thread cannot start, the others take its share.
            let _ = std::thread::Builder::new()
                .name("dizzy-prefault".into())
                .spawn_scoped(sc, work);
        }
        work();
    });
    total
}

/// Start a prefault of `snapshot` in the background unless one is running; `running` is
/// cleared when it ends. It makes way while `busy` (`touch_yielding`). Returns whether it
/// started.
pub(crate) fn start(
    snapshot: Arc<Snapshot>,
    running: Arc<AtomicBool>,
    busy: Box<dyn Fn() -> bool + Send + Sync>,
) -> bool {
    if running.swap(true, Ordering::AcqRel) {
        return false;
    }
    let flag = running.clone();
    let started = std::thread::Builder::new()
        .name("dizzy-prefault".into())
        .spawn(move || {
            touch_yielding(&snapshot, false, &*busy);
            flag.store(false, Ordering::Release);
        })
        .is_ok();
    if !started {
        running.store(false, Ordering::Release);
    }
    started
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_working_set_well_below_the_index_counts_as_trimmed() {
        let mb = 1 << 20;
        // Windows at 20M: warm, then after EmptyWorkingSet.
        assert!(!trimmed(1233 * mb, 961 * mb, 946 * mb));
        assert!(trimmed(1233 * mb, 150 * mb, 946 * mb));
        // Linux without swap: private never exceeds resident.
        assert!(!trimmed(500 * mb, 510 * mb, 450 * mb));
        assert!(!trimmed(500 * mb, 10 * mb, 0));
    }

    #[test]
    fn a_prefault_needs_twice_the_missing_memory_available() {
        let mb = 1 << 20;
        // The same: about 1.1 GB missing, 4.2-4.9 GB available.
        assert!(room(1233 * mb, 150 * mb, 4200 * mb));
        assert!(!room(1233 * mb, 150 * mb, 2000 * mb));
    }
}
