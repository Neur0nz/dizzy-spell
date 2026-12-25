//! Hard drive mode: a saved index opened as from a hard drive, against
//! the usual opening, with the disk time a hard drive would take modeled from the reads made.
//!
//! ```text
//! cargo run --profile gate -p engine --example perf -- save <source> 20000000 <work>
//! cargo run --profile gate -p engine --example hdd_bench -- <work>/store <usual|hard> [--packed] [--names ram|compressed|auto] [--limit MB] [--seek-ms 8] [--mb-s 150]
//! ```
//!
//! The store's files are dropped from the operating system's file cache first
//! (`testkit::bench::drop_file_cache`, Linux and Windows), then the opening runs with every read of a saved file
//! recorded (`index_core::trace_reads`). The model charges a seek (`--seek-ms`, 8 ms) to each
//! read that does not start where the last one ended in the same file, and the bytes at
//! `--mb-s` (150 MB/s): reads from parallel lanes interleave in the trace as they would at
//! the disk's head. Then the queries of `paged_bench` run (first screen, count, type counts),
//! still traced: on a hard drive no search may read a page of the index after opening. The
//! digest of what they found must be the same in every mode.
//!
//! Output lines: `open_ms`, `open.reads`, `open.bytes_mb`, `open.seeks`, `open.disk_model_ms`,
//! `open.device_model_ms` (the opening's timed trace replayed through the shared device model,
//! `DISK_MODEL` or the `hdd` preset, docs/perf/device-model.md; `TRACE_OUT=<file>` saves the
//! trace for `disk_replay`), `search.reads` (reads of saved files by all queries),
//! `search.device_model_ms`, `pager.misses`, `pager.reads` (positioned reads, bytes, most in
//! flight, read-ahead wasted), `results.digest`, `rss_anon_mb`.

use engine::{Engine, Sort, SortBy};
use index_core::{NamePlace, RowPlace, Store, StoreOptions, WriterOptions};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::Instant;
use testkit::bench;

const QUERIES: &[&str] = &[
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
    "size:>10mb",
    "size:>1gb",
    "dm:2025",
    "type:image",
    "size:>1mb lib",
    "file: size:<1k e",
];

const SORTED: &[&str] = &["", "lib", "con", "size:>1mb"];

/// Reads, bytes, seeks and modeled milliseconds of a trace.
fn model(trace: &[(PathBuf, u64, u64)], seek_ms: f64, mb_s: f64) -> (usize, u64, usize, f64) {
    let mut last: Option<(&Path, u64)> = None;
    let (mut bytes, mut seeks) = (0u64, 0usize);
    for (f, at, len) in trace {
        if last != Some((f.as_path(), *at)) {
            seeks += 1;
        }
        bytes += len;
        last = Some((f.as_path(), at + len));
    }
    let ms = seeks as f64 * seek_ms + bytes as f64 / (mb_s * 1e6) * 1e3;
    (trace.len(), bytes, seeks, ms)
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    if a.len() < 2 {
        eprintln!("usage: hdd_bench <store dir> <usual|hard> [--packed] [--names ram|compressed|auto] [--limit MB] [--seek-ms 8] [--mb-s 150]");
        std::process::exit(2);
    }
    let dir = PathBuf::from(&a[0]);
    let mut opt = StoreOptions::default();
    opt.rows = RowPlace::Ram;
    opt.names = NamePlace::Ram;
    opt.hard_drive = a[1] == "hard";
    let (mut seek_ms, mut mb_s) = (8.0, 150.0);
    let mut rest = a[2..].iter();
    while let Some(x) = rest.next() {
        let mut val = || rest.next().expect("a value").clone();
        match x.as_str() {
            "--packed" => opt.packed = true,
            "--names" => {
                opt.names = match val().as_str() {
                    "compressed" => NamePlace::Compressed,
                    "auto" => NamePlace::Auto,
                    _ => NamePlace::Ram,
                }
            }
            "--limit" => opt.memory_limit = val().parse::<u64>().ok().map(|mb| mb << 20),
            "--seek-ms" => seek_ms = val().parse().expect("a number"),
            "--mb-s" => mb_s = val().parse().expect("a number"),
            other => panic!("unknown argument {other}"),
        }
    }

    engine::tune_allocator();
    bench::drop_file_cache(&dir).expect("drops the files from the file cache");
    index_core::trace_reads(true);
    let t = Instant::now();
    let (store, s) = Store::open(&dir, b"bench", opt).expect("opens");
    let open_ms = t.elapsed().as_secs_f64() * 1e3;
    let timed = index_core::trace_reads_timed(true);
    let trace: Vec<(PathBuf, u64, u64)> = timed
        .iter()
        .map(|r| (r.file.clone(), r.at, r.len))
        .collect();
    let (reads, bytes, seeks, disk_ms) = model(&trace, seek_ms, mb_s);
    println!("open_ms\t{open_ms:.1}");
    println!("open.reads\t{reads}");
    println!("open.bytes_mb\t{:.1}", bytes as f64 / 1e6);
    println!("open.seeks\t{seeks}");
    println!("open.disk_model_ms\t{disk_ms:.0}");
    // The same reads through the shared device model (docs/perf/device-model.md), each
    // thread's reads in order after the one before, with the gaps they left: `DISK_MODEL`, or
    // the hard drive preset.
    let spec = index_core::DeviceSpec::from_env()
        .expect("DISK_MODEL or SIM_US")
        .unwrap_or(index_core::DeviceSpec::preset("hdd").expect("a preset"));
    let r = index_core::replay(&spec, &timed, false);
    println!(
        "open.device_model_ms\t{:.0}\trecorded {:.0}\t{spec}",
        r.modeled_ns as f64 / 1e6,
        r.recorded_ns as f64 / 1e6
    );
    if let Ok(out) = std::env::var("TRACE_OUT") {
        let mut f = std::fs::File::create(&out).expect("creates TRACE_OUT");
        index_core::write_trace(&mut f, &timed).expect("writes the trace");
        println!("open.trace\t{out}");
    }
    println!(
        "names\t{}",
        if s.base().names().dictionary().is_compressed() {
            "compressed"
        } else {
            "raw"
        }
    );

    let pager = store.pager().clone();
    let engine = Engine::new(vec![PathBuf::from("/")]);
    let feed = engine.install_snapshot((*s).clone(), WriterOptions::default());
    s.warm();
    let mut digest = DefaultHasher::new();
    let mut run = |text: &str, sort: Sort| {
        let t = Instant::now();
        let Ok(h) = engine.search(text, sort) else {
            return;
        };
        let rows = h.rows(0, 30);
        let first = t.elapsed().as_secs_f64() * 1e3;
        let n = h.count();
        let tabs = h.type_counts();
        for r in &rows {
            format!("{r:?}").hash(&mut digest);
        }
        n.hash(&mut digest);
        format!("{tabs:?}").hash(&mut digest);
        let label = match (sort.by, sort.descending) {
            (SortBy::Name, false) => text.to_string(),
            (b, d) => format!("{text} sort={b:?}{}", if d { " desc" } else { "" }),
        };
        println!("query\t{label}\t{first:.2}\t{n}");
    };
    for q in QUERIES {
        run(q, Sort::default());
    }
    for q in SORTED {
        for by in [SortBy::Size, SortBy::Modified] {
            run(
                q,
                Sort {
                    by,
                    descending: true,
                },
            );
        }
    }
    let after_timed = index_core::trace_reads_timed(false);
    let after: Vec<(PathBuf, u64, u64)> = after_timed
        .iter()
        .map(|r| (r.file.clone(), r.at, r.len))
        .collect();
    let (sr, sb, _, _) = model(&after, seek_ms, mb_s);
    println!("search.reads\t{sr}\t{:.1} MB", sb as f64 / 1e6);
    println!(
        "search.device_model_ms\t{:.0}",
        index_core::replay(&spec, &after_timed, false).modeled_ns as f64 / 1e6
    );
    let st = pager.stats();
    println!("pager.misses\t{}", st.misses);
    println!(
        "pager.reads\t{}\t{:.1} MB\tmax in flight {}\twasted {}",
        st.reads,
        st.bytes as f64 / 1e6,
        st.max_in_flight,
        st.wasted
    );
    println!("results.digest\t{:016x}", digest.finish());
    println!("rss_anon_mb\t{:.0}", bench::mem().anon as f64 / 1e6);
    drop(feed);
    engine.shutdown();
}

testkit::global_allocator!();
