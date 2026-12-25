//! What the disk space window asks of the index, at scale: a folder's contents and file counts,
//! the folders a treemap opens, the files by type, and what a search matched.
//!
//! ```text
//! cargo run --profile gate -p engine --example perf -- save <source> 20000000 <work>
//! cargo run --profile gate -p engine --example space_bench -- <work>/store <ram|packed|disk|tiny>
//! ```
//!
//! `ram`, `packed` and `disk` hold the index in memory, bit-packed in memory, and with its rows
//! on disk (`RowPlace::Disk`, no memory limit); `tiny` writes the tiny file beside the store
//! (or uses the one there) and reads it through an 8 MiB cache, over an engine of nothing else.
//! Every time is the best of three with whatever the earlier ones left in the caches, except
//! `.first`, which is the first call: from a cleared pager and file cache under `disk` and
//! `tiny`.
//!
//! `treemap.<w>x<h>` opens folders as a treemap of the root in that many pixels would: the
//! contents of every folder whose box is at least 4 pixels, largest first, down to children of
//! less than 4 pixels. It lays nothing out: it is what reading the boxes costs.
//!
//! Output: `name<TAB>value<TAB>unit`. The lines that count (`rows`, `files`, `boxes`,
//! `matched`) are the same for every mode over one store: they check the modes against one
//! another.

use engine::{ExtTotal, SpaceKind};
use index_core::{
    extension_of, Budget, ExtSet, Kind, LiveRow, Pager, QueryWatch, RowOptions, RowPlace, RowQuery,
    SizedChild, Snapshot, Store, StoreOptions, Tiny, TinyFolder, TinyLive, TinySpace, ROOT,
};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use testkit::bench;

/// The two ways the index is held, by one set of calls.
enum Index {
    Whole(Arc<Snapshot>),
    Tiny(TinySpace),
}

#[derive(Clone, Copy)]
enum Folder {
    Whole(u32),
    Tiny(TinyFolder),
}

impl Index {
    fn root(&self) -> Folder {
        match self {
            Index::Whole(_) => Folder::Whole(ROOT),
            Index::Tiny(t) => Folder::Tiny(t.root()),
        }
    }

    /// A folder's children, largest first: size, and the folder of one.
    fn children(
        &self,
        f: Folder,
        kids: &mut Vec<SizedChild>,
        out: &mut Vec<(u64, Option<Folder>)>,
    ) {
        out.clear();
        match (self, f) {
            (Index::Whole(s), Folder::Whole(f)) => {
                s.sized_children(f, None, kids);
                out.extend(kids.iter().map(|k| (k.size, k.folder.map(Folder::Whole))));
            }
            (Index::Tiny(t), Folder::Tiny(f)) => {
                let kids = t.children(f).into_iter();
                out.extend(kids.map(|k| (k.size, k.folder.map(Folder::Tiny))));
            }
            _ => unreachable!(),
        }
    }

    /// Files beneath each child folder, summed.
    fn child_files(&self, f: Folder) -> u64 {
        match (self, f) {
            (Index::Whole(s), Folder::Whole(f)) => {
                let kids = s.files_beneath_children(f).unwrap();
                kids.into_iter().map(|(_, n)| n).sum()
            }
            (Index::Tiny(t), Folder::Tiny(f)) => {
                let kids = t.children(f).into_iter().filter_map(|k| k.folder);
                kids.map(|f| t.space(f).files).sum()
            }
            _ => unreachable!(),
        }
    }

    fn by_type(&self, f: Folder) -> Vec<ExtTotal> {
        let watch = QueryWatch::default();
        let total = |ext: &[u8], files, bytes| ExtTotal {
            ext: String::from_utf8_lossy(ext).into_owned(),
            kind: SpaceKind::of(ext),
            files,
            bytes,
        };
        match (self, f) {
            (Index::Whole(s), Folder::Whole(f)) => {
                let all = s.space_by_extension(f, &watch).unwrap().into_iter();
                all.map(|x| total(s.extension(x.ext), x.files, x.bytes))
                    .collect()
            }
            (Index::Tiny(t), Folder::Tiny(f)) => {
                let all = t.by_extension(f, &watch).unwrap().into_iter();
                all.map(|x| total(&x.ext, x.files, x.bytes)).collect()
            }
            _ => unreachable!(),
        }
    }

    /// How many entries match `q`, and the bytes beneath the root they take up; `None` for the
    /// tiny file and more matches than the window asks it for.
    fn matched(&self, q: &RowQuery<'_>) -> Option<(u64, u64)> {
        match self {
            Index::Whole(s) => {
                let m = s.matched_space(q, &RowOptions::default(), None);
                let m = m.expect("a valid query").expect("counted");
                Some((m.entries(), m.size(ROOT)))
            }
            Index::Tiny(t) => {
                let mut q = *q;
                q.limit = 1 << 16;
                let found = t.view().query(&q, None).expect("a valid query");
                let n = found.total.unwrap();
                let rows: Vec<LiveRow> = found.rows;
                (n <= 1 << 16).then(|| (n, t.matched_size(&t.matched(&rows), t.root())))
            }
        }
    }
}

fn out(name: &str, value: f64, unit: &str) {
    println!("{name}\t{value:.3}\t{unit}");
}

/// Time `f`: its first call after `cold`, then the best of three more.
fn time<T>(name: &str, cold: &dyn Fn(), mut f: impl FnMut() -> T) -> T {
    cold();
    let t = Instant::now();
    let v = f();
    out(
        &format!("{name}.first"),
        t.elapsed().as_secs_f64() * 1e3,
        "ms",
    );
    let best = (0..3)
        .map(|_| {
            let t = Instant::now();
            std::hint::black_box(f());
            t.elapsed().as_secs_f64() * 1e3
        })
        .fold(f64::MAX, f64::min);
    out(name, best, "ms");
    v
}

/// The folders and the boxes a treemap of `area` pixels reads.
fn treemap(ix: &Index, area: f64) -> (u64, u64) {
    let (mut kids, mut list) = (Vec::new(), Vec::new());
    ix.children(ix.root(), &mut kids, &mut list);
    let total: u64 = list.iter().map(|k| k.0).sum();
    let least = (4.0 * total as f64 / area) as u64;
    let mut open = vec![ix.root()];
    let (mut folders, mut boxes) = (0, 0);
    while let Some(f) = open.pop() {
        ix.children(f, &mut kids, &mut list);
        folders += 1;
        for &(_, folder) in list.iter().take_while(|k| k.0 >= least.max(1)) {
            match folder {
                Some(f) => open.push(f),
                None => boxes += 1,
            }
        }
    }
    (folders, boxes)
}

fn open(dir: &Path, mode: &str) -> (Index, Box<dyn Fn()>) {
    let mut o = StoreOptions::default();
    o.packed = mode == "packed";
    if mode == "disk" {
        o.rows = RowPlace::Disk;
    }
    if mode != "tiny" {
        let (store, snap) = Store::open(dir, b"bench", o).expect("opens");
        let mut snap = (*snap).clone();
        let t = Instant::now();
        snap.count_folder_sizes();
        out("folder_totals", t.elapsed().as_secs_f64() * 1e3, "ms");
        let pager = store.pager().clone();
        let dir = dir.to_path_buf();
        let cold = move || {
            pager.clear();
            for f in std::fs::read_dir(&dir).unwrap() {
                let _ = bench::drop_file_cache(&f.unwrap().path());
            }
        };
        // The store holds the folder's lock and the pager: kept for the run.
        std::mem::forget(store);
        return (Index::Whole(Arc::new(snap)), Box::new(cold));
    }
    let file = dir.parent().unwrap().join("tiny");
    if !file.exists() {
        let snap = Store::open_read(dir, b"bench").expect("opens");
        Tiny::write(&snap, 1, file.parent().unwrap(), "tiny").expect("writes");
    }
    let pager = Pager::new(Budget::new(Some(8 << 20)));
    let tiny = Arc::new(Tiny::open(&file, &pager).expect("opens"));
    let cold = {
        let pager = pager.clone();
        move || {
            pager.clear();
            bench::drop_file_cache(&file).expect("drops the file from the file cache");
        }
    };
    let watch = QueryWatch::default();
    let totals = time("folder_totals", &cold, || {
        tiny.folder_totals(&watch).unwrap()
    });
    out("folder_totals.held", totals.bytes() as f64 / 1e6, "MB");
    let view = TinyLive::new(tiny).view();
    let space = TinySpace::new(view, Arc::new(totals)).expect("its own totals");
    (Index::Tiny(space), Box::new(cold))
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let modes = ["ram", "packed", "disk", "tiny"];
    if a.len() != 2 || !modes.contains(&a[1].as_str()) {
        eprintln!("usage: space_bench <store dir> <ram|packed|disk|tiny>");
        std::process::exit(2);
    }
    engine::tune_allocator();
    let (ix, cold) = open(Path::new(&a[0]), &a[1]);
    out("rss.open", bench::mem().resident as f64 / 1e6, "MB");

    // The folder with the most children, and the way down to it by the largest folder.
    let (mut kids, mut list) = (Vec::new(), Vec::new());
    let mut widest = (0usize, ix.root());
    let mut open = vec![ix.root()];
    let mut seen = 0;
    while let Some(f) = open.pop() {
        ix.children(f, &mut kids, &mut list);
        if list.len() > widest.0 {
            widest = (list.len(), f);
        }
        seen += 1;
        if seen < 20_000 {
            open.extend(list.iter().filter_map(|k| k.1));
        }
    }
    out("widest.children", widest.0 as f64, "x");
    time("children.widest", &*cold, || {
        ix.children(widest.1, &mut kids, &mut list)
    });
    let top = {
        ix.children(ix.root(), &mut kids, &mut list);
        list.iter().find_map(|k| k.1).unwrap_or(ix.root())
    };
    for (name, f) in [("root", ix.root()), ("top", top), ("widest", widest.1)] {
        let n = time(&format!("child_files.{name}"), &*cold, || ix.child_files(f));
        out(&format!("child_files.{name}.files"), n as f64, "files");
    }
    for (w, h) in [(1664, 660), (3200, 1600)] {
        let name = format!("treemap.{w}x{h}");
        let (folders, boxes) = time(&name, &*cold, || treemap(&ix, (w * h) as f64));
        out(&format!("{name}.folders"), folders as f64, "folders");
        out(&format!("{name}.boxes"), boxes as f64, "boxes");
    }
    for (name, f) in [("root", ix.root()), ("top", top)] {
        let types = time(&format!("by_type.{name}"), &*cold, || ix.by_type(f));
        let files: u64 = types.iter().map(|t| t.files).sum();
        let bytes: u64 = types.iter().map(|t| t.bytes).sum();
        out(&format!("by_type.{name}.exts"), types.len() as f64, "x");
        out(&format!("by_type.{name}.files"), files as f64, "files");
        out(&format!("by_type.{name}.size"), bytes as f64 / 1e9, "GB");
        let code = types.iter().filter(|t| t.kind == SpaceKind::Code);
        let code: u64 = code.map(|t| t.bytes).sum();
        out(&format!("by_type.{name}.code"), code as f64 / 1e9, "GB");
    }
    debug_assert_eq!(extension_of(b"a.b"), Some(&b"b"[..]));
    let so: [&[u8]; 1] = [b"so"];
    let queries: [(&str, &[u8], Kind, bool); 5] = [
        ("libstdc", b"libstdc", Kind::Any, false),
        ("ext_so", b"", Kind::Any, true),
        ("config", b"config", Kind::Any, false),
        ("folders_src", b"src", Kind::Folders, false),
        ("e", b"e", Kind::Any, false),
    ];
    for (name, text, kind, ext) in queries {
        let mut q = RowQuery::default();
        q.text = (!text.is_empty()).then_some(text);
        q.kind = kind;
        q.exts = ext.then_some(ExtSet {
            exts: &so,
            outside: false,
        });
        let name = format!("matched.{name}");
        match time(&name, &*cold, || ix.matched(&q)) {
            Some((n, bytes)) => {
                out(&format!("{name}.entries"), n as f64, "x");
                out(&format!("{name}.size"), bytes as f64 / 1e9, "GB");
            }
            None => println!("{name}.entries\ttoo many\t"),
        }
    }
    let m = bench::mem();
    out("rss.end", m.resident as f64 / 1e6, "MB");
    out("rss.peak", m.peak as f64 / 1e6, "MB");
}
