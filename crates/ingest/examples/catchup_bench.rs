//! Time what catching up after a restart costs, step by step: opening the saved index, the walk
//! with watches, applying the walk to a writer, and publishing.
//!
//!   cargo run --release -p ingest --example catchup_bench -- <tree> <store dir> [repeats]
//!
//! `<tree>` and `<store dir>` are a tree on disk and a store saved for it with the tree as the
//! only root, as `engine`'s `perf live` leaves them under its work dir (`tree`, `store`). The
//! store is opened read-only, so it is not changed. The walk runs warm. Each repeat applies to a
//! fresh writer on the opened snapshot; times are the best of `repeats` (default 3).

use index_core::{Change as Item, SendError, Store, Writer, WriterOptions};
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Applies each item at once, on the calling thread, so that the apply time is the writer's
/// own work and not the queue's.
struct Inline(Mutex<Writer>);

impl ingest::Sink for Inline {
    fn send(&self, item: Item) -> Result<(), SendError> {
        item(&mut *self.0.lock().unwrap());
        Ok(())
    }
}

/// The name the engine saves an index of `roots` under (`engine::identity`), for Unix paths.
fn identity(roots: &[PathBuf]) -> Vec<u8> {
    let mut r: Vec<Vec<Vec<u8>>> = roots
        .iter()
        .map(|p| {
            p.components()
                .filter_map(|c| match c {
                    std::path::Component::Normal(n) => Some(n.as_encoded_bytes().to_vec()),
                    _ => None,
                })
                .collect()
        })
        .collect();
    r.sort();
    r.dedup();
    let mut out = Vec::new();
    let len = |out: &mut Vec<u8>, n: usize| out.extend_from_slice(&(n as u64).to_le_bytes());
    len(&mut out, r.len());
    for root in &r {
        len(&mut out, root.len());
        for c in root {
            len(&mut out, c.len());
            out.extend_from_slice(c);
        }
    }
    out
}

fn ms(d: Duration) -> String {
    format!("{:8.0} ms", d.as_secs_f64() * 1e3)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let tree = PathBuf::from(
        args.get(1)
            .expect("catchup_bench <tree> <store dir> [repeats]"),
    );
    let store = PathBuf::from(
        args.get(2)
            .expect("catchup_bench <tree> <store dir> [repeats]"),
    );
    let repeats: usize = args.get(3).map_or(3, |a| a.parse().expect("repeats"));
    let roots = vec![tree];

    let t = Instant::now();
    let snap = match Store::open_read(&store, &identity(&roots)) {
        Ok(s) => s,
        Err(e) => panic!("the store does not open for this tree ({e}); check the identity"),
    };
    println!("open_read   {} ({} rows)", ms(t.elapsed()), snap.rows());

    let mut best = [Duration::MAX; 5];
    for _ in 0..repeats {
        let t = Instant::now();
        let w = ingest::Watcher::new(&roots, &ingest::WatchOptions::default()).expect("watches");
        let walked = std::sync::Arc::new(w.walk());
        let walk = t.elapsed();
        let t = Instant::now();
        let plain = ingest::walk(&roots, &ingest::WalkOptions::default()).expect("walks");
        let plain_walk = t.elapsed();
        drop(plain);

        let sink = Inline(Mutex::new(Writer::new(&snap, WriterOptions::default())));
        let t = Instant::now();
        ingest::send(&walked, &sink).expect("applies");
        let apply = t.elapsed();
        let mut writer = sink.0.into_inner().unwrap();
        let changed = writer.has_unpublished();
        let t = Instant::now();
        let published = writer.publish();
        let publish = t.elapsed();
        drop(w);
        for (b, d) in
            best.iter_mut()
                .zip([walk, plain_walk, apply, publish, walk + apply + publish])
        {
            *b = (*b).min(d);
        }
        println!(
            "  walk {} (no watches {}), apply {}, publish {} (changes: {changed}, published: {}), entries {}",
            ms(walk),
            ms(plain_walk),
            ms(apply),
            ms(publish),
            published.is_some(),
            walked.entries(),
        );
    }
    println!(
        "best of {repeats}: walk {} (no watches {}), apply {}, publish {}, total {}",
        ms(best[0]),
        ms(best[1]),
        ms(best[2]),
        ms(best[3]),
        ms(best[4])
    );
}
