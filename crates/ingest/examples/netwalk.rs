//! Time a walk at several thread counts, for latency-bound roots such as network shares:
//! `cargo run --release -p ingest --example netwalk -- <root> [threads...]`. A root on a network
//! file system lists as many folders at once as its latency allows, up to `remote_threads`
//! (256 unless set here with `r<n>`); `FIXED=1` keeps that many in flight from the start,
//! as walks did before they adapted. `ingest::tune_from_env` has more to set, such as the
//! size of the listing buffers.
//!
//! `REWALK=1` also times a share rescan of the unchanged tree, listing every folder and then
//! skipping unchanged ones. `RESTART=1` times the catch-up after a restart from a saved index
//! (saved to a temporary folder, closed and opened again), listing every folder as before
//! listed times were saved, then skipping unchanged ones, with the save's sizes.
use index_core::{
    BuildOptions, Change as Item, SendError, Store, StoreOptions, Writer, WriterOptions,
};
use std::sync::Mutex;
use std::time::Instant;

/// The index a skipping re-walk asks: items applied at once, on the calling thread.
struct Inline(Mutex<Writer>);

impl ingest::Sink for Inline {
    fn send(&self, item: Item) -> Result<(), SendError> {
        item(&mut *self.0.lock().unwrap());
        Ok(())
    }
}

fn main() {
    let mut a = std::env::args().skip(1);
    let root: std::path::PathBuf = a.next().expect("a root").into();
    let mut remote = None;
    let threads: Vec<usize> = a
        .filter_map(|t| match t.strip_prefix('r') {
            Some(r) => {
                remote = Some(r.parse().expect("a thread count"));
                None
            }
            None => Some(t.parse().expect("a thread count")),
        })
        .collect();
    let threads = if threads.is_empty() {
        vec![ingest::WalkOptions::default().threads]
    } else {
        threads
    };
    let fixed = std::env::var("FIXED").is_ok_and(|v| v == "1");
    ingest::tune_from_env();
    for t in threads {
        let opt = walk_options(t, remote, fixed);
        let n = opt.remote_threads;
        let flight = opt.flight.clone().unwrap();
        let s = Instant::now();
        // `TRACE=1`: the limit every 100 ms, to see the controller settle. `TRACE=tsv`: every
        // 250 ms on stderr, seconds, entries so far, entries a second since the last line, the
        // limit, listings in flight, and the base and last round's quartile in milliseconds.
        let done = std::sync::atomic::AtomicBool::new(false);
        let progress = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let mut opt = opt;
        opt.progress = Some(progress.clone());
        let trace = std::env::var("TRACE").unwrap_or_default();
        let w = std::thread::scope(|sc| {
            if trace == "1" {
                sc.spawn(|| {
                    let mut seen = Vec::new();
                    while !done.load(std::sync::atomic::Ordering::Relaxed) {
                        seen.push(flight.limit());
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    println!("limit every 100 ms: {seen:?}");
                });
            }
            if trace == "tsv" {
                sc.spawn(|| {
                    use std::sync::atomic::Ordering::Relaxed;
                    let ms = |d: Option<std::time::Duration>| {
                        d.map_or(String::from("-"), |d| {
                            format!("{:.2}", d.as_secs_f64() * 1e3)
                        })
                    };
                    eprintln!("secs\tentries\trate\tlimit\tin_flight\tbase_ms\tlast_ms");
                    let (mut at, mut was) = (Instant::now(), 0);
                    while !done.load(Relaxed) {
                        std::thread::sleep(std::time::Duration::from_millis(250));
                        let n = progress.load(Relaxed);
                        let f = flight.now();
                        let dt = at.elapsed().as_secs_f64();
                        at = Instant::now();
                        eprintln!(
                            "{:.2}\t{n}\t{:.0}\t{}\t{}\t{}\t{}",
                            s.elapsed().as_secs_f64(),
                            (n - was) as f64 / dt,
                            f.limit,
                            f.in_flight,
                            ms(f.base),
                            ms(f.last),
                        );
                        was = n;
                    }
                });
            }
            let w = ingest::walk(std::slice::from_ref(&root), &opt).unwrap();
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            w
        });
        let e = s.elapsed();
        println!(
            "threads {t:>3} (remote {n}{}): {} entries in {:.2} s, {:.0} entries/s, \
             in flight at the end {}, at most {}",
            if fixed { ", fixed" } else { "" },
            w.entries(),
            e.as_secs_f64(),
            w.entries() as f64 / e.as_secs_f64(),
            flight.limit(),
            flight.now().peak,
        );
    }
    if std::env::var_os("WATCHED").is_some() {
        let s = Instant::now();
        let w = ingest::Watcher::new(std::slice::from_ref(&root), &watch_options(remote, fixed))
            .unwrap();
        let walked = w.walk();
        println!(
            "watched walk: {} entries in {:.2} s, stats {:?}",
            walked.entries(),
            s.elapsed().as_secs_f64(),
            w.stats()
        );
    }
    if std::env::var_os("REWALK").is_some() {
        // A share rescan: the watcher listed the tree, and nothing changed since.
        let w = ingest::Watcher::new(std::slice::from_ref(&root), &watch_options(remote, fixed))
            .unwrap();
        let first = w.walk().snapshot(&BuildOptions::default()).unwrap();
        let index = Inline(Mutex::new(Writer::new(&first, WriterOptions::default())));
        for skip in [false, true] {
            let s = Instant::now();
            let walked = if skip {
                w.walk_skipping_unchanged(&index)
            } else {
                w.walk()
            };
            println!(
                "re-walk, skipping unchanged {skip}: {} entries in {:.2} s, skipped {}",
                walked.entries(),
                s.elapsed().as_secs_f64(),
                w.stats()
                    .unchanged_skipped
                    .load(std::sync::atomic::Ordering::Relaxed)
            );
        }
    }
    if std::env::var_os("RESTART").is_some() {
        restart(&root, &|| watch_options(remote, fixed));
    }
}

/// The walk's options with `threads` threads, `remote` (or the default) on a share, and the
/// share's controller: fixed at `remote` with `FIXED=1`, else adapting from `START`.
fn walk_options(threads: usize, remote: Option<usize>, fixed: bool) -> ingest::WalkOptions {
    let mut opt = ingest::WalkOptions::default();
    opt.threads = threads;
    if let Some(r) = remote {
        opt.remote_threads = r;
    }
    let n = opt.remote_threads;
    opt.flight = Some(std::sync::Arc::new(if fixed {
        ingest::Flights::new(n, n, n)
    } else {
        ingest::Flights::new(ingest::START, 1, n)
    }));
    opt
}

/// The watcher's options for `WATCHED`, `REWALK` and `RESTART`, with `r<n>` and `FIXED=1`
/// applied as for the timed walks. `FIXED=1` fixes the listings' controller only; the
/// watcher's own controller for polling shares still adapts, up to `r<n>`.
fn watch_options(remote: Option<usize>, fixed: bool) -> ingest::WatchOptions {
    let mut opt = ingest::WatchOptions::default();
    opt.walk = walk_options(opt.walk.threads, remote, fixed);
    opt
}

/// Bytes of the files in `dir` whose names start with `prefix`.
fn bytes_of(dir: &std::path::Path, prefix: &str) -> u64 {
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
        .map(|e| e.metadata().unwrap().len())
        .sum()
}

/// This process's CPU time so far, user and system, in seconds (Linux; 0 elsewhere).
fn cpu_seconds() -> f64 {
    let Ok(s) = std::fs::read_to_string("/proc/self/stat") else {
        return 0.0;
    };
    // After the command name in parentheses: fields 14 and 15 are utime and stime, in ticks.
    let rest = &s[s.rfind(')').map_or(0, |i| i + 2)..];
    let f: Vec<&str> = rest.split(' ').collect();
    let ticks: f64 = f[11].parse::<f64>().unwrap_or(0.0) + f[12].parse::<f64>().unwrap_or(0.0);
    ticks / 100.0
}

/// See `RESTART` above.
/// `opt` gives each watcher its options, with a controller of its own, as a restart of the app
/// starts one afresh.
fn restart(root: &std::path::Path, opt: &dyn Fn() -> ingest::WatchOptions) {
    let dir = std::env::temp_dir().join(format!("netwalk-restart-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let id = b"netwalk".to_vec();
    let roots = [root.to_path_buf()];
    // The first index, then the catch-up of a first restart, which lists everything and
    // records the full listing; closed, so its listed times are saved.
    let w = ingest::Watcher::new(&roots, &opt()).unwrap();
    let first = std::sync::Arc::new(w.walk().snapshot(&BuildOptions::default()).unwrap());
    let (store, snap) = Store::create_from(&dir, &id, first, StoreOptions::default())
        .map_err(|(e, _)| e)
        .unwrap();
    let index = Inline(Mutex::new(Writer::new(&snap, WriterOptions::default())));
    let mut w = ingest::Watcher::new(&roots, &opt()).unwrap();
    let c = w.catch_up_skipping(None, Some(&index));
    let (_, sent) = w.send_catch_up(c, &index);
    sent.unwrap();
    let mut writer = index.0.into_inner().unwrap();
    let last = writer.publish().expect("the full listing publishes");
    store.close(&last).unwrap();
    println!(
        "saved: delta file {} B, full listing {:?}",
        bytes_of(&dir, "delta-"),
        last.full_listing()
    );
    for skip in [false, true] {
        let (store, snap) = Store::open(&dir, &id, StoreOptions::default()).unwrap();
        let index = Inline(Mutex::new(Writer::new(&snap, WriterOptions::default())));
        let mut w = ingest::Watcher::new(&roots, &opt()).unwrap();
        w.set_full_listing(if skip { snap.full_listing() } else { None });
        let (s, cpu) = (Instant::now(), cpu_seconds());
        let c = w.catch_up_skipping(None, Some(&index));
        let read = s.elapsed();
        let skipped = c.skipped_unchanged;
        let (_, sent) = w.send_catch_up(c, &index);
        sent.unwrap();
        println!(
            "restart catch-up, skipping unchanged {skip}: read {:.2} s, sent {:.2} s, \
             CPU {:.2} s, skipped {skipped}",
            read.as_secs_f64(),
            s.elapsed().as_secs_f64(),
            cpu_seconds() - cpu
        );
        drop(store);
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
