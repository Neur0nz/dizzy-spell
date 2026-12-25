//! How long a polling round takes when nothing is watched: `cargo run --release --example pollbench -- /usr`.
//! `POLL_SHARE` sets the share of the time polling may take (0.05), `SECONDS` how long to
//! poll (12).
use index_core::{
    spawn, BuildOptions, Cell, CellKind, Snapshot, ThreadOptions, Writer, WriterOptions,
};
use std::sync::{atomic::Ordering::Relaxed, Arc};
use std::time::Duration;
fn main() {
    let roots: Vec<std::path::PathBuf> = std::env::args().skip(1).map(Into::into).collect();
    let mut opt = ingest::WatchOptions::default();
    opt.max_watches = Some(0);
    opt.full_every = std::env::var("FULL_EVERY")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(20);
    let env = |k: &str| std::env::var(k).ok().and_then(|s| s.parse::<f64>().ok());
    opt.poll_share = env("POLL_SHARE").unwrap_or(opt.poll_share);
    let w = ingest::Watcher::new(&roots, &opt).unwrap();
    let walked = w.walk();
    let first = Arc::new(Snapshot::new(Arc::new(
        walked.build(&BuildOptions::default()).unwrap(),
    )));
    let writer = Writer::new(&first, WriterOptions::default());
    let (publisher, _cell) = Cell::new(first, 0, 2, CellKind::LockFree);
    let (feed, _t) = spawn(writer, publisher, ThreadOptions::default());
    let h = w.attach(feed);
    let s = h.stats().clone();
    std::thread::sleep(Duration::from_secs_f64(env("SECONDS").unwrap_or(12.0)));
    println!(
        "polled {} folders: rounds {}, last round {} ms, polls {}, relists {}",
        s.unwatched.load(Relaxed),
        s.rounds.load(Relaxed),
        s.round_ms.load(Relaxed),
        s.polls.load(Relaxed),
        s.relists.load(Relaxed)
    );
}
