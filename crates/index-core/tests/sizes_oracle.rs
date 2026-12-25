//! The oracle for folder sizes: after every batch of changes through the writer (adds,
//! removals, resizes, renames and moves of files and folders, merges and dictionary rewrites),
//! every folder's `Snapshot::folder_size` equals a naive recursive sum of the files beneath
//! it, read back through `children` and `entry` alone. So do the answers of the disk space
//! window's calls (`space_is_what_the_entries_say`).

use index_core::{
    extension_of, validate_snapshot, Attr, AttrSet, Attrs, Base, BuildOptions, EntryInput,
    FolderId, Hit, Kind, OnlineSpace, Order, QueryWatch, RowOptions, RowQuery, Snapshot, SortKey,
    Writer, WriterOptions, NO_EXT, NO_PARENT, ROOT,
};
use proptest::prelude::*;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// The total of `folder` by its definition: its files, and its folders' totals.
fn naive(s: &Snapshot, folder: FolderId) -> u64 {
    let mut total = 0;
    for hit in s.children(folder).expect("a living folder") {
        let e = s.entry(hit).expect("a living child");
        total += match e.folder {
            Some(f) => naive(s, f),
            None => e.size,
        };
    }
    total
}

/// What a file takes up, and what of it is online only, by its flag.
fn parted(e: &index_core::Entry<'_>) -> (u64, u64) {
    match e.extra.flags & Attrs::ONLINE {
        0 => (e.size, 0),
        _ => (0, e.size),
    }
}

/// What the files beneath `folder` take up, and what of them is online only.
fn space_of(s: &Snapshot, folder: FolderId) -> (u64, u64) {
    let mut all = Vec::new();
    files(s, folder, &mut all);
    let parts = all.iter().map(|&h| parted(&s.entry(h).unwrap()));
    parts.fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1))
}

/// Every living folder, the root first, depth first.
fn folders(s: &Snapshot) -> Vec<FolderId> {
    let mut out = vec![ROOT];
    let mut i = 0;
    while i < out.len() {
        for hit in s.children(out[i]).unwrap() {
            if let Some(f) = s.entry(hit).unwrap().folder {
                out.push(f);
            }
        }
        i += 1;
    }
    out
}

fn check(s: &Snapshot) -> Result<(), TestCaseError> {
    prop_assert!(s.has_folder_sizes());
    for f in folders(s) {
        prop_assert_eq!(s.folder_size(f), Some(naive(s, f)), "folder {}", f);
    }
    validate_snapshot(s).map_err(TestCaseError::fail)?;
    sorted_by_size(s)?;
    space_is_what_the_entries_say(s)?;
    Ok(())
}

/// Every file beneath `folder`, at every depth.
fn files(s: &Snapshot, folder: FolderId, out: &mut Vec<Hit>) {
    for hit in s.children(folder).unwrap() {
        match s.entry(hit).unwrap().folder {
            Some(f) => files(s, f, out),
            None => out.push(hit),
        }
    }
}

/// `sized_children`, `files_beneath`, `files_beneath_children` and `space_by_extension` of
/// every folder, and `matched_space` of some queries, by their definitions over the entries.
fn space_is_what_the_entries_say(s: &Snapshot) -> Result<(), TestCaseError> {
    let all = folders(s);
    let online: Option<OnlineSpace> = s.online_space(&QueryWatch::default());
    let online = online.as_ref();
    prop_assert_eq!(online.is_some(), space_of(s, ROOT).1 > 0);
    let stopped = QueryWatch::default();
    stopped.stop();
    prop_assert!(s.online_space(&stopped).is_none());
    let mut kids = Vec::new();
    for &f in &all {
        let mut beneath = Vec::new();
        files(s, f, &mut beneath);
        prop_assert_eq!(s.files_beneath(f), Some(beneath.len() as u64));

        prop_assert_eq!(online.map_or(0, |o| o.size(f)), space_of(s, f).1);

        prop_assert!(s.sized_children(f, online, &mut kids));
        prop_assert!(kids
            .windows(2)
            .all(|w| w[1].size < w[0].size || (w[1].size == w[0].size && w[0].hit < w[1].hit)));
        let mut got: Vec<_> = kids.iter().map(|k| k.hit).collect();
        let mut want = s.children(f).unwrap();
        got.sort_unstable();
        want.sort_unstable();
        prop_assert_eq!(got, want);
        for k in &kids {
            let e = s.entry(k.hit).unwrap();
            prop_assert_eq!(k.folder, e.folder);
            let want = e.folder.map_or(parted(&e), |f| space_of(s, f));
            prop_assert_eq!((k.size, k.online), want);
            let ext = extension_of(&e.name).filter(|_| e.folder.is_none());
            prop_assert_eq!(k.ext == NO_EXT, ext.is_none());
            prop_assert_eq!(s.extension(k.ext), ext.unwrap_or_default());
        }

        let mut counts = s.files_beneath_children(f).unwrap();
        counts.sort_unstable();
        let mut want: Vec<(FolderId, u64)> = kids
            .iter()
            .filter_map(|k| Some((k.folder?, s.files_beneath(k.folder?).unwrap())))
            .collect();
        want.sort_unstable();
        prop_assert_eq!(counts, want);

        let watch = QueryWatch::default();
        let want = by_extension(s, &beneath);
        let got = s.space_by_extension(f, &watch).unwrap();
        prop_assert!(got.windows(2).all(|w| w[0].bytes >= w[1].bytes));
        prop_assert_eq!(got.len(), want.len());
        for x in got {
            prop_assert_eq!(
                want.get(s.extension(x.ext)).copied(),
                Some((x.files, x.bytes))
            );
        }
        watch.stop();
        prop_assert!(s.space_by_extension(f, &watch).is_none());
    }

    for (text, kind, scope, size) in [
        (None, Kind::Any, None, None),
        (Some(&b"1"[..]), Kind::Any, None, None),
        (Some(&b"d1"[..]), Kind::Folders, None, None),
        (Some(&b"txt"[..]), Kind::Any, all.get(1).copied(), None),
        (Some(&b"no such name"[..]), Kind::Any, None, None),
        (None, Kind::Files, None, Some((2000, u64::MAX))),
    ] {
        let mut q = RowQuery::default();
        q.text = text;
        q.kind = kind;
        q.scope = scope;
        q.size = size;
        q.limit = usize::MAX;
        let hits = s.query(&q, &RowOptions::default()).unwrap().rows;
        let hit: HashSet<Hit> = hits.iter().copied().collect();
        for opt in [RowOptions::default(), RowOptions::all_off()] {
            let got = s.matched_space(&q, &opt, online).unwrap().expect("counted");
            prop_assert_eq!(got.entries(), hits.len() as u64);
            matched_beneath(s, ROOT, false, &hit, &got)?;
            let mut counted = HashSet::new();
            counted_files(s, ROOT, false, &hit, &mut counted);
            for &f in &all {
                let mut beneath = Vec::new();
                files(s, f, &mut beneath);
                beneath.retain(|h| counted.contains(h));
                let watch = QueryWatch::default();
                let types = s.matched_by_extension(&q, &opt, &got, f, &watch);
                let types = types.unwrap().unwrap();
                prop_assert!(types.windows(2).all(|w| w[0].bytes >= w[1].bytes));
                let types: HashMap<Vec<u8>, (u64, u64)> = types
                    .into_iter()
                    .map(|x| (s.extension(x.ext).to_vec(), (x.files, x.bytes)))
                    .collect();
                prop_assert_eq!(types, by_extension(s, &beneath));
            }
        }
    }
    Ok(())
}

/// `files` by extension: how many and their bytes.
fn by_extension(s: &Snapshot, files: &[Hit]) -> HashMap<Vec<u8>, (u64, u64)> {
    let mut sums: HashMap<Vec<u8>, (u64, u64)> = HashMap::new();
    for &h in files {
        let e = s.entry(h).unwrap();
        let ext = extension_of(&e.name).unwrap_or_default();
        let t = sums.entry(ext.to_vec()).or_default();
        t.0 += 1;
        t.1 += parted(&e).0;
    }
    sums
}

/// The files beneath `folder` that `hit` holds, or that lie beneath a folder it holds.
fn counted_files(
    s: &Snapshot,
    folder: FolderId,
    whole: bool,
    hit: &HashSet<Hit>,
    out: &mut HashSet<Hit>,
) {
    for h in s.children(folder).unwrap() {
        let whole = whole || hit.contains(&h);
        match s.entry(h).unwrap().folder {
            Some(f) => counted_files(s, f, whole, hit, out),
            None if whole => {
                out.insert(h);
            }
            None => {}
        }
    }
}

/// The bytes beneath `folder` that `hit` holds, a hit folder's everything, checking what `got`
/// says of it and of every folder beneath it.
fn matched_beneath(
    s: &Snapshot,
    folder: FolderId,
    whole: bool,
    hit: &HashSet<Hit>,
    got: &index_core::MatchedSpace,
) -> Result<u64, TestCaseError> {
    let mut total = 0;
    for h in s.children(folder).unwrap() {
        let e = s.entry(h).unwrap();
        let whole = whole || hit.contains(&h);
        total += match e.folder {
            Some(f) => matched_beneath(s, f, whole, hit, got)?,
            None if whole => parted(&e).0,
            None => 0,
        };
    }
    prop_assert_eq!(got.size(folder), total);
    prop_assert_eq!(got.whole(folder), whole);
    Ok(total)
}

/// A query sorted by size, by its definition: every entry the query matches in tree order,
/// stably sorted by its size, a folder's being its total; then the window.
fn sorted_by_size(s: &Snapshot) -> Result<(), TestCaseError> {
    let ask = |q: &RowQuery<'_>, opt: &RowOptions| s.query(q, opt).expect("a valid query");
    for kind in [Kind::Any, Kind::Folders] {
        for text in [None, Some(&b"d"[..]), Some(&b"1"[..])] {
            let mut q = RowQuery::default();
            q.kind = kind;
            q.text = text;
            q.limit = usize::MAX;
            let in_tree: Vec<Hit> = ask(&q, &RowOptions::default()).rows;
            let key = |h: Hit| {
                let e = s.entry(h).unwrap();
                e.folder.map_or(e.size, |f| naive(s, f))
            };
            for descending in [false, true] {
                let mut want = in_tree.clone();
                want.sort_by(|&a, &b| {
                    let o = key(a).cmp(&key(b));
                    if descending {
                        o.reverse()
                    } else {
                        o
                    }
                });
                q.order = Order {
                    key: SortKey::Attr(Attr::Size),
                    descending,
                };
                for (offset, limit) in [(0, usize::MAX), (0, 1), (0, 3), (2, 4), (5, 100)] {
                    q.offset = offset;
                    q.limit = limit;
                    for opt in [RowOptions::default(), RowOptions::all_off()] {
                        let got = ask(&q, &opt);
                        let window: Vec<Hit> =
                            want.iter().copied().skip(offset).take(limit).collect();
                        prop_assert_eq!(
                            &got.rows,
                            &window,
                            "{:?} {:?} desc {}",
                            kind,
                            text,
                            descending
                        );
                        prop_assert_eq!(got.total, Some(in_tree.len() as u64));
                    }
                }
            }
        }
    }
    Ok(())
}

#[derive(Clone, Debug)]
enum Op {
    /// Put a file (new, or a new size for one there) in the folder at index `.0`, online only
    /// or not.
    File(usize, u8, u64, bool),
    Folder(usize, u8),
    /// Remove the child at index `.1` of the folder at index `.0`.
    Remove(usize, usize),
    /// Move the child at index `.1` of folder `.0` into folder `.2`, named `.3`.
    Rename(usize, usize, usize, u8),
    Publish,
    Merge,
    Rewrite,
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (any::<usize>(), 0u8..12, 0u64..1_000_000, any::<bool>())
            .prop_map(|(a, n, s, o)| Op::File(a, n, s, o)),
        2 => (any::<usize>(), 0u8..12).prop_map(|(a, n)| Op::Folder(a, n)),
        2 => (any::<usize>(), any::<usize>()).prop_map(|(a, b)| Op::Remove(a, b)),
        3 => (any::<usize>(), any::<usize>(), any::<usize>(), 0u8..12)
            .prop_map(|(a, b, c, n)| Op::Rename(a, b, c, n)),
        2 => Just(Op::Publish),
        1 => Just(Op::Merge),
        1 => Just(Op::Rewrite),
    ]
}

fn name(n: u8, dir: bool) -> Vec<u8> {
    if dir {
        format!("d{n}").into_bytes()
    } else {
        format!("f{n}.txt").into_bytes()
    }
}

fn extra(online: bool) -> Attrs {
    Attrs {
        flags: if online { Attrs::ONLINE } else { 0 },
        ..Attrs::default()
    }
}

/// A starting tree: `shape[i]` is (parent index among earlier folders, is_dir, size). A file
/// whose size is a multiple of 3 is online only.
fn base(shape: &[(usize, bool, u64)], packed: bool) -> Base {
    let mut names: Vec<Vec<u8>> = Vec::new();
    let mut parents: Vec<u32> = Vec::new();
    let mut dirs: Vec<u32> = Vec::new();
    for (i, &(p, is_dir, _)) in shape.iter().enumerate() {
        let parent = if dirs.is_empty() || p % (dirs.len() + 1) == 0 {
            NO_PARENT
        } else {
            dirs[p % (dirs.len() + 1) - 1]
        };
        names.push(
            name(i as u8, is_dir)
                .into_iter()
                .chain(format!("_{i}").into_bytes())
                .collect(),
        );
        parents.push(parent);
        if is_dir {
            dirs.push(i as u32);
        }
    }
    let inputs: Vec<EntryInput<'_>> = shape
        .iter()
        .enumerate()
        .map(|(i, &(_, is_dir, size))| EntryInput {
            parent: parents[i],
            name: &names[i],
            is_dir,
            // A folder's own row may carry a size; a total counts only files.
            size,
            modified: 0,
        })
        .collect();
    let mut opt = BuildOptions::default();
    opt.segment_rows = 8;
    opt.block_rows = 4;
    opt.dir_chunk = 4;
    opt.leaf_pieces = 2;
    opt.bitmap_rows = 16;
    opt.packed = packed;
    opt.attrs = AttrSet::ONLINE;
    let extra: Vec<Attrs> = shape
        .iter()
        .map(|&(_, is_dir, size)| extra(!is_dir && size % 3 == 0))
        .collect();
    Base::build_attrs(&inputs, &extra, &opt).expect("a small tree builds")
}

/// Every living folder of the writer's working state, the root first.
fn working_folders(w: &Writer) -> Vec<FolderId> {
    let mut out = vec![ROOT];
    let mut i = 0;
    while i < out.len() {
        for (_, found) in w.children(out[i]).unwrap() {
            out.extend(found.folder);
        }
        i += 1;
    }
    out
}

fn run(shape: &[(usize, bool, u64)], ops: &[Op], packed: bool) -> Result<(), TestCaseError> {
    let first = Snapshot::new(Arc::new(base(shape, packed)));
    prop_assert!(!first.has_folder_sizes());
    let mut counted = first.clone();
    counted.count_folder_sizes();
    check(&counted)?;
    let mut w = Writer::new(&first, WriterOptions::default());
    for op in ops {
        let dirs = working_folders(&w);
        let pick = |i: usize| dirs[i % dirs.len()];
        let child = |w: &Writer, f: FolderId, i: usize| -> Option<Vec<u8>> {
            let kids = w.children(f).unwrap();
            (!kids.is_empty()).then(|| kids[i % kids.len()].0.clone())
        };
        let fresh = match *op {
            Op::File(a, n, size, online) => {
                let _ = w.put_file_with(pick(a), &name(n, false), size, 0, &extra(online));
                None
            }
            Op::Folder(a, n) => {
                let _ = w.put_folder(pick(a), &name(n, true), 0);
                None
            }
            Op::Remove(a, b) => {
                if let Some(c) = child(&w, pick(a), b) {
                    w.remove(pick(a), &c);
                }
                None
            }
            Op::Rename(a, b, c, n) => {
                if let Some(old) = child(&w, pick(a), b) {
                    let is_dir = old.first() == Some(&b'd');
                    // Refused when it would move a folder beneath itself, or onto a folder
                    // above it: a refusal changes nothing.
                    let _ = w.rename(pick(a), &old, pick(c), &name(n, is_dir));
                }
                None
            }
            Op::Publish => w.publish(),
            Op::Merge => w.merge(),
            Op::Rewrite => Some(w.rewrite_dictionary().expect("a rewrite of a small index")),
        };
        if let Some(s) = fresh {
            check(&s)?;
        }
    }
    if let Some(s) = w.publish() {
        check(&s)?;
    }
    Ok(())
}

proptest! {
    #![proptest_config(testkit::config(96))]

    #[test]
    fn folder_sizes_equal_a_recursive_sum_after_every_change(
        shape in prop::collection::vec((0usize..8, any::<bool>(), 0u64..5000), 0..40),
        ops in prop::collection::vec(op(), 0..60),
        packed in any::<bool>(),
    ) {
        run(&shape, &ops, packed)?;
    }
}

/// Downloading a file changes nothing else about it: that alone is a change.
#[test]
fn a_file_that_was_downloaded_takes_up_space() {
    let b = base(&[(0, true, 0), (1, false, 9), (1, false, 10)], true);
    let mut w = Writer::new(&Snapshot::new(Arc::new(b)), WriterOptions::default());
    let d = w.resolve(&[b"d0_0"]).unwrap();
    w.put_file_with(d, b"f1.txt_1", 9, 0, &extra(true)).unwrap();
    assert!(w.publish().is_none(), "online only already");
    w.put_file_with(d, b"f2.txt_2", 10, 0, &extra(true))
        .unwrap();
    let s = w.publish().unwrap();
    let watch = QueryWatch::default();
    assert_eq!(s.online_space(&watch).unwrap().size(ROOT), 19);
    assert_eq!(s.folder_size(ROOT), Some(19));
    for name in [&b"f1.txt_1"[..], b"f2.txt_2"] {
        let size = if name[1] == b'1' { 9 } else { 10 };
        w.put_file_with(d, name, size, 0, &extra(false)).unwrap();
    }
    let s = w.publish().unwrap();
    assert!(s.online_space(&watch).is_none(), "all of it is here");
}

#[test]
fn a_moved_folder_takes_its_total_along() {
    let shape = [
        (0, true, 0),
        (0, true, 0),
        (1, false, 10),
        (1, false, 5),
        (2, false, 7),
    ];
    let b = base(&shape, false);
    let mut w = Writer::new(&Snapshot::new(Arc::new(b)), WriterOptions::default());
    let d0 = w.resolve(&[b"d0_0"]).unwrap();
    let d1 = w.resolve(&[b"d1_1"]).unwrap();
    let s = w.publish();
    assert!(s.is_none(), "nothing changed yet");
    w.put_file(d0, b"big.bin", 6 << 32, 0).unwrap();
    let s = w.publish().unwrap();
    assert_eq!(s.folder_size(d0), Some((6 << 32) + 15));
    assert_eq!(s.folder_size(d1), Some(7));
    assert_eq!(s.folder_size(ROOT), Some((6 << 32) + 22));
    w.rename(ROOT, b"d0_0", d1, b"moved").unwrap();
    let s = w.publish().unwrap();
    assert_eq!(s.folder_size(d1), Some((6 << 32) + 22));
    assert_eq!(s.folder_size(d0), Some((6 << 32) + 15));
    w.remove(d1, b"moved");
    let s = w.publish().unwrap();
    assert_eq!(s.folder_size(d1), Some(7));
    assert_eq!(s.folder_size(d0), None);
    assert_eq!(s.folder_size(ROOT), Some(7));
}
