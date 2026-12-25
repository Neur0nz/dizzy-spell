//! The thin oracle for row queries: a plain model of a tree (path -> attributes) and one naive
//! statement of what a query means. Every switch combination of the real base must agree.

mod model;

use index_core::{
    validate_base, AttrSet, Attrs, Base, BaseQuery, Budget, BuildOptions, EntryInput, Expand,
    ExtSet, Kind, Order, Pager, QueryError, RowOptions, RowPlace, RowQuery, Snapshot, SortKey,
    Store, StoreOptions, Tiny, TinyCount, TinyPlan, NO_PARENT,
};
use model::*;
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::select;
use std::collections::{BTreeSet, HashSet};
use std::fmt::Debug;
use std::sync::Arc;
use testkit::fold::fold as oracle_fold;

// ---------------------------------------------------------------------------------------------
// The model and the definition
// ---------------------------------------------------------------------------------------------

/// What a query must return, from the model alone.
fn expected(m: &Entries, q: &Q) -> Answer {
    expected_by(m, q, |_, a| a.size)
}

// ---------------------------------------------------------------------------------------------
// From the model's terms to the crate's and back
// ---------------------------------------------------------------------------------------------

/// One entry as handed to the build: its parent by position in the list.
#[derive(Clone, Debug)]
struct Ent {
    parent: Option<usize>,
    name: Vec<u8>,
    attr: Attr,
}

fn model(ents: &[Ent]) -> Entries {
    let path_of = |i: usize| {
        let mut path = Vec::new();
        let mut at = Some(i);
        while let Some(j) = at {
            path.push(ents[j].name.clone());
            at = ents[j].parent;
        }
        path.reverse();
        path
    };
    let m: Entries = (0..ents.len())
        .map(|i| (path_of(i), ents[i].attr))
        .collect();
    assert_eq!(m.len(), ents.len(), "the generated tree has a duplicate");
    m
}

fn build(ents: &[Ent], segment_rows: usize, block_rows: usize) -> Base {
    let raw = vec![Attrs::default(); ents.len()];
    build_attrs(ents, &raw, AttrSet::EMPTY, segment_rows, block_rows)
}

/// A build keeping `set`, handed `raw[i]` as the attributes of `ents[i]`: values the set
/// does not keep included, which the build must drop.
fn build_attrs(
    ents: &[Ent],
    raw: &[Attrs],
    set: AttrSet,
    segment_rows: usize,
    block_rows: usize,
) -> Base {
    let inputs: Vec<EntryInput<'_>> = ents
        .iter()
        .map(|e| EntryInput {
            parent: e.parent.map_or(NO_PARENT, |p| p as u32),
            name: &e.name,
            is_dir: e.attr.is_dir,
            size: e.attr.size,
            modified: e.attr.modified,
        })
        .collect();
    let mut opt = BuildOptions::default();
    opt.segment_rows = segment_rows;
    // Half the cases in the packed profile: the same answers from the packed forms.
    opt.packed = segment_rows % 2 == 1;
    opt.block_rows = block_rows;
    opt.attrs = set;
    Base::build_attrs(&inputs, raw, &opt).unwrap()
}

/// The tree as a whole: valid, and of the model's size.
fn check_base(base: &Base, m: &Entries) -> Result<(), TestCaseError> {
    prop_assert_eq!(validate_base(base), Ok(()));
    prop_assert_eq!(base.rows() as usize, m.len());
    let folders = m.values().filter(|a| a.is_dir).count();
    prop_assert_eq!(base.folders() as usize, folders + 1);
    Ok(())
}

/// One query under every configuration, against the model.
fn check(base: &Base, m: &Entries, q: &Q) -> Result<(), TestCaseError> {
    let want = expected(m, q);
    for opt in configs() {
        let got = answer(base, q, &opt);
        prop_assert_eq!(&got, &want, "query {:?} under {:?}", q, opt);
    }
    // The same over compressed names (the names read through decoded pages).
    let packed = base.with_compressed_names();
    for opt in [RowOptions::default(), all_off_but(|_| {})] {
        let got = answer(&packed, q, &opt);
        prop_assert_eq!(
            &got,
            &want,
            "compressed names: query {:?} under {:?}",
            q,
            opt
        );
    }
    // The rows read back with the model's attributes.
    let l = lists(base, q);
    let hits = base
        .query(&row_query(base, q, &l), &RowOptions::default())
        .unwrap();
    for &id in &hits.rows {
        let path = base.path_of(id);
        let e = base.entry(id).expect("a returned row can be read");
        let got = Attr {
            is_dir: e.is_dir,
            size: e.size,
            modified: e.modified,
            extra: e.extra,
            token: 0,
        };
        prop_assert_eq!(e.name, path.last().unwrap().as_slice());
        // The optional attributes the base does not keep read back unknown.
        prop_assert_eq!(Some(&got), m.get(&path), "attributes of {:?}", path);
    }
    check_one_by_one(base, m, q)?;
    check_refused(base, q)
}

/// The query with each optional attribute the base does not keep added, as a filter or as the
/// order: refused under every configuration, whatever else the query asks for. The values
/// come from the query's own draws, so the generated cases stay as they were. The attributes
/// the base keeps are queried through `AttrQ` instead.
fn check_refused(base: &Base, q: &Q) -> Result<(), TestCaseError> {
    use index_core::Attr::{Accessed, Created, Owner};
    let time = q.modified.unwrap_or((0, 0));
    let size = q.size.unwrap_or((0, 0));
    let order = |key| Order {
        key,
        descending: q.order.descending,
    };
    let changes: [(AttrSet, Edit<'_>); 8] = [
        (AttrSet::CREATED, &|rq| rq.created = Some(time)),
        (AttrSet::ACCESSED, &|rq| rq.accessed = Some(time)),
        (AttrSet::OWNER, &|rq| rq.owner = Some(size.0 as u32)),
        (AttrSet::FLAGS, &|rq| {
            rq.flags = Some((size.0 as u8, size.1 as u8))
        }),
        (AttrSet::CREATED, &|rq| {
            rq.order = order(SortKey::Attr(Created))
        }),
        (AttrSet::ACCESSED, &|rq| {
            rq.order = order(SortKey::Attr(Accessed))
        }),
        (AttrSet::OWNER, &|rq| rq.order = order(SortKey::Attr(Owner))),
        (AttrSet::FLAGS, &|rq| rq.order = order(SortKey::Flags)),
    ];
    let l = lists(base, q);
    for (attr, change) in changes {
        if base.attrs().contains(attr) {
            continue;
        }
        let mut rq = row_query(base, q, &l);
        change(&mut rq);
        for opt in configs() {
            prop_assert_eq!(
                base.query(&rq, &opt),
                Err(QueryError::NotIndexed(attr)),
                "{:?} under {:?}",
                rq,
                opt
            );
        }
    }
    Ok(())
}

const EVERYTHING: usize = 1 << 20;

/// Properties between queries, from the crate's own answers under the default options.
/// `extra` supplies the filters that are added to `q` one at a time.
fn check_between(base: &Base, q: &Q, extra: &Q) -> Result<(), TestCaseError> {
    let on = RowOptions::default();
    let whole = Q {
        offset: 0,
        limit: EVERYTHING,
        want_total: true,
        ..q.clone()
    };
    let (total, rows) = answer(base, &whole, &on);
    prop_assert_eq!(total, Some(rows.len() as u64));
    let set: BTreeSet<Path> = rows.iter().cloned().collect();
    prop_assert_eq!(set.len(), rows.len(), "a row was returned twice: {:?}", q);

    // (a) One more filter never adds a row.
    let mut narrower: Vec<Q> = Vec::new();
    let mut add = |absent: bool, present: bool, set: &dyn Fn(&mut Q)| {
        if absent && present {
            let mut n = whole.clone();
            set(&mut n);
            narrower.push(n);
        }
    };
    add(q.text.is_none(), extra.text.is_some(), &|n| {
        n.text = extra.text.clone()
    });
    add(q.ext.is_none(), extra.ext.is_some(), &|n| {
        n.ext = extra.ext.clone()
    });
    add(q.also.is_empty(), !extra.also.is_empty(), &|n| {
        n.also = extra.also.clone()
    });
    add(q.not.is_empty(), !extra.not.is_empty(), &|n| {
        n.not = extra.not.clone()
    });
    add(q.exts.is_none(), extra.exts.is_some(), &|n| {
        n.exts = extra.exts.clone()
    });
    add(q.scope.is_none(), extra.scope.is_some(), &|n| {
        n.scope = extra.scope.clone()
    });
    add(q.kind == Kind::Any, extra.kind != Kind::Any, &|n| {
        n.kind = extra.kind
    });
    add(q.size.is_none(), extra.size.is_some(), &|n| {
        n.size = extra.size
    });
    add(q.modified.is_none(), extra.modified.is_some(), &|n| {
        n.modified = extra.modified
    });
    add(q.created.is_none(), extra.created.is_some(), &|n| {
        n.created = extra.created
    });
    add(q.accessed.is_none(), extra.accessed.is_some(), &|n| {
        n.accessed = extra.accessed
    });
    add(q.owner.is_none(), extra.owner.is_some(), &|n| {
        n.owner = extra.owner
    });
    add(q.flags.is_none(), extra.flags.is_some(), &|n| {
        n.flags = extra.flags
    });
    for n in &narrower {
        let (n_total, n_rows) = answer(base, n, &on);
        prop_assert!(n_total <= total, "{:?} has more rows than {:?}", n, q);
        let stray = n_rows.iter().find(|p| !set.contains(*p));
        prop_assert_eq!(stray, None, "{:?} has a row that {:?} lacks", n, q);
    }

    // (b) The order changes neither the count nor the set.
    for order in orders(base.attrs()) {
        let reordered = Q {
            order,
            ..whole.clone()
        };
        let (o_total, o_rows) = answer(base, &reordered, &on);
        prop_assert_eq!(o_total, total, "count under {:?} of {:?}", order, q);
        let o_set: BTreeSet<Path> = o_rows.into_iter().collect();
        prop_assert_eq!(&o_set, &set, "set under {:?} of {:?}", order, q);
    }

    // (c) A window is a slice of the whole.
    let (w_total, w_rows) = answer(base, q, &on);
    let lo = q.offset.min(rows.len());
    let hi = q.offset.saturating_add(q.limit).min(rows.len());
    prop_assert_eq!(&w_rows[..], &rows[lo..hi], "window of {:?}", q);
    prop_assert_eq!(w_total, q.want_total.then_some(rows.len() as u64));
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Generated trees
// ---------------------------------------------------------------------------------------------

const SIZES: &[u64] = &[
    0,
    1,
    2,
    7,
    999_999,
    1_000_000,
    1_000_001,
    1_000_002,
    u64::MAX - 1,
    u64::MAX,
];
const TIMES: &[i64] = &[
    i64::MIN,
    i64::MIN + 1,
    -1_000_000,
    -5,
    -1,
    0,
    1,
    1_700_000_000,
    1_700_000_001,
    1_700_000_002,
    i64::MAX - 1,
    i64::MAX,
];

fn xorshift(s: &mut u64) -> u64 {
    *s ^= *s << 13;
    *s ^= *s >> 7;
    *s ^= *s << 17;
    *s
}

/// (parent choice, name, is_dir, size, modified)
type RawEnt = (usize, Vec<u8>, bool, u64, i64);

/// Give each entry one of the earlier folders, or the root, as its parent, and drop an entry
/// whose name a sibling already has.
fn resolve(raw: Vec<RawEnt>) -> Vec<Ent> {
    let mut ents: Vec<Ent> = Vec::new();
    let mut folders: Vec<Option<usize>> = vec![None];
    let mut seen: HashSet<(Option<usize>, Vec<u8>)> = HashSet::new();
    for (choice, name, is_dir, size, modified) in raw {
        let parent = folders[choice % folders.len()];
        if !seen.insert((parent, name.clone())) {
            continue;
        }
        if is_dir {
            folders.push(Some(ents.len()));
        }
        let attr = Attr {
            is_dir,
            size,
            modified,
            extra: Attrs::default(),
            token: 0,
        };
        ents.push(Ent { parent, name, attr });
    }
    ents
}

/// The same tree with its entries in another order, so children can come before parents.
fn shuffle(ents: &[Ent], seed: u64) -> Vec<Ent> {
    let mut s = seed | 1;
    let mut old_at: Vec<usize> = (0..ents.len()).collect();
    for i in (1..old_at.len()).rev() {
        old_at.swap(i, (xorshift(&mut s) % (i as u64 + 1)) as usize);
    }
    let mut new_of = vec![0usize; ents.len()];
    for (new, &old) in old_at.iter().enumerate() {
        new_of[old] = new;
    }
    let moved = |&old: &usize| Ent {
        parent: ents[old].parent.map(|p| new_of[p]),
        ..ents[old].clone()
    };
    old_at.iter().map(moved).collect()
}

/// Every folder's path, the root's empty one first.
fn folder_paths(m: &Entries) -> Vec<Path> {
    let folders = m.iter().filter(|(_, a)| a.is_dir).map(|(p, _)| p.clone());
    std::iter::once(Vec::new()).chain(folders).collect()
}

fn tree_strategy() -> impl Strategy<Value = Vec<Ent>> + Clone {
    let name = prop_oneof![vec(select(ALPHABET), 1..6), pieces(1..4)];
    let ent = (
        0usize..64,
        name,
        proptest::bool::weighted(0.4),
        select(SIZES),
        select(TIMES),
    );
    (vec(ent, 0..40), any::<u64>()).prop_map(|(raw, seed)| shuffle(&resolve(raw), seed))
}

/// A range from the clustered values: usually `lo <= hi`, sometimes one value, sometimes
/// inverted.
fn range<T: Ord + Copy + Debug + 'static>(
    values: &'static [T],
) -> impl Strategy<Value = (T, T)> + Clone {
    (
        select(values),
        select(values),
        proptest::bool::weighted(0.2),
    )
        .prop_map(|(a, b, as_drawn)| {
            if as_drawn {
                (a, b)
            } else {
                (a.min(b), a.max(b))
            }
        })
}

/// A query whose scope is still a choice among the tree's folders.
fn query_strategy() -> impl Strategy<Value = (Q, Option<usize>)> + Clone {
    use proptest::option::weighted;
    let filters = (
        weighted(0.4, word(1..4)),
        weighted(0.3, vec(select(EXT_ALPHABET), 1..3)),
        weighted(0.4, 0usize..64),
        select(&[Kind::Any, Kind::Any, Kind::Files, Kind::Folders][..]),
        weighted(0.3, range(SIZES)),
        weighted(0.3, range(TIMES)),
    );
    let window = (
        select(&ORDERS[..]),
        0usize..12,
        prop_oneof![4 => 0usize..12, 1 => Just(EVERYTHING)],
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
            size: f.4,
            modified: f.5,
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

fn with_scope((mut q, choice): (Q, Option<usize>), folders: &[Path]) -> Q {
    q.scope = choice.map(|c| folders[c % folders.len()].clone());
    q
}

const OWNERS: &[u32] = &[0, 1, 1000, 1001, u32::MAX - 1, u32::MAX];

// ---------------------------------------------------------------------------------------------
// The law, stated once: inputs and property. The proptest below, the fuzz target `rows` and the
// replay of saved fuzz inputs all run this same pair (see `testkit`).
// ---------------------------------------------------------------------------------------------

type RawQ = (Q, Option<usize>);
/// The optional attributes: the set kept (its bits), each entry's values by position (an
/// entry past the end has unknown ones), and conditions for each query and for `extra`.
type AttrInput = (u8, Vec<Attrs>, Vec<AttrQ>, AttrQ);
/// An order by label or flags for each query, in place of its own.
type LabelInput = Vec<Option<Order>>;
type Input = (
    Vec<Ent>,
    usize,
    usize,
    Vec<RawQ>,
    RawQ,
    AttrInput,
    LabelInput,
);

fn input() -> impl Strategy<Value = Input> + Clone {
    (
        tree_strategy(),
        1usize..=8,
        1usize..=5,
        vec(query_strategy(), 1..5),
        query_strategy(),
        // Drawn last, so that saved inputs make the same trees and queries as before.
        (
            0u8..32,
            vec(attrs_strategy(TIMES, OWNERS), 0..40),
            vec(attr_query_strategy(range(TIMES), OWNERS), 0..5),
            attr_query_strategy(range(TIMES), OWNERS),
        ),
        vec(label_order_strategy(), 4),
    )
}

fn property(
    (ents, segment_rows, block_rows, queries, extra, attrs, labels): Input,
) -> Result<(), TestCaseError> {
    let (bits, values, attr_queries, attr_extra) = attrs;
    let set = AttrSet::from_bits(bits).unwrap();
    let raw: Vec<Attrs> = (0..ents.len())
        .map(|i| values.get(i).copied().unwrap_or_default())
        .collect();
    let ents: Vec<Ent> = ents
        .into_iter()
        .zip(&raw)
        .map(|(mut e, &a)| {
            e.attr.extra = kept(a, set);
            e
        })
        .collect();
    let m = model(&ents);
    let base = Arc::new(build_attrs(&ents, &raw, set, segment_rows, block_rows));
    check_base(&base, &m)?;
    prop_assert_eq!(base.attrs(), set);
    // The same base saved and opened again with its row side on disk, read through the
    // page cache: every query must answer as in RAM.
    let saved = Saved::new(base.clone());
    let paged = saved.snapshot.base();
    check_base(paged, &m)?;
    let folders = folder_paths(&m);
    let tiny = tiny_of(&base);
    for f in &folders {
        let c: Vec<&[u8]> = f.iter().map(|x| x.as_slice()).collect();
        prop_assert!(tiny.folder_by_path(&c).is_some(), "folder {:?}", f);
    }
    let extra = with_attrs(with_scope(extra, &folders), &attr_extra, set);
    for (i, raw) in queries.into_iter().enumerate() {
        let a = attr_queries.get(i).cloned().unwrap_or_default();
        let q = with_attrs(with_scope(raw, &folders), &a, set);
        let q = in_order(q, labels[i], set);
        for b in [&base, paged] {
            check(b, &m, &q)?;
            check_between(b, &q, &extra)?;
        }
        check_tiny(&tiny, &base, &m, &q)?;
    }
    check_tiny(&tiny, &base, &m, &extra)?;
    prop_assert!(!saved.store.pager().stats().damaged);
    Ok(())
}

/// The tiny file of a base, opened with a page cache of the least size.
fn tiny_of(base: &Arc<Base>) -> Tiny {
    let snap = Snapshot::new(base.clone());
    let bytes = Tiny::write_to_vec(&snap, 7).unwrap();
    Tiny::from_bytes(bytes, &Pager::new(Budget::new(Some(0)))).unwrap()
}

/// The tiny index answers as the base does, under every plan: the same refusals, rows, counts
/// and entries, and a quick count that is the count or above it.
fn check_tiny(tiny: &Tiny, base: &Base, m: &Entries, q: &Q) -> Result<(), TestCaseError> {
    let l = lists(base, q);
    let mut rq = row_query(base, q, &l);
    rq.scope = q.scope.as_ref().map(|s| {
        let c: Vec<&[u8]> = s.iter().map(|x| x.as_slice()).collect();
        tiny.folder_by_path(&c).expect("scope is a folder")
    });
    let mut plain = row_query(base, q, &l);
    let want = base.query(&plain, &RowOptions::default());
    for plan in [
        TinyPlan::Auto,
        TinyPlan::Lists,
        TinyPlan::Scan,
        TinyPlan::Stretch,
    ] {
        let got = tiny.query_planned(&rq, plan);
        match (&want, got) {
            (Err(a), Err(b)) => prop_assert_eq!(a, &b),
            (Ok(_), Err(b)) => prop_assert!(false, "tiny refused {:?} with {:?}", q, b),
            (Err(a), Ok(_)) => prop_assert!(false, "tiny answered {:?}, base refused {:?}", q, a),
            (Ok(_), Ok(hits)) => {
                let expect = expected(m, q);
                let entries = tiny.entries(&hits.rows);
                let paths: Vec<Path> = entries.iter().map(|e| e.path.clone()).collect();
                prop_assert_eq!(
                    (hits.total, &paths),
                    (expect.0, &expect.1),
                    "tiny, plan {:?}, query {:?}",
                    plan,
                    q
                );
                for e in &entries {
                    let got = Attr {
                        is_dir: e.is_dir,
                        size: e.size,
                        modified: e.modified,
                        extra: e.extra,
                        token: 0,
                    };
                    prop_assert_eq!(
                        Some(&got),
                        m.get(&e.path),
                        "tiny attributes of {:?}",
                        e.path
                    );
                }
            }
        }
    }
    if want.is_ok() {
        plain.want_total = true;
        rq.want_total = true;
        let total = base
            .query(&plain, &RowOptions::default())
            .unwrap()
            .total
            .unwrap();
        match tiny.quick_count(&rq).unwrap() {
            TinyCount::Exact(n) => prop_assert_eq!(n, total, "quick count of {:?}", q),
            TinyCount::AtMost(n) => prop_assert!(n >= total, "bound {} < {} for {:?}", n, total, q),
        }
    }
    prop_assert!(!tiny.damaged());
    Ok(())
}

/// A base saved in a folder of its own and opened with its row side on disk.
struct Saved {
    snapshot: Arc<Snapshot>,
    store: Store,
    _dir: testkit::TempDir,
}

impl Saved {
    fn new(base: Arc<Base>) -> Saved {
        let dir = testkit::TempDir::new();
        drop(Store::create(&dir, b"oracle", base, StoreOptions::default()).unwrap());
        let mut opt = StoreOptions::default();
        opt.rows = RowPlace::Disk;
        opt.memory_limit = Some(0);
        let (store, snapshot) = Store::open(&dir, b"oracle", opt).unwrap();
        Saved {
            snapshot,
            store,
            _dir: dir,
        }
    }
}

/// The entry point of the fuzz target `rows`.
pub fn fuzz_one(data: &[u8]) {
    testkit::run_bytes(data, input(), property)
}

proptest! {
    #![proptest_config(testkit::config(300))]

    #[test]
    fn queries_agree_with_the_model(input in input()) {
        property(input)?;
    }
}

/// A tree and queries with folder chains: words drawn, or folder names of the tree's own
/// paths, picked in order (`(folder, mask)`), so that chains often hold.
type ChainInput = (
    Vec<Ent>,
    usize,
    usize,
    Vec<((Q, Option<usize>), Vec<(Vec<Vec<u8>>, Option<(usize, u8)>)>)>,
);

fn chain_input() -> impl Strategy<Value = ChainInput> + Clone {
    use proptest::option::weighted;
    let chain = (
        vec(word(1..3), 1..3),
        weighted(0.6, (0usize..64, any::<u8>())),
    );
    (
        tree_strategy(),
        1usize..=8,
        1usize..=5,
        vec((query_strategy(), vec(chain, 1..3)), 1..5),
    )
}

fn chain_property(
    (ents, segment_rows, block_rows, queries): ChainInput,
) -> Result<(), TestCaseError> {
    let m = model(&ents);
    let base = build(&ents, segment_rows, block_rows);
    let folders = folder_paths(&m);
    for (raw, chains) in queries {
        let mut q = with_scope(raw, &folders);
        // The scope too only half the time, so that chains are tested alone as well.
        if q.offset.is_multiple_of(2) {
            q.scope = None;
        }
        // Whole names next to one another a third of the time: picked as a run of a path.
        q.whole = q.limit.is_multiple_of(3);
        q.chains = chains
            .into_iter()
            .map(|(words, pick)| match pick {
                Some((c, mask)) if !folders.is_empty() && q.whole => {
                    let f = &folders[c % folders.len()];
                    if f.is_empty() {
                        return words;
                    }
                    let start = mask as usize % f.len();
                    let len = 1 + (mask as usize >> 4) % 3;
                    let span = &f[start..(start + len + 1).min(f.len())];
                    // Sometimes the two ends of a longer run, or names cut short: what words
                    // in names match and whole names next to one another do not.
                    let mut run = match span {
                        [a, _, .., b] if mask & 0x40 != 0 => vec![a.clone(), b.clone()],
                        _ => span[..len.min(span.len())].to_vec(),
                    };
                    if mask & 0x80 != 0 {
                        for w in &mut run {
                            w.truncate(w.len().div_ceil(2));
                        }
                    }
                    run
                }
                Some((c, mask)) if !folders.is_empty() => {
                    let f = &folders[c % folders.len()];
                    let picked: Vec<Vec<u8>> = f
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| mask >> (i % 8) & 1 != 0)
                        .map(|(_, n)| n.clone())
                        .collect();
                    if picked.is_empty() {
                        words
                    } else {
                        picked
                    }
                }
                _ => words,
            })
            .filter(|c| c.iter().all(|w| !oracle_fold(w, q.bare).is_empty()))
            .collect();
        // Rows tested by folder and name a quarter of the time. The row test rides on the
        // chains' folder set, so only while a chain is left: words that fold to nothing (a
        // lone combining mark under bare fold) drop every chain.
        if q.limit % 4 == 1 && !q.chains.is_empty() {
            q.paired = Some(folders.clone());
            q.picked = true;
        }
        check(&base, &m, &q)?;
    }
    Ok(())
}

proptest! {
    #![proptest_config(testkit::config(200))]

    #[test]
    fn folder_chains_agree_with_the_model(input in chain_input()) {
        chain_property(input)?;
    }
}

#[test]
fn saved_fuzz_inputs_still_pass() {
    testkit::replay("rows", input(), property);
}

// ---------------------------------------------------------------------------------------------
// A tree made by hand
// ---------------------------------------------------------------------------------------------

fn p(path: &str) -> Path {
    path.split('/').map(|c| c.as_bytes().to_vec()).collect()
}

/// Entries given by path, in any order.
fn ents_from_paths(rows: &[(&str, bool, u64, i64)]) -> Vec<Ent> {
    let paths: Vec<Path> = rows.iter().map(|r| p(r.0)).collect();
    let ent = |(path, r): (&Path, &(&str, bool, u64, i64))| {
        let (name, parent) = path.split_last().unwrap();
        Ent {
            parent: (!parent.is_empty())
                .then(|| paths.iter().position(|q| q[..] == *parent).unwrap()),
            name: name.clone(),
            attr: Attr {
                is_dir: r.1,
                size: r.2,
                modified: r.3,
                extra: Attrs::default(),
                token: 0,
            },
        }
    };
    paths.iter().zip(rows).map(ent).collect()
}

fn hand_made() -> Vec<Ent> {
    ents_from_paths(&[
        ("docs/sub/deep/x.gz", false, u64::MAX, i64::MIN),
        ("docs/Report.TXT", false, 10, 100),
        ("docs/report.txt", false, 20, 50),
        ("docs", true, 0, 0),
        ("docs/notes.", false, 5, 0),
        ("docs/.gitignore", false, 0, -5),
        ("docs/a.tar.gz", false, 1_000_000, i64::MAX),
        ("docs/sub/.a.b", false, 7, 9),
        ("docs/sub", true, 0, 0),
        ("docs/sub/deep", true, 0, 0),
        ("Docs/b.txt", false, 3, 3),
        ("Docs", true, 0, 0),
        ("src/main.rs", false, 2, 2),
        ("src", true, 0, 0),
        ("readme.txt", false, 1, 1),
        ("zeta", false, 0, 0),
    ])
}

fn paths(list: &[&str]) -> Vec<Path> {
    list.iter().map(|s| p(s)).collect()
}

#[test]
fn a_hand_made_tree_answers_as_written() {
    let ents = hand_made();
    let m = model(&ents);
    let base = build(&ents, 4, 3);
    check_base(&base, &m).unwrap();
    let by = |key, descending| Order { key, descending };
    let q = || Q {
        limit: 100,
        want_total: true,
        ..Q::default()
    };
    let cases: Vec<(Q, Option<u64>, Vec<Path>)> = vec![
        (
            q(),
            Some(16),
            paths(&[
                "Docs",
                "docs",
                "readme.txt",
                "src",
                "zeta",
                "Docs/b.txt",
                "docs/.gitignore",
                "docs/a.tar.gz",
                "docs/notes.",
                "docs/Report.TXT",
                "docs/report.txt",
                "docs/sub",
                "docs/sub/.a.b",
                "docs/sub/deep",
                "docs/sub/deep/x.gz",
                "src/main.rs",
            ]),
        ),
        (
            Q {
                ext: Some(b"txt".to_vec()),
                ..q()
            },
            Some(4),
            paths(&[
                "readme.txt",
                "Docs/b.txt",
                "docs/Report.TXT",
                "docs/report.txt",
            ]),
        ),
        (
            Q {
                ext: Some(b"GZ".to_vec()),
                order: by(SortKey::Attr(index_core::Attr::Size), true),
                ..q()
            },
            Some(2),
            paths(&["docs/sub/deep/x.gz", "docs/a.tar.gz"]),
        ),
        (
            Q {
                ext: Some(b"b".to_vec()),
                ..q()
            },
            Some(1),
            paths(&["docs/sub/.a.b"]),
        ),
        (
            Q {
                ext: Some(b"gitignore".to_vec()),
                ..q()
            },
            Some(0),
            vec![],
        ),
        (
            Q {
                text: Some(b"REP".to_vec()),
                scope: Some(p("docs")),
                order: by(SortKey::Name, true),
                ..q()
            },
            Some(2),
            paths(&["docs/report.txt", "docs/Report.TXT"]),
        ),
        (
            Q {
                scope: Some(p("docs/sub")),
                kind: Kind::Folders,
                ..q()
            },
            Some(1),
            paths(&["docs/sub/deep"]),
        ),
        (
            Q {
                kind: Kind::Folders,
                order: by(SortKey::Tree, true),
                offset: 1,
                limit: 2,
                ..q()
            },
            Some(5),
            paths(&["docs/sub", "src"]),
        ),
        (
            Q {
                size: Some((1, 3)),
                order: by(SortKey::Attr(index_core::Attr::Modified), false),
                want_total: false,
                ..q()
            },
            None,
            paths(&["readme.txt", "src/main.rs", "Docs/b.txt"]),
        ),
        (
            // Equal sizes fall back to tree order ascending, also when descending.
            Q {
                scope: Some(vec![]),
                size: Some((0, 0)),
                order: by(SortKey::Attr(index_core::Attr::Size), true),
                ..q()
            },
            Some(7),
            paths(&[
                "Docs",
                "docs",
                "src",
                "zeta",
                "docs/.gitignore",
                "docs/sub",
                "docs/sub/deep",
            ]),
        ),
        (
            Q {
                modified: Some((5, -5)),
                ..q()
            },
            Some(0),
            vec![],
        ),
    ];
    for (q, total, rows) in &cases {
        assert_eq!(
            expected(&m, q),
            (*total, rows.clone()),
            "the model on {q:?}"
        );
        check(&base, &m, q).unwrap();
    }
}

#[test]
fn a_bad_query_is_refused_with_its_own_error() {
    let ents = hand_made();
    let base = build(&ents, 4, 3);
    const LONG: &[u8] = &[b'a'; 65];
    let mut cases: Vec<(RowQuery<'_>, QueryError)> = Vec::new();
    let mut case = |change: &dyn Fn(&mut RowQuery<'_>), error| {
        let mut rq = RowQuery::default();
        rq.limit = 10;
        change(&mut rq);
        cases.push((rq, error));
    };
    case(&|q| q.text = Some(b""), QueryError::EmptyText);
    case(&|q| q.text = Some(LONG), QueryError::TextTooLong);
    case(&|q| q.text = Some(b"a\0b"), QueryError::SeparatorInText);
    case(&|q| q.ext = Some(b""), QueryError::BadExtension);
    case(&|q| q.ext = Some(b"a.b"), QueryError::BadExtension);
    case(&|q| q.ext = Some(b"."), QueryError::BadExtension);
    case(&|q| q.ext = Some(b"a\0"), QueryError::BadExtension);
    case(
        &|q| q.scope = Some(base.folders()),
        QueryError::UnknownScope,
    );
    case(&|q| q.scope = Some(u32::MAX), QueryError::UnknownScope);
    for (rq, error) in &cases {
        for opt in configs() {
            assert_eq!(base.query(rq, &opt), Err(*error), "{rq:?} under {opt:?}");
        }
    }
    // The longest text allowed, and the last folder number, are not errors.
    let mut rq = RowQuery::default();
    rq.text = Some(&LONG[..64]);
    rq.scope = Some(base.folders() - 1);
    for opt in configs() {
        let hits = base.query(&rq, &opt).unwrap();
        assert_eq!((hits.total, hits.rows.len()), (Some(0), 0));
    }
}

// ---------------------------------------------------------------------------------------------
// A larger fixed tree
// ---------------------------------------------------------------------------------------------

#[test]
fn queries_agree_with_the_model_on_a_larger_tree() {
    const LETTERS: &[u8] = b"abAB.1\xC3xyZ_";
    let mut s = 0x9E37_79B9_7F4A_7C15u64;
    let mut raw: Vec<RawEnt> = Vec::new();
    for i in 0..4_000u64 {
        let r = xorshift(&mut s);
        let len = 1 + (r % 6) as usize;
        let name: Vec<u8> = (0..len)
            .map(|_| LETTERS[(xorshift(&mut s) % LETTERS.len() as u64) as usize])
            .collect();
        // One entry in eight sits in the root; the others in any earlier folder.
        let choice = if r >> 8 & 7 == 0 {
            0
        } else {
            (r >> 16) as usize
        };
        let size = match r >> 40 & 3 {
            0 => SIZES[(r >> 44) as usize % SIZES.len()],
            1 => 1_000_000 + (r >> 44) % 64,
            _ => (r >> 44) % 5_000,
        };
        let modified = match r >> 36 & 3 {
            0 => TIMES[(r >> 48) as usize % TIMES.len()],
            1 => 1_700_000_000 + i as i64 / 7,
            _ => (r >> 48) as i64 - 30_000,
        };
        raw.push((choice, name, r >> 4 & 7 < 2, size, modified));
    }
    let ents = shuffle(&resolve(raw), s);
    assert!(ents.len() > 3_000);
    let m = model(&ents);
    let base = build(&ents, 256, 16);
    check_base(&base, &m).unwrap();

    let folders = folder_paths(&m);
    let big = folders
        .iter()
        .max_by_key(|f| {
            m.keys()
                .filter(|p| p.starts_with(f) && !f.is_empty())
                .count()
        })
        .unwrap();
    let filters: Vec<Q> = vec![
        Q::default(),
        Q {
            text: Some(b"a".to_vec()),
            ..Q::default()
        },
        Q {
            text: Some(b"aB.".to_vec()),
            ..Q::default()
        },
        Q {
            ext: Some(b"B".to_vec()),
            kind: Kind::Files,
            ..Q::default()
        },
        Q {
            scope: Some(big.clone()),
            ..Q::default()
        },
        Q {
            text: Some(b"\xC3".to_vec()),
            scope: Some(big.clone()),
            kind: Kind::Folders,
            ..Q::default()
        },
        Q {
            size: Some((1_000_000, 1_000_040)),
            ..Q::default()
        },
        Q {
            scope: Some(folders[folders.len() / 2].clone()),
            modified: Some((-100, 1_700_000_300)),
            ..Q::default()
        },
        Q {
            text: Some(b"y".to_vec()),
            size: Some((7, u64::MAX - 1)),
            modified: Some((i64::MIN + 1, 0)),
            ..Q::default()
        },
        Q {
            ext: Some(b"1".to_vec()),
            scope: Some(vec![]),
            size: Some((0, 0)),
            ..Q::default()
        },
    ];
    let windows = [
        (0, 50, true),
        (10, 25, false),
        (0, 0, true),
        (5, EVERYTHING, true),
        (100_000, 5, false),
        (3, usize::MAX, false),
        (40, 1, true),
    ];
    let mut n = 0;
    for filter in &filters {
        for order in orders(AttrSet::EMPTY) {
            let (offset, limit, want_total) = windows[n % windows.len()];
            n += 1;
            let q = Q {
                order,
                offset,
                limit,
                want_total,
                ..filter.clone()
            };
            check(&base, &m, &q).unwrap();
        }
    }
    check_between(&base, &filters[1], &filters[7]).unwrap();
    check_between(&base, &filters[4], &filters[8]).unwrap();

    // The same tree keeping every optional attribute, with values in clusters so that blocks
    // have narrow ranges and filters cut through them.
    let all = AttrSet::CREATED
        .union(AttrSet::ACCESSED)
        .union(AttrSet::OWNER)
        .union(AttrSet::FLAGS);
    let raw: Vec<Attrs> = (0..ents.len())
        .map(|i| {
            let r = xorshift(&mut s);
            Attrs {
                created: match r & 3 {
                    0 => TIMES[(r >> 8) as usize % TIMES.len()],
                    1 => 1_600_000_000 + i as i64 / 9,
                    _ => (r >> 16) as i64 % 20_000 - 10_000,
                },
                accessed: match r >> 2 & 3 {
                    0 => i64::MIN,
                    _ => 1_700_000_000 - i as i64 / 3,
                },
                owner: if r >> 4 & 7 == 0 {
                    OWNERS[(r >> 24) as usize % OWNERS.len()]
                } else {
                    (i / 400) as u32
                },
                flags: (r >> 32) as u8,
            }
        })
        .collect();
    let ents: Vec<Ent> = ents
        .into_iter()
        .zip(&raw)
        .map(|(mut e, &a)| {
            e.attr.extra = kept(a, all);
            e
        })
        .collect();
    let m = model(&ents);
    let base = build_attrs(&ents, &raw, all, 256, 16);
    check_base(&base, &m).unwrap();
    let filters: Vec<Q> = vec![
        Q {
            created: Some((1_600_000_000, 1_600_000_100)),
            ..Q::default()
        },
        Q {
            created: Some((i64::MIN, -5_000)),
            text: Some(b"a".to_vec()),
            ..Q::default()
        },
        Q {
            accessed: Some((1_699_999_500, 1_700_000_000)),
            kind: Kind::Files,
            ..Q::default()
        },
        Q {
            owner: Some(3),
            ..Q::default()
        },
        Q {
            owner: Some(u32::MAX),
            scope: Some(big.clone()),
            ..Q::default()
        },
        Q {
            flags: Some((Attrs::HIDDEN, Attrs::HIDDEN)),
            ..Q::default()
        },
        Q {
            flags: Some((Attrs::READONLY | Attrs::SYSTEM, Attrs::SYSTEM)),
            owner: Some(1),
            scope: Some(vec![]),
            ..Q::default()
        },
    ];
    for filter in &filters {
        for order in orders(all) {
            let (offset, limit, want_total) = windows[n % windows.len()];
            n += 1;
            let q = Q {
                order,
                offset,
                limit,
                want_total,
                ..filter.clone()
            };
            check(&base, &m, &q).unwrap();
        }
    }
    check_between(&base, &filters[3], &filters[5]).unwrap();
    check_between(&base, &filters[0], &filters[2]).unwrap();
}

/// Read-ahead reads no page that reading on demand would not, beyond the batches a first
/// screen reads past its last row, and evicts nothing it read ahead before reading it, with
/// the page cache at its least (256 pages: the 1 MB cache of a tight limit, where on a SATA
/// disk read-ahead read 2-4x the pages and was 3-9x slower). Name order and a sparse size
/// filter, with the total: a walk keeping the best rows by name (or by label, which takes the
/// name too) and the lists of every name, each more pages than the cache holds; a walk that
/// only counts, which reads no name IDs at all; and the type tabs' totals, one walk reading the
/// name of every row the filter keeps. 300k files on disk at the least cache, 600 folders of
/// 500 names (`f<j>.txt` in each), with sizes spread so that `size:>99000` keeps one file in a
/// hundred.
fn sparse_sizes() -> Saved {
    sparse_sizes_in(600)
}

fn sparse_sizes_in(folders: usize) -> Saved {
    #[allow(non_snake_case)]
    let FOLDERS: usize = folders;
    const NAMES: usize = 500;
    let mut ents = Vec::with_capacity(FOLDERS * (NAMES + 1));
    for d in 0..FOLDERS {
        let folder = ents.len();
        ents.push(Ent {
            parent: None,
            name: format!("d{d}").into_bytes(),
            attr: Attr {
                is_dir: true,
                size: 0,
                modified: 0,
                extra: Attrs::default(),
                token: 0,
            },
        });
        for j in 0..NAMES {
            let i = (d * NAMES + j) as u64;
            ents.push(Ent {
                parent: Some(folder),
                name: format!("f{j}.txt").into_bytes(),
                attr: Attr {
                    is_dir: false,
                    size: i * 7919 % 100_000,
                    modified: 0,
                    extra: Attrs::default(),
                    token: 0,
                },
            });
        }
    }
    Saved::new(Arc::new(build(&ents, 1 << 22, 256)))
}

/// Pages read ahead and evicted unread that `read_ahead_reads_no_more_pages_than_reading_on_demand`
/// lets pass: the workers' timing, not the policy.
const MAY_WASTE: u64 = 2;

#[test]
fn read_ahead_reads_no_more_pages_than_reading_on_demand() {
    let saved = sparse_sizes();
    let pager = saved.store.pager();
    let mut rq = RowQuery::default();
    rq.size = Some((99_000, u64::MAX));
    rq.want_total = true;
    for (key, expand, limit) in [
        (SortKey::Name, Expand::Rows, 30),
        (SortKey::Name, Expand::Lists, 30),
        (SortKey::Label(&LABELS), Expand::Rows, 30),
        (SortKey::Name, Expand::Rows, 0),
    ] {
        rq.order = Order {
            key,
            descending: false,
        };
        rq.limit = limit;
        let mut opt = RowOptions::default();
        opt.expand = expand;
        let read = |ahead: bool| {
            pager.set_read_ahead(ahead);
            pager.clear();
            let before = pager.stats();
            let hits = saved.snapshot.base().query(&rq, &opt).unwrap();
            let after = pager.stats();
            (
                hits,
                after.misses - before.misses,
                after.prefetched - before.prefetched,
                after.wasted - before.wasted,
            )
        };
        let (want, on_demand, _, _) = read(false);
        let (got, pages, prefetched, wasted) = read(true);
        assert_eq!(got, want, "{expand:?} {limit}");
        assert_eq!(
            prefetched > 0,
            limit > 0,
            "{expand:?} {limit}: what is read ahead"
        );
        // The I/O workers insert while the reader evicts, so on a loaded machine a page now
        // and then goes before its read (1 in 40-60 runs); the read-ahead bug this test was
        // written for wasted hundreds.
        assert!(
            wasted <= MAY_WASTE,
            "{expand:?} {limit}: {wasted} pages read ahead were evicted unread"
        );
        // Two batches of an eighth of the cache past the window, at most.
        assert!(
            pages <= on_demand + 64,
            "{expand:?} {limit}: {pages} pages read with read-ahead, {on_demand} without"
        );
    }
    let txt: &[&[u8]] = &[b"txt"];
    let sets = [ExtSet {
        exts: txt,
        outside: false,
    }];
    rq.limit = 0;
    let tabs = |ahead: bool| {
        pager.set_read_ahead(ahead);
        pager.clear();
        let before = pager.stats();
        let totals = saved
            .snapshot
            .query_tabs(&rq, &sets, &RowOptions::default())
            .unwrap()
            .expect("answered in one walk");
        let after = pager.stats();
        (
            totals,
            after.misses - before.misses,
            after.prefetched - before.prefetched,
            after.wasted - before.wasted,
        )
    };
    let (want, on_demand, _, _) = tabs(false);
    let (got, pages, prefetched, wasted) = tabs(true);
    assert_eq!(got, want);
    assert_eq!(want.files, [want.all]);
    assert!(prefetched > 0 && on_demand > 0);
    assert!(wasted <= MAY_WASTE, "tab totals: {wasted} pages wasted");
    // A page two batches share is read once, and may be evicted between its two reads.
    assert!(
        pages <= on_demand + 8,
        "tab totals: {pages} pages read with read-ahead, {on_demand} without"
    );
    pager.set_read_ahead(true);
}

/// The time a modeled device takes for `query`, run cold with read-ahead on or off, and the
/// pages read.
fn modeled(saved: &Saved, model: &str, ahead: bool, query: &dyn Fn()) -> (f64, u64) {
    let pager = saved.store.pager();
    pager.set_read_ahead(ahead);
    pager.clear();
    pager.set_device(Some(index_core::DeviceSpec::parse(model).unwrap()));
    let before = pager.stats();
    query();
    let after = pager.stats();
    pager.set_device(None);
    pager.set_read_ahead(true);
    (after.device_ns as f64 / 1e6, after.misses - before.misses)
}

#[test]
fn read_ahead_is_not_slower_than_reading_on_demand_on_a_modeled_device() {
    // 1.2M files at the least cache (256 pages): a scan of the sparse size filter reads
    // about 1,200 pages, over four caches' worth, as the 20M index did at a 1 MB cache on
    // the Windows run where read-ahead was 3-9x slower. The scan needs that size, so it is
    // not scaled down in the fast tier; it builds and runs in about a second.
    // Before the fix (CLOCK keeping a scan's read pages over its read-ahead, half the cache
    // per read-ahead) read-ahead read 1.8x the pages here; on the SATA model the walk took
    // 1.65-1.75x the time of reading on demand (the lists 1.17x, the tab totals 1.12x), the
    // tab totals 1.8x on the hard drive model, and the first screen of `9.txt` by size got
    // slower (51 ms against 41-45). Since, the scans take 0.3-0.36x on the SATA model and the
    // first screens 0.2-0.3x.
    let saved = sparse_sizes_in(2400);
    let mut rq = RowQuery::default();
    rq.size = Some((99_000, u64::MAX));
    rq.order = Order {
        key: SortKey::Name,
        descending: false,
    };
    rq.limit = 30;
    let txt: &[&[u8]] = &[b"txt"];
    let sets = [ExtSet {
        exts: txt,
        outside: false,
    }];
    let snapshot = &saved.snapshot;
    let walk = |expand: Expand| {
        let mut opt = RowOptions::default();
        opt.expand = expand;
        move || {
            snapshot.base().query(&rq, &opt).unwrap();
        }
    };
    let tabs = || {
        let mut rq = rq;
        rq.limit = 0;
        rq.want_total = true;
        saved
            .snapshot
            .query_tabs(&rq, &sets, &RowOptions::default())
            .unwrap();
    };
    let (rows, lists) = (walk(Expand::Rows), walk(Expand::Lists));
    let scans: [(&str, &dyn Fn()); 3] = [("walk", &rows), ("lists", &lists), ("tabs", &tabs)];
    // On the hard drive model only the tab totals are compared: reading on demand there is
    // one thread's stream, while the walks read on demand from more than one thread, which
    // the model makes seek between them (5-6 s, from run to run), and the lists' read-ahead,
    // in runs with gaps between them, seeks where reading on demand does not (204 ms against
    // 155): the app keeps the index in RAM on a hard drive.
    for (what, scan) in scans {
        for model in ["sata-ssd,virtual", "hdd,virtual"] {
            if model.starts_with("hdd") && what != "tabs" {
                continue;
            }
            let (off, off_pages) = modeled(&saved, model, false, scan);
            let (on, on_pages) = modeled(&saved, model, true, scan);
            assert!(
                on <= off * 1.2,
                "{model} {what}: read-ahead {on:.1} ms ({on_pages} pages), on demand {off:.1} ms \
                 ({off_pages} pages)"
            );
        }
    }
    // First screens of text queries: read-ahead of the names' lists overlaps their reads.
    for (text, key, expand) in [
        (
            &b"9.txt"[..],
            SortKey::Attr(index_core::Attr::Size),
            Expand::Rows,
        ),
        (b"f1", SortKey::Tree, Expand::Lists),
    ] {
        let mut rq = RowQuery::default();
        rq.text = Some(text);
        rq.order = Order {
            key,
            descending: key != SortKey::Tree,
        };
        rq.limit = 30;
        let mut opt = RowOptions::default();
        opt.expand = expand;
        let first = || {
            saved.snapshot.base().query(&rq, &opt).unwrap();
        };
        let (off, _) = modeled(&saved, "sata-ssd,virtual", false, &first);
        let (on, _) = modeled(&saved, "sata-ssd,virtual", true, &first);
        // Reading on demand, the query's threads reach the model in the order they run, so
        // its time moves from run to run with the same pages read: 35-49 ms for `9.txt` on a
        // 4-core Linux machine, 18.59-20.45 ms on an 8-core Windows PC, whose threads overlap
        // their reads best (read-ahead: 9.43 ms on both, every run). 1.8x keeps a margin
        // below that best case of 1.97x.
        assert!(
            on * 1.8 <= off,
            "first screen of {:?}: read-ahead {on:.2} ms, on demand {off:.2} ms",
            String::from_utf8_lossy(text)
        );
    }
}
