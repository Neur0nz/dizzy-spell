//! Time saving and opening a synthetic index: `cargo run --release -p index-core --example
//! store_bench -- <entries> [opens]`. Prints sizes and times only. With `opens`, the index is
//! opened that many more times, so that a profile of the run is mostly opening.
//!
//! `store_bench -- save <entries> <dir>` saves the index in `dir` and keeps it; `store_bench --
//! open <dir>` then opens it in a fresh process and prints the time and the resident memory
//! (`testkit::bench`, Linux and Windows), so that opening's memory is measured apart from
//! building's, and the data size (VmData on Linux, commit on Windows), which counts capacity
//! allocated but never touched, then the time of the audit that checks what opening did not
//! (`index_core::audit`).

use index_core::{Base, BuildOptions, EntryInput, Store, StoreOptions, NO_PARENT};
use std::sync::Arc;
use std::time::Instant;

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn trim() {
    extern "C" {
        fn malloc_trim(pad: usize) -> i32;
    }
    // SAFETY: glibc's malloc_trim takes a byte count and only returns free memory to the OS.
    unsafe {
        malloc_trim(0);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn trim() {}

/// `VmRSS:`, `VmHWM:` or `VmData:` as `/proc/self/status` writes it, from
/// `testkit::bench::mem` (Linux and Windows; "?" where it reads zero).
fn status(field: &str) -> String {
    let m = testkit::bench::mem();
    let b = match field {
        "VmHWM:" => m.peak,
        "VmData:" => m.commit,
        _ => m.resident,
    };
    if b == 0 {
        "?".into()
    } else {
        format!("{} kB", b / 1024)
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("open") {
        let dir = std::path::PathBuf::from(args.get(2).expect("store_bench open <dir>"));
        let t = Instant::now();
        let (store, s) = Store::open(&dir, b"bench", StoreOptions::default()).expect("opens");
        let ms = t.elapsed().as_secs_f64() * 1e3;
        let after = status("VmRSS:");
        trim();
        println!(
            "open       {ms:>8.0} ms ({} rows), resident {after} after, {} trimmed, peak {}, \
             data {} (committed: touched or not)",
            s.rows(),
            status("VmRSS:"),
            status("VmHWM:"),
            status("VmData:")
        );
        let t = Instant::now();
        let audited = index_core::audit(&s, &mut || true);
        println!(
            "audit      {:>8.0} ms on this thread: {audited:?}",
            t.elapsed().as_secs_f64() * 1e3
        );
        drop((store, s));
        return;
    }
    let keep = (args.get(1).map(String::as_str) == Some("save")).then(|| {
        args.get(3)
            .expect("store_bench save <entries> <dir>")
            .clone()
    });
    let n: usize = std::env::args()
        .nth(if keep.is_some() { 2 } else { 1 })
        .and_then(|a| a.parse().ok())
        .unwrap_or(1_000_000);
    // Groups of 20 entries under the first entry of an earlier group, which is a folder, four
    // groups to a folder. Names repeat across folders but never within one.
    let mut names: Vec<Vec<u8>> = Vec::with_capacity(n);
    let mut x = 0x2545_F491_4F6C_DD1Du64;
    for i in 0..n {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let ext = ["rs", "txt", "png", "json", "md"][(x % 5) as usize];
        names.push(format!("file{}_{}.{ext}", x % 50_000, i % 80).into_bytes());
    }
    let mut entries = Vec::with_capacity(n);
    for (i, name) in names.iter().enumerate() {
        let is_dir = i % 20 == 0;
        let parent = if i < 20 {
            NO_PARENT
        } else {
            ((i / 20 - 1) / 4 * 20) as u32
        };
        entries.push(EntryInput {
            parent,
            name,
            is_dir,
            size: if is_dir { 0 } else { (i * 37 % 100_000) as u64 },
            modified: 1_700_000_000 + (i % 86_400) as i64,
        });
    }
    let t = Instant::now();
    let base = Base::build(&entries, &BuildOptions::default()).expect("builds");
    println!("build      {:>8.0} ms", t.elapsed().as_secs_f64() * 1e3);
    let dir = keep.as_ref().map_or_else(
        || std::env::temp_dir().join(format!("dizzy-store-bench-{}", std::process::id())),
        std::path::PathBuf::from,
    );
    let _ = std::fs::remove_dir_all(&dir);
    let t = Instant::now();
    let (store, _s) =
        Store::create(&dir, b"bench", Arc::new(base), StoreOptions::default()).expect("saves");
    println!("save       {:>8.0} ms", t.elapsed().as_secs_f64() * 1e3);
    drop(store);
    let bytes: u64 = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().metadata().unwrap().len())
        .sum();
    println!("on disk    {:>8.1} MB for {n} entries", bytes as f64 / 1e6);
    if keep.is_some() {
        return;
    }
    let t = Instant::now();
    let (_store, s) = Store::open(&dir, b"bench", StoreOptions::default()).expect("opens");
    println!(
        "open       {:>8.0} ms ({} rows)",
        t.elapsed().as_secs_f64() * 1e3,
        s.rows()
    );
    drop((_store, s));
    let opens: usize = std::env::args()
        .nth(2)
        .and_then(|a| a.parse().ok())
        .unwrap_or(0);
    if opens > 0 {
        let t = Instant::now();
        for _ in 0..opens {
            drop(Store::open(&dir, b"bench", StoreOptions::default()).expect("opens"));
        }
        println!(
            "open x{opens}   {:>8.0} ms each",
            t.elapsed().as_secs_f64() * 1e3 / opens as f64
        );
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    let t = Instant::now();
    let _r = Store::open_read(&dir, b"bench").expect("reads");
    println!("open_read  {:>8.0} ms", t.elapsed().as_secs_f64() * 1e3);
    std::fs::remove_dir_all(&dir).unwrap();
}

testkit::global_allocator!();
