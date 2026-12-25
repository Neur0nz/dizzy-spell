//! Whether reading the drives' tables with administrator rights finds what a walk finds, and
//! how long each takes:
//!
//! ```text
//! cargo run --release -p ingest --example adminwalk -- <rounds> <folder>...
//! ```
//!
//! Windows asks for the rights once a round. What changes between the two walks shows as a
//! difference: a few lines on a drive in use, none on one that is not.

use ingest::{admin, Walked, WatchOptions, Watcher};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Instant;

/// Every entry by a hash of its path.
fn by_path(w: &Walked) -> HashMap<u64, index_core::EntryInput<'_>> {
    let all = w.inputs();
    let mut hashes: Vec<Option<u64>> = vec![None; all.len()];
    let mut way = Vec::new();
    for i in 0..all.len() {
        let mut at = i as u32;
        while at != index_core::NO_PARENT && hashes[at as usize].is_none() {
            way.push(at as usize);
            at = all[at as usize].parent;
        }
        for i in way.drain(..).rev() {
            let up = match all[i].parent {
                index_core::NO_PARENT => 0,
                p => hashes[p as usize].expect("the folder before what is in it"),
            };
            let path = up
                .to_le_bytes()
                .into_iter()
                .chain(all[i].name.iter().copied());
            hashes[i] = Some(oskit::fnv1a(path));
        }
    }
    hashes.into_iter().flatten().zip(all).collect()
}

fn walk(roots: &[PathBuf], admin: Option<u64>) -> Walked {
    let mut opt = WatchOptions::default();
    opt.admin = admin;
    let watcher = Watcher::new(roots, &opt).expect("the folders are there");
    let t = Instant::now();
    let w = watcher.walk();
    println!("{} entries in {:.2?}", w.entries(), t.elapsed());
    if admin.is_some() {
        println!("  {:?}", admin::last_read());
    }
    w
}

fn main() {
    if admin::helper_if_asked() {
        return;
    }
    ingest::tune_from_env();
    let mut args = std::env::args().skip(1);
    let rounds: usize = args.next().and_then(|n| n.parse().ok()).expect("rounds");
    let roots: Vec<PathBuf> = args.map(Into::into).collect();
    for _ in 0..rounds {
        let listed = walk(&roots, None);
        let read = walk(&roots, Some(4 << 30));
        let (listed, read) = (by_path(&listed), by_path(&read));
        let mut differ = [
            ("only listed", &listed, &read),
            ("only read", &read, &listed),
        ]
        .iter()
        .flat_map(|(which, a, b)| {
            let missing = a.iter().filter(|(k, _)| !b.contains_key(k));
            missing.map(move |(_, e)| format!("{which}: {}", String::from_utf8_lossy(e.name)))
        })
        .collect::<Vec<_>>();
        for (k, a) in &listed {
            if let Some(b) = read.get(k) {
                let of = |e: &index_core::EntryInput<'_>| (e.is_dir, e.size, e.modified);
                if of(a) != of(b) {
                    let name = String::from_utf8_lossy(a.name);
                    differ.push(format!("{name}: {:?} listed, {:?} read", of(a), of(b)));
                }
            }
        }
        println!("{} differ", differ.len());
        for d in differ.iter().take(20) {
            println!("  {d}");
        }
    }
}
