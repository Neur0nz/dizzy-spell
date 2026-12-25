//! What keeps memory and first searches quick beside the index: warming a snapshot, and
//! trimming the allocator.

use crate::{memory, Activity};
use index_core::Snapshot;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Build, on a thread of its own, what the index otherwise builds on a query's first use, so
/// that opening returns at once and no query waits for it. Not for one-shot clients: a query
/// that needs the work does it anyway, and one that does not would pay for it in CPU.
pub(crate) fn warm(snapshot: &Arc<Snapshot>) {
    let s = snapshot.clone();
    // If the thread cannot start, the first query that needs the work does it.
    let _ = std::thread::Builder::new()
        .name("dizzy-warm".into())
        .spawn(move || s.warm());
}

/// Make the allocator give freed memory back to the system. The engine allocates large
/// vectors that live briefly (a build's working tables, a file being read, a merge's rows).
/// glibc raises its mmap threshold each time such a block is freed, so later ones come from
/// the heap instead and stay resident after they are freed, along with the fragments around
/// them. A fixed threshold keeps every block of 1 MiB or more in its own mapping, returned
/// to the system when freed. On the frozen 1M-entry perf tree, resident memory after a build
/// fell from 84 to 56 MB and after opening from 68 to 52 MB, for a build about 5-10% slower.
///
/// glibc also gives each set of contending threads an arena of its own, up to 8 per core,
/// and keeps what is freed in each. The engine's searches and opening run on many threads, so
/// at 20M entries 32 arenas kept 244 MB freed after a burst of queries (resident 581 MB
/// against a Budget of 324 MB). With `ARENA_MAX` arenas most of it is reused instead (398 MB),
/// and the engine trims what is left once searches go quiet (`trim_when_idle`, 347 MB); see
/// docs/perf/memory.md for the measurements. The cap was 2 until 2026-12-12: walks list on
/// many threads, and with 2 arenas they queued on the arenas' locks (a 2M-entry first index
/// 7.1 s against 6.0 s with 4, the same memory at 20M). A setting in `GLIBC_TUNABLES`
/// (`glibc.malloc.mmap_threshold`, `glibc.malloc.arena_max`) wins over these, so either can be
/// measured without a rebuild.
///
/// Process-wide, so the program decides: the app and the command line call it first thing;
/// benchmarks measure the allocator's defaults unless they call it too. Does nothing on other
/// platforms. Under another global allocator (a `mimalloc` build) it still tunes glibc's malloc
/// and starts the idle trim, which then find next to nothing to give back.
pub fn tune_allocator() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            extern "C" {
                fn mallopt(param: std::ffi::c_int, value: std::ffi::c_int) -> std::ffi::c_int;
            }
            /// `M_MMAP_THRESHOLD` and `M_ARENA_MAX` in glibc's malloc.h.
            const M_MMAP_THRESHOLD: std::ffi::c_int = -3;
            const M_ARENA_MAX: std::ffi::c_int = -8;
            let tunables = std::env::var("GLIBC_TUNABLES").unwrap_or_default();
            let set = |name: &str| tunables.contains(name);
            // SAFETY: mallopt takes no pointers and only changes a tuning parameter; glibc
            // applies it under its own lock. It fails only for values out of range, which
            // these are not, and a failure leaves the default in place.
            unsafe {
                if !set("glibc.malloc.mmap_threshold") {
                    mallopt(M_MMAP_THRESHOLD, MMAP_THRESHOLD);
                }
                if !set("glibc.malloc.arena_max") {
                    mallopt(M_ARENA_MAX, ARENA_MAX);
                }
            }
            IDLE_TRIM.store(true, Ordering::Relaxed);
        });
    }
}

/// Whether engines made from now on trim the allocator when searches go quiet (see
/// `trim_when_idle`): [`tune_allocator`] turns it on where trimming returns memory (glibc).
pub(crate) static IDLE_TRIM: AtomicBool = AtomicBool::new(false);

/// How long searches must have been quiet before the allocator is trimmed: a pause in typing
/// is shorter, so a trim never lands between keystrokes.
const TRIM_AFTER_QUIET: Duration = Duration::from_secs(1);

/// How often the trimming thread looks while searches are made.
const TRIM_TICK: Duration = Duration::from_secs(2);

/// How often it looks while none is, for what an open, a merge or `ask_for_trim` let go of.
const TRIM_IDLE: Duration = Duration::from_secs(30);

/// How much the process's private bytes must have grown since the last trim to trim again.
const TRIM_OVER: u64 = 16 << 20;

/// Set by [`ask_for_trim`], cleared by the trim it asks for.
static TRIM_ASKED: AtomicBool = AtomicBool::new(false);

/// Ask the idle trim (`trim_when_idle`) to trim at its next look once searches are quiet,
/// though the process's private bytes did not grow: for code that just let go of much it held,
/// such as the preview's grammars (near 100 MB once a TypeScript file was coloured), which
/// glibc keeps resident until a trim. The idle trim cannot see that by itself without asking
/// the allocator, and glibc's `mallinfo2` walks every arena's free lists under their locks
/// (tens of ms at 420k free chunks), where `/proc/self/status` takes 0.05 ms. Only sets a flag;
/// where there is no idle trim (off glibc Linux, so Windows and Android, or before
/// [`tune_allocator`]) nothing reads it.
pub fn ask_for_trim() {
    TRIM_ASKED.store(true, Ordering::Relaxed);
}

/// Trim the allocator (`memory::trim_allocator`) once searches have been quiet for
/// `TRIM_AFTER_QUIET` and the process's private bytes grew by `TRIM_OVER` since the last trim,
/// or a trim was asked for ([`ask_for_trim`]): after a burst of searches, an open, a merge or a
/// rewrite, or once the preview's grammars were dropped. glibc keeps what is freed in its
/// arenas until a trim; at 20M entries, with two arenas, resident memory went from 398 MB after
/// the queries to 347 MB once idle, in a trim of 2-10 ms. A thread of its own at low
/// priority, which looks `TRIM_TICK` after a search, or every `TRIM_IDLE`, and ends with the
/// engine's last handle.
pub(crate) fn trim_when_idle(activity: &Arc<Activity>) {
    let searched = Arc::downgrade(activity);
    let trimmer = std::thread::Builder::new()
        .name("dizzy-trim".into())
        .spawn(move || {
            ingest::lower_this_thread(false);
            let mut floor = 0;
            loop {
                std::thread::park_timeout(TRIM_IDLE);
                loop {
                    match searched.upgrade() {
                        None => return,
                        Some(a) if a.busy(TRIM_AFTER_QUIET) => {}
                        Some(_) => break,
                    }
                    std::thread::sleep(TRIM_TICK);
                }
                let Some(held) = memory::private_now() else {
                    return;
                };
                let asked = TRIM_ASKED.swap(false, Ordering::Relaxed);
                if !memory::trim_due(held, floor, TRIM_OVER, asked) {
                    // Memory went back to the system or the index shrank: measure from here.
                    floor = floor.min(held);
                    continue;
                }
                memory::trim_allocator();
                floor = memory::private_now().unwrap_or(held);
            }
        });
    if let Ok(t) = trimmer {
        let _ = activity.trimmer.set(t.thread().clone());
    }
}

/// glibc's `M_MMAP_THRESHOLD` once [`tune_allocator`] ran: a block of 1 MiB or more is mapped on
/// its own and goes back to the system when it is freed.
pub const MMAP_THRESHOLD: std::ffi::c_int = 1 << 20;

/// The arenas glibc may make (`M_ARENA_MAX`) once [`tune_allocator`] ran.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
pub const ARENA_MAX: std::ffi::c_int = 4;
