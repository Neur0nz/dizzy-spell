//! Walk a folder and build a base, timing each step: `cargo run --release --example walkbench -- /usr`.
//! `--low` first walks at background priority, as walks behind a searchable index do.
//! `NO_SKIPS=1` leaves nothing out (no skipped names, no system entries), to compare with
//! `floorwalk`, which lists everything. `ingest::tune_from_env` has more to set.
use std::sync::{atomic::AtomicBool, Arc};
use std::time::Instant;
fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    ingest::tune_from_env();
    let low = args.first().is_some_and(|a| a == "--low");
    if low {
        args.remove(0);
    }
    let roots: Vec<std::path::PathBuf> = args.into_iter().map(Into::into).collect();
    // WALK_THREADS=8,16 picks the thread counts; WALK_ONLY=1 leaves out the walk with watches.
    let counts: Vec<usize> = std::env::var("WALK_THREADS")
        .map(|v| v.split(',').map(|n| n.trim().parse().unwrap()).collect())
        .unwrap_or(vec![1, 4, 8, 16]);
    for threads in counts {
        let mut opt = ingest::WalkOptions::default();
        opt.threads = threads;
        if std::env::var_os("NO_SKIPS").is_some() {
            opt.settings.skip_names.clear();
            opt.settings.skip_system = false;
        }
        if low {
            opt.low_priority = Some(Arc::new(AtomicBool::new(true)));
        }
        let t = Instant::now();
        let w = ingest::walk(&roots, &opt).unwrap();
        let walk = t.elapsed();
        let t = Instant::now();
        let base = w.build(&index_core::BuildOptions::default()).unwrap();
        println!(
            "threads {threads}: {} entries, walk {walk:?}, build {:?}, unreadable {}, base {} MB",
            w.entries(),
            t.elapsed(),
            w.unreadable(),
            base.bytes().total() >> 20
        );
    }
    if std::env::var_os("WALK_ONLY").is_some() {
        return;
    }
    let t = Instant::now();
    let mut wo = ingest::WatchOptions::default();
    if std::env::var_os("NO_SKIPS").is_some() {
        wo.walk.settings.skip_names.clear();
        wo.walk.settings.skip_system = false;
    }
    let watcher = ingest::Watcher::new(&roots, &wo).unwrap();
    let w = watcher.walk();
    println!(
        "walk with watches: {} entries, {:?}, stats {:?}",
        w.entries(),
        t.elapsed(),
        watcher.stats()
    );
}
