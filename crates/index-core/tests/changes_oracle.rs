//! The thin oracle for changes: a plain model of a tree (path -> attributes) with the four
//! changes applied in the plainest way, and a naive statement of what a query means.
//! The model knows nothing of positions, pieces, runs, dead rows or batches.

mod model;

use index_core::{
    validate_base, validate_snapshot, AttrSet, Attrs, Base, BuildOptions, ChangeError, EntryInput,
    FirstIndex, Kind, Order, Outcome, QueryError, RowOptions, RowQuery, Snapshot, SortKey, Writer,
    WriterOptions, NO_PARENT, ROOT,
};
use model::*;
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::select;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;
use testkit::fold::fold as oracle_fold;

// ---------------------------------------------------------------------------------------------
// The model and the definition of a query
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
struct Model {
    map: BTreeMap<Path, Attr>,
    next_token: u64,
    /// The optional attributes the index keeps.
    set: AttrSet,
}

/// The total of every file beneath a folder: its size in a size order, once the index counts
/// folder totals (`totals`).
fn total_beneath(m: &Model, folder: &Path) -> u64 {
    m.map
        .iter()
        .filter(|(p, a)| !a.is_dir && p.len() > folder.len() && p.starts_with(folder))
        .map(|(_, a)| a.size)
        .fold(0u64, u64::wrapping_add)
}

fn expected(m: &Model, q: &Q, totals: bool) -> Answer {
    expected_by(&m.map, q, |p, a| {
        if totals && a.is_dir {
            total_beneath(m, p)
        } else {
            a.size
        }
    })
}

// ---------------------------------------------------------------------------------------------
// The four changes on paths, in the plainest way
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum Change {
    PutFile(Path, Vec<u8>, u64, i64),
    PutFolder(Path, Vec<u8>, i64),
    Remove(Path, Vec<u8>),
    Rename(Path, Vec<u8>, Path, Vec<u8>),
}

fn check_name(name: &[u8]) -> Result<(), ChangeError> {
    if name.is_empty() {
        Err(ChangeError::EmptyName)
    } else if name.contains(&0) {
        Err(ChangeError::SeparatorInName)
    } else {
        Ok(())
    }
}

fn join(parent: &Path, name: &[u8]) -> Path {
    let mut p = parent.clone();
    p.push(name.to_vec());
    p
}

impl Model {
    fn is_folder(&self, p: &Path) -> bool {
        p.is_empty() || self.map.get(p).is_some_and(|a| a.is_dir)
    }

    /// Remove an entry and everything beneath it.
    fn remove_all(&mut self, p: &Path) {
        let beneath: Vec<Path> = self
            .map
            .range(p.clone()..)
            .take_while(|(q, _)| q.starts_with(p))
            .map(|(q, _)| q.clone())
            .collect();
        for q in beneath {
            self.map.remove(&q);
        }
    }

    fn folder(&mut self, modified: i64, extra: Attrs) -> Attr {
        self.next_token += 1;
        Attr {
            is_dir: true,
            size: 0,
            modified,
            token: self.next_token,
            extra,
        }
    }

    /// Apply a change, a put carrying the optional attributes `x`: whether it changed
    /// anything, or why it was refused. Only the attributes the index keeps count.
    fn apply(&mut self, c: &Change, x: &Attrs) -> Result<Outcome, ChangeError> {
        let x = kept(*x, self.set);
        match c {
            Change::PutFile(parent, name, size, modified) => {
                if !self.is_folder(parent) {
                    return Err(ChangeError::NoParent);
                }
                check_name(name)?;
                let p = join(parent, name);
                let a = Attr {
                    is_dir: false,
                    size: *size,
                    modified: *modified,
                    token: 0,
                    extra: x,
                };
                if self.map.get(&p) == Some(&a) {
                    return Ok(Outcome::Unchanged);
                }
                self.remove_all(&p);
                self.map.insert(p, a);
                Ok(Outcome::Changed)
            }
            Change::PutFolder(parent, name, modified) => {
                if !self.is_folder(parent) {
                    return Err(ChangeError::NoParent);
                }
                check_name(name)?;
                let p = join(parent, name);
                match self.map.get(&p).copied() {
                    Some(a) if a.is_dir => {
                        if a.modified == *modified && a.extra == x {
                            return Ok(Outcome::Unchanged);
                        }
                        self.map.insert(
                            p,
                            Attr {
                                modified: *modified,
                                extra: x,
                                ..a
                            },
                        );
                    }
                    _ => {
                        self.remove_all(&p);
                        let a = self.folder(*modified, x);
                        self.map.insert(p, a);
                    }
                }
                Ok(Outcome::Changed)
            }
            Change::Remove(parent, name) => {
                let p = join(parent, name);
                if name.is_empty() || !self.map.contains_key(&p) {
                    return Ok(Outcome::Unchanged);
                }
                self.remove_all(&p);
                Ok(Outcome::Changed)
            }
            Change::Rename(parent, name, to, to_name) => {
                check_name(to_name)?;
                let src = join(parent, name);
                let Some(a) = self.map.get(&src).copied() else {
                    return Err(ChangeError::NoEntry);
                };
                if name.is_empty() {
                    return Err(ChangeError::NoEntry);
                }
                if !self.is_folder(to) {
                    return Err(ChangeError::NoParent);
                }
                if a.is_dir && to.starts_with(&src) {
                    return Err(ChangeError::IntoItself);
                }
                let dst = join(to, to_name);
                if dst == src {
                    return Ok(Outcome::Unchanged);
                }
                if self.map.get(&dst).is_some_and(|t| t.is_dir) && src.starts_with(&dst) {
                    return Err(ChangeError::OntoAncestor);
                }
                self.remove_all(&dst);
                // Rewrite the path of the entry and of everything beneath it.
                let moved: Vec<(Path, Attr)> = self
                    .map
                    .range(src.clone()..)
                    .take_while(|(q, _)| q.starts_with(&src))
                    .map(|(q, a)| (q.clone(), *a))
                    .collect();
                for (q, _) in &moved {
                    self.map.remove(q);
                }
                for (q, a) in moved {
                    let mut n = dst.clone();
                    n.extend_from_slice(&q[src.len()..]);
                    self.map.insert(n, a);
                }
                Ok(Outcome::Changed)
            }
        }
    }

    /// Every folder's path, the root's empty one first.
    fn folders(&self) -> Vec<Path> {
        let f = self
            .map
            .iter()
            .filter(|(_, a)| a.is_dir)
            .map(|(p, _)| p.clone());
        std::iter::once(Vec::new()).chain(f).collect()
    }
}

// ---------------------------------------------------------------------------------------------
// From the model to the crate and back
// ---------------------------------------------------------------------------------------------

/// A folder that is not there.
const MISSING: u32 = 0x7FFF_FFF0;

fn resolve(w: &Writer, path: &Path) -> u32 {
    let parts: Vec<&[u8]> = path.iter().map(|c| c.as_slice()).collect();
    w.resolve(&parts).unwrap_or(MISSING)
}

/// Apply a change to the writer, a put carrying the optional attributes `x`, naming folders by
/// the IDs the working state gives their paths.
fn apply(w: &mut Writer, c: &Change, x: &Attrs) -> Result<Outcome, ChangeError> {
    match c {
        Change::PutFile(parent, name, size, modified) => {
            w.put_file_with(resolve(w, parent), name, *size, *modified, x)
        }
        Change::PutFolder(parent, name, modified) => {
            let before = w.find(resolve(w, parent), name);
            let id = w.put_folder_with(resolve(w, parent), name, *modified, x)?;
            let after = w.find(resolve(w, parent), name);
            assert_eq!(after.and_then(|f| f.folder), Some(id));
            Ok(if before == after {
                Outcome::Unchanged
            } else {
                Outcome::Changed
            })
        }
        Change::Remove(parent, name) => Ok(w.remove(resolve(w, parent), name)),
        Change::Rename(parent, name, to, to_name) => {
            w.rename(resolve(w, parent), name, resolve(w, to), to_name)
        }
    }
}

/// An entry as read back: folder flag, size, modified time, folder ID, optional attributes.
type Read = (bool, u64, i64, Option<u32>, Attrs);

/// Every living entry of a snapshot, with its folder ID for folders.
fn entries(s: &Snapshot) -> BTreeMap<Path, Read> {
    let mut out = BTreeMap::new();
    let mut stack = vec![(ROOT, Vec::new())];
    while let Some((f, prefix)) = stack.pop() {
        for hit in s.children(f).expect("a living folder") {
            let e = s.entry(hit).expect("a living row");
            assert_eq!(e.parent, f);
            let p = join(&prefix, &e.name);
            assert_eq!(s.lookup(f, &e.name), Some(hit), "identity of {p:?}");
            out.insert(p.clone(), (e.is_dir, e.size, e.modified, e.folder, e.extra));
            if let Some(c) = e.folder {
                assert_eq!(s.parent_of(c), Some(f));
                stack.push((c, p));
            }
        }
    }
    out
}

/// A snapshot kept to be read again, with the answers it gave.
type Kept = (Arc<Snapshot>, Vec<(Q, Answer)>);

/// A base built from scratch out of the model's entries, keeping the model's attributes.
fn build(m: &Model, opt: &BuildOptions) -> Base {
    let mut opt = *opt;
    opt.attrs = m.set;
    let paths: Vec<&Path> = m.map.keys().collect();
    let index: HashMap<&Path, u32> = paths
        .iter()
        .enumerate()
        .map(|(i, p)| (*p, i as u32))
        .collect();
    let inputs: Vec<EntryInput<'_>> = m
        .map
        .iter()
        .map(|(p, a)| EntryInput {
            parent: if p.len() == 1 {
                NO_PARENT
            } else {
                index[&p[..p.len() - 1].to_vec()]
            },
            name: p.last().unwrap(),
            is_dir: a.is_dir,
            size: a.size,
            modified: a.modified,
        })
        .collect();
    let extra: Vec<Attrs> = m.map.values().map(|a| a.extra).collect();
    Base::build_attrs(&inputs, &extra, &opt).unwrap()
}

/// The model's entries put through the staged first index, parents before children, with a
/// stage part way: the snapshot a writer starts from after a first index.
fn first_index(m: &Model, opt: &BuildOptions) -> Snapshot {
    let mut opt = *opt;
    opt.attrs = m.set;
    let opt = &opt;
    let mut first = FirstIndex::new();
    let mut ids: HashMap<Path, u32> = HashMap::new();
    ids.insert(Vec::new(), ROOT);
    let half = m.map.len() / 2;
    for (i, (p, a)) in m.map.iter().enumerate() {
        if i == half {
            let staged = first.snapshot(opt).expect("a stage builds");
            assert_eq!(staged.rows(), i as u64);
        }
        let parent = ids[&p[..p.len() - 1].to_vec()];
        let name = p.last().unwrap();
        if a.is_dir {
            assert_eq!(a.size, 0);
            let id = first
                .add_folder_with(parent, name, a.modified, &a.extra)
                .unwrap();
            ids.insert(p.clone(), id);
        } else {
            first
                .add_file_with(parent, name, a.size, a.modified, &a.extra)
                .unwrap();
        }
    }
    let s = first.snapshot(opt).expect("the last stage builds");
    for (p, id) in &ids {
        if !p.is_empty() {
            let parent = &p[..p.len() - 1];
            let hit = s.lookup(ids[&parent.to_vec()], p.last().unwrap()).unwrap();
            assert_eq!(
                s.entry(hit).unwrap().folder,
                Some(*id),
                "the ID given is kept"
            );
        }
    }
    s
}

// ---------------------------------------------------------------------------------------------
// Generation
// ---------------------------------------------------------------------------------------------

const SIZES: &[u64] = &[0, 1, 2, 7, 1_000_000, u64::MAX];
const TIMES: &[i64] = &[i64::MIN, -5, 0, 1, 1_700_000_000, i64::MAX];

fn name_strategy() -> impl Strategy<Value = Vec<u8>> + Clone {
    prop_oneof![vec(select(ALPHABET), 1..5), pieces(1..4)]
}

/// A starting tree: entries as (parent choice, name, folder, size, time).
type RawEnt = (usize, Vec<u8>, bool, u64, i64);

/// The starting tree keeping `set`; `extra[i]` holds the optional attributes of the `i`th
/// raw entry, unknown past its end.
fn start_model(raw: &[RawEnt], set: AttrSet, extra: &[Attrs]) -> Model {
    let mut m = Model {
        set,
        ..Model::default()
    };
    let mut folders: Vec<Path> = vec![Vec::new()];
    for (i, (choice, name, is_dir, size, modified)) in raw.iter().enumerate() {
        let parent = folders[choice % folders.len()].clone();
        let p = join(&parent, name);
        if m.map.contains_key(&p) {
            continue;
        }
        let x = kept(extra.get(i).copied().unwrap_or_default(), set);
        let a = if *is_dir {
            folders.push(p.clone());
            m.folder(*modified, x)
        } else {
            Attr {
                is_dir: false,
                size: *size,
                modified: *modified,
                token: 0,
                extra: x,
            }
        };
        m.map.insert(p, a);
    }
    m
}

/// A change as drawn: a kind and raw choices that are resolved against the model at the time
/// the change is applied, so that most changes touch what is there.
#[derive(Clone, Debug)]
struct RawChange {
    kind: u8,
    a: usize,
    b: usize,
    name: Vec<u8>,
    size: u64,
    modified: i64,
    publish: bool,
}

fn raw_change(kinds: u8) -> impl Strategy<Value = RawChange> + Clone {
    (
        0..kinds,
        any::<usize>(),
        any::<usize>(),
        name_strategy(),
        select(SIZES),
        select(TIMES),
        proptest::bool::weighted(0.3),
    )
        .prop_map(|(kind, a, b, name, size, modified, publish)| RawChange {
            kind,
            a,
            b,
            name,
            size,
            modified,
            publish,
        })
}

/// Kinds of change that touch files only.
const FILE_KINDS: u8 = 9;

/// Turn a drawn change into a change on paths.
fn resolve_change(m: &Model, r: &RawChange, kinds_limit: u8) -> Change {
    let files_only = kinds_limit == FILE_KINDS;
    let folders = m.folders();
    let entries: Vec<&Path> = m
        .map
        .iter()
        .filter(|(_, a)| !(files_only && a.is_dir))
        .map(|(p, _)| p)
        .collect();
    let files: Vec<&Path> = m
        .map
        .iter()
        .filter(|(_, a)| !a.is_dir)
        .map(|(p, _)| p)
        .collect();
    let folder = folders[r.b % folders.len()].clone();
    // With files only, a new file's name must not land on a folder.
    let mut name = r.name.clone();
    while files_only && m.map.get(&join(&folder, &name)).is_some_and(|a| a.is_dir) {
        name.push(b'f');
    }
    let parent_name = |p: &Path| (p[..p.len() - 1].to_vec(), p.last().unwrap().clone());
    match r.kind {
        // A new or replaced file under a folder.
        0 | 1 => Change::PutFile(folder, name, r.size, r.modified),
        // An existing file put again: unchanged, or with a new size or time.
        2 if !files.is_empty() => {
            let (p, n) = parent_name(files[r.a % files.len()]);
            let a = m.map[&join(&p, &n)];
            let size = if r.publish { a.size } else { r.size };
            Change::PutFile(p, n, size, a.modified)
        }
        // Remove an existing entry, or one that is not there.
        3 if !entries.is_empty() => {
            let (p, n) = parent_name(entries[r.a % entries.len()]);
            Change::Remove(p, n)
        }
        4 => Change::Remove(folder, name),
        // Rename a file, to a new name or onto an existing entry.
        5 | 6 if !files.is_empty() => {
            let (p, n) = parent_name(files[r.a % files.len()]);
            let to_name = if r.kind == 6 && !entries.is_empty() {
                entries[r.b % entries.len()].last().unwrap().clone()
            } else {
                name.clone()
            };
            if files_only
                && m.map
                    .get(&join(&folder, &to_name))
                    .is_some_and(|a| a.is_dir)
            {
                return Change::Remove(folder, b"\x01absent".to_vec());
            }
            Change::Rename(p, n, folder, to_name)
        }
        // Calls that must be refused.
        7 => match r.a % 4 {
            0 => Change::PutFile(join(&folder, b"\x01missing"), r.name.clone(), 1, 1),
            1 => Change::PutFile(folder, Vec::new(), 1, 1),
            2 => Change::PutFile(folder, b"a\0b".to_vec(), 1, 1),
            _ => Change::Rename(folder, b"\x01absent".to_vec(), Vec::new(), r.name.clone()),
        },
        // Long repetition on one entry happens through kind 2; this one puts a fixed name.
        8 => Change::PutFile(Vec::new(), b"hot".to_vec(), r.size, r.modified),
        // Folder changes.
        9 => Change::PutFolder(folder, name, r.modified),
        10 if folders.len() > 1 => {
            let (p, n) = parent_name(&folders[1 + r.a % (folders.len() - 1)]);
            Change::PutFolder(p, n, if r.publish { 0 } else { r.modified })
        }
        11 if folders.len() > 1 => {
            let (p, n) = parent_name(&folders[1 + r.a % (folders.len() - 1)]);
            Change::Remove(p, n)
        }
        // Move or rename a folder: into another folder, often one beneath it (refused), or
        // onto an existing entry.
        12 | 13 if folders.len() > 1 => {
            let (p, n) = parent_name(&folders[1 + r.a % (folders.len() - 1)]);
            let to_name = if r.kind == 13 {
                let all: Vec<&Path> = m.map.keys().collect();
                all[r.b % all.len()].last().unwrap().clone()
            } else {
                name
            };
            Change::Rename(p, n, folder, to_name)
        }
        // A rename that changes only case, which may or may not change the order.
        14 if !m.map.is_empty() => {
            let all: Vec<&Path> = m.map.keys().collect();
            let (p, n) = parent_name(all[r.a % all.len()]);
            let mut to = n.clone();
            if let Some(c) = to.iter_mut().find(|c| c.is_ascii_alphabetic()) {
                *c ^= 0x20;
            }
            Change::Rename(p, n, p_clone(m, r), to)
        }
        // A file put where a folder is, or a folder where a file is.
        15 if !m.map.is_empty() => {
            let all: Vec<&Path> = m.map.keys().collect();
            let (p, n) = parent_name(all[r.a % all.len()]);
            if m.map[&join(&p, &n)].is_dir {
                Change::PutFile(p, n, r.size, r.modified)
            } else {
                Change::PutFolder(p, n, r.modified)
            }
        }
        _ => Change::PutFile(folder, name, r.size, r.modified),
    }
}

/// The parent of a drawn entry, used where a rename keeps its parent.
fn p_clone(m: &Model, r: &RawChange) -> Path {
    let all: Vec<&Path> = m.map.keys().collect();
    let p = all[r.a % all.len()];
    p[..p.len() - 1].to_vec()
}

/// Changes that come in sequences: a move and its reverse, a new tree inside a new tree with
/// an existing folder moved into it, and a file turned into a folder and back.
fn compound(m: &Model, r: &RawChange) -> Option<Vec<Change>> {
    let folders = m.folders();
    let folder = folders[r.b % folders.len()].clone();
    match r.kind {
        16 if folders.len() > 1 => {
            let f = &folders[1 + r.a % (folders.len() - 1)];
            let (p, n) = (f[..f.len() - 1].to_vec(), f.last().unwrap().clone());
            Some(vec![
                Change::Rename(p.clone(), n.clone(), folder.clone(), r.name.clone()),
                Change::Rename(folder, r.name.clone(), p, n),
            ])
        }
        17 => {
            let top = join(&folder, &r.name);
            let inner = join(&top, b"in");
            let mut v = vec![
                Change::PutFolder(folder.clone(), r.name.clone(), r.modified),
                Change::PutFolder(top.clone(), b"in".to_vec(), r.modified),
                Change::PutFile(inner.clone(), b"f.x".to_vec(), r.size, r.modified),
                Change::PutFolder(inner.clone(), b"deep".to_vec(), 0),
            ];
            if folders.len() > 1 {
                let f = &folders[1 + r.a % (folders.len() - 1)];
                let (p, n) = (f[..f.len() - 1].to_vec(), f.last().unwrap().clone());
                v.push(Change::Rename(p, n, inner, b"moved".to_vec()));
            }
            Some(v)
        }
        18 if !m.map.is_empty() => {
            let all: Vec<&Path> = m.map.keys().collect();
            let e = all[r.a % all.len()];
            let (p, n) = (e[..e.len() - 1].to_vec(), e.last().unwrap().clone());
            Some(vec![
                Change::PutFolder(p.clone(), n.clone(), 3),
                Change::PutFile(join(&p, &n), b"x".to_vec(), 1, 1),
                Change::PutFile(p, n, r.size, r.modified),
            ])
        }
        _ => None,
    }
}

/// The optional attributes drawn for a change: values, and a choice of what a put of an
/// entry that is there already carries (see `extra_for`).
type RawExtra = (Attrs, u8);

/// The optional attributes a change carries when it is a put, from its draw: for an entry of
/// the same kind already there, often its own values, or its own values with another accessed
/// time; otherwise the values drawn.
fn extra_for(m: &Model, c: &Change, (drawn, choice): &RawExtra) -> Attrs {
    let (p, is_dir) = match c {
        Change::PutFile(parent, name, ..) => (join(parent, name), false),
        Change::PutFolder(parent, name, _) => (join(parent, name), true),
        Change::Remove(..) | Change::Rename(..) => return Attrs::default(),
    };
    match m.map.get(&p) {
        Some(a) if a.is_dir == is_dir => match choice % 3 {
            0 => Attrs {
                accessed: drawn.accessed,
                ..a.extra
            },
            1 => a.extra,
            _ => *drawn,
        },
        _ => *drawn,
    }
}

/// The changes a drawn change stands for.
fn changes_of(m: &Model, r: &RawChange, kinds_limit: u8) -> Vec<Change> {
    compound(m, r).unwrap_or_else(|| vec![resolve_change(m, r, kinds_limit)])
}

/// Every kind of change.
const ALL_KINDS: u8 = 19;

/// A range of times, `lo <= hi`.
fn time_range() -> impl Strategy<Value = (i64, i64)> + Clone {
    (select(TIMES), select(TIMES)).prop_map(|(a, b)| (a.min(b), a.max(b)))
}

fn query_strategy() -> impl Strategy<Value = (Q, Option<usize>)> + Clone {
    use proptest::option::weighted;
    let filters = (
        weighted(0.4, word(1..3)),
        weighted(0.2, vec(select(EXT_ALPHABET), 1..3)),
        weighted(0.4, any::<usize>()),
        select(&[Kind::Any, Kind::Any, Kind::Files, Kind::Folders][..]),
        weighted(0.2, (select(SIZES), select(SIZES))),
        weighted(0.2, (select(TIMES), select(TIMES))),
    );
    let window = (
        select(&ORDERS[..]),
        0usize..6,
        prop_oneof![3 => 0usize..8, 1 => Just(1 << 20)],
        (any::<bool>(), any::<bool>()),
    );
    (filters, words_strategy(), window).prop_map(|(f, x, w)| {
        let q = Q {
            text: f.0,
            ext: f.1,
            also: x.0,
            not: x.1,
            exts: x.2,
            kind: f.3,
            size: f.4.map(|(a, b)| (a.min(b), a.max(b))),
            modified: f.5.map(|(a, b)| (a.min(b), a.max(b))),
            order: w.0,
            offset: w.1,
            limit: w.2,
            want_total: w.3 .0,
            bare: w.3 .1,
            ..Q::default()
        };
        (q, f.2)
    })
}

fn with_scope((mut q, choice): (Q, Option<usize>), m: &Model) -> Q {
    let folders = m.folders();
    q.scope = choice.map(|c| folders[c % folders.len()].clone());
    q
}

const OWNERS: &[u32] = &[0, 1, 1000, u32::MAX];

/// A query as drawn: its scope a choice among the folders, its conditions on the optional
/// attributes, and an order by label or flags in place of its own.
type DrawnQ = (RawQ, AttrQ, Option<Order>);

/// The query a draw stands for against the model as it is.
fn query_of((raw, a, label): &DrawnQ, m: &Model) -> Q {
    let q = with_attrs(with_scope(raw.clone(), m), a, m.set);
    in_order(q, *label, m.set)
}

// ---------------------------------------------------------------------------------------------
// The checks
// ---------------------------------------------------------------------------------------------

/// After a publish: the snapshot is valid, its entries are the model's, folders kept their IDs,
/// and every query agrees with the model under every configuration.
fn check_snapshot(
    s: &Snapshot,
    m: &Model,
    queries: &[DrawnQ],
    ids: &mut HashMap<u64, u32>,
) -> Result<(), TestCaseError> {
    prop_assert_eq!(validate_snapshot(s), Ok(()));
    prop_assert_eq!(s.attrs(), m.set);
    let got = entries(s);
    let want: BTreeMap<Path, (bool, u64, i64, Attrs)> = m
        .map
        .iter()
        .map(|(p, a)| (p.clone(), (a.is_dir, a.size, a.modified, a.extra)))
        .collect();
    let got_plain: BTreeMap<Path, (bool, u64, i64, Attrs)> = got
        .iter()
        .map(|(p, e)| (p.clone(), (e.0, e.1, e.2, e.4)))
        .collect();
    prop_assert_eq!(&got_plain, &want);
    prop_assert_eq!(s.rows(), m.map.len() as u64);
    prop_assert_eq!(s.folders(), m.folders().len() as u64);
    // A folder's ID is the same before and after anything that happens to it.
    for (p, a) in &m.map {
        if a.is_dir {
            let id = got[p].3.expect("a folder has an ID");
            let first = *ids.entry(a.token).or_insert(id);
            prop_assert_eq!(first, id, "folder {:?} changed its ID", p);
        }
    }
    for q in queries
        .iter()
        .flat_map(|drawn| with_chains(query_of(drawn, m), m))
    {
        let want = expected(m, &q, s.has_folder_sizes());
        for opt in changed_configs() {
            let got = answer(s, &q, &opt);
            prop_assert_eq!(&got, &want, "query {:?} under {:?}", q, opt);
        }
        check_between(s, &q)?;
        check_one_by_one(s, &m.map, &q)?;
    }
    Ok(())
}

/// The query, and a form of it with a folder chain, made from its own draws so that saved
/// inputs keep their meaning: the scope's folder names, the last alone or all of them, in
/// place of the scope; or else its word, as a folder word.
fn with_chains(q: Q, m: &Model) -> Vec<Q> {
    let mut chained = q.clone();
    if let Some(scope) = chained.scope.take() {
        chained.chains = if q.offset.is_multiple_of(2) {
            vec![scope]
        } else {
            vec![scope.last().into_iter().cloned().collect()]
        };
    } else if let Some(t) = chained.text.take() {
        chained.chains = vec![vec![t]];
    } else {
        return vec![q];
    }
    chained.chains.retain(|c| !c.is_empty());
    let empty = chained
        .chains
        .iter()
        .flatten()
        .any(|w| oracle_fold(w, q.bare).is_empty());
    if empty || chained.chains.is_empty() {
        return vec![q];
    }
    let paired = Q {
        paired: Some(m.folders()),
        ..chained.clone()
    };
    vec![q, chained, paired]
}

/// A query on each optional attribute the snapshot does not keep, as a filter or as the
/// order: refused under every configuration. Run once a case, on its last snapshot.
fn check_refused(s: &Snapshot) -> Result<(), TestCaseError> {
    use index_core::Attr::{Accessed, Created, Owner};
    let order = |key| Order {
        key,
        descending: false,
    };
    let changes: [(AttrSet, Edit<'_>); 8] = [
        (AttrSet::CREATED, &|rq| rq.created = Some((0, 1))),
        (AttrSet::ACCESSED, &|rq| {
            rq.accessed = Some((i64::MIN, i64::MAX))
        }),
        (AttrSet::OWNER, &|rq| rq.owner = Some(0)),
        (AttrSet::FLAGS, &|rq| rq.flags = Some((Attrs::HIDDEN, 0))),
        (AttrSet::CREATED, &|rq| {
            rq.order = order(SortKey::Attr(Created))
        }),
        (AttrSet::ACCESSED, &|rq| {
            rq.order = order(SortKey::Attr(Accessed))
        }),
        (AttrSet::OWNER, &|rq| rq.order = order(SortKey::Attr(Owner))),
        (AttrSet::FLAGS, &|rq| rq.order = order(SortKey::Flags)),
    ];
    for (attr, change) in changes {
        let mut rq = RowQuery::default();
        rq.limit = 5;
        rq.want_total = true;
        change(&mut rq);
        for opt in changed_configs() {
            let got = s.query(&rq, &opt);
            if s.attrs().contains(attr) {
                prop_assert!(got.is_ok(), "{:?} under {:?}", rq, opt);
            } else {
                prop_assert_eq!(got, Err(QueryError::NotIndexed(attr)), "{:?}", rq);
            }
        }
    }
    Ok(())
}

/// Properties between queries, from the snapshot's own answers: one more filter never adds a
/// row, the order changes neither the total nor the set, and a window is a slice of the whole.
fn check_between(s: &Snapshot, q: &Q) -> Result<(), TestCaseError> {
    let on = RowOptions::default();
    let whole = Q {
        offset: 0,
        limit: 1 << 20,
        want_total: true,
        ..q.clone()
    };
    let (total, rows) = answer(s, &whole, &on);
    prop_assert_eq!(total, Some(rows.len() as u64));
    let set: BTreeSet<Path> = rows.iter().cloned().collect();
    prop_assert_eq!(set.len(), rows.len(), "a row was returned twice: {:?}", q);
    let mut narrower = Vec::new();
    if q.kind == Kind::Any {
        narrower.push(Q {
            kind: Kind::Files,
            ..whole.clone()
        });
    }
    if q.text.is_none() {
        narrower.push(Q {
            text: Some(b"a".to_vec()),
            ..whole.clone()
        });
    }
    if q.size.is_none() {
        narrower.push(Q {
            size: Some((1, u64::MAX - 1)),
            ..whole.clone()
        });
    }
    if q.flags.is_none() && s.attrs().contains(AttrSet::FLAGS) {
        narrower.push(Q {
            flags: Some((Attrs::HIDDEN, Attrs::HIDDEN)),
            ..whole.clone()
        });
    }
    for n in &narrower {
        let (n_total, n_rows) = answer(s, n, &on);
        prop_assert!(n_total <= total, "{:?} has more rows than {:?}", n, q);
        prop_assert!(n_rows.iter().all(|p| set.contains(p)), "{:?} adds a row", n);
    }
    for order in orders(s.attrs()) {
        let (o_total, o_rows) = answer(
            s,
            &Q {
                order,
                ..whole.clone()
            },
            &on,
        );
        prop_assert_eq!(o_total, total);
        let o_set: BTreeSet<Path> = o_rows.into_iter().collect();
        prop_assert_eq!(&o_set, &set, "the set changes with the order {:?}", order);
    }
    let (_, w_rows) = answer(s, q, &on);
    let lo = q.offset.min(rows.len());
    let hi = q.offset.saturating_add(q.limit).min(rows.len());
    prop_assert_eq!(&w_rows[..], &rows[lo..hi], "window of {:?}", q);
    Ok(())
}

/// The snapshot and a base built from scratch out of its living entries answer every query
/// identically: delta transparency.
fn check_transparent(s: &Snapshot, m: &Model, queries: &[DrawnQ]) -> Result<(), TestCaseError> {
    let mut fresh = Snapshot::new(Arc::new(build(m, &BuildOptions::default())));
    if s.has_folder_sizes() {
        fresh.count_folder_sizes();
    }
    prop_assert_eq!(validate_base(fresh.base()), Ok(()));
    for drawn in queries {
        let q = query_of(drawn, m);
        let on = RowOptions::default();
        prop_assert_eq!(answer(s, &q, &on), answer(&fresh, &q, &on), "query {:?}", q);
    }
    Ok(())
}

fn small_options(segment_rows: usize, small: usize) -> BuildOptions {
    let mut opt = BuildOptions::default();
    opt.segment_rows = segment_rows;
    opt.block_rows = small.max(1);
    opt.dir_chunk = small.max(1);
    opt.leaf_pieces = small.max(1);
    opt.bitmap_rows = small.max(1);
    opt.count_chunk = small.max(1);
    opt.name_chunk_bytes = 65 + small * 7;
    // Half the cases in the packed profile, merges and rewrites included.
    opt.packed = small % 2 == 1;
    opt
}

fn writer_options(floor: usize, ratio: usize) -> WriterOptions {
    let mut w = WriterOptions::default();
    w.run_floor = floor;
    w.run_ratio = ratio;
    w.merge_segments = 1;
    w
}

/// Run a sequence: apply each change to the model and to the writer, publish where drawn, check
/// after each publish, rebuild the writer at some publishes, and keep some snapshots to read
/// again at the end.
#[allow(clippy::too_many_arguments)]
fn run_sequence(
    raw_tree: &[RawEnt],
    changes: &[RawChange],
    kinds_limit: u8,
    segment_rows: usize,
    small: usize,
    floor: usize,
    queries: &[DrawnQ],
    x: &Extras<'_>,
) -> Result<(), TestCaseError> {
    let mut m = start_model(raw_tree, x.set, x.tree);
    let opt = small_options(segment_rows, small);
    // Half the sequences start from a build, half from a first index.
    let start = if segment_rows.is_multiple_of(2) {
        first_index(&m, &opt)
    } else {
        Snapshot::new(Arc::new(build(&m, &opt)))
    };
    let mut w = Writer::new(&start, writer_options(floor, 2));
    let mut ids: HashMap<u64, u32> = HashMap::new();
    let mut kept: Vec<Kept> = Vec::new();
    let mut last: Option<Arc<Snapshot>> = None;
    for (i, r) in changes.iter().enumerate() {
        let r = RawChange {
            kind: r.kind % kinds_limit,
            ..r.clone()
        };
        for c in changes_of(&m, &r, kinds_limit) {
            let e = extra_for(&m, &c, &x.change(i));
            let want = m.clone().apply(&c, &e);
            let before = if want.is_err() {
                Some(writer_entries(&w))
            } else {
                None
            };
            let got = apply(&mut w, &c, &e);
            prop_assert_eq!(&got, &want, "change {:?} with {:?}", c, e);
            if let Some(before) = before {
                prop_assert_eq!(
                    writer_entries(&w),
                    before,
                    "a refused change changed something"
                );
            }
            m.apply(&c, &e).ok();
        }
        if r.publish || i + 1 == changes.len() {
            let s = match w.publish() {
                Some(s) => s,
                None => continue,
            };
            check_snapshot(&s, &m, queries, &mut ids)?;
            if i % 3 == 0 {
                let answers = queries
                    .iter()
                    .map(|drawn| {
                        let q = query_of(drawn, &m);
                        let a = answer(&*s, &q, &RowOptions::default());
                        (q, a)
                    })
                    .collect();
                kept.push((s.clone(), answers));
            }
            // Merges, at some publishes: the same entries, folder IDs and answers, the delta
            // consumed and tree order one piece per segment again. At others a part of one,
            // with the changes to come before the next.
            let s = if r.b.is_multiple_of(3) {
                match w.merge() {
                    Some(merged) => {
                        let st = merged.stats();
                        prop_assert_eq!(st.runs, 0);
                        prop_assert_eq!(st.dead_base_rows, 0);
                        prop_assert_eq!(st.new_folders, 0);
                        prop_assert_eq!(st.pieces, merged.base().segments());
                        prop_assert!(merged.version() > s.version());
                        check_snapshot(&merged, &m, queries, &mut ids)?;
                        prop_assert!(w.merge().is_none(), "a second merge has nothing to do");
                        merged
                    }
                    None => s,
                }
            } else if r.b % 3 == 1 {
                match w.merge_part() {
                    Some(part) => {
                        prop_assert_eq!(part.version(), s.version() + 1);
                        check_snapshot(&part, &m, queries, &mut ids)?;
                        part
                    }
                    None => s,
                }
            } else if r.b % 11 == 5 {
                let rewritten = w
                    .rewrite_dictionary()
                    .expect("a rewrite of valid entries builds");
                prop_assert_eq!(rewritten.stats().new_names, 0);
                prop_assert_eq!(rewritten.version(), s.version() + 1);
                check_snapshot(&rewritten, &m, queries, &mut ids)?;
                rewritten
            } else {
                s
            };
            if r.a.is_multiple_of(4) {
                // A writer thrown away and rebuilt from its last snapshot continues the same.
                w = Writer::new(&s, writer_options(floor, 2));
            }
            last = Some(s);
        }
    }
    if let Some(s) = &last {
        check_transparent(s, &m, queries)?;
        check_refused(s)?;
    }
    // A snapshot never changes.
    for (s, answers) in &kept {
        for (q, a) in answers {
            prop_assert_eq!(
                &answer(&**s, q, &RowOptions::default()),
                a,
                "kept snapshot, {:?}",
                q
            );
        }
    }
    Ok(())
}

/// Optional attributes in a form that sorts.
type AttrsKey = (i64, i64, u32, u8);

fn key(a: Attrs) -> AttrsKey {
    (a.created, a.accessed, a.owner, a.flags)
}

/// The working state's entries, by walking from the root.
fn writer_entries(w: &Writer) -> BTreeSet<(Path, bool, u64, i64, AttrsKey)> {
    let mut out = BTreeSet::new();
    let mut stack = vec![(ROOT, Vec::new())];
    while let Some((f, prefix)) = stack.pop() {
        for (name, found) in w.children(f).expect("a living folder") {
            let p = join(&prefix, &name);
            out.insert((
                p.clone(),
                found.is_dir,
                found.size,
                found.modified,
                key(found.extra),
            ));
            if let Some(c) = found.folder {
                stack.push((c, p));
            }
        }
    }
    out
}

/// One sequence applied with every publish point, with publishes where drawn, and as one batch,
/// ends in the same entries: batch boundaries do not matter.
fn check_batches(
    raw_tree: &[RawEnt],
    changes: &[RawChange],
    kinds_limit: u8,
    x: &Extras<'_>,
) -> Result<(), TestCaseError> {
    let m0 = start_model(raw_tree, x.set, x.tree);
    let opt = small_options(3, 2);
    let base = Arc::new(build(&m0, &opt));
    let mut results = Vec::new();
    for mode in 0..3 {
        let mut m = m0.clone();
        let mut w = Writer::new(&Snapshot::new(base.clone()), writer_options(2, 2));
        let mut last = Arc::new(Snapshot::new(base.clone()));
        for (i, r) in changes.iter().enumerate() {
            let r = RawChange {
                kind: r.kind % kinds_limit,
                ..r.clone()
            };
            for c in changes_of(&m, &r, kinds_limit) {
                let e = extra_for(&m, &c, &x.change(i));
                let _ = apply(&mut w, &c, &e);
                m.apply(&c, &e).ok();
            }
            let publish = match mode {
                0 => true,
                1 => r.publish,
                _ => false,
            };
            if publish {
                if let Some(s) = w.publish() {
                    last = s;
                }
            }
        }
        let s = w.publish().unwrap_or(last);
        results.push(
            entries(&s)
                .into_iter()
                .map(|(p, e)| (p, e.0, e.1, e.2, e.4))
                .collect::<Vec<_>>(),
        );
    }
    prop_assert_eq!(&results[0], &results[1]);
    prop_assert_eq!(&results[0], &results[2]);
    Ok(())
}

fn tree_strategy() -> impl Strategy<Value = Vec<RawEnt>> + Clone {
    vec(
        (
            0usize..32,
            name_strategy(),
            proptest::bool::weighted(0.35),
            select(SIZES),
            select(TIMES),
        ),
        0..30,
    )
}

// ---------------------------------------------------------------------------------------------
// The laws, stated once: inputs and property. The proptests below, the fuzz targets
// `file_changes` and `folder_changes` and the replay of saved fuzz inputs all run these pairs
// (see `testkit`).
// ---------------------------------------------------------------------------------------------

type RawQ = (Q, Option<usize>);
/// The optional attributes: the set kept (its bits), the starting entries' values and each
/// drawn change's by position (unknown past the end), and each query's conditions on them.
type AttrInput = (u8, Vec<Attrs>, Vec<RawExtra>, Vec<AttrQ>);
/// Each query's order by label or flags, if it has one.
type LabelInput = Vec<Option<Order>>;
type Input = (
    Vec<RawEnt>,
    Vec<RawChange>,
    usize,
    usize,
    usize,
    Vec<RawQ>,
    AttrInput,
    LabelInput,
);

/// The optional attributes of a case, as the sequences use them.
struct Extras<'a> {
    set: AttrSet,
    tree: &'a [Attrs],
    changes: &'a [RawExtra],
}

impl Extras<'_> {
    /// The draw for the `i`th change.
    fn change(&self, i: usize) -> RawExtra {
        self.changes
            .get(i)
            .copied()
            .unwrap_or((Attrs::default(), 2))
    }
}

fn input(kinds: u8, max_segment_rows: usize) -> impl Strategy<Value = Input> + Clone {
    (
        tree_strategy(),
        vec(raw_change(kinds), 1..30),
        1usize..max_segment_rows,
        1usize..4,
        1usize..4,
        vec(query_strategy(), 1..4),
        // Drawn last, so that saved inputs make the same trees, changes and queries as before.
        (
            0u8..32,
            vec(attrs_strategy(TIMES, OWNERS), 0..30),
            vec((attrs_strategy(TIMES, OWNERS), any::<u8>()), 0..30),
            vec(attr_query_strategy(time_range(), OWNERS), 0..4),
        ),
        vec(label_order_strategy(), 3),
    )
}

fn file_input() -> impl Strategy<Value = Input> + Clone {
    input(FILE_KINDS, 6)
}

fn folder_input() -> impl Strategy<Value = Input> + Clone {
    input(ALL_KINDS, 9)
}

fn property(
    kinds: u8,
    (tree, changes, segment_rows, small, floor, queries, attrs, labels): Input,
) -> Result<(), TestCaseError> {
    let (bits, tree_extra, change_extra, attr_queries) = attrs;
    let x = Extras {
        set: AttrSet::from_bits(bits).unwrap(),
        tree: &tree_extra,
        changes: &change_extra,
    };
    let queries: Vec<DrawnQ> = queries
        .into_iter()
        .zip(labels)
        .enumerate()
        .map(|(i, (q, l))| (q, attr_queries.get(i).cloned().unwrap_or_default(), l))
        .collect();
    run_sequence(
        &tree,
        &changes,
        kinds,
        segment_rows,
        small,
        floor,
        &queries,
        &x,
    )?;
    check_batches(&tree, &changes, kinds, &x)
}

fn file_property(i: Input) -> Result<(), TestCaseError> {
    property(FILE_KINDS, i)
}

fn folder_property(i: Input) -> Result<(), TestCaseError> {
    property(ALL_KINDS, i)
}

/// The entry point of the fuzz target `file_changes`.
pub fn fuzz_files(data: &[u8]) {
    testkit::run_bytes(data, file_input(), file_property)
}

/// The entry point of the fuzz target `folder_changes`.
pub fn fuzz_folders(data: &[u8]) {
    testkit::run_bytes(data, folder_input(), folder_property)
}

proptest! {
    #![proptest_config(testkit::config(96))]

    #[test]
    fn file_changes_agree_with_the_model(input in file_input()) {
        file_property(input)?;
    }

    #[test]
    fn folder_changes_agree_with_the_model(input in folder_input()) {
        folder_property(input)?;
    }
}

#[test]
fn saved_fuzz_inputs_still_pass() {
    testkit::replay("file_changes", file_input(), file_property);
    testkit::replay("folder_changes", folder_input(), folder_property);
}
