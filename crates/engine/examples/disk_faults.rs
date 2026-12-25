//! Read errors from a real disk: what a saved index does when the device fails a read of one
//! of its pages. Run by `scripts/slowdisk.sh faults` on a Linux block device that fails the
//! chosen blocks (dm-dust), and by the `bench` workflow. See docs/perf/benches.md.
//!
//! ```text
//! cargo run --profile gate -p engine --example disk_faults -- <store dir> trace
//! cargo run --profile gate -p engine --example disk_faults -- <store dir> check <clean|damaged>
//! ```
//!
//! Both open the store with its rows on disk, as under a memory limit, and run the same
//! queries (first screens, counts, sorts), each with the pager's cache cleared first.
//!
//! - `trace` prints `read<TAB>file<TAB>offset<TAB>length` for every read of a saved file the
//!   queries made after the store was open: the pages a bad block can be put under.
//! - `check` prints `damaged<TAB>true|false`, `open<TAB>ok|error: ...` and the pager's
//!   counts. It exits 1 when the outcome is not the one expected: `clean` wants every query
//!   to finish with the pager undamaged; `damaged` wants every query to finish with the pager
//!   damaged (a failed read is handed out as a clamped page and marks it), or the store to
//!   refuse to open with an error. A panic anywhere is a failure in both.

use engine::{Engine, Sort, SortBy};
use index_core::{RowPlace, Store, StoreOptions, WriterOptions};
use std::path::PathBuf;

const QUERIES: &[&str] = &[
    "e",
    "con",
    "config",
    "*.rs",
    "file: lib",
    "lib !test",
    "size:>10mb",
    "dm:2025",
    "type:image",
    "size:>1mb lib",
];

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let (dir, mode, want) = match a.as_slice() {
        [d, m] if m == "trace" => (PathBuf::from(d), "trace", ""),
        [d, m, w] if m == "check" && (w == "clean" || w == "damaged") => {
            (PathBuf::from(d), "check", w.as_str())
        }
        _ => {
            eprintln!("usage: disk_faults <store dir> trace | check <clean|damaged>");
            std::process::exit(2);
        }
    };
    let mut opt = StoreOptions::default();
    opt.rows = RowPlace::Disk;
    let (store, s) = match Store::open(&dir, b"bench", opt) {
        Ok(x) => x,
        Err(e) => {
            println!("open\terror: {e:?}");
            // A device error at open must come back as an error, never as a crash.
            std::process::exit(if want == "damaged" { 0 } else { 1 });
        }
    };
    println!("open\tok");
    let pager = store.pager().clone();
    let engine = Engine::new(vec![PathBuf::from("/")]);
    let _feed = engine.install_snapshot((*s).clone(), WriterOptions::default());
    s.warm();

    if mode == "trace" {
        index_core::trace_reads(true);
    }
    let sorts = [
        Sort::default(),
        Sort {
            by: SortBy::Size,
            descending: true,
        },
        Sort {
            by: SortBy::Modified,
            descending: true,
        },
    ];
    let mut rows = 0;
    for q in QUERIES {
        for sort in sorts {
            pager.clear();
            let Ok(h) = engine.search(q, sort) else {
                continue;
            };
            rows += h.rows(0, 30).len();
            let _ = h.count();
            let _ = h.type_counts();
        }
    }
    if mode == "trace" {
        for (file, at, len) in index_core::trace_reads(false) {
            let name = file
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            println!("read\t{name}\t{at}\t{len}");
        }
        return;
    }
    let damaged = pager.damaged();
    println!("rows\t{rows}");
    println!("damaged\t{damaged}");
    println!("pager\t{:?}", pager.stats());
    if damaged != (want == "damaged") {
        eprintln!("expected the pager to be {want}");
        std::process::exit(1);
    }
}

testkit::global_allocator!();
