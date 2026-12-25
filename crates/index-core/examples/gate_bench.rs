//! The benchmark the gate checks: fixed, seeded work whose instruction count is compared with a
//! committed baseline by `scripts/bench_gate.py`. It is not a timing tool; wall-clock numbers
//! come from the other examples, run on a quiet machine.
//!
//!   cargo run --release -p index-core --example gate_bench -- <scenario>
//!
//! Each scenario builds its input outside the measured part, then calls one `measure_*`
//! function. The gate runs the program under callgrind with collection switched on only inside
//! `measure_*`, so the count is the work of the scenario alone. Scenarios: `build`, `names`,
//! `rows`, `changes`, `merge`, `counts`, or `list` to print them.
//!
//! The corpus is `testkit::corpus::tree` from a fixed seed, the same on every machine: changing
//! the generator changes every count, so bump `CORPUS` and refresh the baseline in the same
//! commit.

use index_core::{
    Attr, Base, BuildOptions, EntryInput, ExtSet, Kind, NameIndex, Options, Order, RowOptions,
    RowQuery, Snapshot, SortKey, Writer, WriterOptions, NO_PARENT, ROOT,
};
use std::hint::black_box;
use std::sync::Arc;
use testkit::corpus::{tree, Entry, STEMS};
use testkit::Rng;

/// The corpus version. Printed so the gate can refuse to compare counts across generators.
const CORPUS: u32 = 1;
const ENTRIES: usize = 60_000;

fn inputs(c: &[Entry]) -> Vec<EntryInput<'_>> {
    c.iter()
        .map(|e| EntryInput {
            parent: e.parent.unwrap_or(NO_PARENT),
            name: &e.name,
            is_dir: e.is_dir,
            size: e.size,
            modified: e.modified,
        })
        .collect()
}

fn base(c: &[Entry]) -> Base {
    Base::build(&inputs(c), &BuildOptions::default()).expect("the corpus builds")
}

#[inline(never)]
fn measure_build(entries: &[EntryInput<'_>]) -> Base {
    Base::build(entries, &BuildOptions::default()).expect("the corpus builds")
}

const NAME_QUERIES: &[&[u8]] = &[b"e", b"re", b"log", b"Report_1", b"config.toml", b"zzqq"];

#[inline(never)]
fn measure_names(ix: &NameIndex) -> u64 {
    let opt = Options::default();
    let mut n = 0;
    for q in NAME_QUERIES {
        n += ix.search(q, 50, &opt).expect("a valid query").names;
        n += ix.search(q, 5_000, &opt).expect("a valid query").names;
    }
    n
}

/// One query: defaults changed by `f`. `RowQuery` is non-exhaustive, so it is built this way.
fn q(f: impl FnOnce(&mut RowQuery<'static>)) -> RowQuery<'static> {
    let mut q = RowQuery::default();
    f(&mut q);
    q
}

fn row_queries(scope: u32) -> Vec<RowQuery<'static>> {
    let o = |key, descending| Order { key, descending };
    vec![
        q(|q| q.limit = 100),
        q(|q| {
            q.text = Some(b"report");
            q.order = o(SortKey::Name, false);
            q.limit = 50;
            q.want_total = true;
        }),
        q(|q| {
            q.ext = Some(b"txt");
            q.order = o(SortKey::Attr(Attr::Size), true);
            q.limit = 50;
            q.want_total = true;
        }),
        q(|q| {
            q.scope = Some(scope);
            q.kind = Kind::Files;
            q.order = o(SortKey::Attr(Attr::Modified), true);
            q.limit = 50;
            q.want_total = true;
        }),
        q(|q| {
            q.text = Some(b"a");
            q.modified = Some((1_710_000_000, 1_720_000_000));
            q.offset = 200;
            q.limit = 50;
        }),
    ]
}

#[inline(never)]
fn measure_rows(s: &Snapshot, queries: &[RowQuery<'_>]) -> u64 {
    let opt = RowOptions::default();
    let mut n = 0;
    for q in queries {
        let h = s.query(q, &opt).expect("a valid query");
        n += h.rows.len() as u64 + h.total.unwrap_or(0);
    }
    n
}

const CODE: &[&[u8]] = &[b"rs", b"json", b"toml"];
const PICTURES: &[&[u8]] = &[b"jpg", b"png"];
const KNOWN: &[&[u8]] = &[
    b"rs", b"json", b"toml", b"jpg", b"png", b"txt", b"md", b"pdf",
];

/// What a window's type tabs ask for on each keystroke: totals only, by kind and by sets of
/// extensions, with more than one word and an excluded one.
fn count_queries() -> Vec<RowQuery<'static>> {
    let total = |f: &dyn Fn(&mut RowQuery<'static>)| {
        q(|q| {
            q.want_total = true;
            f(q)
        })
    };
    let mut out = Vec::new();
    for text in [None, Some(&b"re"[..])] {
        out.push(total(&|q| q.text = text));
        out.push(total(&|q| {
            q.text = text;
            q.kind = Kind::Folders;
        }));
        for (exts, outside) in [(CODE, false), (PICTURES, false), (KNOWN, true)] {
            out.push(total(&|q| {
                q.text = text;
                q.kind = Kind::Files;
                q.exts = Some(ExtSet { exts, outside });
            }));
        }
    }
    out.push(total(&|q| {
        q.text = Some(b"report");
        q.also = &[b"_1"];
        q.not = &[b"txt"];
    }));
    out.push(q(|q| {
        q.text = Some(b"report");
        q.also = &[b"_1"];
        q.order = Order {
            key: SortKey::Name,
            descending: false,
        };
        q.limit = 50;
    }));
    out
}

#[inline(never)]
fn measure_counts(s: &Snapshot, queries: &[RowQuery<'_>]) -> u64 {
    let opt = RowOptions::default();
    let mut n = 0;
    for q in queries {
        let h = s.query(q, &opt).expect("a valid query");
        n += h.rows.len() as u64 + h.total.unwrap_or(0);
    }
    n
}

/// The changes of `measure_changes`, applied and published, without the last publish.
fn apply_changes(s: &Snapshot) -> (Writer, u64) {
    let mut w = Writer::new(s, WriterOptions::default());
    let mut r = Rng(0x9E37_79B9_7F4A_7C15);
    let mut folders = vec![ROOT];
    let mut published = 0;
    for i in 0..3_000u64 {
        let parent = folders[r.below(folders.len() as u64) as usize];
        let name = format!("{}_{}.new", STEMS[(i % STEMS.len() as u64) as usize], i);
        match i % 10 {
            0 => {
                if let Ok(f) = w.put_folder(parent, format!("dir{i}").as_bytes(), i as i64) {
                    folders.push(f);
                }
            }
            1..=6 => {
                let _ = w.put_file(parent, name.as_bytes(), i, i as i64);
            }
            7 => {
                let old = format!(
                    "{}_{}.new",
                    STEMS[((i - 1) % STEMS.len() as u64) as usize],
                    i - 1
                );
                let _ = w.rename(parent, old.as_bytes(), parent, name.as_bytes());
            }
            _ => {
                let old = format!(
                    "{}_{}.new",
                    STEMS[((i - 2) % STEMS.len() as u64) as usize],
                    i - 2
                );
                w.remove(parent, old.as_bytes());
            }
        }
        if i % 500 == 499 && w.publish().is_some() {
            published += 1;
        }
    }
    (w, published)
}

#[inline(never)]
fn measure_changes(s: &Snapshot) -> u64 {
    let (mut w, published) = apply_changes(s);
    let last = w.publish();
    published + last.map_or(0, |s| s.rows())
}

/// Folding the published changes into the base's segments.
#[inline(never)]
fn measure_merge(w: &mut Writer) -> u64 {
    w.merge().map_or(0, |s| s.rows() + s.stats().runs as u64)
}

fn main() {
    let scenario = std::env::args().nth(1).unwrap_or_default();
    let c = tree(ENTRIES, 0x2545_F491_4F6C_DD1D);
    let out = match scenario.as_str() {
        "build" => {
            let e = inputs(&c);
            measure_build(black_box(&e)).rows() as u64
        }
        "names" => {
            let b = base(&c);
            measure_names(black_box(b.names()))
        }
        "rows" => {
            let b = base(&c);
            let scope = b.folder_by_path(&[b"report"]).unwrap_or(ROOT);
            let s = Snapshot::new(Arc::new(b));
            measure_rows(black_box(&s), &row_queries(scope))
        }
        "changes" => {
            let s = Snapshot::new(Arc::new(base(&c)));
            measure_changes(black_box(&s))
        }
        "merge" => {
            let s = Snapshot::new(Arc::new(base(&c)));
            let (mut w, _) = apply_changes(&s);
            let _ = w.publish();
            measure_merge(black_box(&mut w))
        }
        "counts" => {
            let s = Snapshot::new(Arc::new(base(&c)));
            measure_counts(black_box(&s), &count_queries())
        }
        "list" => {
            println!("build names rows changes merge counts");
            return;
        }
        _ => {
            eprintln!("usage: gate_bench <build|names|rows|changes|merge|counts|list>");
            std::process::exit(2);
        }
    };
    // The result, so the work cannot be optimized away and a change in it is visible.
    println!("corpus {CORPUS} scenario {scenario} result {out}");
}

testkit::global_allocator!();
