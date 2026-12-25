//! Memory of an index: heap bytes by part, and the process's resident and peak memory while it
//! builds, saves and opens.
//!
//!   cargo run --release -p index-core --example mem_bench -- --walk <directory> [--copies N]
//!   cargo run --release -p index-core --example mem_bench -- --synthetic <entries>
//!
//! The first form walks a real tree once and indexes it `N` times over, each copy under its own
//! folder at the root, so that a small machine can stand in for a large disk with real names.
//! The program builds a base, saves it, then runs itself again in a fresh process that only
//! opens the saved index (`--open <dir>`), so the open's peak is not hidden by the build's.
//!
//! `--keep` leaves the saved index in place and prints where, for timing `--open` alone.
//!
//! Prints only counts, bytes and times, never a name or a path.

use index_core::{Base, BuildOptions, EntryInput, Snapshot, Store, StoreOptions, NO_PARENT, SEP};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Instant, UNIX_EPOCH};

/// Resident memory and its peak in MiB (`testkit::bench::mem`). Zeroes where they cannot be
/// read.
fn rss() -> (f64, f64) {
    let m = testkit::bench::mem();
    let mib = |b: u64| b as f64 / (1 << 20) as f64;
    (mib(m.resident), mib(m.peak))
}

/// Return freed heap to the system where the allocator holds on to it, so that resident
/// memory after a step is what the step keeps, not what it once touched.
fn trim() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        extern "C" {
            fn malloc_trim(pad: usize) -> i32;
        }
        // SAFETY: glibc's malloc_trim takes any pad and only releases free memory.
        unsafe {
            malloc_trim(0);
        }
    }
}

fn stage(label: &str, t: Instant) {
    if std::env::var_os("NO_TRIM").is_none() {
        trim();
    }
    let (now, peak) = rss();
    println!(
        "{label:<22} {:>8.0} ms   rss {now:>8.1} MB   peak {peak:>8.1} MB",
        t.elapsed().as_secs_f64() * 1e3
    );
}

struct Walked {
    parent: u32,
    start: usize,
    end: usize,
    is_dir: bool,
    size: u64,
    modified: i64,
}

#[derive(Default)]
struct Walk {
    arena: Vec<u8>,
    found: Vec<Walked>,
}

fn walk(root: &Path) -> Walk {
    let mut w = Walk::default();
    let mut pending: Vec<(PathBuf, u32)> = vec![(root.to_path_buf(), NO_PARENT)];
    while let Some((dir, parent)) = pending.pop() {
        let Ok(listing) = std::fs::read_dir(&dir) else {
            continue;
        };
        for item in listing.flatten() {
            let Ok(ft) = item.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            let meta = item.metadata().ok();
            let os = item.file_name();
            let name = os.as_encoded_bytes();
            if name.is_empty() || name.contains(&0) || name.contains(&SEP) {
                continue;
            }
            let is_dir = ft.is_dir();
            let index = w.found.len() as u32;
            let start = w.arena.len();
            w.arena.extend_from_slice(name);
            w.found.push(Walked {
                parent,
                start,
                end: w.arena.len(),
                is_dir,
                size: match (&meta, is_dir) {
                    (Some(m), false) => m.len(),
                    _ => 0,
                },
                modified: meta
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs() as i64),
            });
            if is_dir {
                pending.push((item.path(), index));
            }
        }
    }
    w
}

/// `copies` copies of the walked tree, each under a folder `copyN` at the root.
fn copies<'a>(w: &'a Walk, labels: &'a [Vec<u8>]) -> Vec<EntryInput<'a>> {
    let n = w.found.len() as u32 + 1;
    let mut out = Vec::with_capacity(n as usize * labels.len());
    for label in labels {
        let top = out.len() as u32;
        out.push(EntryInput {
            parent: NO_PARENT,
            name: label,
            is_dir: true,
            size: 0,
            modified: 0,
        });
        for e in &w.found {
            out.push(EntryInput {
                parent: if e.parent == NO_PARENT {
                    top
                } else {
                    top + 1 + e.parent
                },
                name: &w.arena[e.start..e.end],
                is_dir: e.is_dir,
                size: e.size,
                modified: e.modified,
            });
        }
    }
    out
}

fn synthetic(n: usize) -> (Vec<u8>, Vec<(usize, usize)>) {
    let mut arena = Vec::new();
    let mut spans = Vec::with_capacity(n);
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    for i in 0..n {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let ext = ["rs", "txt", "png", "json", "md"][(x % 5) as usize];
        let start = arena.len();
        arena.extend_from_slice(format!("file{}_{}.{ext}", x % 50_000, i % 80).as_bytes());
        spans.push((start, arena.len()));
    }
    (arena, spans)
}

fn report_bytes(base: &Base) {
    let b = base.bytes();
    let mb = |v: usize| v as f64 / 1e6;
    println!("heap by part (MB)");
    for (k, v) in [
        ("dictionary", b.dictionary),
        ("name helpers", b.name_helpers),
        ("folders", b.folders),
        ("tree", b.tree),
        ("name ids", b.name_ids),
        ("flags", b.flags),
        ("size", b.size),
        ("modified", b.modified),
        ("postings", b.postings),
    ] {
        println!("  {k:<14} {:>8.1}", mb(v));
    }
    println!("  {:<14} {:>8.1}", "total", mb(b.total()));
}

fn open(dir: &Path) {
    let t = Instant::now();
    let (store, s): (Store, Arc<Snapshot>) =
        Store::open(dir, b"mem", StoreOptions::default()).expect("opens");
    stage("open", t);
    println!("rows {}", s.rows());
    drop(store);
    let t = Instant::now();
    drop(s);
    stage("dropped", t);
    let t = Instant::now();
    let r = Store::open_read(dir, b"mem").expect("reads");
    stage("open_read", t);
    drop(r);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let get = |k: &str| {
        args.iter()
            .position(|a| a == k)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    if let Some(d) = get("--open") {
        return open(Path::new(&d));
    }
    stage("start", Instant::now());
    let t = Instant::now();
    let walked;
    let labels: Vec<Vec<u8>>;
    let syn;
    let entries: Vec<EntryInput<'_>> = if let Some(root) = get("--walk") {
        let k: usize = get("--copies").and_then(|v| v.parse().ok()).unwrap_or(1);
        walked = walk(Path::new(&root));
        labels = (0..k).map(|i| format!("copy{i}").into_bytes()).collect();
        copies(&walked, &labels)
    } else {
        let n: usize = get("--synthetic")
            .and_then(|v| v.parse().ok())
            .unwrap_or(1_000_000);
        syn = synthetic(n);
        syn.1
            .iter()
            .enumerate()
            .map(|(i, &(a, b))| EntryInput {
                parent: if i < 20 {
                    NO_PARENT
                } else {
                    ((i / 20 - 1) / 4 * 20) as u32
                },
                name: &syn.0[a..b],
                is_dir: i % 20 == 0,
                size: (i * 37 % 100_000) as u64,
                modified: 1_700_000_000 + (i % 86_400) as i64,
            })
            .collect()
    };
    println!("entries {}", entries.len());
    stage("input", t);
    let t = Instant::now();
    let base = Base::build(&entries, &BuildOptions::default()).expect("builds");
    stage("build", t);
    report_bytes(&base);
    let dir = std::env::temp_dir().join(format!("dizzy-mem-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let t = Instant::now();
    let (store, s) =
        Store::create(&dir, b"mem", Arc::new(base), StoreOptions::default()).expect("saves");
    stage("save", t);
    drop((store, s, entries));
    let bytes: u64 = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().metadata().unwrap().len())
        .sum();
    println!("on disk {:.1} MB", bytes as f64 / 1e6);
    println!("--- fresh process");
    let st = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--open")
        .arg(&dir)
        .status()
        .expect("runs");
    assert!(st.success());
    if args.iter().any(|a| a == "--keep") {
        println!("kept in {}", dir.display());
    } else {
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

testkit::global_allocator!();
