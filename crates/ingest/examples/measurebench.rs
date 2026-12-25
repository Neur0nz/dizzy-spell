//! Times a measure (`ingest::measure`) of a folder and says what it kept.
//!
//! `cargo run --release -p ingest --example measurebench -- /usr [threads]`

use ingest::{measure, MeasureOptions};
use std::time::Instant;

fn main() {
    let mut args = std::env::args().skip(1);
    let top = args.next().expect("a folder to measure");
    let mut opt = MeasureOptions::default();
    if let Some(n) = args.next() {
        opt.threads = n.parse().expect("a number of threads");
    }
    if cfg!(windows) {
        opt.links_below = std::env::var_os("SystemRoot").map(Into::into);
    }
    for _ in 0..3 {
        let from = Instant::now();
        let m = measure(top.as_ref(), &opt).unwrap().unwrap();
        let took = from.elapsed();
        let all = &m.folders[0];
        println!(
            "{took:.1?}: {} bytes in {} files, {} folders kept, {} folded, at least: {}",
            all.sums.bytes,
            all.sums.files,
            m.folders.len(),
            all.folded,
            all.at_least
        );
    }
}
