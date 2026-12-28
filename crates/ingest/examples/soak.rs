//! Whether following changes for long holds more and more memory, or costs more and more:
//!
//!   cargo run --profile gate -p ingest --example soak -- [part ...]
//!
//! Each part works in a folder of its own below the system's temporary one:
//! - `churn`: programs that make and delete whole trees, over and over; what the index and the
//!   watcher hold after each round.
//! - `stuck`: the watcher waits for something slow while a program writes one file all the time.
//! - `waiting`: a file written in each of many folders over and over; the CPU time for each event.
//!
//! `ROUNDS=n` and `FOLDERS=n` set how much; the defaults take some 20 s a part.

use index_core::{
    spawn, BuildOptions, Cell, CellKind, Change, SendError, ThreadOptions, Writer, WriterOptions,
};
use ingest::{Sink, WatchOptions, Watcher};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn env(name: &str, or: usize) -> usize {
    let set = std::env::var(name).ok().and_then(|v| v.parse().ok());
    set.unwrap_or(or)
}

/// What the heap holds, in KiB.
fn held() -> u64 {
    testkit::bench::heap().in_use / 1024
}

/// A sink whose every change waits while `gate` is held.
struct Gated<S>(S, Arc<Mutex<()>>);

impl<S: Sink> Sink for Gated<S> {
    fn send(&self, item: Change) -> Result<(), SendError> {
        drop(self.1.lock().unwrap());
        self.0.send(item)
    }
}

/// Follow `root`, give `work` the watcher's handle and what holds its changes up, and stop.
fn follow(root: &Path, work: impl FnOnce(&ingest::WatchHandle, &Mutex<()>)) {
    let watcher = Watcher::new(&[root.to_path_buf()], &WatchOptions::default()).unwrap();
    let first = watcher.walk().snapshot(&BuildOptions::default()).unwrap();
    let first = Arc::new(first);
    let writer = Writer::new(&first, WriterOptions::default());
    let (publisher, _cell) = Cell::new(first, 0, 4, CellKind::LockFree);
    let (feed, _thread) = spawn(writer, publisher, ThreadOptions::default());
    let gate = Arc::new(Mutex::new(()));
    let handle = watcher.attach(Gated(feed, gate.clone()));
    work(&handle, &gate);
    handle.stop();
}

fn folders(root: &Path, n: usize) -> Vec<PathBuf> {
    let all: Vec<PathBuf> = (0..n)
        .map(|i| root.join(format!("{}/{i}", i % 50)))
        .collect();
    for d in &all {
        std::fs::create_dir_all(d).unwrap();
        std::fs::write(d.join("f"), b"1").unwrap();
    }
    all
}

/// Wait until nothing was heard or listed for a while.
fn quiet(h: &ingest::WatchHandle) {
    let seen = || {
        (
            h.stats().events.load(Relaxed),
            h.stats().relists.load(Relaxed),
        )
    };
    let mut last = (seen(), Instant::now());
    while last.1.elapsed() < Duration::from_millis(1500) {
        std::thread::sleep(Duration::from_millis(50));
        if seen() != last.0 {
            last = (seen(), Instant::now());
        }
    }
}

fn churn(root: &Path) {
    folders(root, 1000);
    let n = env("FOLDERS", 3000);
    follow(root, |h, _| {
        println!("churn\tround\theld_kib\tfolders_watched\tcpu_s");
        for round in 0..env("ROUNDS", 6) {
            let cpu = testkit::bench::cpu_secs();
            let tree = root.join(format!("tree-{round}"));
            folders(&tree, n);
            std::thread::sleep(Duration::from_millis(500));
            std::fs::remove_dir_all(&tree).unwrap();
            quiet(h);
            let watched = h.stats().watches.load(Relaxed);
            let cpu = testkit::bench::cpu_secs() - cpu;
            println!("churn\t{round}\t{}\t{watched}\t{cpu:.2}", held());
        }
    });
}

fn stuck(root: &Path) {
    folders(root, 10);
    follow(root, |h, gate| {
        println!("stuck\twrites\theld_kib");
        let held_up = gate.lock().unwrap();
        let step = env("ROUNDS", 5) * 10_000;
        for i in 0..=5 * step {
            // Other files between, or the system itself makes one event of two alike.
            std::fs::write(root.join(["0/0/log", "1/1/log"][i % 2]), b"line").unwrap();
            if i % step == 0 {
                std::thread::sleep(Duration::from_millis(100));
                println!("stuck\t{i}\t{}", held());
            }
        }
        drop(held_up);
        quiet(h);
        println!("stuck\tafter\t{}", held());
    });
}

fn waiting(root: &Path) {
    let all = folders(root, env("FOLDERS", 4000));
    follow(root, |h, _| {
        let began = Instant::now();
        let (cpu, mut writes) = (testkit::bench::cpu_secs(), 0u64);
        let long = Duration::from_secs(env("ROUNDS", 10) as u64);
        let own = std::process::Command::new("sh")
            .arg("-c")
            .arg("cd \"$0\" && while :; do for f in */*/f; do echo x >> \"$f\"; done; done")
            .arg(root)
            .spawn();
        let mut own = own.unwrap();
        while began.elapsed() < long {
            std::thread::sleep(Duration::from_millis(100));
            writes = h.stats().events.load(Relaxed);
        }
        let cpu = testkit::bench::cpu_secs() - cpu;
        own.kill().unwrap();
        own.wait().unwrap();
        println!("waiting\tfolders\tevents\tcpu_s\tus_an_event\tlisted");
        let each = cpu * 1e6 / writes.max(1) as f64;
        let listed = h.stats().relists.load(Relaxed);
        println!(
            "waiting\t{}\t{writes}\t{cpu:.2}\t{each:.1}\t{listed}",
            all.len()
        );
    });
}

fn main() {
    let asked: Vec<String> = std::env::args().skip(1).collect();
    type Part = (&'static str, fn(&Path));
    let parts: [Part; 3] = [("churn", churn), ("stuck", stuck), ("waiting", waiting)];
    for (name, part) in parts {
        if asked.is_empty() || asked.iter().any(|a| a == name) {
            let d = testkit::TempDir::new();
            part(&std::fs::canonicalize(d.path()).unwrap());
        }
    }
}
