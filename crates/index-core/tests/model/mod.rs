//! What both row oracles share: the plain statement of what a query means over a tree given as
//! paths and attributes, the drawing of queries, and asking the crate for the same answers.
//! `rows_oracle` puts it to a built base, `changes_oracle` to snapshots made by changes. The
//! model knows nothing of positions, segments, runs or dead rows.
//!
//! The order in which the strategies draw is part of the saved regressions and fuzz inputs:
//! a new draw goes last, or the inputs come to mean other trees and queries.

// Each test uses its own part.
#![allow(dead_code)]

use index_core::{
    AttrSet, Attrs, Base, BaseQuery, Chain, Expand, ExtSet, Fold, FolderSet, Hit, Kind, Labels,
    Options, Order, QueryError, RowHits, RowMatch, RowOptions, RowQuery, RowTest, Snapshot,
    SortKey, NO_PARENT,
};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::select;
use std::cmp::Ordering;
use std::collections::BTreeMap;
use testkit::fold::{contains, fold as oracle_fold, text, PIECES};

/// The names from the root down to an entry, the entry's own name last.
pub type Path = Vec<Vec<u8>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attr {
    pub is_dir: bool,
    pub size: u64,
    pub modified: i64,
    /// The optional attributes as the index keeps them (see `kept`).
    pub extra: Attrs,
    /// For a folder that changes may rename, a token that travels with it: the test's way of
    /// knowing that a folder kept its identity, without the model knowing about folder IDs.
    /// 0 where nothing asks.
    pub token: u64,
}

pub type Entries = BTreeMap<Path, Attr>;

/// A query in the model's terms: the scope is a folder's path (empty for the root).
#[derive(Clone, Debug, Default)]
pub struct Q {
    pub text: Option<Vec<u8>>,
    pub ext: Option<Vec<u8>>,
    /// More words the name contains, and words it does not.
    pub also: Vec<Vec<u8>>,
    pub not: Vec<Vec<u8>>,
    /// Extensions, and whether the name's must be outside them.
    pub exts: Option<(Vec<Vec<u8>>, bool)>,
    pub scope: Option<Path>,
    /// Folder chains: words of folder names above the entry, in order down its path.
    pub chains: Vec<Vec<Vec<u8>>>,
    /// Whether the chains are of whole folder names next to one another (`Chain::whole`).
    pub whole: bool,
    /// With chains: the folder set also tests each row by its folder and name
    /// (`FolderSet::with_rows`), passing those whose name and folder's name have lengths of
    /// an even sum (`is_paired`). Holds the tree's folder paths, to find each folder's ID.
    pub paired: Option<Vec<Path>>,
    /// With `paired`: only the folders `is_picked` keeps, a set with gaps down each path.
    pub picked: bool,
    pub kind: Kind,
    pub size: Option<(u64, u64)>,
    pub modified: Option<(i64, i64)>,
    pub created: Option<(i64, i64)>,
    pub accessed: Option<(i64, i64)>,
    pub owner: Option<u32>,
    /// (mask, want) over the hidden, read-only and system flags.
    pub flags: Option<(u8, u8)>,
    pub order: Order,
    pub offset: usize,
    pub limit: usize,
    pub want_total: bool,
    /// Accents are ignored as well as case (`Fold::Bare`).
    pub bare: bool,
}

/// The hidden, read-only and system bits of the flags.
pub const FLAG_BITS: u8 = Attrs::HIDDEN | Attrs::READONLY | Attrs::SYSTEM;

/// An entry's optional attributes as an index keeping `set` holds them, stated plainly: the
/// values of attributes it does not keep are unknown, and only the four flags are flags.
pub fn kept(a: Attrs, set: AttrSet) -> Attrs {
    let on = |x: AttrSet| set.contains(x);
    Attrs {
        created: if on(AttrSet::CREATED) {
            a.created
        } else {
            i64::MIN
        },
        accessed: if on(AttrSet::ACCESSED) {
            a.accessed
        } else {
            i64::MIN
        },
        owner: if on(AttrSet::OWNER) {
            a.owner
        } else {
            u32::MAX
        },
        flags: match (on(AttrSet::FLAGS), on(AttrSet::ONLINE)) {
            (true, true) => a.flags & (FLAG_BITS | Attrs::ONLINE),
            (true, false) => a.flags & FLAG_BITS,
            (false, true) => a.flags & Attrs::ONLINE,
            (false, false) => 0,
        },
    }
}

/// The oracle's own case fold, spelled out and not imported from the crate under test.
#[allow(clippy::manual_is_ascii_check)]
pub fn fold(b: u8) -> u8 {
    if (b'A'..=b'Z').contains(&b) {
        b + 32
    } else {
        b
    }
}

pub fn eq_folded(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(&x, &y)| fold(x) == fold(y))
}

/// Dictionary order of names: folded bytes, then exact bytes.
pub fn dictionary_order(a: &[u8], b: &[u8]) -> Ordering {
    let fa: Vec<u8> = a.iter().map(|&x| fold(x)).collect();
    let fb: Vec<u8> = b.iter().map(|&x| fold(x)).collect();
    fa.cmp(&fb).then_with(|| a.cmp(b))
}

/// Paths component by component in dictionary order, a prefix coming first.
pub fn path_order(a: &[Vec<u8>], b: &[Vec<u8>]) -> Ordering {
    for (x, y) in a.iter().zip(b) {
        let c = dictionary_order(x, y);
        if c != Ordering::Equal {
            return c;
        }
    }
    a.len().cmp(&b.len())
}

/// Tree order: the parents' paths, then the entries' own names.
pub fn tree_order(a: &Path, b: &Path) -> Ordering {
    let (a_name, a_parent) = a.split_last().unwrap();
    let (b_name, b_parent) = b.split_last().unwrap();
    path_order(a_parent, b_parent).then_with(|| dictionary_order(a_name, b_name))
}

/// The bytes after the last `.`, when that `.` is not the first byte and something follows it.
pub fn extension(name: &[u8]) -> Option<&[u8]> {
    let dot = name.iter().rposition(|&b| b == b'.')?;
    (dot != 0 && dot + 1 < name.len()).then(|| &name[dot + 1..])
}

/// What an entry is called by `labels`, folded: the plain statement of `Labels`.
fn label(labels: &Labels, path: &Path, a: &Attr) -> Vec<u8> {
    let said = match extension(path.last().unwrap()) {
        _ if a.is_dir => labels.folder.as_bytes(),
        None => labels.none.as_bytes(),
        Some(x) => {
            let known = labels.known.iter().find(|k| eq_folded(k.0.as_bytes(), x));
            known.map_or(x, |k| k.1.as_bytes())
        }
    };
    said.iter().map(|&b| fold(b)).collect()
}

pub fn matches(path: &Path, a: &Attr, q: &Q) -> bool {
    let name = path.last().unwrap();
    let text = q.text.as_ref().is_none_or(|t| contains(name, t, q.bare));
    let ext = q
        .ext
        .as_ref()
        .is_none_or(|e| extension(name).is_some_and(|x| eq_folded(x, e)));
    let words = q.also.iter().all(|w| contains(name, w, q.bare))
        && !q.not.iter().any(|w| contains(name, w, q.bare));
    let exts = q.exts.as_ref().is_none_or(|(set, outside)| {
        let inside = extension(name).is_some_and(|x| set.iter().any(|e| eq_folded(x, e)));
        inside != *outside
    });
    let ext = ext && words && exts;
    let scope = q
        .scope
        .as_ref()
        .is_none_or(|s| path.len() > s.len() && path[..s.len()] == s[..]);
    // Each chain's words, in order, in the names of folders above the entry, as a subsequence
    // of its path: searched for every way of placing them, not only the first.
    fn placed(above: &[Vec<u8>], words: &[Vec<u8>], bare: bool) -> bool {
        match words.split_first() {
            None => true,
            Some((w, rest)) => (0..above.len())
                .any(|i| contains(&above[i], w, bare) && placed(&above[i + 1..], rest, bare)),
        }
    }
    let above = &path[..path.len() - 1];
    // Whole names: the words are the folders' names, at some run of folders down the path.
    let named = |c: &Vec<Vec<u8>>| {
        above.windows(c.len()).any(|run| {
            run.iter()
                .zip(c)
                .all(|(n, w)| oracle_fold(n, q.bare) == oracle_fold(w, q.bare))
        })
    };
    let scope = scope
        && q.chains.iter().all(|c| match q.whole {
            true => named(c),
            false => placed(above, c, q.bare),
        });
    let name = path.last().expect("an entry has a name");
    let folder_name = above.last().map_or(0, Vec::len);
    let scope = scope
        && (q.paired.is_none() || is_paired(folder_name, name))
        && (!q.picked || is_picked(folder_name));
    let kind = match q.kind {
        Kind::Any => true,
        Kind::Files => !a.is_dir,
        Kind::Folders => a.is_dir,
    };
    let size = q.size.is_none_or(|(lo, hi)| lo <= a.size && a.size <= hi);
    let modified = q
        .modified
        .is_none_or(|(lo, hi)| lo <= a.modified && a.modified <= hi);
    let x = &a.extra;
    let created = q
        .created
        .is_none_or(|(lo, hi)| lo <= x.created && x.created <= hi);
    let accessed = q
        .accessed
        .is_none_or(|(lo, hi)| lo <= x.accessed && x.accessed <= hi);
    let owner = q.owner.is_none_or(|o| x.owner == o);
    // Bits of the mask that are not flags are ignored.
    let flags = q.flags.is_none_or(|(mask, want)| {
        let mask = mask & FLAG_BITS;
        x.flags & mask == want & mask
    });
    let extra = created && accessed && owner && flags;
    text && ext && scope && kind && size && modified && extra
}

/// What a query must return, from the model alone: (total, the window as paths). `size` is what
/// an entry has in a size order.
pub fn expected_by(m: &Entries, q: &Q, size: impl Fn(&Path, &Attr) -> u64) -> Answer {
    let mut hits: Vec<(&Path, &Attr)> = m.iter().filter(|(p, a)| matches(p, a, q)).collect();
    hits.sort_by(|a, b| {
        let (x, y) = (&a.1.extra, &b.1.extra);
        let key = match q.order.key {
            SortKey::Tree => tree_order(a.0, b.0),
            SortKey::Name => dictionary_order(a.0.last().unwrap(), b.0.last().unwrap()),
            SortKey::Attr(index_core::Attr::Size) => size(a.0, a.1).cmp(&size(b.0, b.1)),
            SortKey::Attr(index_core::Attr::Modified) => a.1.modified.cmp(&b.1.modified),
            SortKey::Attr(index_core::Attr::Created) => x.created.cmp(&y.created),
            SortKey::Attr(index_core::Attr::Accessed) => x.accessed.cmp(&y.accessed),
            SortKey::Attr(index_core::Attr::Owner) => x.owner.cmp(&y.owner),
            SortKey::Label(l) => label(l, a.0, a.1).cmp(&label(l, b.0, b.1)),
            SortKey::Flags => (x.flags & FLAG_BITS).cmp(&(y.flags & FLAG_BITS)),
        };
        let key = if q.order.descending {
            key.reverse()
        } else {
            key
        };
        key.then_with(|| tree_order(a.0, b.0))
    });
    let total = q.want_total.then_some(hits.len() as u64);
    let rows = hits.iter().skip(q.offset).take(q.limit);
    (total, rows.map(|(p, _)| (*p).clone()).collect())
}

/// A query's total and window as paths.
pub type Answer = (Option<u64>, Vec<Path>);

/// The row test of a `paired` query: the lengths of the folder's name (0 for the root) and
/// the row's name sum to an even number.
fn is_paired(folder_name: usize, name: &[u8]) -> bool {
    (folder_name + name.len()).is_multiple_of(2)
}

/// The folders a `picked` query keeps, by the length of their names, the root left out.
fn is_picked(folder_name: usize) -> bool {
    !folder_name.is_multiple_of(3)
}

// ---------------------------------------------------------------------------------------------
// From the model's terms to the crate's and back
// ---------------------------------------------------------------------------------------------

/// What a base and a snapshot are both asked.
pub trait Index {
    fn ask(&self, q: &RowQuery<'_>, opt: &RowOptions) -> Result<RowHits, QueryError>;
    fn tester(&self, q: &RowQuery<'_>) -> Result<RowTest<'_>, QueryError>;
    fn chain_set(&self, chains: &[Chain<'_>], fold: Fold) -> Result<FolderSet, QueryError>;
    fn folder(&self, path: &[Vec<u8>]) -> Option<u32>;
    fn find(&self, folder: u32, name: &[u8]) -> Option<Hit>;
    fn path_of(&self, hit: Hit) -> Path;
}

macro_rules! index {
    ($($t:ty)*) => {$(
        impl Index for $t {
            fn ask(&self, q: &RowQuery<'_>, opt: &RowOptions) -> Result<RowHits, QueryError> {
                self.query(q, opt)
            }
            fn tester(&self, q: &RowQuery<'_>) -> Result<RowTest<'_>, QueryError> {
                self.row_test(q)
            }
            fn chain_set(&self, chains: &[Chain<'_>], fold: Fold) -> Result<FolderSet, QueryError> {
                self.folder_set_of(chains, fold, &RowOptions::default())
            }
            fn folder(&self, path: &[Vec<u8>]) -> Option<u32> {
                self.folder_by_path(&refs(path))
            }
            fn find(&self, folder: u32, name: &[u8]) -> Option<Hit> {
                self.lookup(folder, name)
            }
            fn path_of(&self, hit: Hit) -> Path {
                let path = self.path(hit).expect("a returned row has a path");
                path.iter().map(|c| c.to_vec()).collect()
            }
        }
    )*};
}
index!(Base Snapshot);

/// The lists a `RowQuery` borrows, held for it, and the folder set of its chains.
pub struct Lists<'a> {
    also: Vec<&'a [u8]>,
    not: Vec<&'a [u8]>,
    exts: Vec<&'a [u8]>,
    within: Option<FolderSet>,
}

pub fn refs(v: &[Vec<u8>]) -> Vec<&[u8]> {
    v.iter().map(|w| w.as_slice()).collect()
}

fn fold_of(q: &Q) -> Fold {
    if q.bare {
        Fold::Bare
    } else {
        Fold::Case
    }
}

pub fn lists<'a>(ix: &impl Index, q: &'a Q) -> Lists<'a> {
    let within = (!q.chains.is_empty()).then(|| {
        let chains: Vec<Vec<&[u8]>> = q.chains.iter().map(|c| refs(c)).collect();
        let chains: Vec<Chain<'_>> = chains
            .iter()
            .map(|words| Chain {
                words,
                whole: q.whole,
                also: &[],
            })
            .collect();
        let set = ix
            .chain_set(&chains, fold_of(q))
            .expect("a chain of words that fold to something");
        let Some(folders) = &q.paired else {
            return set;
        };
        let mut len: Vec<usize> = Vec::new();
        let mut parent: Vec<u32> = Vec::new();
        let id_of = |f: &[Vec<u8>]| ix.folder(f).expect("a folder of the tree") as usize;
        for f in folders {
            let id = id_of(f);
            if len.len() <= id {
                len.resize(id + 1, 0);
                parent.resize(id + 1, NO_PARENT);
            }
            len[id] = f.last().map_or(0, Vec::len);
            if let Some((_, up)) = f.split_last() {
                parent[id] = id_of(up) as u32;
            }
        }
        let set = if q.picked {
            // The chains' folders that are picked too, as one set of single folders, with
            // gaps down a path and anchors of its own.
            let mut bits = vec![0u64; len.len().div_ceil(64)];
            for (id, &l) in len.iter().enumerate() {
                if is_picked(l) && set.contains(id as u32) {
                    bits[id / 64] |= 1 << (id % 64);
                }
            }
            FolderSet::of_folders(bits, &parent)
        } else {
            set
        };
        set.with_rows(RowMatch::new(move |f, n| {
            is_paired(len.get(f as usize).copied().unwrap_or(0), n)
        }))
    });
    Lists {
        also: refs(&q.also),
        not: refs(&q.not),
        exts: q.exts.as_ref().map(|(e, _)| refs(e)).unwrap_or_default(),
        within,
    }
}

pub fn row_query<'a>(ix: &impl Index, q: &'a Q, l: &'a Lists<'a>) -> RowQuery<'a> {
    let mut rq = RowQuery::default();
    rq.text = q.text.as_deref();
    rq.ext = q.ext.as_deref();
    rq.also = &l.also;
    rq.not = &l.not;
    rq.exts = q.exts.as_ref().map(|(_, outside)| ExtSet {
        exts: &l.exts,
        outside: *outside,
    });
    rq.scope = q
        .scope
        .as_ref()
        .map(|s| ix.folder(s).expect("a scope is a folder"));
    rq.within = l.within.as_ref();
    rq.kind = q.kind;
    rq.size = q.size;
    rq.modified = q.modified;
    rq.created = q.created;
    rq.accessed = q.accessed;
    rq.owner = q.owner;
    rq.flags = q.flags;
    rq.order = q.order;
    rq.offset = q.offset;
    rq.limit = q.limit;
    rq.want_total = q.want_total;
    rq.fold = fold_of(q);
    rq
}

/// The crate's answer, as the model states answers.
pub fn answer(ix: &impl Index, q: &Q, opt: &RowOptions) -> Answer {
    let l = lists(ix, q);
    let hits = ix.ask(&row_query(ix, q, &l), opt).unwrap();
    let paths = hits.rows.iter().map(|&hit| ix.path_of(hit)).collect();
    (hits.total, paths)
}

/// Testing entries one at a time agrees with the definition, for every entry of the tree.
pub fn check_one_by_one(ix: &impl Index, m: &Entries, q: &Q) -> Result<(), TestCaseError> {
    let l = lists(ix, q);
    let test = ix.tester(&row_query(ix, q, &l)).unwrap();
    for (path, a) in m {
        let (name, parent) = path.split_last().unwrap();
        let folder = ix.folder(parent).expect("the parent is a folder");
        let hit = ix.find(folder, name).expect("every entry can be looked up");
        prop_assert_eq!(
            test.holds(hit),
            matches(path, a, q),
            "entry {:?} under {:?}",
            path,
            q
        );
    }
    Ok(())
}

pub fn all_on_but(change: impl FnOnce(&mut RowOptions)) -> RowOptions {
    let mut opt = RowOptions::default();
    change(&mut opt);
    opt
}

pub fn all_off_but(change: impl FnOnce(&mut RowOptions)) -> RowOptions {
    let mut opt = RowOptions::all_off();
    change(&mut opt);
    opt
}

/// The switches that change how any index is searched, each turned from the default alone, and
/// the pairs that open a path of their own.
pub fn configs() -> Vec<RowOptions> {
    vec![
        RowOptions::default(),
        RowOptions::all_off(),
        all_on_but(|o| o.expand = Expand::Rows),
        all_on_but(|o| o.expand = Expand::Lists),
        all_on_but(|o| o.scope_rows = false),
        all_on_but(|o| o.zone_maps = false),
        all_on_but(|o| o.early_exit = false),
        all_on_but(|o| o.top_k = false),
        all_on_but(|o| o.key_bounds = false),
        all_on_but(|o| o.direct_names = false),
        all_on_but(|o| o.block_decode = false),
        all_on_but(|o| o.folder_rows = false),
        all_on_but(|o| o.folder_table = false),
        all_on_but(|o| o.order_map = false),
        all_on_but(|o| o.subtree_hint = false),
        all_off_but(|o| o.folder_rows = true),
        all_on_but(|o| {
            o.scope_rows = false;
            o.expand = Expand::Lists;
        }),
        all_on_but(|o| o.names = Options::all_off()),
        all_off_but(|o| o.expand = Expand::Lists),
    ]
}

/// `configs`, and the switches that matter only once an index has changed.
pub fn changed_configs() -> Vec<RowOptions> {
    let mut all = configs();
    all.extend([
        all_on_but(|o| o.dead_counts = false),
        all_on_but(|o| o.run_names = false),
        all_on_but(|o| o.piece_steps = false),
        all_on_but(|o| o.delta_merge = false),
        all_on_but(|o| {
            o.delta_merge = false;
            o.scope_rows = false;
        }),
        all_on_but(|o| o.run_headers = false),
        all_on_but(|o| {
            o.run_headers = false;
            o.scope_rows = false;
        }),
        all_on_but(|o| {
            o.piece_steps = false;
            o.expand = Expand::Lists;
        }),
        all_on_but(|o| {
            o.run_names = false;
            o.expand = Expand::Lists;
        }),
    ]);
    all
}

/// A change to a query.
pub type Edit<'a> = &'a dyn Fn(&mut RowQuery<'_>);

// ---------------------------------------------------------------------------------------------
// Drawing queries
// ---------------------------------------------------------------------------------------------

/// Both cases of two letters, the dot, a digit and a non-ASCII byte.
pub const ALPHABET: &[u8] = b"abAB.1\xC3";
pub const EXT_ALPHABET: &[u8] = b"abAB1\xC3";

/// The orders by the optional attributes, drawn apart from `ORDERS` so that the draws of
/// saved inputs keep their meaning.
pub const ATTR_ORDERS: [Order; 6] = {
    const fn o(key: SortKey, descending: bool) -> Order {
        Order { key, descending }
    }
    use index_core::Attr::{Accessed, Created, Owner};
    [
        o(SortKey::Attr(Created), false),
        o(SortKey::Attr(Created), true),
        o(SortKey::Attr(Accessed), false),
        o(SortKey::Attr(Accessed), true),
        o(SortKey::Attr(Owner), false),
        o(SortKey::Attr(Owner), true),
    ]
};

pub const ORDERS: [Order; 8] = {
    const fn o(key: SortKey, descending: bool) -> Order {
        Order { key, descending }
    }
    [
        o(SortKey::Tree, false),
        o(SortKey::Tree, true),
        o(SortKey::Name, false),
        o(SortKey::Name, true),
        o(SortKey::Attr(index_core::Attr::Size), false),
        o(SortKey::Attr(index_core::Attr::Size), true),
        o(SortKey::Attr(index_core::Attr::Modified), false),
        o(SortKey::Attr(index_core::Attr::Modified), true),
    ]
};

/// Labels for the extensions these alphabets make: two extensions of one label, a label that is
/// another extension's own, in another case, and words for folders and for no extension that
/// fall among the extensions, the folders' being an extension's own label too.
pub static LABELS: Labels = Labels {
    known: &[("a", "Bb"), ("1", "bB"), ("ab", "zz")],
    folder: "Ba",
    none: "aB",
};

/// The table that calls every extension by itself and the rest nothing.
pub static EXTENSIONS: Labels = Labels {
    known: &[],
    folder: "",
    none: "",
};

/// The orders by label and by flags, drawn apart from `ORDERS` as `ATTR_ORDERS` are.
pub const LABEL_ORDERS: [Order; 6] = {
    const fn o(key: SortKey, descending: bool) -> Order {
        Order { key, descending }
    }
    [
        o(SortKey::Label(&LABELS), false),
        o(SortKey::Label(&LABELS), true),
        o(SortKey::Label(&EXTENSIONS), false),
        o(SortKey::Label(&EXTENSIONS), true),
        o(SortKey::Flags, false),
        o(SortKey::Flags, true),
    ]
};

/// An order of `LABEL_ORDERS` for a query, in place of its own, for half of them.
pub fn label_order_strategy() -> impl Strategy<Value = Option<Order>> + Clone {
    proptest::option::of(select(&LABEL_ORDERS[..]))
}

/// `q` in `order`, when there is one and an index keeping `set` can answer it.
pub fn in_order(mut q: Q, order: Option<Order>, set: AttrSet) -> Q {
    if let Some(o) = order.filter(|o| set.contains(o.key.needs())) {
        q.order = o;
    }
    q
}

/// Every order an index keeping `set` can answer.
pub fn orders(set: AttrSet) -> impl Iterator<Item = Order> {
    let all = ORDERS.into_iter().chain(ATTR_ORDERS).chain(LABEL_ORDERS);
    all.filter(move |o| set.contains(o.key.needs()))
}

/// Text made of `testkit::fold::PIECES`: cased, accented and uncased characters.
pub fn pieces(len: std::ops::Range<usize>) -> impl Strategy<Value = Vec<u8>> + Clone {
    vec(0..PIECES.len(), len).prop_map(|v| text(&v))
}

/// A query word: ASCII or pieces, never one that folds to nothing (that is an error, tested
/// on its own).
pub fn word(len: std::ops::Range<usize>) -> impl Strategy<Value = Vec<u8>> + Clone {
    prop_oneof![vec(select(ALPHABET), len.clone()), pieces(len)].prop_map(|mut w| {
        if std::str::from_utf8(&w).is_ok() && oracle_fold(&w, true).is_empty() {
            w.push(b'a');
        }
        w
    })
}

/// A query's further words: `also`, `not` and `exts`.
pub type Words = (Vec<Vec<u8>>, Vec<Vec<u8>>, Option<(Vec<Vec<u8>>, bool)>);

pub fn words_strategy() -> impl Strategy<Value = Words> + Clone {
    (
        vec(word(1..3), 0..3),
        vec(word(1..3), 0..2),
        proptest::option::weighted(
            0.3,
            (vec(vec(select(EXT_ALPHABET), 1..3), 0..3), any::<bool>()),
        ),
    )
}

/// The optional attributes of one entry, drawn: flags with bits that are not flags too.
pub fn attrs_strategy(
    times: &'static [i64],
    owners: &'static [u32],
) -> impl Strategy<Value = Attrs> + Clone {
    (select(times), select(times), select(owners), any::<u8>()).prop_map(
        |(created, accessed, owner, flags)| Attrs {
            created,
            accessed,
            owner,
            flags,
        },
    )
}

/// The conditions and order of a query on the optional attributes, drawn apart from the rest
/// of the query. Only those on attributes the index keeps are added (see `with_attrs`).
#[derive(Clone, Debug, Default)]
pub struct AttrQ {
    pub created: Option<(i64, i64)>,
    pub accessed: Option<(i64, i64)>,
    pub owner: Option<u32>,
    pub flags: Option<(u8, u8)>,
    pub order: Option<Order>,
}

/// `time` draws a range of times.
pub fn attr_query_strategy(
    time: impl Strategy<Value = (i64, i64)> + Clone,
    owners: &'static [u32],
) -> impl Strategy<Value = AttrQ> + Clone {
    use proptest::option::weighted;
    (
        weighted(0.3, time.clone()),
        weighted(0.3, time),
        weighted(0.2, select(owners)),
        weighted(0.3, (any::<u8>(), any::<u8>())),
        weighted(0.3, select(&ATTR_ORDERS[..])),
    )
        .prop_map(|(created, accessed, owner, flags, order)| AttrQ {
            created,
            accessed,
            owner,
            flags,
            order,
        })
}

/// `q` with the conditions and order of `a` on the attributes of `set`.
pub fn with_attrs(mut q: Q, a: &AttrQ, set: AttrSet) -> Q {
    let on = |x: AttrSet| set.contains(x);
    q.created = a.created.filter(|_| on(AttrSet::CREATED));
    q.accessed = a.accessed.filter(|_| on(AttrSet::ACCESSED));
    q.owner = a.owner.filter(|_| on(AttrSet::OWNER));
    q.flags = a.flags.filter(|_| on(AttrSet::FLAGS));
    in_order(q, a.order, set)
}
