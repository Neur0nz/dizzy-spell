//! The disk gate's work: fixed queries on a generated index read through the simulated device
//! in virtual time, with the pager's counters. `scripts/disk_gate.py` compares the output with
//! `bench/disk_baseline.json` (docs/perf/device-model.md).
//!
//! ```text
//! cargo run --profile gate -p index-core --example disk_gate -- [entries] [model...]
//! ```
//!
//! The index (500,000 entries by default, from a fixed seed) is saved with its rows on disk
//! and opened at the least page cache (256 pages), where read-ahead once read 2-4x the pages
//! (`docs/perf/device-model.md`); a Tiny file of it is written and opened the same way. Each
//! query then runs cold (cache cleared, a new device) under each model (`sata-ssd,virtual`
//! and `hdd,virtual` by default) with read-ahead on, as the app reads. One line per query
//! and model, tab-separated: `model, query, pages read, pages wasted (read ahead and evicted
//! unread), positioned reads, modeled ms, result` (rows shown and the total: a different
//! result means a different corpus or different work, not a slower disk). Then `corpus`
//! with the entries, build and save seconds.

use index_core::{
    Attr, Base, Budget, BuildOptions, DeviceSpec, EntryInput, ExtSet, Fold, Order, Pager,
    RowOptions, RowPlace, RowQuery, Snapshot, SortKey, Store, StoreOptions, Tiny, NO_PARENT,
};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;
use testkit::corpus::{Entry, Shape};

/// The corpus version: changing the generator changes every number, so bump it and refresh
/// the baseline in the same commit.
const CORPUS: u32 = 1;
/// Now, for date filters: the corpus's dates are the 400 days before it.
const NOW: i64 = 1_700_000_000 + 400 * 86_400;

/// gate_bench's tree, larger: more names, longer chains, and sizes spread over powers of two
/// so that size filters keep few.
fn corpus(n: usize) -> Vec<Entry> {
    let shape = Shape {
        top: 200,
        back: 256,
        numbers: 50_000,
        size: |r| {
            let bits = r.below(31);
            r.below(1 << bits)
        },
    };
    shape.tree(n, 0x2545_F491_4F6C_DD1D)
}

/// One query: defaults changed by `f`.
fn q(f: impl FnOnce(&mut RowQuery<'static>)) -> RowQuery<'static> {
    let mut q = RowQuery::default();
    q.order = Order {
        key: SortKey::Name,
        descending: false,
    };
    q.limit = 30;
    f(&mut q);
    q
}

const MB: u64 = 1 << 20;
const CODE: &[&[u8]] = &[b"rs", b"json", b"toml"];
const PICTURES: &[&[u8]] = &[b"jpg", b"png"];

/// The store's queries, named as a search box would write them: first screens (30 rows),
/// filters with their totals, the type tabs' totals and sorted first screens.
fn store_queries() -> Vec<(&'static str, RowQuery<'static>, bool)> {
    let by = |key, f: fn(&mut RowQuery<'static>)| {
        q(move |q| {
            q.order = Order {
                key,
                descending: true,
            };
            f(q)
        })
    };
    let mut v = Vec::new();
    for t in ["e", "con", "config", "report_1", "zzqq"] {
        v.push((t, q(|q| q.text = Some(t.as_bytes())), false));
    }
    v.push((
        "size:>100mb",
        q(|q| q.size = Some((100 * MB, u64::MAX))),
        false,
    ));
    v.push((
        "size:>100mb count",
        q(|q| {
            q.size = Some((100 * MB, u64::MAX));
            q.limit = 0;
            q.want_total = true;
        }),
        false,
    ));
    v.push((
        "size:>1mb lib +count",
        q(|q| {
            q.text = Some(b"lib");
            q.size = Some((MB, u64::MAX));
            q.want_total = true;
        }),
        false,
    ));
    v.push((
        "dm:last30d +count",
        q(|q| {
            q.modified = Some((NOW - 30 * 86_400, i64::MAX));
            q.want_total = true;
        }),
        false,
    ));
    v.push((
        "size:<1k e tabs",
        q(|q| {
            q.text = Some(b"e");
            q.size = Some((0, 1023));
            q.limit = 0;
            q.want_total = true;
        }),
        true,
    ));
    v.push(("re tabs", q(|q| q.text = Some(b"re")), true));
    v.push(("sort=Size", by(SortKey::Attr(Attr::Size), |_| {}), false));
    v.push((
        "lib sort=Modified",
        by(SortKey::Attr(Attr::Modified), |q| q.text = Some(b"lib")),
        false,
    ));
    v.push((
        "con sort=Size",
        by(SortKey::Attr(Attr::Size), |q| q.text = Some(b"con")),
        false,
    ));
    v.push((
        "size:>1mb sort=Size",
        by(SortKey::Attr(Attr::Size), |q| q.size = Some((MB, u64::MAX))),
        false,
    ));
    v
}

/// Tiny's queries: the first screen of each prefix in name, tree, size and date order, and a
/// filtered name-order walk.
fn tiny_queries() -> Vec<(String, RowQuery<'static>)> {
    let mut v = Vec::new();
    for t in ["c", "con", "conf"] {
        for (what, key, descending) in [
            ("name", SortKey::Name, false),
            ("tree", SortKey::Tree, false),
            ("size", SortKey::Attr(Attr::Size), true),
            ("date", SortKey::Attr(Attr::Modified), true),
        ] {
            v.push((
                format!("tiny {t} {what}"),
                q(|q| {
                    q.text = Some(t.as_bytes());
                    q.fold = Fold::Bare;
                    q.order = Order { key, descending };
                }),
            ));
        }
    }
    v.push((
        "tiny config size:>100mb name".into(),
        q(|q| {
            q.text = Some(b"config");
            q.fold = Fold::Bare;
            q.size = Some((100 * MB, u64::MAX));
        }),
    ));
    v
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let entries: usize = a.first().and_then(|x| x.parse().ok()).unwrap_or(500_000);
    let mut models: Vec<String> = a.iter().skip(1).cloned().collect();
    if models.is_empty() {
        models = vec!["sata-ssd,virtual".into(), "hdd,virtual".into()];
    }
    let dir: PathBuf = std::env::temp_dir().join(format!("dizzy-disk-gate-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("a scratch folder");

    let t = Instant::now();
    let c = corpus(entries);
    let inputs: Vec<EntryInput<'_>> = c
        .iter()
        .map(|e| EntryInput {
            parent: e.parent.unwrap_or(NO_PARENT),
            name: &e.name,
            is_dir: e.is_dir,
            size: e.size,
            modified: e.modified,
        })
        .collect();
    let base = Arc::new(Base::build(&inputs, &BuildOptions::default()).expect("builds"));
    drop(inputs);
    drop(c);
    let build_s = t.elapsed().as_secs_f64();
    let t = Instant::now();
    drop(Store::create(&dir, b"gate", base.clone(), StoreOptions::default()).expect("saves"));
    Tiny::write(&Snapshot::new(base.clone()), 1, &dir, "tiny").expect("writes the tiny file");
    drop(base);
    let save_s = t.elapsed().as_secs_f64();

    let mut opt = StoreOptions::default();
    opt.rows = RowPlace::Disk;
    opt.memory_limit = Some(0);
    let (store, snap) = Store::open(&dir, b"gate", opt).expect("opens");
    let pager = store.pager().clone();
    let tiny_pager = Pager::new(Budget::new(Some(0)));
    let tiny = Tiny::open(&dir.join("tiny"), &tiny_pager).expect("opens the tiny file");

    let sets = [
        ExtSet {
            exts: CODE,
            outside: false,
        },
        ExtSet {
            exts: PICTURES,
            outside: false,
        },
    ];
    let row_opt = RowOptions::default();
    let measure = |pager: &Pager, spec: DeviceSpec, run: &dyn Fn() -> String| {
        pager.clear();
        pager.set_device(Some(spec));
        let s0 = pager.stats();
        let result = run();
        let s1 = pager.stats();
        pager.set_device(None);
        format!(
            "{}\t{}\t{}\t{:.3}\t{result}",
            s1.misses + s1.swept - s0.misses - s0.swept,
            s1.wasted - s0.wasted,
            s1.reads - s0.reads,
            s1.device_ns as f64 / 1e6,
        )
    };
    println!("model\tquery\tpages\twasted\treads\tmodel_ms\tresult");
    for m in &models {
        let spec = DeviceSpec::parse(m).expect("a device spec");
        assert!(spec.virtual_time, "the gate models in virtual time: {m}");
        for (name, rq, tabs) in store_queries() {
            let line = measure(&pager, spec, &|| {
                if tabs {
                    let t = snap
                        .query_tabs(&rq, &sets, &row_opt)
                        .expect("valid")
                        .expect("answered in one walk");
                    format!("{} {:?}", t.all, t.files)
                } else {
                    let h = snap.query(&rq, &row_opt).expect("valid");
                    format!("{} {:?}", h.rows.len(), h.total)
                }
            });
            println!("{m}\t{name}\t{line}");
        }
        for (name, rq) in tiny_queries() {
            let line = measure(&tiny_pager, spec, &|| {
                let h = tiny.query(&rq).expect("valid");
                let e = tiny.entries(&h.rows);
                format!("{} {:?}", e.len(), h.total)
            });
            println!("{m}\t{name}\t{line}");
        }
    }
    println!("corpus\t{CORPUS}\t{entries}\tbuild {build_s:.1} s\tsave {save_s:.1} s");
    drop(tiny);
    drop(snap);
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}

testkit::global_allocator!();
