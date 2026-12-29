#![allow(clippy::field_reassign_with_default)]
//! The tiny index against the snapshot it was written from, on trees large enough that every
//! section spans many pages, and on a snapshot with changes over its base (new names, runs).
//! The thin model check lives in rows_oracle.rs; this one compares with `Snapshot::query`.

use super::compare::RUN;
use super::query::FIRST_PAGES;
use super::*;
use crate::attr::AttrSet;
use crate::base::{Base, BuildOptions, EntryInput, NO_PARENT};
use crate::budget::{Budget, Tag};
use crate::error::QueryError;
use crate::fold::Fold;
use crate::rows::{ExtSet, Kind, Labels, Order, RowQuery, SortKey};
use crate::target::ListedChild;
use crate::view::Hit;
use crate::writer::{Writer, WriterOptions};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len())]
    }
}

const WORDS: &[&str] = &[
    "config",
    "main",
    "lib",
    "readme",
    "system",
    "python",
    "src",
    "Résumé",
    "ÉCOLE",
    "ecole",
    "e\u{301}cole",
    "straße",
    "STRASSE",
    "Ωmega",
    "data",
    "x",
    "ab",
    "abc",
    "abcd",
    "abcde",
    "driver",
    "kernel",
    "window",
    "zz",
    "q",
    "mod",
    "test",
    "photo",
    "ſecret",
    "KELVIN",
    "\u{212A}elvin",
];
const EXTS: &[&str] = &[
    "", ".rs", ".txt", ".PNG", ".png", ".md", ".tar.gz", ".", ".c", ".jpg",
];

fn name(rng: &mut Rng, long: bool) -> Vec<u8> {
    let mut s = String::new();
    for _ in 0..1 + rng.below(3) {
        s.push_str(rng.pick(WORDS));
        if rng.below(3) == 0 {
            s.push_str(&format!("{}", rng.below(50)));
        }
    }
    if long && rng.below(20) == 0 {
        for _ in 0..rng.below(40) {
            s.push_str(rng.pick(WORDS));
        }
    }
    s.push_str(rng.pick(EXTS));
    s.into_bytes()
}

/// A random tree of about `n` entries, as build input.
fn tree(rng: &mut Rng, n: usize) -> Vec<(u32, Vec<u8>, bool, u64, i64)> {
    let mut out: Vec<(u32, Vec<u8>, bool, u64, i64)> = Vec::new();
    let mut folders: Vec<u32> = vec![NO_PARENT];
    let mut seen = std::collections::HashSet::new();
    while out.len() < n {
        let parent = *rng.pick(&folders);
        let is_dir = rng.below(6) == 0;
        let nm = name(rng, true);
        if !seen.insert((parent, nm.clone())) {
            continue;
        }
        let size = if is_dir {
            0
        } else {
            [0, 1, 7, 4096, 1 << 30][rng.below(5)] + rng.below(3) as u64
        };
        let modified = [0i64, -5, 1_700_000_000, 42][rng.below(4)] + rng.below(4) as i64;
        if is_dir {
            folders.push(out.len() as u32);
        }
        out.push((parent, nm, is_dir, size, modified));
    }
    out
}

/// Add folders inside one another, each with a file and a folder beside the next, down to
/// paths of some 9,000 bytes: more than a page of the file holds. Beside them, folders whose
/// paths are up to three bytes under and over the longest written out, some first in a page.
fn add_deep(t: &mut Vec<(u32, Vec<u8>, bool, u64, i64)>) {
    let mut parent = NO_PARENT;
    for i in 0..60 {
        let at = t.len() as u32;
        t.push((
            parent,
            format!("{i:02}{}", "deep".repeat(37)).into_bytes(),
            true,
            0,
            5,
        ));
        t.push((at, format!("config {i}.rs").into_bytes(), false, i, 7));
        t.push((at, b"beside".to_vec(), true, 0, 9));
        t.push((at + 2, b"main.png".to_vec(), false, 2 * i, 3));
        parent = at;
    }
    let mut parent = NO_PARENT;
    let mut len = 0;
    for _ in 0..40 {
        let at = t.len() as u32;
        t.push((parent, b"e".repeat(99), true, 0, 5));
        len += 99 + usize::from(parent != NO_PARENT);
        parent = at;
    }
    for path in super::format::PATH_MAX - 3..=super::format::PATH_MAX + 3 {
        for c in [b"a", b"m", b"z"] {
            let at = t.len() as u32;
            t.push((parent, c.repeat(path - len - 1), true, 0, 5));
            t.push((at, b"config.rs".to_vec(), false, 1, 7));
        }
    }
}

/// The attributes of an entry of these trees: about a third of the files are online only, and
/// half are hidden or read-only, as folders are.
fn extra_of(is_dir: bool, size: u64) -> Attrs {
    let online = !is_dir && size % 3 == 2;
    let shown = [Attrs::READONLY, 0, Attrs::HIDDEN | Attrs::SYSTEM, 0];
    Attrs {
        flags: shown[(size % 4) as usize] | if online { Attrs::ONLINE } else { 0 },
        ..Attrs::default()
    }
}

/// Labels of the extensions above: "TXT" files are called as folders are but for the case, and
/// "gz" ones by the extension of others.
static LABELS: Labels = Labels {
    known: &[("rs", "Rust"), ("txt", "FOLDER"), ("gz", "Md")],
    folder: "Folder",
    none: "File",
};

const ORDERS: [SortKey; 6] = [
    SortKey::Tree,
    SortKey::Name,
    SortKey::Attr(Attr::Size),
    SortKey::Attr(Attr::Modified),
    SortKey::Label(&LABELS),
    SortKey::Flags,
];

fn base_of(t: &[(u32, Vec<u8>, bool, u64, i64)]) -> Base {
    base_keeping(t, AttrSet::ONLINE)
}

/// A base that also keeps the flags rows are sorted by: `base_of` refuses that order.
fn flagged_base_of(t: &[(u32, Vec<u8>, bool, u64, i64)]) -> Base {
    base_keeping(t, AttrSet::ONLINE.union(AttrSet::FLAGS))
}

fn base_keeping(t: &[(u32, Vec<u8>, bool, u64, i64)], attrs: AttrSet) -> Base {
    let entries: Vec<EntryInput> = t
        .iter()
        .map(|(parent, name, is_dir, size, modified)| EntryInput {
            parent: *parent,
            name,
            is_dir: *is_dir,
            size: *size,
            modified: *modified,
        })
        .collect();
    let mut opt = BuildOptions::default();
    opt.segment_rows = 700;
    opt.block_rows = 64;
    opt.attrs = attrs;
    let extra: Vec<Attrs> = t.iter().map(|e| extra_of(e.2, e.3)).collect();
    Base::build_attrs(&entries, &extra, &opt).unwrap()
}

fn path(snap: &Snapshot, h: Hit) -> Vec<Vec<u8>> {
    snap.path(h).unwrap().iter().map(|c| c.to_vec()).collect()
}

fn folder_path(snap: &Snapshot, mut f: u32) -> Vec<Vec<u8>> {
    // Walk up through the folder rows: the path of any entry of the folder, less its name.
    let view = snap.view();
    let mut out = Vec::new();
    while f != crate::base::ROOT {
        let e = view.tree.dir.get(f).unwrap();
        out.push(view.name(e.name).to_vec());
        f = e.parent;
    }
    out.reverse();
    out
}

fn check_all(snap: &Snapshot, rng: &mut Rng, queries: usize) {
    let bytes = Tiny::write_to_vec(snap, 9).unwrap();
    let mut tiny = Tiny::from_bytes(bytes, &Pager::new(Budget::new(Some(0)))).unwrap();
    assert_eq!(tiny.rows(), snap.rows());
    // Every folder is found by its path.
    let view = snap.view();
    let mut folders: Vec<(u32, Vec<Vec<u8>>)> = Vec::new();
    for f in 0..view.tree.dir.ids() {
        if f != crate::base::ROOT && view.tree.dir.get(f).is_some() {
            let p = folder_path(snap, f);
            let refs: Vec<&[u8]> = p.iter().map(Vec::as_slice).collect();
            assert_eq!(snap.folder_by_path(&refs), Some(f));
            let t = tiny
                .folder_by_path(&refs)
                .unwrap_or_else(|| panic!("folder {p:?}"));
            folders.push((t, p));
        }
    }
    let texts: Vec<Vec<u8>> = [
        "e", "E", "co", "con", "conf", "confi", "config", "system", "ecole", "école", "ÉCOLE",
        "strasse", "straße", "ss", "s", "k", "kelvin", "abcde", "zzq", "qq", ".png", "rs", "1",
        "résumé", "resume", "ωm", "x.t", "ab",
    ]
    .iter()
    .map(|s| s.as_bytes().to_vec())
    .chain([vec![0xff, b'a'], b"de\xc3".to_vec()])
    .collect();
    for i in 0..queries {
        // Few enough blocks that some lists are passed over, or as many as the program reads.
        tiny.list_blocks = [tiny.block_fences.len() as u64 / 2, LIST_BLOCKS][i % 2];
        let text = (rng.below(5) != 0).then(|| rng.pick(&texts).clone());
        let also_w: Vec<Vec<u8>> = (0..rng.below(3) / 2)
            .map(|_| rng.pick(&texts).clone())
            .collect();
        let not_w: Vec<Vec<u8>> = (0..rng.below(4) / 3)
            .map(|_| rng.pick(&texts).clone())
            .collect();
        let also: Vec<&[u8]> = also_w.iter().map(Vec::as_slice).collect();
        let not: Vec<&[u8]> = not_w.iter().map(Vec::as_slice).collect();
        let exts_v: Vec<&[u8]> = vec![b"png", b"RS", b"md"];
        let mut q = RowQuery::default();
        q.text = text.as_deref();
        q.also = &also;
        q.not = &not;
        if rng.below(8) == 0 {
            q.ext = Some([b"png".as_slice(), b"rs", b"gz", b"TXT"][rng.below(4)]);
        }
        if rng.below(8) == 0 {
            q.exts = Some(ExtSet {
                exts: &exts_v,
                outside: rng.below(2) == 0,
            });
        }
        q.kind = [Kind::Any, Kind::Any, Kind::Files, Kind::Folders][rng.below(4)];
        if rng.below(5) == 0 {
            q.size = Some([(0, 0), (1, 5000), (1 << 30, u64::MAX), (5, 3)][rng.below(4)]);
        }
        if rng.below(6) == 0 {
            q.modified = Some([(0, 2), (-10, 0), (1_700_000_000, i64::MAX)][rng.below(3)]);
        }
        let scope = (rng.below(3) == 0 && !folders.is_empty()).then(|| rng.pick(&folders).clone());
        q.order = Order {
            key: *rng.pick(&ORDERS),
            descending: rng.below(2) == 0,
        };
        q.offset = [0, 0, 1, 7, 100][rng.below(5)];
        q.limit = [0, 1, 5, 30, 1000][rng.below(5)];
        q.want_total = rng.below(2) == 0;
        q.fold = if rng.below(2) == 0 {
            Fold::Case
        } else {
            Fold::Bare
        };
        let mut tq = q;
        if let Some((t, p)) = &scope {
            let refs: Vec<&[u8]> = p.iter().map(Vec::as_slice).collect();
            q.scope = snap.folder_by_path(&refs);
            tq.scope = Some(*t);
        }
        let want = plain(snap).query(&q, &crate::rows::RowOptions::default());
        for plan in [
            TinyPlan::Auto,
            TinyPlan::Lists,
            TinyPlan::Scan,
            TinyPlan::Stretch,
        ] {
            let got = tiny.query_planned(&tq, plan);
            match (&want, got) {
                (Err(a), Err(b)) => assert_eq!(*a, b),
                (Ok(w), Ok(g)) => {
                    let wp: Vec<Vec<Vec<u8>>> = w.rows.iter().map(|&h| path(snap, h)).collect();
                    let gp: Vec<Vec<Vec<u8>>> =
                        tiny.entries(&g.rows).into_iter().map(|e| e.path).collect();
                    assert_eq!(w.total, g.total, "query {i} {q:?} plan {plan:?}");
                    assert_eq!(wp, gp, "query {i} {q:?} plan {plan:?}");
                }
                (w, g) => panic!("query {i} {q:?}: {w:?} against {g:?}"),
            }
        }
        if want.is_ok() {
            let mut cq = q;
            cq.want_total = true;
            cq.limit = 0;
            let n = snap
                .query(&cq, &crate::rows::RowOptions::default())
                .unwrap()
                .total
                .unwrap();
            match tiny.quick_count(&tq).unwrap() {
                TinyCount::Exact(m) => assert_eq!(m, n, "{q:?}"),
                TinyCount::AtMost(m) => assert!(m >= n, "{q:?}: {m} < {n}"),
            }
        }
    }
    assert!(!tiny.damaged());
}

#[test]
fn a_large_tree_answers_as_its_snapshot() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let t = tree(&mut rng, 6000);
    let snap = Snapshot::new(Arc::new(flagged_base_of(&t)));
    check_all(&snap, &mut rng, 400);
}

#[test]
fn a_snapshot_with_changes_answers_as_itself() {
    let mut rng = Rng(12345);
    let t = tree(&mut rng, 2500);
    let start = Snapshot::new(Arc::new(flagged_base_of(&t)));
    let mut w = Writer::new(&start, WriterOptions::default());
    let mut folders = vec![crate::base::ROOT];
    for _ in 0..600 {
        let parent = *rng.pick(&folders);
        let nm = name(&mut rng, false);
        match rng.below(5) {
            0 => {
                if let Ok(f) = w.put_folder(parent, &nm, 3) {
                    folders.push(f);
                }
            }
            1 => {
                w.remove(parent, &nm);
            }
            _ => {
                let size = rng.below(9000) as u64;
                let extra = extra_of(false, size);
                let _ = w.put_file_with(parent, &nm, size, rng.below(9) as i64, &extra);
            }
        }
    }
    let snap = w.publish().expect("changes");
    check_all(&snap, &mut rng, 300);
}

// ---------------------------------------------------------------------------------------------
// The live layer: the file plus changes against the same changes on the index held whole
// ---------------------------------------------------------------------------------------------

/// The folder at `comps` through a target's own lookups, as the ingest layer finds it.
fn resolve(t: &dyn crate::target::Target, comps: &[Vec<u8>]) -> Option<u32> {
    let mut f = crate::base::ROOT;
    for c in comps {
        f = t.find(f, c)?.folder?;
    }
    Some(f)
}

/// One change, by paths, made the way the ingest layer makes them.
#[derive(Clone, Debug)]
enum Op {
    /// The folder holds exactly these children.
    List(Vec<Vec<u8>>, Vec<(Vec<u8>, bool, u64, i64)>),
    Remove(Vec<Vec<u8>>, Vec<u8>),
    /// Make sure the folder exists, creating the missing folders above it (`apply::ensure`).
    Ensure(Vec<Vec<u8>>, i64),
    /// Keep a listed time for the folder, or forget it.
    Listed(Vec<Vec<u8>>, Option<i64>),
    /// Where the change journal stands.
    Mark(Vec<u8>),
}

/// `children` as a listing found them.
fn listing_of(children: &[(Vec<u8>, bool, u64, i64)]) -> Vec<ListedChild<'_>> {
    children
        .iter()
        .map(|&(ref name, is_dir, size, modified)| ListedChild {
            name,
            is_dir,
            size,
            modified,
            extra: extra_of(is_dir, size),
        })
        .collect()
}

fn apply_op(t: &mut dyn crate::target::Target, op: &Op) {
    match op {
        Op::List(comps, children) => {
            if let Some(f) = resolve(t, comps) {
                let listing = listing_of(children);
                t.sync_children(f, &listing);
            }
        }
        Op::Remove(comps, name) => {
            if let Some(f) = resolve(t, comps) {
                t.remove(f, name);
            }
        }
        Op::Mark(m) => {
            t.set_mark(m);
        }
        Op::Listed(comps, time) => {
            if let Some(f) = resolve(t, comps) {
                t.set_listed(f, *time);
            }
        }
        Op::Ensure(comps, modified) => {
            let mut f = crate::base::ROOT;
            for (i, c) in comps.iter().enumerate() {
                let last = i + 1 == comps.len();
                if !last {
                    if let Some(g) = t.find(f, c).and_then(|x| x.folder) {
                        f = g;
                        continue;
                    }
                }
                f = match if last {
                    t.put_folder_with(f, c, *modified, &Attrs::default())
                } else {
                    t.put_folder(f, c, 0)
                } {
                    Ok(g) => g,
                    Err(_) => return,
                };
            }
        }
    }
}

/// Every living folder of `snap` with its path.
fn folders_of(snap: &Snapshot) -> Vec<(u32, Vec<Vec<u8>>)> {
    let view = snap.view();
    (0..view.tree.dir.ids())
        .filter(|&f| view.tree.dir.get(f).is_some())
        .map(|f| (f, folder_path(snap, f)))
        .collect()
}

fn random_op(rng: &mut Rng, w: &Writer, folders: &[(u32, Vec<Vec<u8>>)]) -> Op {
    let (f, comps) = rng.pick(folders).clone();
    match rng.below(14) {
        13 => Op::Mark(vec![b'm', rng.below(250) as u8]),
        10 | 11 => Op::Listed(comps, [None, Some(5), Some(77), Some(-3)][rng.below(4)]),
        12 => {
            // A listing that changes nothing.
            let children = w
                .children(f)
                .unwrap_or_default()
                .into_iter()
                .map(|(n, x)| (n, x.is_dir, x.size, x.modified))
                .collect();
            Op::List(comps, children)
        }
        0..=5 => {
            let mut children: Vec<(Vec<u8>, bool, u64, i64)> = w
                .children(f)
                .unwrap_or_default()
                .into_iter()
                .map(|(n, x)| (n, x.is_dir, x.size, x.modified))
                .collect();
            children.retain(|_| rng.below(6) != 0);
            for c in children.iter_mut() {
                match rng.below(8) {
                    0 => c.2 = rng.below(5000) as u64,
                    1 => c.3 = rng.below(9) as i64,
                    2 => {
                        c.1 = !c.1;
                        if c.1 {
                            c.2 = 0;
                        }
                    }
                    _ => {}
                }
            }
            for _ in 0..rng.below(5) {
                let d = rng.below(4) == 0;
                children.push((
                    name(rng, false),
                    d,
                    if d { 0 } else { rng.below(9000) as u64 },
                    rng.below(9) as i64,
                ));
            }
            Op::List(comps, children)
        }
        6 | 7 => {
            let kids = w.children(f).unwrap_or_default();
            let n = if kids.is_empty() || rng.below(4) == 0 {
                name(rng, false)
            } else {
                rng.pick(&kids).0.clone()
            };
            Op::Remove(comps, n)
        }
        _ => {
            let mut c = comps;
            for _ in 0..1 + rng.below(2) {
                c.push(name(rng, false));
            }
            Op::Ensure(c, rng.below(9) as i64)
        }
    }
}

/// `snap` without its folder totals: the tiny profile keeps none, so its folders sort by their
/// own row's size, as the index does before it counts them.
fn plain(snap: &Snapshot) -> Snapshot {
    let mut s = snap.clone();
    s.forget_folder_sizes();
    s
}

fn check_live(snap: &Snapshot, view: &TinyView, rng: &mut Rng, queries: usize) {
    let folders = folders_of(snap);
    let texts: Vec<&[u8]> = vec![
        b"e", b"co", b"conf", b"config", b"ecole", b"strasse", b"s", b"abcde", b".png", b"rs",
        b"1", b"resume", b"x", b"zz",
    ];
    for i in 0..queries {
        let mut q = RowQuery::default();
        q.text = (rng.below(4) != 0).then(|| *rng.pick(&texts));
        q.kind = [Kind::Any, Kind::Any, Kind::Files, Kind::Folders][rng.below(4)];
        if rng.below(6) == 0 {
            q.size = Some([(0, 0), (1, 5000), (1 << 30, u64::MAX)][rng.below(3)]);
        }
        q.order = Order {
            key: *rng.pick(&ORDERS),
            descending: rng.below(2) == 0,
        };
        q.offset = [0, 0, 1, 7, 100][rng.below(5)];
        q.limit = [0, 1, 5, 30, 1000][rng.below(5)];
        q.want_total = rng.below(3) != 0;
        let scope = (rng.below(3) == 0).then(|| rng.pick(&folders).clone());
        let refs: Option<Vec<&[u8]>> = scope
            .as_ref()
            .map(|(_, p)| p.iter().map(Vec::as_slice).collect());
        let mut fq = q;
        fq.scope = scope.as_ref().map(|s| s.0);
        let want = plain(snap).query(&fq, &crate::rows::RowOptions::default());
        for plan in [
            TinyPlan::Auto,
            TinyPlan::Lists,
            TinyPlan::Scan,
            TinyPlan::Stretch,
        ] {
            let got = view.query_planned(&q, refs.as_deref(), plan);
            match (&want, got) {
                (Err(a), Err(b)) => assert_eq!(*a, b),
                (Ok(w), Ok(g)) => {
                    let wp: Vec<Vec<Vec<u8>>> = w.rows.iter().map(|&h| path(snap, h)).collect();
                    let gp: Vec<Vec<Vec<u8>>> =
                        view.entries(&g.rows).into_iter().map(|e| e.path).collect();
                    assert_eq!(
                        w.total, g.total,
                        "query {i} {q:?} scope {scope:?} plan {plan:?}"
                    );
                    assert_eq!(wp, gp, "query {i} {q:?} scope {scope:?} plan {plan:?}");
                }
                (w, g) => panic!("query {i} {q:?}: {w:?} against {g:?}"),
            }
        }
        if let Ok(w) = &want {
            let mut cq = fq;
            cq.want_total = true;
            cq.limit = 0;
            let n = snap
                .query(&cq, &crate::rows::RowOptions::default())
                .unwrap()
                .total
                .unwrap();
            let _ = w;
            match view.quick_count(&q, refs.as_deref()).unwrap() {
                TinyCount::Exact(m) => assert_eq!(m, n, "{q:?} {scope:?}"),
                TinyCount::AtMost(m) => assert!(m >= n, "{q:?}: {m} < {n}"),
            }
        }
    }
}

/// The disk space calls of the live view, against the same calls of the index held whole:
/// every folder's total, files, children and extensions, and what some searches matched.
fn same_space(snap: &Snapshot, view: &Arc<TinyView>) {
    use crate::{MatchedSpace, QueryWatch, TinySpace};
    let mut counted = snap.clone();
    counted.count_folder_sizes();
    let snap = &counted;
    let watch = QueryWatch::default();
    let totals = Arc::new(view.tiny().folder_totals(&watch).unwrap());
    let space = TinySpace::new(view.clone(), totals).unwrap();
    let online = snap.online_space(&watch);
    let online_of = |f: u32| online.as_ref().map_or(0, |o| o.size(f));
    let folders = folders_of(snap);
    let refs = |p: &[Vec<u8>]| -> Vec<Vec<u8>> { p.to_vec() };
    let mut searches: Vec<(MatchedSpace, crate::TinyMatched)> = Vec::new();
    for (text, kind) in [("co", Kind::Any), ("e", Kind::Files), ("s", Kind::Folders)] {
        let mut q = RowQuery::default();
        q.text = Some(text.as_bytes());
        q.kind = kind;
        q.limit = 1 << 16;
        let hits = view.query(&q, None).unwrap().rows;
        let opt = crate::rows::RowOptions::default();
        let full = snap.matched_space(&q, &opt, online.as_ref());
        searches.push((full.unwrap().unwrap(), space.matched(&hits)));
    }
    for (id, path) in &folders {
        let path = refs(path);
        let comps: Vec<&[u8]> = path.iter().map(Vec::as_slice).collect();
        let f = space.folder(&comps).expect("a living folder");
        assert_eq!(space.path(f), path);
        let want = TinySum {
            bytes: snap.folder_size(*id).unwrap() - online_of(*id),
            files: snap.files_beneath(*id).unwrap(),
            online: online_of(*id),
        };
        assert_eq!(space.space(f), want, "{path:?}");

        let mut kids = Vec::new();
        assert!(snap.sized_children(*id, online.as_ref(), &mut kids));
        let mut want: Vec<(u64, u64, Vec<u8>, bool)> = kids
            .iter()
            .map(|k| {
                let name = snap.entry(k.hit).unwrap().name.to_vec();
                (k.size, k.online, name, k.folder.is_some())
            })
            .collect();
        let found = space.children(f);
        assert!(found.windows(2).all(|w| w[0].size >= w[1].size));
        let mut got: Vec<(u64, u64, Vec<u8>, bool)> = found
            .iter()
            .map(|k| (k.size, k.online, k.name.clone(), k.folder.is_some()))
            .collect();
        got.sort();
        want.sort();
        assert_eq!(got, want, "{path:?}");
        for k in &found {
            let e = &view.entries(&[k.row])[0];
            assert_eq!(e.path.split_last().unwrap(), (&k.name, &path[..]));
            if let Some(kf) = k.folder {
                let comps: Vec<&[u8]> = e.path.iter().map(Vec::as_slice).collect();
                assert_eq!(space.folder(&comps), Some(kf));
            }
        }

        let mut want: Vec<(Vec<u8>, u64, u64)> = snap
            .space_by_extension(*id, &watch)
            .unwrap()
            .into_iter()
            .map(|x| (snap.extension(x.ext).to_vec(), x.files, x.bytes))
            .collect();
        let mut got: Vec<(Vec<u8>, u64, u64)> = space
            .by_extension(f, &watch)
            .unwrap()
            .into_iter()
            .map(|x| (x.ext, x.files, x.bytes))
            .collect();
        want.sort();
        got.sort();
        assert_eq!(got, want, "{path:?}");

        for (full, tiny) in &searches {
            assert_eq!(space.matched_whole(tiny, f), full.whole(*id), "{path:?}");
            assert_eq!(space.matched_size(tiny, f), full.size(*id), "{path:?}");
        }
    }
}

/// Every folder looks up, and keeps a listed time, as on the index held whole: by path, each
/// child found the same (but for folder IDs), and the folder found again from its parent.
fn same_lookups(full: &Writer, live: &TinyLive, folders: &[(u32, Vec<Vec<u8>>)]) {
    use crate::target::Target;
    for (_, comps) in folders {
        let a = resolve(full, comps).expect("the folder");
        let b = resolve(live, comps).expect("the folder, live");
        assert_eq!(full.listed(a), Target::listed(live, b), "{comps:?}");
        for (name, x) in full.children(a).unwrap_or_default() {
            let y = Target::find(live, b, &name).expect("the child, live");
            assert_eq!(
                (x.is_dir, x.size, x.modified, x.extra, x.folder.is_some()),
                (y.is_dir, y.size, y.modified, y.extra, y.folder.is_some()),
                "{comps:?} {name:?}"
            );
            if let Some(f) = y.folder {
                assert!(live.is_folder_at(f, b, &name), "{comps:?} {name:?}");
                assert!(!live.is_folder_at(f, b, b"no such name"));
            }
        }
    }
}

/// Listing every folder again as it is changes nothing: nothing is read in from the file, the
/// view stays the file's, and the listed times set on the way are kept by the file's folders.
#[test]
fn listing_an_unchanged_tree_reads_nothing_in() {
    use crate::target::Target;
    let mut rng = Rng(5);
    let t = tree(&mut rng, 3000);
    let snap = Snapshot::new(Arc::new(base_of(&t)));
    let bytes = Tiny::write_to_vec(&snap, 1).unwrap();
    let tiny = Arc::new(Tiny::from_bytes(bytes, &Pager::new(Budget::new(Some(0)))).unwrap());
    let mut live = TinyLive::new(tiny);
    let empty = live.held_bytes();
    let w = Writer::new(&snap, WriterOptions::default());
    for (i, (f, comps)) in folders_of(&snap).into_iter().enumerate() {
        let children: Vec<(Vec<u8>, bool, u64, i64)> = w
            .children(f)
            .unwrap_or_default()
            .into_iter()
            .map(|(n, x)| (n, x.is_dir, x.size, x.modified))
            .collect();
        apply_op(&mut live, &Op::List(comps.clone(), children));
        apply_op(&mut live, &Op::Listed(comps.clone(), Some(1000 + i as i64)));
        let g = resolve(&live, &comps).unwrap();
        assert_eq!(Target::listed(&live, g), Some(1000 + i as i64));
    }
    let view = live.view();
    assert!(view.unchanged(), "nothing read in");
    assert!(
        live.held_bytes() < empty + 200_000,
        "{} bytes held",
        live.held_bytes()
    );
}

/// The folders that changed over the file, under the places asked for, and those on the way to
/// them: what the file lacks.
#[test]
fn the_live_layer_names_the_folders_that_changed() {
    let path = |p: &str| -> Vec<Vec<u8>> { p.split('/').map(|c| c.as_bytes().to_vec()).collect() };
    let entries = [
        (NO_PARENT, b"nas".to_vec(), true, 0, 5),
        (0, b"a".to_vec(), true, 0, 5),
        (0, b"b".to_vec(), true, 0, 5),
        (NO_PARENT, b"local".to_vec(), true, 0, 5),
    ];
    let snap = Snapshot::new(Arc::new(base_of(&entries)));
    let bytes = Tiny::write_to_vec(&snap, 1).unwrap();
    let tiny = Arc::new(Tiny::from_bytes(bytes, &Pager::new(Budget::new(Some(0)))).unwrap());
    let mut live = TinyLive::new(tiny);
    let nas = [path("nas")];
    assert_eq!(live.changed_under(&nas, 9), Some(vec![]));
    for (folder, file) in [("nas/a", "new"), ("local", "new")] {
        let file = (file.as_bytes().to_vec(), false, 1, 1);
        apply_op(&mut live, &Op::List(path(folder), vec![file]));
    }
    assert_eq!(
        live.changed_under(&nas, 9),
        Some(vec![path("nas"), path("nas/a")])
    );
    assert_eq!(live.changed_under(&nas, 1), None, "too many");
    let both = [path("nas"), path("local")];
    assert_eq!(
        live.changed_under(&both, 9),
        Some(vec![path("local"), path("nas"), path("nas/a")])
    );
}

/// A query the index refuses is refused with its own error, in any folder: one of the file, one
/// of the changes, one that neither has, or none.
#[test]
fn the_live_layer_refuses_what_the_index_refuses() {
    use crate::target::Target;
    let entries = [
        (NO_PARENT, b"in-file".to_vec(), true, 0, 5),
        (0, b"a.txt".to_vec(), false, 9, 5),
    ];
    let snap = Snapshot::new(Arc::new(base_of(&entries)));
    let bytes = Tiny::write_to_vec(&snap, 1).unwrap();
    let tiny = Arc::new(Tiny::from_bytes(bytes, &Pager::new(Budget::new(Some(0)))).unwrap());
    let mut live = TinyLive::new(tiny);
    live.put_folder_with(crate::ROOT, b"in-changes", 1, &Attrs::default())
        .unwrap();
    let view = live.view();
    let good = RowQuery {
        limit: 10,
        want_total: true,
        ..Default::default()
    };
    let bad = [
        (
            RowQuery {
                text: Some(b""),
                ..good
            },
            QueryError::EmptyText,
        ),
        (
            RowQuery {
                also: &[b"a\0b"],
                ..good
            },
            QueryError::SeparatorInText,
        ),
        (
            RowQuery {
                not: &[b""],
                ..good
            },
            QueryError::EmptyText,
        ),
        (
            RowQuery {
                ext: Some(b"a.b"),
                ..good
            },
            QueryError::BadExtension,
        ),
        (
            RowQuery {
                created: Some((0, 1)),
                ..good
            },
            QueryError::NotIndexed(AttrSet::CREATED),
        ),
        (
            RowQuery {
                order: Order {
                    key: SortKey::Flags,
                    descending: false,
                },
                ..good
            },
            QueryError::NotIndexed(AttrSet::FLAGS),
        ),
    ];
    let known: [Option<&[&[u8]]>; 3] = [None, Some(&[b"in-file"]), Some(&[b"in-changes"])];
    let unknown: Option<&[&[u8]]> = Some(&[b"nowhere"]);
    for (q, error) in &bad {
        for scope in known.into_iter().chain([unknown]) {
            assert_eq!(view.query(q, scope).unwrap_err(), *error, "{q:?} {scope:?}");
            assert_eq!(view.quick_count(q, scope), Err(*error), "{q:?} {scope:?}");
        }
    }
    for scope in known {
        assert!(view.query(&good, scope).is_ok(), "{scope:?}");
    }
    let error = QueryError::UnknownScope;
    assert_eq!(view.query(&good, unknown).unwrap_err(), error);
    assert_eq!(view.quick_count(&good, unknown), Err(error));
}

// One test per seed, so the test threads run the seeds side by side: together they were the
// slowest unit test of index-core (37 s of the fast tier's 67 s, 2026-12-06).
#[test]
fn the_live_layer_answers_as_the_index_with_the_same_changes_seed_7() {
    live_layer_answers_as_the_index(&tree(&mut Rng(7), 1500), 7);
}

#[test]
fn the_live_layer_answers_as_the_index_with_the_same_changes_seed_99() {
    live_layer_answers_as_the_index(&tree(&mut Rng(99), 1500), 99);
}

#[test]
fn the_live_layer_answers_as_the_index_with_the_same_changes_seed_2024() {
    live_layer_answers_as_the_index(&tree(&mut Rng(2024), 1500), 2024);
}

#[test]
fn the_live_layer_answers_as_the_index_with_paths_longer_than_a_page() {
    let mut t = tree(&mut Rng(41), 300);
    add_deep(&mut t);
    live_layer_answers_as_the_index(&t, 41);
}

fn live_layer_answers_as_the_index(t: &[(u32, Vec<u8>, bool, u64, i64)], seed: u64) {
    let mut rng = Rng(seed);
    let mut start = Snapshot::new(Arc::new(flagged_base_of(t)));
    for (f, _) in folders_of(&start.clone()) {
        if rng.below(3) == 0 {
            start.set_listed(f, Some(1 + rng.below(50) as i64));
        }
    }
    let bytes = Tiny::write_to_vec(&start, 1).unwrap();
    let tiny = Arc::new(Tiny::from_bytes(bytes, &Pager::new(Budget::new(Some(0)))).unwrap());
    let mut full = Writer::new(&start, WriterOptions::default());
    let mut live = TinyLive::new(tiny);
    let mut snap = Arc::new(start.clone());
    for round in 0..6 {
        let folders = folders_of(&snap);
        for _ in 0..[1, 5, 40][round % 3] {
            let op = random_op(&mut rng, &full, &folders);
            apply_op(&mut full, &op);
            apply_op(&mut live, &op);
        }
        // A new mark is a change, so the publish carries the listed times set since (a
        // writer publishes them only with a change; the live layer keeps the file's at
        // once).
        let mark = Op::Mark(format!("round-{round}").into_bytes());
        apply_op(&mut full, &mark);
        apply_op(&mut live, &mark);
        if let Some(s) = full.publish() {
            snap = s;
        }
        check_live(&snap, &live.view(), &mut rng, 120);
        same_space(&snap, &live.view());
        same_lookups(&full, &live, &folders_of(&snap));
        // Written again from the file and the changes: the file a fresh write gives.
        let frozen = live.freeze();
        let frozen_snap = snap.clone();
        if round % 2 == 1 {
            // Changes go on while the file is written, kept to apply over it.
            live.start_log();
            let folders = folders_of(&snap);
            for _ in 0..12 {
                let op = random_op(&mut rng, &full, &folders);
                apply_op(&mut full, &op);
                apply_op(&mut live, &op);
            }
            let mark = Op::Mark(format!("during-{round}").into_bytes());
            apply_op(&mut full, &mark);
            apply_op(&mut live, &mark);
            if let Some(s) = full.publish() {
                snap = s;
            }
        }
        let again = frozen.write_to_vec(1).unwrap();
        let fresh = Tiny::write_to_vec(&frozen_snap, 1).unwrap();
        assert!(again == fresh, "seed {seed} round {round}: rewrite differs");
        if round % 2 == 1 {
            // Carry on over the new file.
            let tiny =
                Arc::new(Tiny::from_bytes(again, &Pager::new(Budget::new(Some(0)))).unwrap());
            let mut next = TinyLive::new(tiny);
            next.replay(live.take_log());
            live = next;
            check_live(&snap, &live.view(), &mut rng, 60);
            same_lookups(&full, &live, &folders_of(&snap));
        }
    }
}

#[test]
fn a_tree_with_paths_longer_than_a_page_answers_as_its_snapshot() {
    let mut rng = Rng(77);
    let mut t = tree(&mut rng, 1000);
    add_deep(&mut t);
    let snap = Snapshot::new(Arc::new(base_of(&t)));
    check_all(&snap, &mut rng, 200);
    let pages = |t: &[_]| {
        let bytes = Tiny::write_to_vec(&Snapshot::new(Arc::new(base_of(t))), 1).unwrap();
        let tiny = Tiny::from_bytes(bytes, &Pager::new(Budget::new(Some(0)))).unwrap();
        tiny.path_fences.len()
    };
    // The long ones take no page each.
    assert!(pages(&t) <= pages(&t[..1000]) + 64);
}

/// The file's format, pinned as the store's is (`store::tests::the_saved_format_is_unchanged`).
#[test]
fn the_tiny_format_is_unchanged() {
    let t = tree(&mut Rng(0x7119), 3000);
    let bytes = Tiny::write_to_vec(&Snapshot::new(Arc::new(base_of(&t))), 9).unwrap();
    assert_eq!(crate::hash::xxh64(&bytes), 0x7FD3_AA65_2930_34FB);
}

#[test]
fn the_memory_a_file_and_its_comparers_hold_is_counted() {
    let t = tree(&mut Rng(3), 4000);
    let bytes = Tiny::write_to_vec(&Snapshot::new(Arc::new(base_of(&t))), 1).unwrap();
    let sums = bytes.len() / PAGE * 8;
    let budget = Budget::new(Some(0));
    let tiny = Tiny::from_bytes(bytes, &Pager::new(budget.clone())).unwrap();
    assert!(tiny.resident_bytes() > sums);
    let used = budget.used(Tag::Scratch);
    let mut comparer = tiny.comparer();
    comparer.compare(0, &[], None);
    assert!(budget.used(Tag::Scratch) >= used + (RUN * PAGE) as u64);
    drop(comparer);
    assert_eq!(budget.used(Tag::Scratch), used);
}

#[test]
fn a_comparison_with_the_file_agrees_with_the_live_layer_seed_5() {
    comparison_agrees_with_the_live_layer(5);
}

#[test]
fn a_comparison_with_the_file_agrees_with_the_live_layer_seed_77() {
    comparison_agrees_with_the_live_layer(77);
}

/// `TinyComparer::compare` (what a catch-up's walk asks, `ingest::Baseline`) says a listing
/// changes nothing exactly when listing the folder again would change nothing on an index held
/// whole (`Writer::sync_children`) and on the live layer over the file (its listed time too);
/// and each child folder it names is the file's folder at that path. One comparer goes through
/// the folders in a random order, as a walk's thread does, its pages reused.
fn comparison_agrees_with_the_live_layer(seed: u64) {
    use crate::target::Target;
    let mut rng = Rng(seed);
    let t = tree(&mut rng, 4000);
    let mut start = Snapshot::new(Arc::new(base_of(&t)));
    for (f, _) in folders_of(&start.clone()) {
        if rng.below(3) == 0 {
            start.set_listed(f, Some(1 + rng.below(50) as i64));
        }
    }
    let bytes = Tiny::write_to_vec(&start, 1).unwrap();
    let tiny = Arc::new(Tiny::from_bytes(bytes, &Pager::new(Budget::new(Some(0)))).unwrap());
    let full = Writer::new(&start, WriterOptions::default());
    let mut folders = folders_of(&start);
    for i in (1..folders.len()).rev() {
        folders.swap(i, rng.below(i + 1));
    }
    let mut comparer = tiny.comparer();
    let (mut same_seen, mut changed_seen) = (0, 0);
    for (_, comps) in &folders {
        let refs: Vec<&[u8]> = comps.iter().map(Vec::as_slice).collect();
        let k = tiny
            .folder_by_path(&refs)
            .expect("the file holds the folder");
        let f = resolve(&full, comps).expect("the folder");
        let listed = full.listed(f);
        let op = match rng.below(3) {
            // As it is, half the time.
            0 | 1 => {
                let children = full
                    .children(f)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(n, x)| (n, x.is_dir, x.size, x.modified))
                    .collect();
                Op::List(comps.clone(), children)
            }
            _ => loop {
                if let op @ Op::List(..) = random_op(&mut rng, &full, &folders) {
                    break match op {
                        Op::List(_, children) => Op::List(comps.clone(), children),
                        _ => unreachable!(),
                    };
                }
            },
        };
        let Op::List(_, children) = &op else {
            unreachable!()
        };
        let kept = match rng.below(4) {
            0 => Some(1 + rng.below(50) as i64),
            1 => None,
            _ => listed,
        };
        let listing = listing_of(children);
        let (same, bases) = comparer.compare(k, &listing, kept);
        assert_eq!(
            (same, bases.clone()),
            tiny.compare_listing(k, &listing, kept),
            "{comps:?}: a fresh comparer answers the same"
        );
        // On the index held whole.
        let mut w = Writer::new(&start, WriterOptions::default());
        w.sync_children(f, &listing);
        let unchanged = !w.has_unpublished();
        // On the live layer: a listing that changes nothing leaves the file's folder as it
        // is, and its listed time is the one kept.
        let mut live = TinyLive::new(tiny.clone());
        let id = resolve(&live, comps).expect("the folder, live");
        live.sync_children(id, &listing);
        live.set_listed(id, kept);
        let id = resolve(&live, comps).expect("the folder, live");
        let live_same = live.view().unchanged() && Target::listed(&live, id) == tiny.listed(k);
        assert_eq!(
            same,
            unchanged && live_same,
            "seed {seed} {comps:?}: listing {listing:?} kept {kept:?}"
        );
        if same {
            same_seen += 1;
        } else {
            changed_seen += 1;
        }
        for (i, b) in bases.iter().enumerate() {
            let Some(b) = b else {
                continue;
            };
            let mut path = refs.clone();
            path.push(listing[i].name);
            assert_eq!(tiny.folder_by_path(&path), Some(*b), "{path:?}");
            assert!(listing[i].is_dir, "only folders have a number");
        }
        if same {
            let dirs = listing.iter().filter(|l| l.is_dir).count();
            assert_eq!(
                bases.iter().flatten().count(),
                dirs,
                "every child folder named"
            );
        }
    }
    assert!(
        same_seen > 20 && changed_seen > 20,
        "{same_seen} {changed_seen}"
    );
}

/// A file keeps the identity it was written with and the journal mark of its state, and a
/// rewrite keeps the identity and takes the changes' mark.
#[test]
fn a_file_keeps_its_identity_and_mark() {
    use crate::target::Target;
    let mut rng = Rng(3);
    let t = tree(&mut rng, 500);
    let snap = Snapshot::new(Arc::new(base_of(&t)));
    let mut w = Writer::new(&snap, WriterOptions::default());
    w.set_mark(b"journal-1");
    let snap = w.publish().expect("the mark is a change");
    let dir = testkit::TempDir::new();
    Tiny::write_within(&snap, 1, b"roots-and-attrs", &dir, "tiny", 1 << 20).unwrap();
    let pager = Pager::new(Budget::new(Some(1 << 20)));
    let tiny = Arc::new(Tiny::open(&dir.join("tiny"), &pager).unwrap());
    assert_eq!(tiny.identity(), b"roots-and-attrs");
    assert_eq!(tiny.mark(), Some(&b"journal-1"[..]));
    let mut live = TinyLive::new(tiny);
    Target::set_mark(&mut live, b"journal-2");
    live.freeze().write(2, &dir, "tiny.b", 1 << 20).unwrap();
    let again = Tiny::open(&dir.join("tiny.b"), &pager).unwrap();
    assert_eq!(again.identity(), b"roots-and-attrs");
    assert_eq!(again.mark(), Some(&b"journal-2"[..]));
}

#[test]
fn a_file_written_in_runs_is_the_file_written_whole() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let t = tree(&mut rng, 6000);
    let snap = Snapshot::new(Arc::new(base_of(&t)));
    let whole = Tiny::write_to_vec(&snap, 9).unwrap();
    let dir = testkit::TempDir::new();
    Tiny::write_within(&snap, 9, &[], &dir, "tiny", 4096).unwrap();
    let runs = std::fs::read(dir.join("tiny")).unwrap();
    std::fs::remove_file(dir.join("tiny")).unwrap();
    assert_eq!(
        std::fs::read_dir(&dir).unwrap().count(),
        0,
        "no temporaries left"
    );
    std::fs::remove_dir(&dir).unwrap();
    assert!(runs == whole, "the same bytes");
}

/// A query told to stop returns without reading on, and one let run tells how far its
/// longest stretch got.
#[test]
fn a_watched_query_tells_its_progress_and_stops() {
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let t = tree(&mut rng, 20000);
    let snap = Snapshot::new(Arc::new(flagged_base_of(&t)));
    let tiny = Tiny::from_bytes(
        Tiny::write_to_vec(&snap, 1).unwrap(),
        &Pager::new(Budget::new(Some(0))),
    )
    .unwrap();
    // No name matches: every order reads its whole stretch.
    for key in [
        SortKey::Tree,
        SortKey::Attr(Attr::Size),
        SortKey::Name,
        SortKey::Label(&LABELS),
        SortKey::Flags,
    ] {
        let mut q = RowQuery::default();
        q.text = Some(b"zzzz-none");
        q.size = Some((0, u64::MAX - 1));
        q.order = Order {
            key,
            descending: false,
        };
        q.limit = 10;
        q.want_total = false;
        let watch = crate::rows::QueryWatch::default();
        q.watch = Some(&watch);
        let hits = tiny.query_planned(&q, TinyPlan::Scan).unwrap();
        assert!(hits.rows.is_empty());
        if key != SortKey::Name {
            assert!(watch.progress().is_some_and(|p| p > 0), "{key:?}");
        }
        // Stopped: a match-everything query returns nothing.
        watch.stop();
        q.text = None;
        q.size = None;
        assert!(
            tiny.query_planned(&q, TinyPlan::Scan)
                .unwrap()
                .rows
                .is_empty(),
            "{key:?}"
        );
        q.watch = None;
        assert_eq!(
            tiny.query_planned(&q, TinyPlan::Scan).unwrap().rows.len(),
            10
        );
    }
}

/// An exact count of a long word (a test of every candidate name), or of its tabs, that is no
/// longer wanted reads no name pages.
#[test]
fn a_stopped_count_of_names_reads_nothing_more() {
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let t = tree(&mut rng, 20000);
    let snap = Snapshot::new(Arc::new(base_of(&t)));
    let pager = Pager::new(Budget::new(Some(0)));
    let tiny = Tiny::from_bytes(Tiny::write_to_vec(&snap, 1).unwrap(), &pager).unwrap();
    for tabs in [false, true] {
        let pages = |stop: bool| {
            let watch = crate::rows::QueryWatch::default();
            if stop {
                watch.stop();
            }
            let mut q = RowQuery::default();
            q.text = Some(b"config");
            q.limit = 0;
            q.want_total = true;
            q.watch = Some(&watch);
            pager.clear();
            let before = pager.stats().misses;
            let total = if tabs {
                tiny.query_tabs(&q, &[&[b"rs"]]).unwrap().map(|t| t.all)
            } else {
                tiny.query(&q).unwrap().total
            };
            (pager.stats().misses - before, total)
        };
        let (read, total) = pages(false);
        assert!(read >= 8, "the count reads few pages: {read}");
        assert!(total.is_some_and(|n| n > 0));
        let (stopped, _) = pages(true);
        assert!(stopped < read / 4, "stopped {stopped} of {read}");
    }
}

/// A panic on one of the threads of a pass over the names is the caller's: it is not a smaller
/// count.
#[test]
fn a_panic_in_a_pass_over_the_names_reaches_the_caller() {
    let snap = Snapshot::new(Arc::new(base_of(&tree(&mut Rng(77), 5000))));
    let pager = Pager::new(Budget::new(Some(0)));
    let tiny = Tiny::from_bytes(Tiny::write_to_vec(&snap, 1).unwrap(), &pager).unwrap();
    let p = tiny.prep(&RowQuery::default()).unwrap();
    let c = tiny.cands(&p);
    let last = tiny.names - 1;
    let pass = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        tiny.over_names(&p, &c, || (), |_, nr, _| assert!(nr.id != last))
    }));
    assert!(pass.is_err());
}

/// A folder is found in a search of the names, whatever they are, not in a read of every page
/// that holds its letters; and a folder or a file that is not one is not found.
#[test]
fn a_folder_is_found_in_few_reads() {
    let mut t: Vec<(u32, Vec<u8>, bool, u64, i64)> = Vec::new();
    t.push((NO_PARENT, b"lib".to_vec(), true, 0, 5));
    for i in 0..20_000 {
        t.push((0, format!("{i:05}-lib-of-files").into_bytes(), false, 1, 5));
    }
    let snap = Snapshot::new(Arc::new(base_of(&t)));
    let pager = Pager::new(Budget::new(None));
    let tiny = Tiny::from_bytes(Tiny::write_to_vec(&snap, 1).unwrap(), &pager).unwrap();
    assert!(tiny.name_fences.len() > 64);
    for (name, found) in [
        (b"lib".as_slice(), true),
        (b"Lib", false),
        (b"li", false),
        (b"", false),
        (b"zzz", false),
        (b"00007-lib-of-files", false),
    ] {
        pager.clear();
        let before = pager.stats().misses;
        assert_eq!(tiny.folder_by_path(&[name]).is_some(), found, "{name:?}");
        let read = pager.stats().misses - before;
        assert!(read <= 12, "{read} pages for {name:?}");
    }
}

/// A common word with a size filter that few of its rows pass, in name and tree order and
/// counted: the rows of the snapshot, from about the pages of the size copy's stretch, not a
/// read per candidate row (a name-order search for "config" over 10 MB read every candidate's
/// record: 26 s on a SATA SSD at 20M).
#[test]
fn a_rare_range_does_not_walk_the_candidates() {
    let mut t: Vec<(u32, Vec<u8>, bool, u64, i64)> = Vec::new();
    for f in 0..400u32 {
        let dir = t.len() as u32;
        t.push((NO_PARENT, format!("folder{f}").into_bytes(), true, 0, 5));
        for j in 0..100 {
            let name = format!("config-{j}.xml").into_bytes();
            t.push((dir, name, false, 100 + j as u64, 7));
        }
        // A large file in every folder, and in three of them a large "config" one.
        t.push((dir, format!("disk{f}.iso").into_bytes(), false, 1 << 31, 9));
        if f % 140 == 3 {
            t.push((dir, b"config-big.bin".to_vec(), false, 1 << 31, 9));
        }
    }
    let snap = Snapshot::new(Arc::new(base_of(&t)));
    let tiny = Tiny::from_bytes(
        Tiny::write_to_vec(&snap, 1).unwrap(),
        &Pager::new(Budget::new(Some(0))),
    )
    .unwrap();
    for text in [b"config".as_slice(), b"config-1"] {
        for key in [SortKey::Name, SortKey::Tree] {
            for limit in [0, 30] {
                let mut q = RowQuery::default();
                q.text = Some(text);
                q.size = Some((1 << 30, u64::MAX));
                q.order = Order {
                    key,
                    descending: false,
                };
                q.limit = limit;
                q.want_total = limit == 0;
                let want = snap.query(&q, &crate::rows::RowOptions::default()).unwrap();
                let want = (
                    want.total,
                    want.rows
                        .iter()
                        .map(|&h| path(&snap, h))
                        .collect::<Vec<_>>(),
                );
                let mut pages = Vec::new();
                for plan in [TinyPlan::Auto, TinyPlan::Lists, TinyPlan::Stretch] {
                    let r0 = reads();
                    let got = tiny.query_planned(&q, plan).unwrap();
                    pages.push(reads() - r0);
                    let got = (
                        got.total,
                        tiny.entries(&got.rows)
                            .into_iter()
                            .map(|e| e.path)
                            .collect::<Vec<_>>(),
                    );
                    assert_eq!(got, want, "{text:?} {key:?} {limit} {plan:?}");
                }
                let [auto, lists, stretch] = pages[..] else {
                    unreachable!()
                };
                let what =
                    format!("{text:?} {key:?} {limit}: pages auto, lists, stretch {pages:?}");
                assert!(auto <= 2 * stretch + FIRST_PAGES + 8, "{what}");
                if text == b"config" {
                    // The walk reads a page per 150 or so of the 40,000 candidates.
                    assert!(lists > 250 && auto * 3 < lists, "{what}");
                }
            }
        }
    }
    assert!(!tiny.damaged());
}

/// The first rows by extension within a range that most rows are in come from the lists, though
/// the range's stretch reads fewer pages: it unpacks one for every row (six times the time here).
#[test]
fn a_label_order_within_a_wide_range_goes_by_the_lists() {
    let mut t: Vec<(u32, Vec<u8>, bool, u64, i64)> = Vec::new();
    for f in 0..300u32 {
        let dir = t.len() as u32;
        t.push((NO_PARENT, format!("folder{f}").into_bytes(), true, 0, 5));
        for j in 0..100 {
            // Most names have no extension, and those sort first: none is passed over.
            let name = format!("note-{f}-{j}{}", if j == 0 { ".txt" } else { "" });
            t.push((dir, name.into_bytes(), false, 100 + j as u64, 7));
        }
    }
    let snap = Snapshot::new(Arc::new(base_of(&t)));
    let tiny = Tiny::from_bytes(
        Tiny::write_to_vec(&snap, 1).unwrap(),
        &Pager::new(Budget::new(Some(0))),
    )
    .unwrap();
    let mut q = RowQuery::default();
    q.size = Some((101, u64::MAX));
    q.order.key = SortKey::Label(&LABELS);
    q.limit = 30;
    let [auto, lists] = [TinyPlan::Auto, TinyPlan::Lists].map(|plan| {
        let r0 = reads();
        assert_eq!(tiny.query_planned(&q, plan).unwrap().rows.len(), 30);
        reads() - r0
    });
    // The lists' own pages, but for the few read before it was known how many there may be.
    let off = auto.abs_diff(lists);
    assert!(off <= FIRST_PAGES + 8, "pages auto {auto}, lists {lists}");
}

/// Every plan gives the same window and count on a tree large enough that `Auto` runs out of
/// its first pages and turns to a range's stretch, or runs its plan again with the stretch's
/// pages: every order but an attribute's both ways, offsets, kinds, two ranges, and rows hidden
/// for a live layer.
#[test]
fn a_plan_that_runs_out_of_pages_answers_as_the_others() {
    let mut t: Vec<(u32, Vec<u8>, bool, u64, i64)> = Vec::new();
    for f in 0..300u32 {
        let dir = t.len() as u32;
        t.push((NO_PARENT, format!("folder{f}").into_bytes(), true, 0, 5));
        for j in 0..100u32 {
            let name = format!("config-{j}.xml").into_bytes();
            let size = if (f * 7 + j) % 997 == 0 {
                1 << 31
            } else {
                100 + j as u64
            };
            t.push((dir, name, false, size, 5 + (f % 50) as i64));
        }
        t.push((dir, format!("disk{f}.iso").into_bytes(), false, 1 << 31, 9));
        if f % 3 == 0 {
            t.push((dir, format!("config-dir{f}").into_bytes(), true, 0, 9));
        }
    }
    let snap = Snapshot::new(Arc::new(flagged_base_of(&t)));
    let tiny = Tiny::from_bytes(
        Tiny::write_to_vec(&snap, 1).unwrap(),
        &Pager::new(Budget::new(Some(0))),
    )
    .unwrap();
    let rows = tiny.rows();
    let mut rng = Rng(0x5EED_1234_ABCD_0001);
    let texts: [Option<&[u8]>; 5] = [
        Some(b"config"),
        Some(b"config-1"),
        Some(b"xml"),
        Some(b"dir"),
        None,
    ];
    for _ in 0..testkit::scaled(240) {
        let mut q = RowQuery::default();
        q.text = *rng.pick(&texts);
        q.size = [None, Some((1 << 30, u64::MAX)), Some((150, 160))][rng.below(3)];
        q.modified = [None, None, Some((9, 9)), Some((40, i64::MAX))][rng.below(4)];
        if q.size.is_none() && q.modified.is_none() {
            q.size = Some((1 << 30, u64::MAX));
        }
        q.kind = [Kind::Any, Kind::Files, Kind::Folders][rng.below(3)];
        q.order = Order {
            key: *rng.pick(&[
                SortKey::Tree,
                SortKey::Name,
                SortKey::Label(&LABELS),
                SortKey::Flags,
            ]),
            descending: rng.below(2) == 0,
        };
        q.offset = [0, 0, 3][rng.below(3)];
        q.limit = [1, 30, 30][rng.below(3)];
        q.want_total = rng.below(2) == 0;
        let ranges = [(0, rows / 3), (rows / 2, rows / 2 + 500)];
        let hidden = [&[], &ranges[..1], &ranges[1..]][rng.below(3)];
        let want = tiny.query_hiding(&q, TinyPlan::Lists, hidden).unwrap();
        for plan in [TinyPlan::Auto, TinyPlan::Scan, TinyPlan::Stretch] {
            let got = tiny.query_hiding(&q, plan, hidden).unwrap();
            assert_eq!(got, want, "{plan:?} {q:?} hidden {hidden:?}");
        }
        if hidden.is_empty() {
            let s = snap.query(&q, &crate::rows::RowOptions::default()).unwrap();
            assert_eq!(want.total, s.total, "{q:?}");
            assert_eq!(want.rows.len(), s.rows.len(), "{q:?}");
        }
    }
    assert!(!tiny.damaged());
}

#[test]
fn totals_are_whole_or_not_given_when_a_page_is_damaged() {
    use crate::{QueryWatch, TinySpace};
    let mut t = vec![(NO_PARENT, b"d".to_vec(), true, 0, 0)];
    let file = |i: u32| {
        (
            0,
            format!("f{i}").into_bytes(),
            false,
            i as u64 * 977,
            i as i64,
        )
    };
    t.extend((0..3000).map(file));
    let bytes = Tiny::write_to_vec(&Snapshot::new(Arc::new(base_of(&t))), 1).unwrap();
    let watch = QueryWatch::default();
    let total = |bytes: Vec<u8>| {
        let tiny = Tiny::from_bytes(bytes, &Pager::new(Budget::new(None))).ok()?;
        let tiny = Arc::new(tiny);
        let totals = tiny.folder_totals(&watch);
        assert_eq!(totals.is_none(), tiny.damaged());
        let space = TinySpace::new(TinyLive::new(tiny).view(), Arc::new(totals?)).unwrap();
        let sum = space.space(space.root());
        Some(sum.bytes + sum.online)
    };
    let whole = total(bytes.clone()).unwrap();
    assert_eq!(whole, t.iter().map(|e| e.3).sum::<u64>());
    let mut refused = 0;
    for page in 0..bytes.len() / 4096 {
        let mut bad = bytes.clone();
        bad[page * 4096 + 100] ^= 1;
        match total(bad) {
            Some(n) => assert_eq!(n, whole, "page {page}"),
            None => refused += 1,
        }
    }
    assert!(refused > 0);
}
