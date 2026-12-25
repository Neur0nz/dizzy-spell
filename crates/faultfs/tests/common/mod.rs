//! What the fault tests share: a saved index made from a synthetic tree, the queries run on
//! it, and a guard that turns a hang into a failure.

#![allow(dead_code)]

use engine::{Engine, Sort, SortBy};
use index_core::{
    Base, BuildOptions, EntryInput, Pager, RowPlace, Snapshot, Store, StoreOptions, WriterOptions,
    NO_PARENT,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub const ID: &[u8] = b"faults";

pub struct E {
    pub parent: u32,
    pub name: Vec<u8>,
    pub is_dir: bool,
    pub size: u64,
    pub modified: i64,
}

/// `n` entries under `/r`: names from a few words, numbers and extensions, so that the
/// queries below match many rows across many pages.
pub fn tree(seed: u64, n: usize) -> Vec<E> {
    let mut x = seed | 1;
    let mut next = move |m: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % m
    };
    let mut es = vec![
        E {
            parent: NO_PARENT,
            name: b"/".to_vec(),
            is_dir: true,
            size: 0,
            modified: 0,
        },
        E {
            parent: 0,
            name: b"r".to_vec(),
            is_dir: true,
            size: 0,
            modified: 0,
        },
    ];
    let words = [
        "config", "main", "lib", "test", "readme", "image", "photo", "data", "core", "util",
        "alpha", "zeta",
    ];
    let exts = ["", ".rs", ".txt", ".png", ".md", ".json"];
    let mut dirs = vec![1u32];
    while es.len() < n {
        let parent = dirs[next(dirs.len() as u64) as usize];
        let is_dir = next(8) == 0;
        let mut name = format!(
            "{}{}{}",
            words[next(words.len() as u64) as usize],
            es.len(),
            if is_dir {
                ""
            } else {
                exts[next(exts.len() as u64) as usize]
            }
        );
        if next(3) == 0 {
            name = format!("{}_{name}", words[next(words.len() as u64) as usize]);
        }
        if is_dir {
            dirs.push(es.len() as u32);
        }
        es.push(E {
            parent,
            name: name.into_bytes(),
            is_dir,
            size: if is_dir { 0 } else { next(50_000_000) },
            modified: 1_600_000_000 + next(100_000_000) as i64,
        });
    }
    es
}

/// Save the index of `tree(seed, n)` in `dir`, in segments of 8192 rows.
pub fn save_store(dir: &Path, seed: u64, n: usize) {
    let es = tree(seed, n);
    let inputs: Vec<EntryInput<'_>> = es
        .iter()
        .map(|e| EntryInput {
            parent: e.parent,
            name: &e.name,
            is_dir: e.is_dir,
            size: e.size,
            modified: e.modified,
        })
        .collect();
    let mut opt = BuildOptions::default();
    opt.segment_rows = 8192;
    let base = Base::build(&inputs, &opt).unwrap();
    let (store, snap) = Store::create(dir, ID, Arc::new(base), StoreOptions::default()).unwrap();
    drop(snap);
    drop(store);
}

/// Open the saved index in `dir` with its rows on disk, as under a memory limit.
pub fn open_disk(dir: &Path) -> (Store, Arc<Snapshot>) {
    let mut opt = StoreOptions::default();
    opt.rows = RowPlace::Disk;
    Store::open(dir, ID, opt).expect("opens")
}

/// An engine searching `snap`.
pub fn engine_on(snap: &Snapshot) -> Engine {
    let e = Engine::new(vec![PathBuf::from("/r")]);
    drop(e.install_snapshot(snap.clone(), WriterOptions::default()));
    e
}

pub const QUERIES: &[&str] = &[
    "con",
    "lib",
    "*.rs",
    "photo",
    "size:>10mb",
    "data_ !test",
    "file: zeta",
    "type:image",
];

pub const SORTS: [Sort; 3] = [
    Sort {
        by: SortBy::Name,
        descending: false,
    },
    Sort {
        by: SortBy::Size,
        descending: true,
    },
    Sort {
        by: SortBy::Modified,
        descending: true,
    },
];

/// Every query in every order, each read cold from the pager: its first 30 rows (path, size),
/// its count and its type counts, one line each.
pub fn answers(e: &Engine, pager: &Pager) -> Vec<String> {
    let mut out = Vec::new();
    for q in QUERIES {
        for sort in SORTS {
            pager.clear();
            let h = e.search(q, sort).expect("parses");
            let rows: Vec<String> = h
                .rows(0, 30)
                .into_iter()
                .map(|r| format!("{}:{}", r.path.display(), r.size))
                .collect();
            out.push(format!(
                "{q} {sort:?}: {} | count {} | {:?}",
                rows.join(","),
                h.count(),
                h.type_counts()
            ));
        }
    }
    out
}

/// Run `f` on a thread of its own and fail if it takes longer than `secs`: a read that never
/// returns would otherwise hang the test run.
pub fn within<T: Send + 'static>(secs: u64, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        let _ = tx.send(r);
    });
    match rx.recv_timeout(Duration::from_secs(secs)) {
        Ok(Ok(v)) => v,
        Ok(Err(p)) => std::panic::resume_unwind(p),
        Err(_) => panic!("did not finish within {secs} s"),
    }
}

/// The paged reads of `file` (its name) in a trace, past the header page.
pub fn reads_of(trace: &[(PathBuf, u64, u32)], prefix: &str) -> Vec<(PathBuf, u64, u32)> {
    trace
        .iter()
        .filter(|(p, at, _)| {
            *at >= 4096
                && p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with(prefix))
        })
        .cloned()
        .collect()
}
