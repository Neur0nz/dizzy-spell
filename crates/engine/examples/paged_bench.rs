//! The row side on disk: first screens, scoped searches, sorts and counts
//! read cold through the pager, against the same index all in RAM.
//!
//! ```text
//! cargo run --release -p engine --example perf -- save <source> 20000000 <work>
//! cargo run --release -p engine --example paged_bench -- <work>/store <ram|disk|auto> <limit MB|none> [--names ram|compressed|auto] [--packed] [--typing-only] [scope...]
//! ```
//!
//! `auto` also packs the index when, its rows and names placed, it would leave less than
//! `MIN_CACHE` of the limit for the page cache (`StoreOptions::pack_to_fit`, as the app's Auto).
//! `--names` says how the names are held (`NamePlace`; auto by default: compressed when what
//! stays in RAM is larger than the limit). Typing: words typed a key at a
//! time from a cold start (pager, decoded name pages and file cache cleared before each word),
//! each keystroke timed as the window paints it (a handle and its first 30 rows with paths),
//! with p50, p95 and max over all keystrokes. `--typing-only` skips the rest.
//!
//! Each query runs cold: the pager's cache is cleared and the store's files are dropped from
//! the operating system's file cache (`testkit::bench::drop_file_cache`; on Windows the pager
//! reads unbuffered, so clearing it is what makes a read cold), then
//! the window's first screen is timed (a handle and its first 30 rows with paths), then the
//! count and the type-tab counts, then the first screen again warm. Pages read from disk per
//! phase come from the pager's counters.
//!
//! Output: one line per query, `class<TAB>query<TAB>cold first screen ms<TAB>pages<TAB>count
//! ms<TAB>count pages<TAB>warm first screen ms<TAB>matches<TAB>rows shown<TAB>pages read ahead
//! (first screen)<TAB>pages read ahead (count)<TAB>pages read ahead and evicted unread (both)`,
//! then a `<class>.reads` line: the positioned reads issued, the pages they read, the most reads
//! in flight at once, and the simulated device's time for the first screen and for the count
//! (`DISK_MODEL=...,virtual`, docs/perf/device-model.md; 0 without a device). For the `sorted`
//! class also a `sorted.keep` line: every match kept (`Handle::keep`), cold, and its pages. By
//! marks only when the store keeps the flags (`PERF_FLAGS=1 perf save`). Then memory
//! lines: the budget's tags, the index's parts, and the process and its heap
//! (`testkit::bench::memory_lines`) at four points: `mem.open` (opened and warmed),
//! `mem.queries` (after every query), `mem.idle` (after `IDLE_MS`, default 2000, of nothing:
//! mimalloc returns freed pages after its purge delay) and `mem.trimmed` (after
//! `testkit::bench::trim`: what the allocator was keeping); and the pager's counters.
//! Runs with the app's allocator settings and idle trim (`engine::tune_allocator`);
//! `BENCH_MALLOC=default` keeps glibc's own and starts no trim. `MALLOC_TRIM=1` trims before
//! every point. `MEM_EACH=1` also prints, on stderr after each
//! query, the resident size, the heap in use and kept free, and what the query allocated (its
//! peak, MB and allocations, counted by `testkit::alloc::Counting`, this bench's allocator
//! unless built with `mimalloc`), for its first screen, its counts, and a fetch of 128 rows
//! from the warm handle (also the rows fetched and the fetch's time in µs: one fetch, the
//! handle's first past its first screen, so the query's run is in it). See
//! docs/perf/memory.md.

use engine::{Engine, Sort, SortBy};
use index_core::{NamePlace, RowPlace, Store, StoreOptions, Tag, WriterOptions};
use std::path::PathBuf;
use std::time::Instant;
use testkit::bench;

const NAMES: &[&str] = &[
    "e",
    "re",
    "con",
    "config",
    "main.rs",
    "libstdc",
    "zzqqxj",
    "*.rs",
    "ext:so",
    "file: lib",
    "folder: src",
    "lib so",
    "lib !test",
    "type:code main",
];

const FILTERS: &[&str] = &[
    "size:>10mb",
    "size:>1gb",
    "dm:2025",
    "type:image",
    "size:>1mb lib",
    "file: size:<1k e",
];

const SORTED: &[&str] = &["", "lib", "con", "size:>1mb"];

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 3 {
        eprintln!("usage: paged_bench <store dir> <ram|disk|auto> <limit MB|none> [scope...]");
        std::process::exit(2);
    }
    let dir = PathBuf::from(&a[0]);
    let mut opt = StoreOptions::default();
    opt.rows = match a[1].as_str() {
        "ram" => RowPlace::Ram,
        "disk" => RowPlace::Disk,
        _ => RowPlace::Auto,
    };
    // As the app's Auto profile: packed when, rows and names placed, the index would leave
    // less than `MIN_CACHE` of the limit.
    opt.pack_to_fit = a[1] == "auto";
    opt.memory_limit = a[2].parse::<u64>().ok().map(|mb| mb << 20);
    let mut rest = a[3..].iter();
    let mut scopes: Vec<String> = Vec::new();
    let mut typing_only = false;
    while let Some(x) = rest.next() {
        match x.as_str() {
            "--names" => {
                opt.names = match rest.next().map(String::as_str) {
                    Some("ram") => NamePlace::Ram,
                    Some("compressed") => NamePlace::Compressed,
                    _ => NamePlace::Auto,
                }
            }
            "--typing-only" => typing_only = true,
            "--packed" => opt.packed = true,
            _ => scopes.push(x.clone()),
        }
    }

    // As the app does (glibc keeps large freed blocks otherwise); `BENCH_MALLOC=default`
    // keeps glibc's own settings and starts no idle trim, to compare.
    if bench::malloc_as_app() {
        engine::tune_allocator();
    }
    let before = bench::mem().anon;
    let t = Instant::now();
    let (store, s) = Store::open(&dir, b"bench", opt).expect("opens");
    let open_ms = t.elapsed().as_secs_f64() * 1e3;
    let pager = store.pager().clone();
    let engine = Engine::new(vec![PathBuf::from("/")]);
    let feed = engine.install_snapshot((*s).clone(), WriterOptions::default());
    // The warm-up the engine runs after opening (count tables, sides), so that queries time
    // the row side and not lazily built name tables.
    let (at_open, t) = (s.bytes().total(), Instant::now());
    s.warm();
    println!("open_ms\t{open_ms:.1}");
    println!(
        "warm_ms\t{:.1}\t(index {:.1} MB at open, {:.1} MB warm)",
        t.elapsed().as_secs_f64() * 1e3,
        at_open as f64 / 1e6,
        s.bytes().total() as f64 / 1e6
    );
    phase("open");
    each("open");
    let names = s.base().names();
    println!(
        "names\t{}",
        if names.dictionary().is_compressed() {
            "compressed"
        } else {
            "raw"
        }
    );
    println!(
        "layout\trows {}\t{}",
        if s.base().rows_on_disk() {
            "on disk"
        } else {
            "in RAM"
        },
        if s.base().is_packed() {
            "packed"
        } else {
            "plain"
        }
    );

    // `DISK_MODEL=<preset or spec>` (or the old `SIM_US=<latency>`) models a device instead of
    // this machine's disk (docs/perf/device-model.md): the files stay in the OS cache and
    // every pager read goes through one simulated device, sleeping, or with `,virtual` adding
    // up its time without sleeping (the `model_*` columns). Applies to typing too.
    let sim = index_core::DeviceSpec::from_env().expect("DISK_MODEL or SIM_US");
    if let Some(spec) = sim {
        pager.set_device(Some(spec));
        println!("device\t{spec}");
    }
    // `TRACE_OUT=<file>`: record every read of the store from here on, timed, for
    // `disk_replay` (on a real disk, a trace to check the model against).
    let trace_out = std::env::var("TRACE_OUT").ok();
    if trace_out.is_some() {
        index_core::trace_reads_timed(true);
    }
    // Typing: every keystroke as the window paints it.
    let mut keys: Vec<f64> = Vec::new();
    println!("typing\tword\tper keystroke ms (first screen)");
    for w in TYPED {
        pager.clear();
        names.clear_name_cache();
        if sim.is_none() {
            bench::drop_file_cache(&dir).expect("drops the files from the file cache");
        }
        let mut per = Vec::new();
        for i in 1..=w.len() {
            let t = Instant::now();
            let h = engine.search(&w[..i], Sort::default()).expect("searches");
            let _ = std::hint::black_box(h.rows(0, 30));
            per.push(t.elapsed().as_secs_f64() * 1e3);
        }
        println!(
            "typing\t{w}\t{}",
            per.iter()
                .map(|x| format!("{x:.2}"))
                .collect::<Vec<_>>()
                .join(" ")
        );
        keys.extend(per);
        each(&format!("typing {w}"));
    }
    keys.sort_by(f64::total_cmp);
    let at = |q: f64| keys[((keys.len() - 1) as f64 * q).round() as usize];
    println!(
        "typing.paint\tp50 {:.2}\tp95 {:.2}\tmax {:.2}\tms over {} keystrokes",
        at(0.5),
        at(0.95),
        at(1.0),
        keys.len()
    );
    if typing_only {
        phase("queries");
        report(&pager, &s, before);
        idle_and_trim();
        drop(feed);
        engine.shutdown();
        return;
    }

    // `READ_AHEAD=0` turns the queries' read-ahead off, to compare.
    if std::env::var("READ_AHEAD").is_ok_and(|v| v == "0") {
        pager.set_read_ahead(false);
        println!("read_ahead\toff");
    }
    let run = |class: &str, text: &str, sort: Sort| {
        let label = match (sort.by, sort.descending) {
            (SortBy::Name, false) => text.to_string(),
            (b, d) => format!("{text} sort={b:?}{}", if d { " desc" } else { "" }),
        };
        // `ONLY=<label>` runs just that query (for tracing one).
        if std::env::var("ONLY").is_ok_and(|o| o != label) {
            return;
        }
        pager.clear();
        if sim.is_none() {
            bench::drop_file_cache(&dir).expect("drops the files from the file cache");
        }
        if let Some(d) = pager.device() {
            d.settle();
        }
        pager.reset_max_in_flight();
        let s0 = pager.stats();
        let m0 = pager.stats().misses;
        let w0 = pager.stats().wasted;
        let p0 = pager.stats().prefetched;
        let c0 = count_start();
        let t = Instant::now();
        let Ok(h) = engine.search(text, sort) else {
            return;
        };
        let rows = h.rows(0, 30);
        let first = t.elapsed().as_secs_f64() * 1e3;
        let s1 = pager.stats();
        let first_alloc = count_end(c0);
        let c0 = count_start();
        let m1 = pager.stats().misses;
        let p1 = pager.stats().prefetched;
        let t = Instant::now();
        let n = h.count();
        let _ = h.type_counts();
        let count = t.elapsed().as_secs_f64() * 1e3;
        let count_alloc = count_end(c0);
        let m2 = pager.stats().misses;
        let p2 = pager.stats().prefetched;
        let w2 = pager.stats().wasted;
        let s2 = pager.stats();
        let t = Instant::now();
        let h2 = engine.search(text, sort).expect("searches");
        let _ = h2.rows(0, 30);
        let warm = t.elapsed().as_secs_f64() * 1e3;
        // `MEM_EACH=1`: then a fetch of 128 rows from the warm handle, as the window fetches a
        // page of rows when scrolled: its allocations and time.
        let fetch = if each_on() {
            let c0 = count_start();
            let t = Instant::now();
            let r = h2.rows(0, 128);
            let us = t.elapsed().as_secs_f64() * 1e6;
            let a = count_end(c0);
            format!("{a}\t{}\t{us:.0}", r.len())
        } else {
            String::new()
        };
        println!(
            "{class}\t{label}\t{first:.2}\t{}\t{count:.2}\t{}\t{warm:.2}\t{n}\t{}\t{}\t{}\t{}",
            m1 - m0,
            m2 - m1,
            rows.len(),
            p1 - p0,
            p2 - p1,
            w2 - w0
        );
        let ms = |a: u64, b: u64| (b - a) as f64 / 1e6;
        println!(
            "{class}.reads\t{label}\t{}\t{}\t{}\t{:.2}\t{:.2}",
            s2.reads - s0.reads,
            (s2.bytes - s0.bytes) / 4096,
            s2.max_in_flight,
            ms(s0.device_ns, s1.device_ns),
            ms(s1.device_ns, s2.device_ns),
        );
        if class == "sorted" {
            pager.clear();
            if sim.is_none() {
                bench::drop_file_cache(&dir).expect("drops the files from the file cache");
            }
            let m0 = pager.stats().misses;
            let t = Instant::now();
            h2.keep();
            println!(
                "{class}.keep\t{label}\t{:.2}\t{}",
                t.elapsed().as_secs_f64() * 1e3,
                pager.stats().misses - m0
            );
        }
        drop((h, h2, rows));
        each(&format!("{label}\t{first_alloc}\t{count_alloc}\t{fetch}"));
    };
    println!(
        "class\tquery\tcold_ms\tpages\tcount_ms\tcount_pages\twarm_ms\tmatches\tshown\tread_ahead\tcount_read_ahead\twasted"
    );
    println!("class.reads\tquery\treads\tread_pages\tmax_in_flight\tmodel_cold_ms\tmodel_count_ms");
    println!("class.keep\tquery\tkeep_ms\tkeep_pages");
    for q in NAMES {
        run("name", q, Sort::default());
    }
    for scope in &scopes {
        for rest in ["", " lib", " e", " size:>1mb"] {
            run("in", &format!("in:{scope}{rest}"), Sort::default());
        }
        for by in [SortBy::Size, SortBy::Modified] {
            run(
                "in",
                &format!("in:{scope}"),
                Sort {
                    by,
                    descending: true,
                },
            );
        }
    }
    for q in FILTERS {
        run("filter", q, Sort::default());
    }
    for q in SORTED {
        for (by, descending) in [
            (SortBy::Path, false),
            (SortBy::Size, true),
            (SortBy::Modified, true),
            (SortBy::Type, false),
            (SortBy::Extension, false),
            (SortBy::Marks, true),
        ] {
            if !s.attrs().contains(by.needs()) {
                continue;
            }
            run("sorted", q, Sort { by, descending });
        }
    }
    phase("queries");
    report(&pager, &s, before);
    if let Some(out) = trace_out {
        let trace = index_core::trace_reads_timed(false);
        let mut f = std::fs::File::create(&out).expect("creates TRACE_OUT");
        index_core::write_trace(&mut f, &trace).expect("writes the trace");
        println!("trace\t{out}\t{} reads", trace.len());
    }
    idle_and_trim();
    drop(feed);
    engine.shutdown();
}

/// `MEM_EACH=1`: after each query, a line on stderr with the process's resident memory, the
/// heap in use, the allocator's freed memory kept and its arenas, to see which query leaves
/// memory behind; for a query also, for its first screen and then its counts, the peak above
/// where it started (MB), the MB allocated and the number of allocations.
fn each(label: &str) {
    if each_on() {
        let (m, h) = (bench::mem(), bench::heap());
        eprintln!(
            "mem_each\t{label}\t{:.1}\t{:.1}\t{:.1}\t{}",
            m.resident as f64 / 1e6,
            h.in_use as f64 / 1e6,
            h.free as f64 / 1e6,
            h.arenas
        );
    }
}

fn each_on() -> bool {
    std::env::var("MEM_EACH").is_ok_and(|v| v == "1")
}

/// The process's memory and the allocator's at one point of the run, trimmed first when
/// `MALLOC_TRIM=1`.
fn phase(name: &str) {
    if bench::trim_if_asked() {
        println!("mem.{name}.trimmed_first\t1\tMALLOC_TRIM");
    }
    for l in bench::memory_lines(&format!("mem.{name}")) {
        println!("{l}");
    }
}

/// After the queries and `report` (whose `rss_anon` and budget lines are as the queries left
/// them): `mem.idle` after `IDLE_MS` of nothing, then a trim and `mem.trimmed`.
fn idle_and_trim() {
    let idle = std::env::var("IDLE_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2000);
    std::thread::sleep(std::time::Duration::from_millis(idle));
    phase("idle");
    let t = Instant::now();
    bench::trim();
    println!("mem.trim_ms\t{:.1}\tms", t.elapsed().as_secs_f64() * 1e3);
    for l in bench::memory_lines("mem.trimmed") {
        println!("{l}");
    }
}

/// Words typed a key at a time.
const TYPED: &[&str] = &[
    "config",
    "readme",
    "makefile",
    "kernel",
    "driver",
    "test_",
    "string.h",
    "system32",
    "explorer",
    "microsoft",
    "setup.exe",
    "IMG_2019",
    "report",
    "zzqqxj",
];

fn report(pager: &index_core::Pager, s: &index_core::Snapshot, before: u64) {
    let b = pager.budget();
    for t in Tag::ALL {
        println!("budget.{}\t{:.1}\tMB", t.name(), b.used(t) as f64 / 1e6);
    }
    println!(
        "budget.limit\t{}\tMB",
        b.limit()
            .map_or("none".into(), |l| format!("{:.1}", l as f64 / 1e6))
    );
    println!("index.bytes\t{:.1}\tMB", s.bytes().total() as f64 / 1e6);
    let b = s.base().bytes();
    println!(
        "index.names\t{:.1}\tMB (dictionary {:.1}, helpers {:.1})",
        (b.dictionary + b.name_helpers) as f64 / 1e6,
        b.dictionary as f64 / 1e6,
        b.name_helpers as f64 / 1e6
    );
    println!(
        "index.parts\tdict {:.1} helpers {:.1} folders {:.1} tree {:.1} name_ids {:.1} flags {:.1} size {:.1} modified {:.1} extra {:.1} postings {:.1}\tMB",
        b.dictionary as f64 / 1e6,
        b.name_helpers as f64 / 1e6,
        b.folders as f64 / 1e6,
        b.tree as f64 / 1e6,
        b.name_ids as f64 / 1e6,
        b.flags as f64 / 1e6,
        b.size as f64 / 1e6,
        b.modified as f64 / 1e6,
        b.extra as f64 / 1e6,
        b.postings as f64 / 1e6
    );
    println!(
        "rss_anon\t{:.1}\tMB (before open {:.1})",
        bench::mem().anon as f64 / 1e6,
        before as f64 / 1e6
    );
    let st = pager.stats();
    println!("pager\t{st:?}");
    println!(
        "pager.reads\t{}\t{:.1} MB\tmax in flight {}\twasted {}",
        st.reads,
        st.bytes as f64 / 1e6,
        st.max_in_flight,
        st.wasted
    );
    if let Some(d) = pager.device() {
        println!(
            "device.model_ms\t{:.1}\t{}",
            st.device_ns as f64 / 1e6,
            d.spec()
        );
    }
}

testkit::global_allocator!();

/// Without an allocator feature, the system allocator counted: `MEM_EACH=1` prints what each
/// query allocated (zeros with one).
#[cfg_attr(not(any(feature = "mimalloc", feature = "jemalloc")), global_allocator)]
static COUNTED: testkit::alloc::Counting = testkit::alloc::Counting::new();

/// Start counting one step's allocations (`MEM_EACH=1`).
fn count_start() -> usize {
    COUNTED.reset();
    COUNTED.counts().current
}

/// Since `count_start`: the peak above where it started, MB allocated, and allocations.
fn count_end(start: usize) -> String {
    let c = COUNTED.counts();
    format!(
        "{:.2}/{:.1}/{}",
        c.peak.saturating_sub(start) as f64 / 1e6,
        c.allocated as f64 / 1e6,
        c.allocations
    )
}
