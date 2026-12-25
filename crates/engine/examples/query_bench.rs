//! Wall-clock cost of what the window asks the engine for on each keystroke, over a synthetic
//! index: the first page, the exact count, the type-tab counts, and a page far down the list.
//!
//!   cargo run --release -p engine --example query_bench -- [entries] [repeats] [accented%]
//!
//! `accented%` (default 0) is the share of names built from accented and non-Latin stems, for
//! the cost of Unicode folding: those names are scanned a second time, folded.
//!
//! Times are the best of `repeats` runs (default 5), on whatever machine runs it. Use it to
//! compare two builds on the same machine, not as an absolute figure.

use engine::{Engine, Sort, SortBy};
use index_core::{Base, BuildOptions, EntryInput, NO_PARENT};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use testkit::Rng;

const STEMS: &[&str] = &[
    "report", "config", "index", "main", "readme", "photo", "invoice", "notes", "backup", "data",
    "test", "build", "draft", "music", "video", "lib", "module", "settings", "cache", "log",
    "holiday", "scan", "summary", "budget", "thesis", "chapter", "assets", "widget", "parser",
    "server",
];
/// Stems with accents, other cased scripts and an uncased one.
const ACCENTED: &[&str] = &[
    "résumé",
    "Café",
    "Übersicht",
    "naïve",
    "Ελλάδα",
    "Москва",
    "Ångström",
    "façade",
    "日本",
    "Zürich",
    "Ölüdeniz",
    "Łódź",
];
const EXTS: &[&str] = &[
    "txt", "rs", "json", "jpg", "pdf", "md", "log", "dll", "png", "toml", "docx", "py", "js",
    "mp3", "zip", "html",
];

struct E {
    parent: u32,
    name: Vec<u8>,
    is_dir: bool,
    size: u64,
    modified: i64,
}

fn corpus(n: usize, accented: u64) -> Vec<E> {
    let mut r = Rng(0x2545_F491_4F6C_DD1D);
    let mut out: Vec<E> = Vec::with_capacity(n);
    let mut folders: Vec<u32> = Vec::new();
    let mut taken: std::collections::HashSet<(u32, Vec<u8>)> = Default::default();
    while out.len() < n {
        let parent = if folders.is_empty() || r.below(200) == 0 {
            NO_PARENT
        } else {
            let back = (r.below(64) * r.below(64) / 64) as usize;
            folders[folders.len() - 1 - back.min(folders.len() - 1)]
        };
        let is_dir = r.below(12) == 0;
        let mut name = if accented > 0 && r.below(100) < accented {
            ACCENTED[r.below(ACCENTED.len() as u64) as usize]
        } else {
            STEMS[r.below(STEMS.len() as u64) as usize]
        }
        .as_bytes()
        .to_vec();
        if r.below(2) == 0 {
            name.push(b'_');
            name.extend_from_slice(STEMS[r.below(STEMS.len() as u64) as usize].as_bytes());
        }
        if r.below(3) != 0 {
            name.extend_from_slice(format!("_{}", r.below(50_000)).as_bytes());
        }
        if !is_dir {
            name.push(b'.');
            name.extend_from_slice(EXTS[r.below(EXTS.len() as u64) as usize].as_bytes());
        }
        if r.below(4) == 0 && name[0].is_ascii() {
            name[0] = name[0].to_ascii_uppercase();
        }
        if !taken.insert((parent, name.to_ascii_lowercase())) {
            continue;
        }
        if is_dir {
            folders.push(out.len() as u32);
        }
        out.push(E {
            parent,
            name,
            is_dir,
            size: if is_dir { 0 } else { r.below(1 << 24) },
            modified: 1_700_000_000 + r.below(400 * 86_400) as i64,
        });
    }
    out
}

fn best<T>(repeats: usize, mut f: impl FnMut() -> T) -> Duration {
    (0..repeats)
        .map(|_| {
            let t = Instant::now();
            std::hint::black_box(f());
            t.elapsed()
        })
        .min()
        .unwrap()
}

fn ms(d: Duration) -> String {
    format!("{:9.2}", d.as_secs_f64() * 1e3)
}

const QUERIES: &[&str] = &[
    "",
    "r",
    "report",
    "report_2",
    "report budget",
    "report !txt",
    "type:code",
    "budget type:doc",
    "ext:rs",
    "size:>8mb",
    "zzqq",
    "resume",
    "résumé",
    "accents: résumé",
    "accents: r",
    "москва",
];

fn main() {
    let mut args = std::env::args().skip(1);
    let n: usize = args
        .next()
        .map_or(1_000_000, |a| a.parse().expect("entries"));
    let repeats: usize = args.next().map_or(5, |a| a.parse().expect("repeats"));
    let accented: u64 = args.next().map_or(0, |a| a.parse().expect("accented%"));

    let t = Instant::now();
    let es = corpus(n, accented);
    let inputs: Vec<EntryInput<'_>> = es
        .iter()
        .map(|e| EntryInput {
            parent: e.parent,
            name: &e.name,
            is_dir: e.is_dir,
            size: e.size,
            modified: e.modified,
        })
        .collect();
    let base = Base::build(&inputs, &BuildOptions::default()).expect("the corpus builds");
    let engine = Engine::new(vec![PathBuf::from("/r")]);
    let _feed = engine.install(base);
    eprintln!("built {n} entries in {:.2} s", t.elapsed().as_secs_f64());

    let sort = Sort {
        by: SortBy::Name,
        descending: false,
    };
    println!(
        "{:<18} {:>10} {:>9} {:>9} {:>9} {:>9}   (ms, best of {repeats})",
        "query", "matches", "page", "count", "types", "page@20k"
    );
    for q in QUERIES {
        let h = engine.search(q, sort).expect("the query parses");
        let total = h.count();
        let page = best(repeats, || engine.search(q, sort).unwrap().rows(0, 100));
        let count = best(repeats, || engine.search(q, sort).unwrap().count());
        let types = best(repeats, || engine.search(q, sort).unwrap().type_counts());
        let deep = best(repeats, || {
            engine.search(q, sort).unwrap().rows(20_000, 100)
        });
        println!(
            "{:<18} {:>10} {} {} {} {}",
            format!("{q:?}"),
            total,
            ms(page),
            ms(count),
            ms(types),
            ms(deep)
        );
    }
}

testkit::global_allocator!();
