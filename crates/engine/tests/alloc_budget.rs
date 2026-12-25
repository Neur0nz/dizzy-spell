//! Query scratch budgets: what a search allocates while it runs and what it leaves behind, on a
//! generated index of 1M entries (100k in the fast tier, `testkit::scaled`). The index's own
//! memory is charged to the memory limit's `Budget`; a query's scratch is not, so these tests
//! are what keeps it bounded. See docs/perf/memory.md.
//!
//! The counting allocator below is this binary's global allocator, so this file is its own
//! test binary: its counters see this process only. Each test holds `exclusive()` so that the
//! harness's threads do not count each other, and the engine's warm-up thread has ended before
//! any measuring starts.
#![cfg(not(miri))]

use engine::{Engine, Feed, Sort, SortBy};
use index_core::{
    Base, BuildOptions, EntryInput, NamePlace, Pager, RowPlace, Snapshot, Store, StoreOptions, Tag,
    WriterOptions, NO_PARENT,
};
use std::sync::{Arc, OnceLock};
use testkit::alloc::{budget, exclusive, Counting, Usage};

#[global_allocator]
static ALLOC: Counting = Counting::new();

struct Index {
    engine: Engine,
    _feed: Feed,
    entries: usize,
}

/// The generated tree every test here searches: 1M entries (100k in the fast tier).
fn base() -> Base {
    let entries = testkit::scaled(1_000_000);
    let tree = testkit::corpus::tree(entries, 0x2545_F491_4F6C_DD1D);
    let inputs: Vec<EntryInput<'_>> = tree
        .iter()
        .map(|e| EntryInput {
            parent: e.parent.unwrap_or(NO_PARENT),
            name: &e.name,
            is_dir: e.is_dir,
            size: e.size,
            modified: e.modified,
        })
        .collect();
    Base::build(&inputs, &BuildOptions::default()).expect("the tree builds")
}

/// Install `snapshot` in `engine` with its lazily built tables built first, here, before the
/// engine's warm-up thread starts, so that the thread finds them built and has nothing to
/// allocate (it may not have started, or not yet taken its name, when `await_warm_up` first
/// looks for it); then wait for the thread to end too.
fn install(engine: &Engine, snapshot: Snapshot) -> Feed {
    snapshot.warm();
    let feed = engine.install_snapshot(snapshot, WriterOptions::default());
    await_warm_up();
    feed
}

/// Wait for the engine's warm-up thread, so that nothing else allocates while a test measures.
fn await_warm_up() {
    let t0 = std::time::Instant::now();
    while testkit::bench::thread_names()
        .iter()
        .any(|n| n == "dizzy-warm")
        && t0.elapsed().as_secs() < 60
    {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

/// One engine for every test here, built once: 1M entries take a few seconds to build.
fn index() -> &'static Index {
    static INDEX: OnceLock<Index> = OnceLock::new();
    INDEX.get_or_init(|| {
        let base = base();
        let entries = base.rows() as usize;
        let engine = Engine::new(vec!["/".into()]);
        let feed = install(&engine, Snapshot::new(Arc::new(base)));
        Index {
            engine,
            _feed: feed,
            entries,
        }
    })
}

/// The same tree saved, then opened with its row side on disk and packed, under a limit that
/// leaves the page cache its least (256 pages): every query reads through the pager, and the
/// cache evicts as it reads.
struct Paged {
    ix: Index,
    pager: Pager,
}

fn paged() -> &'static Paged {
    static PAGED: OnceLock<Paged> = OnceLock::new();
    PAGED.get_or_init(|| {
        let dir = testkit::TempDir::new();
        let mut opt = StoreOptions::default();
        opt.rows = RowPlace::Disk;
        opt.names = NamePlace::Ram;
        opt.packed = true;
        opt.memory_limit = Some(1);
        let base = base();
        let entries = base.rows() as usize;
        let made = Store::create(&dir, b"alloc", Arc::new(base), opt).expect("saves");
        drop(made);
        let (store, s) = Store::open(&dir, b"alloc", opt).expect("opens");
        assert!(s.base().rows_on_disk(), "the rows are read from disk");
        let pager = store.pager().clone();
        let engine = Engine::new(vec!["/".into()]);
        let feed = install(&engine, (*s).clone());
        drop(s);
        // The store stays open for the rest of the process. Its open files stay readable
        // without the folder on Linux and macOS; on Windows the folder stays behind.
        std::mem::forget(store);
        Paged {
            ix: Index {
                engine,
                _feed: feed,
                entries,
            },
            pager,
        }
    })
}

/// What the window does with a query: a handle, the first screen of rows, the count and the
/// type-tab counts. The handle is dropped before this returns.
fn search(ix: &Index, text: &str, sort: Sort) -> u64 {
    let h = ix.engine.search(text, sort).expect("parses");
    let rows = h.rows(0, 30).len() as u64;
    let n = h.count();
    let tabs = h.type_counts();
    rows + n + tabs.all
}

/// The query run twice: once to build whatever is built on first use (those are the index's,
/// charged to its budget, not scratch), then measured.
fn measure(ix: &Index, text: &str, sort: Sort) -> Usage {
    let first = search(ix, text, sort);
    let (again, used) = ALLOC.measure(|| search(ix, text, sort));
    assert_eq!(first, again, "{text:?}");
    eprintln!(
        "{text:?} {sort:?} at {} entries: peak {} B ({:.2} B/entry), held {} B, {} allocations, {} B allocated",
        ix.entries,
        used.peak,
        used.peak as f64 / ix.entries as f64,
        used.held,
        used.allocations,
        used.allocated
    );
    used
}

/// Nothing a finished query allocated may stay: a few KiB of slack for a lazily grown table
/// shared between queries (none seen on 2026-12-05: held was 0).
const HELD: isize = 16 << 10;

fn check(ix: &Index, text: &str, sort: Sort, per_entry: f64, fixed: usize) {
    let used = measure(ix, text, sort);
    let most = budget(ix.entries, per_entry, fixed);
    assert!(
        used.peak <= most,
        "{text:?} {sort:?}: peak {} B over its budget of {most} B ({per_entry} B/entry + {fixed} B)",
        used.peak
    );
    // Only what the query kept counts. The counters are the whole process's, and `exclusive()`
    // ends with the test function, before its harness thread has exited and freed what it
    // held, so a free from the previous test can land inside the next one's measurement: on
    // 2026-12-06 "size:>1mb lib" saw -42411 B in 1 of 3 fast-tier runs on a loaded machine.
    assert!(
        used.held <= HELD,
        "{text:?} {sort:?}: held {} B after it returned",
        used.held
    );
}

const NAME: Sort = Sort {
    by: SortBy::Name,
    descending: false,
};

// Budgets: measured on 2026-12-05 on 4 cores at 1M entries and at 100k (the fast tier), then
// given about 1.5x headroom over the larger of the two per entry, the fixed part covering
// what does not grow with the index (a query's parse, its handle, 30 rows with paths). The
// measured peaks are in each comment. Nothing was held after any query. Scratch split across
// worker threads grows a little with the core count; a machine with many more cores may need
// more of the fixed part. A budget that fails after a change
// is a question for that change: is the new scratch needed, and should it be charged to the
// index's Budget instead?

#[test]
fn name_queries_hold_nothing_and_stay_in_budget() {
    let _one = exclusive();
    let ix = index();
    // Peaks at 1M: 76 KB, 50 KB, 81 KB, 0.6 KB, 68 KB (at most 0.08 B/entry); at 100k:
    // 34-39 KB. Name matching walks the names, not the entries: the scratch is a few
    // match lists.
    for q in ["re", "config", "report_1", "zzqqxj", "lib !test"] {
        check(ix, q, NAME, 0.25, 128 << 10);
    }
}

#[test]
fn filtered_queries_hold_nothing_and_stay_in_budget() {
    let _one = exclusive();
    let ix = index();
    // Peaks at 1M: 237 KB, 2.20 MB, 42 KB, 365 KB; at 100k: 35 KB, 275 KB (2.75 B/entry),
    // 39 KB, 45 KB. A date filter over a common word walks every row, with about 2.2 bytes
    // an entry of scratch.
    for q in [
        "size:>1mb lib",
        "dm:2024 e",
        "type:image",
        "ext:rs size:<1kb",
    ] {
        check(ix, q, NAME, 3.5, 128 << 10);
    }
}

#[test]
fn sorted_queries_hold_nothing_and_stay_in_budget() {
    let _one = exclusive();
    let ix = index();
    // Peaks at 1M: 45 KB, 2.20 MB, 132 KB; at 100k: 12 KB, 274 KB (2.74 B/entry), 17 KB. A
    // sort by date over most of the index takes about 2.4 bytes an entry; a full permutation
    // of the matches (4 bytes or more an entry) would fail. A sort by size
    // offers each folder, keyed by its total, into a heap of the window's size as the walk
    // finds it (`rows::run_ranked`): 0.05 B/entry. With a list of every matching folder
    // first it was 1.10 MB at 1M and 138 KB at 100k (2026-12-06), and with a list of every
    // folder's total 2.38 MB and 265 KB (2026-12-05); either would fail this budget.
    for (q, by, per_entry) in [
        ("", SortBy::Size, 0.25),
        ("e", SortBy::Modified, 3.5),
        ("lib", SortBy::Path, 0.25),
    ] {
        check(
            ix,
            q,
            Sort {
                by,
                descending: true,
            },
            per_entry,
            128 << 10,
        );
    }
}

/// The index's charges for the page cache and the pager's buffers, which grow as a cold
/// query reads: memory the Budget counts, not scratch.
fn charged(p: &Pager) -> isize {
    let b = p.budget();
    (b.used(Tag::Cache) + b.used(Tag::Scratch) + b.used(Tag::Io)) as isize
}

/// A query from a cold page cache, as `paged_bench` runs it: its scratch (the peak above
/// what the Budget's cache charges grew by), what it left uncharged, and the bytes it
/// allocated beyond the same query on the index in RAM, for each page it read.
fn check_paged(p: &Paged, text: &str, sort: Sort, per_entry: f64, fixed: usize, per_page: u64) {
    let in_ram = measure(index(), text, sort);
    let first = search(&p.ix, text, sort);
    p.pager.clear();
    let (c0, m0) = (charged(&p.pager), p.pager.stats().misses);
    let (again, used) = ALLOC.measure(|| search(&p.ix, text, sort));
    let (grew, pages) = ((charged(&p.pager) - c0).max(0), p.pager.stats().misses - m0);
    assert_eq!(first, again, "{text:?}");
    let scratch = used.peak.saturating_sub(grew as usize);
    eprintln!(
        "paged {text:?} {sort:?} at {} entries: peak {} B, charged +{grew} B, scratch {scratch} B ({:.2} B/entry), held {} B, {} pages read, {} allocations, {} B allocated ({} B in RAM, {:.0} B more a page)",
        p.ix.entries,
        used.peak,
        scratch as f64 / p.ix.entries as f64,
        used.held,
        pages,
        used.allocations,
        used.allocated,
        in_ram.allocated,
        (used.allocated as f64 - in_ram.allocated as f64) / pages.max(1) as f64
    );
    eprintln!(
        "paged {text:?} {sort:?}: {} allocations, {} in RAM, {:.2} more a page read",
        used.allocations,
        in_ram.allocations,
        (used.allocations as f64 - in_ram.allocations as f64) / pages.max(1) as f64
    );
    let most = in_ram.allocations + pages * ALLOCATIONS_PER_PAGE + 64;
    assert!(
        used.allocations <= most,
        "{text:?} {sort:?}: {} allocations for {pages} pages read, over {most}",
        used.allocations
    );
    let most = budget(p.ix.entries, per_entry, fixed);
    assert!(
        scratch <= most,
        "{text:?} {sort:?}: scratch {scratch} B over its budget of {most} B"
    );
    assert!(
        (used.held - grew).abs() <= HELD,
        "{text:?} {sort:?}: held {} B beyond the cache's charge after it returned",
        used.held - grew
    );
    let most = in_ram.allocated + pages * per_page + (64 << 10);
    assert!(
        used.allocated <= most,
        "{text:?} {sort:?}: {} B allocated for {pages} pages read, over {most} B",
        used.allocated
    );
}

/// Allocations a cold query may make for each page it reads, beyond the same query in RAM.
/// Measured on 2026-12-06 at 1M: 0 to 1.2 ("e" by size); a read that allocated its buffer,
/// its list of pages and each page (before the pager kept them) was 3.
const ALLOCATIONS_PER_PAGE: u64 = 2;

// The same queries from a cold page cache, with the rows on disk (2026-12-05, 4 cores). Their
// scratch at 1M: 68 KB, 555 KB, 2.38 MB, 2.73 MB, 53 KB (at most 2.73 B/entry); at 100k at
// most 4.64 B/entry ("size:>1mb lib": 464 KB). Bytes allocated beyond the same query in RAM,
// for each page read: 65, 2.4K, 2.7K, 148 and 0 at 1M; 27 to 6.5K at 100k: what remains is
// the packed index's own copies of ranges, which the plain index in RAM borrows. Before the
// pager kept its frames and read buffers it was 16 KB a page ("lib", 1M and 100k): each read
// allocated its buffer, a list of the pages and then each page again.
#[test]
fn paged_queries_reuse_their_buffers() {
    let _one = exclusive();
    let p = paged();
    for (q, by) in [
        ("lib", SortBy::Name),
        ("size:>1mb lib", SortBy::Name),
        ("dm:2024 e", SortBy::Name),
        ("e", SortBy::Size),
        ("", SortBy::Modified),
    ] {
        check_paged(
            p,
            q,
            Sort {
                by,
                descending: by != SortBy::Name,
            },
            7.0,
            128 << 10,
            10 << 10,
        );
    }
}

/// Rows fetched a page at a time, as the window fetches them when scrolled: each row is its
/// path, folder, name and extension, and little else. Each path is written into one buffer
/// kept per thread (`Snapshot::write_path`); before, each row made a list of its names and
/// one `Vec` and one `OsString` for each name, and grew its `PathBuf` as it went.
///
/// Measured on 2026-12-06 at 1M (the query's own run included): 401 to 544 allocations for
/// 128 rows (3.1 to 4.3 a row), against 10,008 to 11,612 (78 to 91 a row, two or so for
/// each name of the generated tree's deep paths) before, in the dev and gate profiles alike.
const ALLOCATIONS_PER_ROW: u64 = 4;

#[test]
fn rows_allocate_a_few_blocks_each() {
    let _one = exclusive();
    let ix = index();
    for q in ["lib", "e", "config", "size:>1mb lib"] {
        let h = ix.engine.search(q, NAME).expect("parses");
        let first = h.rows(0, 128);
        let (again, used) = ALLOC.measure(|| h.rows(0, 128));
        assert_eq!(first, again, "{q:?}");
        let n = again.len() as u64;
        eprintln!(
            "rows(0, 128) of {q:?}: {n} rows, {} allocations ({:.2} a row), {} B allocated",
            used.allocations,
            used.allocations as f64 / n.max(1) as f64,
            used.allocated
        );
        assert_eq!(n, 128, "{q:?}: a full page of rows");
        let most = n * ALLOCATIONS_PER_ROW + 256;
        assert!(
            used.allocations <= most,
            "{q:?}: {} allocations for {n} rows, over {most}",
            used.allocations
        );
        drop((first, again));
    }
}
