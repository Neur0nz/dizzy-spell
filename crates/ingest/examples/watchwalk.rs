//! Time a walk with watches alone: `cargo run --release -p ingest --example watchwalk -- <dir>`.
//! `NO_SKIPS=1` leaves nothing out, to compare with `floorwalk`, which lists everything.
//! `WALK_THREADS=n`: the walk's threads on a local disk (default: one a core, 2 to 16).
//! `ingest::tune_from_env` has more to set.
use std::time::Instant;
fn main() {
    let roots: Vec<std::path::PathBuf> = std::env::args().skip(1).map(Into::into).collect();
    ingest::tune_from_env();
    let t = Instant::now();
    let mut opt = ingest::WatchOptions::default();
    if std::env::var_os("NO_SKIPS").is_some() {
        opt.walk.settings.skip_names.clear();
        opt.walk.settings.skip_system = false;
    }
    if let Some(n) = std::env::var("WALK_THREADS")
        .ok()
        .and_then(|n| n.parse().ok())
    {
        opt.walk.threads = n;
    }
    let watcher = ingest::Watcher::new(&roots, &opt).unwrap();
    let w = watcher.walk();
    println!(
        "walk with watches: {} entries, {:?}, {:?}",
        w.entries(),
        t.elapsed(),
        watcher.stats()
    );
}
