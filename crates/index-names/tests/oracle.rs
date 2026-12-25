//! The thin oracle: a plain model of the state and one naive definition of a match.
//! Every switch combination of the real index must agree with it.

use index_names::check_names::validate;
use index_names::error::QueryError;
use index_names::fold::Fold;
use index_names::search::{KernelChoice, NameIndex, Options};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::select;
use std::cmp::Ordering;
use testkit::fold::{contains, fold as oracle_fold, text, PIECES};

/// A small alphabet so that queries hit often: both cases, punctuation, a digit, a space, two
/// non-ASCII bytes, and the four bytes that sit just outside the two letter ranges (`@` and `[`
/// around `A`-`Z`, `` ` `` and `{` around `a`-`z`), which a wrong case fold would confuse with
/// letters.
const ALPHABET: &[u8] = b"abAB.-_1 \xC3\xA9@[`{zZ";

/// The oracle's own case fold. Deliberately not imported from the crate under test, and
/// deliberately spelled out instead of calling a library helper.
#[allow(clippy::manual_is_ascii_check)]
fn fold(b: u8) -> u8 {
    if (b'A'..=b'Z').contains(&b) {
        b + 32
    } else {
        b
    }
}

/// The oracle's own dictionary order: folded bytes, then exact bytes.
fn dictionary_order(a: &[u8], b: &[u8]) -> Ordering {
    let fa: Vec<u8> = a.iter().map(|&x| fold(x)).collect();
    let fb: Vec<u8> = b.iter().map(|&x| fold(x)).collect();
    fa.cmp(&fb).then_with(|| a.cmp(b))
}

/// The model: distinct names in dictionary order with their summed weights.
fn model(names: &[(Vec<u8>, u32)]) -> Vec<(Vec<u8>, u64)> {
    let mut sorted: Vec<(Vec<u8>, u64)> =
        names.iter().map(|(n, w)| (n.clone(), *w as u64)).collect();
    sorted.sort_by(|a, b| dictionary_order(&a.0, &b.0));
    let mut out: Vec<(Vec<u8>, u64)> = Vec::new();
    for (name, w) in sorted {
        match out.last_mut() {
            Some(last) if last.0 == name => last.1 += w,
            _ => out.push((name, w)),
        }
    }
    out
}

/// Every name a search must find, computed from the model alone: (names, entries, IDs).
/// The definition of a match is `testkit::fold::contains`: the name folded contains the query
/// folded, accents removed too when `bare`.
fn expected(model: &[(Vec<u8>, u64)], query: &[u8], bare: bool) -> (u64, u64, Vec<u32>) {
    let ids: Vec<u32> = (0..model.len() as u32)
        .filter(|&i| contains(&model[i as usize].0, query, bare))
        .collect();
    let entries = ids.iter().map(|&i| model[i as usize].1).sum();
    (ids.len() as u64, entries, ids)
}

/// Every optimization on, with one change. `Options` cannot be written as a literal outside its
/// crate, so that new switches can be added.
fn all_on_but(change: impl FnOnce(&mut Options)) -> Options {
    let mut opt = Options::default();
    change(&mut opt);
    opt
}

fn configs() -> Vec<Options> {
    vec![
        Options::default(),
        Options::all_off(),
        all_on_but(|o| o.prefilter = false),
        all_on_but(|o| o.count_table = false),
        all_on_but(|o| o.early_exit = false),
        all_on_but(|o| o.kernel = KernelChoice::Scalar),
        all_on_but(|o| o.kernel = KernelChoice::Naive),
    ]
}

/// A whole result read page by page, each page resuming after the last name of the one before.
/// A page that does not move forward ends the reading, so that a faulty resume shows up as a
/// wrong result and not as a test that never finishes.
fn read_in_pages(ix: &NameIndex, query: &[u8], fold: Fold, page: usize, opt: &Options) -> Vec<u32> {
    let mut all: Vec<u32> = Vec::new();
    let mut from = 0u32;
    loop {
        let ids = ix.search_from_with(query, fold, from, page, opt).unwrap();
        let moved_forward =
            ids.first().is_some_and(|&first| first >= from) && ids.windows(2).all(|w| w[0] < w[1]);
        all.extend(&ids);
        if !moved_forward {
            return all;
        }
        from = ids[ids.len() - 1] + 1;
    }
}

fn check(
    names: &[(Vec<u8>, u32)],
    queries: &[Vec<u8>],
    ks: &[usize],
    froms: &[u32],
    page: usize,
    // Over the arena (false) or over compressed pages (the compressed name rung).
    places: &[bool],
) -> Result<(), TestCaseError> {
    let mut ix = NameIndex::build(names.to_vec()).unwrap();
    prop_assert_eq!(validate(&ix), Ok(()));
    let m = model(names);
    prop_assert_eq!(ix.dictionary().names(), m.len());
    for (id, (name, weight)) in m.iter().enumerate() {
        prop_assert_eq!(ix.dictionary().name(id as u32), name.as_slice());
        prop_assert_eq!(ix.dictionary().weight(id as u32) as u64, *weight);
    }
    let folds = [(Fold::Case, false), (Fold::Bare, true)];
    let wants: Vec<_> = queries
        .iter()
        .flat_map(|q| folds.map(|(fold, bare)| (q, fold, bare, expected(&m, q, bare))))
        .collect();
    for &packed in places {
        ix.compress_names(packed);
        for (q, fold, bare, want) in &wants {
            check_query(&ix, want, q, *fold, *bare, ks, froms, page)?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn check_query(
    ix: &NameIndex,
    (names, entries, all): &(u64, u64, Vec<u32>),
    q: &[u8],
    fold: Fold,
    bare: bool,
    ks: &[usize],
    froms: &[u32],
    page: usize,
) -> Result<(), TestCaseError> {
    if std::str::from_utf8(q).is_ok() && oracle_fold(q, bare).is_empty() {
        // Nothing is left of the query once folded (combining accents alone, ignored).
        for opt in configs() {
            prop_assert_eq!(ix.search_with(q, fold, 1, &opt), Err(QueryError::EmptyText));
        }
        return Ok(());
    }
    for &k in ks {
        let want = (*names, *entries, &all[..k.min(all.len())]);
        for opt in configs() {
            let got = ix.search_with(q, fold, k, &opt).unwrap();
            prop_assert_eq!(
                (got.names, got.entries, got.first.as_slice()),
                want,
                "query {:?} {:?} k {} {:?}",
                String::from_utf8_lossy(q),
                fold,
                k,
                opt
            );
        }
    }
    // Resuming: the first k matching names at or after `from` are the model's matching
    // names from there on, and pages read one after another make up the whole result.
    for opt in configs() {
        for &from in froms {
            for &k in ks {
                let want: Vec<u32> = all
                    .iter()
                    .copied()
                    .filter(|&id| id >= from)
                    .take(k)
                    .collect();
                prop_assert_eq!(
                    ix.search_from_with(q, fold, from, k, &opt).unwrap(),
                    want,
                    "query {:?} from {} k {} {:?}",
                    String::from_utf8_lossy(q),
                    from,
                    k,
                    opt
                );
            }
        }
        prop_assert_eq!(
            &read_in_pages(ix, q, fold, page, &opt),
            all,
            "query {:?} in pages of {} {:?}",
            String::from_utf8_lossy(q),
            page,
            opt
        );
    }
    Ok(())
}

fn name_strategy() -> impl Strategy<Value = Vec<u8>> + Clone {
    prop_oneof![
        5 => vec(select(ALPHABET), 1..24),
        4 => pieces(1..16),
        1 => vec(select(ALPHABET), 60..200),
    ]
}

/// Text made of `testkit::fold::PIECES`: cased, accented and uncased characters.
fn pieces(len: std::ops::Range<usize>) -> impl Strategy<Value = Vec<u8>> + Clone {
    vec(0..PIECES.len(), len).prop_map(|v| text(&v))
}

// ---------------------------------------------------------------------------------------------
// The law, stated once: inputs and property. The proptest below, the fuzz target `names` and the
// replay of saved fuzz inputs all run this same pair (see `testkit`).
// ---------------------------------------------------------------------------------------------

type Input = (Vec<(Vec<u8>, u32)>, Vec<Vec<u8>>, usize, u32, usize);

fn input() -> impl Strategy<Value = Input> + Clone {
    (
        vec((name_strategy(), 1u32..4), 0..300),
        vec(prop_oneof![vec(select(ALPHABET), 1..6), pieces(1..4)], 1..6),
        0usize..8,
        0u32..320,
        8usize..60,
    )
}

fn property((names, queries, k, from, page): Input) -> Result<(), TestCaseError> {
    check(&names, &queries, &[k], &[from], page, &[false, true])
}

/// The entry point of the fuzz target `names`.
pub fn fuzz_one(data: &[u8]) {
    testkit::run_bytes(data, input(), property)
}

proptest! {
    #![proptest_config(testkit::config(200))]

    #[test]
    fn search_agrees_with_the_model(input in input()) {
        property(input)?;
    }
}

#[test]
fn saved_fuzz_inputs_still_pass() {
    testkit::replay("names", input(), property);
}

/// A fixed corpus large enough to span many signature windows, with names whose terminators
/// and matches land on every block offset.
fn search_across_many_windows(packed: bool) {
    let mut names: Vec<(Vec<u8>, u32)> = Vec::new();
    let mut s = 0x9E37_79B9_7F4A_7C15u64;
    for _ in 0..20_000 {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        let len = 1 + (s % 37) as usize;
        let mut name = Vec::with_capacity(len);
        let mut t = s;
        for _ in 0..len {
            t = t
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            name.push(ALPHABET[(t >> 59) as usize % ALPHABET.len()]);
        }
        names.push((name, 1 + (s >> 40) as u32 % 3));
    }
    // Names longer than one, two and three signature windows, so a name can be pending across
    // skipped windows and can hold matches in more than one window.
    let mut long_names: Vec<Vec<u8>> = Vec::new();
    for len in [5_000usize, 9_000, 13_000] {
        let mut name = Vec::with_capacity(len);
        let mut t = s ^ len as u64;
        for _ in 0..len {
            t = t
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            name.push(ALPHABET[(t >> 59) as usize % ALPHABET.len()]);
        }
        long_names.push(name.clone());
        names.push((name, 2));
    }
    // One name that holds a token at both ends with nothing like it in between, so the windows
    // in its middle are skipped by the pre-filter while the name is still pending.
    let token = b"B-1_a@[".to_vec();
    let mut bracketed = token.clone();
    bracketed.extend_from_slice(&[b'z'; 9_000]);
    bracketed.extend_from_slice(&token);
    names.push((bracketed, 3));
    // Queries of 12, 20 and 64 bytes cut from the long names, so they are sure to match.
    let mut queries: Vec<Vec<u8>> = vec![
        long_names[0][100..112].to_vec(),
        long_names[1][4_090..4_110].to_vec(),
        long_names[2][8_150..8_214].to_vec(),
        long_names[2][12_000..12_003].to_vec(),
        token,
    ];
    let short: Vec<Vec<u8>> = [
        &b"a"[..],
        b"ab",
        b"aB.",
        b"1 -_",
        b"b.a-b",
        b"\xC3\xA9",
        b"_1_1_",
        b"AAAAAAAA",
        b"abababab.",
        b"-",
    ]
    .iter()
    .map(|q| q.to_vec())
    .collect();
    queries.extend(short);
    check(
        &names,
        &queries,
        &[0, 1, 50],
        &[0, 1, 4_999, 10_007, 19_990, 25_000],
        997,
        &[packed],
    )
    .unwrap();
}

#[test]
fn search_agrees_with_the_model_across_many_windows() {
    search_across_many_windows(false);
}

#[test]
fn search_agrees_with_the_model_across_many_windows_of_compressed_names() {
    search_across_many_windows(true);
}
