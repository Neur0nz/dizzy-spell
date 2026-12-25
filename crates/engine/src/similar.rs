//! Similar results, which the window calls close matches: the entries that match the query
//! loosely where the exact query does not match them. They are a section of their own below
//! the exact list, which they never change and never repeat.
//!
//! Loosely means each word in its place a little forgiven (`index_core::fuzzy::Pattern::close`):
//! a name word is in the name as a substring, as its letters in order (`rprt` in
//! `report.txt`, words of three letters or more), or within a few typos (one from five
//! letters, two from nine: `confgi` finds `config.toml`). Folder words are taken the same way
//! against folder names (`Snapshot::close_folder_sets`), still in order down the path with
//! any folders between, so `/Foldrname1/halfnam/ my thing.txt` finds
//! `.../FolderName1/x/HalfNamed/my thing.txt`. `in:` names stay exact. Every other
//! condition of the query (extension, type, size, dates, `file:` or `folder:`, excluded words)
//! applies to them as it does to the exact rows.
//!
//! An entry is in the section when it matches loosely and not exactly: its name fails some
//! exact word, or its name is exact and only the loose folder words find its folder.
//!
//! Ranked by tier first: 0 for a match without typos, plus the edits of name words that
//! needed typos, plus 1 when the folder words needed typos. Within a tier, by how well the
//! name words match plus what use adds (`usage::similar_bonus`: at most four matched
//! characters' worth), best first; then the entry used more over the long term, then by name
//! and path. Computed apart from the exact rows, so these never wait on it.
//!
//! `SimilarTest` answers for one entry what this section would: the top hits use it for the
//! items picked or pinned for the text typed whose names are only similar.

use crate::usage::rank::path_bytes;
use crate::usage::similar_bonus;
use crate::{row, Engine, Handle, Pinned, Row, Tab};
use index_core::fuzzy::{Pattern, Scratch};
use index_core::{FolderSet, Hit, Order, RowOptions, RowTest, Snapshot, SortKey};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// How many similar rows the window asks for.
pub const SIMILAR_ROWS: usize = 200;

/// Rounds of the row query at most: each takes the next names by tier and score, twice as
/// many entries' worth as the round before, and the last takes every name left, so the rows
/// are the best whatever the earlier rounds found.
const ROUNDS: usize = 8;

/// One similar result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SimilarRow {
    pub row: Row,
    /// How well the words match its name; higher is better.
    pub score: i32,
    /// What its use adds to `score` for its place (`usage::similar_bonus`), 0 to 64.
    pub usage: i32,
    /// 0 for a match without typos; each edit of a name word adds 1, and folder words that
    /// needed typos add 1. Lower comes first, whatever the score.
    pub tier: u32,
}

/// The folder sets of a query's close matches, for a query with folder words: the folders
/// the exact query takes, those the loose folder words find without typos (which hold the
/// exact ones), those they find with typos too, and the differences the rows need.
pub(crate) struct CloseSets {
    exact: FolderSet,
    near: FolderSet,
    typo: FolderSet,
    /// `typo` less `near`: tier 1 for the folder words.
    typo_only: FolderSet,
    /// `near` less `exact`: where an exact name is still a close match.
    near_new: FolderSet,
}

impl CloseSets {
    pub(crate) fn new(exact: &FolderSet, near: FolderSet, typo: FolderSet) -> CloseSets {
        CloseSets {
            exact: exact.clone(),
            typo_only: typo.minus(&near),
            near_new: near.minus(exact),
            near,
            typo,
        }
    }
}

/// Which folders a row query of the section is limited to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Folders {
    /// The query's own (no folder words, or `in:` alone).
    Own,
    Near,
    /// `near` less the exact folders: for names the exact words match.
    NearNew,
    TypoOnly,
}

impl Folders {
    fn set(self, sets: Option<&CloseSets>) -> Option<&FolderSet> {
        match (self, sets) {
            (Folders::Own, _) | (_, None) => None,
            (Folders::Near, Some(cs)) => Some(&cs.near),
            (Folders::NearNew, Some(cs)) => Some(&cs.near_new),
            (Folders::TypoOnly, Some(cs)) => Some(&cs.typo_only),
        }
    }
}

/// A query prepared to test entries one at a time as the similar section takes them: every
/// condition of the query as `RowTest` tests it, but the name and folder words, which match
/// as the section says. Whether `Engine::similar` would give an entry, with no limit.
pub(crate) struct SimilarTest<'a> {
    snap: &'a Snapshot,
    test: RowTest<'a>,
    pat: Pattern,
    sets: Option<&'a CloseSets>,
}

impl Handle {
    /// The handle's query prepared as `SimilarTest`; `None` where `Engine::similar` gives
    /// nothing whatever the index holds (no word long enough and no folder words, a refused
    /// query, the tiny profile).
    pub(crate) fn similar_test(&self) -> Option<SimilarTest<'_>> {
        let Some(Pinned::Snap(snap)) = self.snap.as_ref() else {
            return None;
        };
        let words: Vec<&[u8]> = self.q.terms.iter().map(Vec::as_slice).collect();
        let pat = Pattern::new(&words, self.fold);
        let sets = self.close_sets();
        if !pat.any() && sets.is_none() {
            return None;
        }
        let within = sets.map(|cs| &cs.typo);
        let test = self
            .full_query_within(Tab::Own, None, within, |_, rq| {
                // The name words are what the pattern tests; the folders, the loose sets.
                rq.text = None;
                rq.also = &[];
                snap.row_test(rq)
            })?
            .ok()?;
        Some(SimilarTest {
            snap,
            test,
            pat,
            sets,
        })
    }
}

impl<'a> SimilarTest<'a> {
    /// The tier and match score of the entry `hit` names when the similar section would hold
    /// it.
    pub fn score(&self, hit: Hit, s: &mut Scratch) -> Option<(u32, i32)> {
        if !self.test.holds(hit) {
            return None;
        }
        let e = self.snap.entry(hit)?;
        let c = self.pat.close(&e.name, s, &|_| true)?;
        match self.sets {
            None => (!c.exact).then_some((c.typos, c.score)),
            Some(cs) => {
                if c.exact && cs.exact.contains(e.parent) {
                    return None;
                }
                let folders = !cs.near.contains(e.parent) as u32;
                // Short words alone score 0, as `exact_beneath` ranks them.
                let score = if self.pat.any() { c.score } else { 0 };
                Some((c.typos + folders, score))
            }
        }
    }

    /// Whether a name can be similar at all: a cheap test before finding its entry.
    pub fn name_may_hold(&self, name: &[u8], s: &mut Scratch) -> bool {
        self.pat
            .close(name, s, &|_| true)
            .is_some_and(|c| self.sets.is_some() || !c.exact)
    }

    pub fn snapshot(&self) -> &'a Snapshot {
        self.snap
    }
}

impl Engine {
    /// At most `limit` similar rows of the handle's query, best first. Empty when no word of
    /// the query has `index_core::fuzzy::MIN_CHARS` characters and it has no folder words,
    /// for a refused query, and with the tiny profile, which reads names from disk a page at
    /// a time: scanning every name there would take seconds, so the section is left to the
    /// full index. Call it off the interface thread; `Handle::cancel` stops it early.
    pub fn similar(&self, h: &Handle, limit: usize) -> Vec<SimilarRow> {
        // A `content:` search shows only what its scan read, in the list's order.
        if h.content.is_some() {
            return Vec::new();
        }
        let mut found = similar_rows(h, limit);
        if found.is_empty() {
            return found;
        }
        let test = h.similar_test();
        let now = crate::now() as f64;
        let mut long: HashMap<PathBuf, f64> = HashMap::new();
        {
            let mut guard = self.usage();
            let u = &mut *guard;
            let (m, resolver) = (&u.history.model, &mut u.resolver);
            for r in &mut found {
                if let Some(it) = m.get(&path_bytes(&r.row.path)) {
                    r.usage = similar_bonus(m, it, now);
                    long.insert(r.row.path.clone(), m.long(it, now));
                }
            }
            // The rows the cut left out score no more than the last kept one; of them only
            // used ones can still pass it, so those are looked for one by one.
            if let Some(test) = &test {
                let have: HashSet<PathBuf> = found.iter().map(|r| r.row.path.clone()).collect();
                let mut s = Scratch::default();
                for (id, it) in m.items.iter().enumerate() {
                    if !it.used() || !test.name_may_hold(it.name(), &mut s) {
                        continue;
                    }
                    let usage = similar_bonus(m, it, now);
                    if usage == 0 {
                        continue;
                    }
                    let snap = test.snapshot();
                    let Some(hit) = resolver.hit(snap, id as u32, it) else {
                        continue;
                    };
                    let Some((tier, score)) = test.score(hit, &mut s) else {
                        continue;
                    };
                    let Some(r) = row(snap, hit) else { continue };
                    if have.contains(&r.path) {
                        continue;
                    }
                    long.insert(r.path.clone(), m.long(it, now));
                    found.push(SimilarRow {
                        row: r,
                        score,
                        usage,
                        tier,
                    });
                }
            }
        }
        if h.cancelled() {
            return Vec::new();
        }
        let used = |r: &SimilarRow| long.get(&r.row.path).copied().unwrap_or(0.0);
        found.sort_by(|a, b| {
            a.tier
                .cmp(&b.tier)
                .then((b.score + b.usage).cmp(&(a.score + a.usage)))
                .then(used(b).total_cmp(&used(a)))
                .then_with(|| a.row.name.cmp(&b.row.name))
                .then_with(|| a.row.path.cmp(&b.row.path))
        });
        found.truncate(limit);
        found
    }
}

/// A name the section may take rows of: its tier and score with the folders it is limited to.
struct Cand {
    id: u32,
    score: i32,
    weight: u64,
    tier: u32,
    folders: Folders,
}

/// The similar rows of `h`, ranked by tier and score alone, at most `limit`.
fn similar_rows(h: &Handle, limit: usize) -> Vec<SimilarRow> {
    if limit == 0 || h.cancelled() {
        return Vec::new();
    }
    let Some(Pinned::Snap(snap)) = h.snap.as_ref() else {
        return Vec::new();
    };
    if h.refused.is_some() {
        return Vec::new();
    }
    let words: Vec<&[u8]> = h.q.terms.iter().map(Vec::as_slice).collect();
    let pat = Pattern::new(&words, h.fold);
    let sets = h.close_sets();
    let out = match sets {
        None if !pat.any() => return Vec::new(),
        Some(cs) if !pat.any() => exact_beneath(h, snap, cs, limit),
        _ => rounds(h, snap, &pat, sets, limit),
    };
    if h.cancelled() {
        return Vec::new();
    }
    out
}

/// The similar rows of a query with a name word long enough to match loosely: the close
/// names (`Snapshot::similar_names`) as candidates in tier and score order, their rows
/// taken in rounds until `limit` of them are in hand.
fn rounds(
    h: &Handle,
    snap: &Snapshot,
    pat: &Pattern,
    sets: Option<&CloseSets>,
    limit: usize,
) -> Vec<SimilarRow> {
    // Exact names are close matches only beneath folders that the loose folder words alone
    // find.
    let want_exact = sets.is_some_and(|cs| !cs.near_new.is_empty() || !cs.typo_only.is_empty());
    let names = snap.similar_names(pat, Some(&h.watch), want_exact);
    if h.cancelled() {
        return Vec::new();
    }
    // Each name in tier order: with folder words, once beneath the folders found without
    // typos, once beneath those found only with them. A name goes nowhere it cannot have
    // rows, so no round is spent on an empty set of folders.
    let mut cands: Vec<Cand> = Vec::with_capacity(names.len() * (1 + sets.is_some() as usize));
    for n in &names {
        let mut add = |tier, folders: Folders| {
            if folders.set(sets).is_some_and(FolderSet::is_empty) {
                return;
            }
            cands.push(Cand {
                id: n.id,
                score: n.score,
                weight: n.weight,
                tier,
                folders,
            })
        };
        match (sets.is_some(), n.exact) {
            (false, _) => add(n.typos, Folders::Own),
            (true, false) => add(n.typos, Folders::Near),
            (true, true) => add(n.typos, Folders::NearNew),
        }
        if sets.is_some() {
            add(n.typos + 1, Folders::TypoOnly);
        }
    }
    drop(names);
    cands.sort_unstable_by(|a, b| {
        (a.tier, Reverse(a.score), a.id, a.folders).cmp(&(
            b.tier,
            Reverse(b.score),
            b.id,
            b.folders,
        ))
    });

    let count = snap.name_count() as usize;
    let mut out: Vec<SimilarRow> = Vec::new();
    let mut at = 0;
    let mut target = limit as u64;
    for round in 0..ROUNDS {
        // Every row of the candidates taken so far is in hand, and none still to come ranks
        // before them: enough of them ends it.
        if at >= cands.len() || out.len() >= limit || h.cancelled() {
            break;
        }
        let need = limit - out.len();
        // The next names by tier and score, up to `target` entries, or all of them in the last
        // round; a name with more entries than that goes alone, cut to what is still needed
        // (its entries all rank the same). Entries outside the folders a name is limited to
        // count too, so a round may find fewer rows than its weight.
        let last = round + 1 == ROUNDS;
        let mut end = at;
        let mut weight = 0u64;
        while end < cands.len() && (end == at || last || weight + cands[end].weight <= target) {
            weight += cands[end].weight;
            end += 1;
        }
        let batch: &[Cand] = &cands[at..end];
        let rows_wanted = if batch.len() == 1 {
            need.min(weight as usize)
        } else {
            weight as usize
        };
        at = end;
        target = target.saturating_mul(2);
        let mut got: Vec<(Key, Hit)> = Vec::new();
        for folders in [
            Folders::Own,
            Folders::Near,
            Folders::NearNew,
            Folders::TypoOnly,
        ] {
            let mut ids = index_core::IdSet::with_ids(count);
            let mut score_of: HashMap<Vec<u8>, (u32, i32)> = HashMap::new();
            for n in batch.iter().filter(|n| n.folders == folders) {
                ids.insert(n.id);
                score_of.insert(snap.name_of(n.id).to_vec(), (n.tier, n.score));
            }
            if score_of.is_empty() {
                continue;
            }
            let hits = h.full_query_within(Tab::Own, Some(&ids.0), folders.set(sets), |_, rq| {
                // Only the chosen names: the exact words are what they fail, or (for exact
                // names) the folder words are.
                rq.text = None;
                rq.also = &[];
                rq.offset = 0;
                rq.limit = rows_wanted;
                rq.want_total = false;
                rq.order = Order {
                    key: SortKey::Name,
                    descending: false,
                };
                snap.query(rq, &RowOptions::default())
            });
            let Some(Ok(hits)) = hits else {
                continue;
            };
            for hit in hits.rows {
                let Some(e) = snap.entry(hit) else { continue };
                if let Some(&(tier, score)) = score_of.get(&e.name[..]) {
                    got.push(((tier, Reverse(score)), hit));
                }
            }
        }
        out.extend(best_rows(snap, got, need));
    }
    out
}

/// A row's rank in the section: tier, then score, best first.
type Key = (u32, Reverse<i32>);

/// Rows of the best `need` of `got` by key, best first; equal keys keep their order.
fn best_rows(snap: &Snapshot, mut got: Vec<(Key, Hit)>, need: usize) -> Vec<SimilarRow> {
    got.sort_by_key(|g| g.0);
    got.truncate(need);
    got.into_iter()
        .filter_map(|((tier, Reverse(score)), hit)| {
            Some(SimilarRow {
                row: row(snap, hit)?,
                score,
                usage: 0,
                tier,
            })
        })
        .collect()
}

/// The similar rows of a query with folder words and no name word long enough to match
/// loosely: its exact names beneath folders the loose folder words alone find, tier 0
/// beneath those found without typos, tier 1 beneath those found only with them. Short words
/// say little about which name is meant, so every row scores 0 and the first `limit` by name
/// do: scoring them all would read every name holding `a` beneath `usr`, 0.7 s at 50M.
fn exact_beneath(h: &Handle, snap: &Snapshot, cs: &CloseSets, limit: usize) -> Vec<SimilarRow> {
    let mut out: Vec<SimilarRow> = Vec::new();
    for (tier, set) in [(0, &cs.near_new), (1, &cs.typo_only)] {
        if out.len() >= limit || h.cancelled() {
            break;
        }
        if set.is_empty() {
            continue;
        }
        let need = limit - out.len();
        let hits = h.full_query_within(Tab::Own, None, Some(set), |_, rq| {
            rq.offset = 0;
            rq.limit = need;
            rq.want_total = false;
            rq.order = Order {
                key: SortKey::Name,
                descending: false,
            };
            snap.query(rq, &RowOptions::default())
        });
        let Some(Ok(hits)) = hits else { continue };
        let got: Vec<(Key, Hit)> = hits
            .rows
            .into_iter()
            .map(|hit| ((tier, Reverse(0)), hit))
            .collect();
        out.extend(best_rows(snap, got, need));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apps::contains;
    use crate::tests::{engine_of, naive, path_in, tree};
    use crate::{Sort, SortBy};
    use index_core::Writer;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    fn subsequence(name: &[u8], w: &[u8]) -> bool {
        let mut it = name.iter();
        w.iter().all(|c| it.any(|b| b == c))
    }

    /// The fewest optimal-string-alignment edits between `w` and any part of `t`.
    fn edits(w: &[u8], t: &[u8]) -> u32 {
        let (n, m) = (w.len(), t.len());
        let mut d = vec![vec![0u32; m + 1]; n + 1];
        for (i, row) in d.iter_mut().enumerate() {
            row[0] = i as u32;
        }
        for i in 1..=n {
            for j in 1..=m {
                let mut v = (d[i - 1][j] + 1)
                    .min(d[i][j - 1] + 1)
                    .min(d[i - 1][j - 1] + (w[i - 1] != t[j - 1]) as u32);
                if i > 1 && j > 1 && w[i - 1] == t[j - 2] && w[i - 2] == t[j - 1] {
                    v = v.min(d[i - 2][j - 2] + 1);
                }
                d[i][j] = v;
            }
        }
        (0..=m).map(|j| d[n][j]).min().unwrap()
    }

    /// How word `w` matches `name` loosely: `Some(edits)` as a substring or, from three
    /// letters, as a subsequence (no edits), else within one edit from five letters and two
    /// from nine.
    fn loose(name: &[u8], w: &[u8]) -> Option<u32> {
        if contains(name, w) || (w.len() >= 3 && subsequence(name, w)) {
            return Some(0);
        }
        let budget = match w.len() {
            0..5 => 0,
            5..=8 => 1,
            _ => 2,
        };
        let d = edits(w, name);
        (budget > 0 && d <= budget).then_some(d)
    }

    /// The folders above entry `i`, top down, lowercased.
    fn above(es: &[crate::tests::E], i: usize) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut at = es[i].parent;
        while at != index_core::NO_PARENT {
            out.push(es[at as usize].name.to_ascii_lowercase());
            at = es[at as usize].parent;
        }
        out.reverse();
        out
    }

    /// Whether `words` sit in folder names of `above` in order, each matched as `fits` says.
    fn placed(above: &[Vec<u8>], words: &[Vec<u8>], fits: &dyn Fn(&[u8], &[u8]) -> bool) -> bool {
        match words.split_first() {
            None => true,
            Some((w, rest)) => {
                (0..above.len()).any(|i| fits(&above[i], w) && placed(&above[i + 1..], rest, fits))
            }
        }
    }

    /// The reference: the entries the query's other conditions keep that match every word
    /// loosely (`loose`), name words in the name and folder words down the path, and not
    /// every word exactly; each with its tier.
    fn naive_similar(es: &[crate::tests::E], q: &crate::Query) -> BTreeMap<PathBuf, u32> {
        let mut rest = q.clone();
        rest.terms.clear();
        rest.chains.clear();
        let kept = naive(es, &rest);
        let terms: Vec<Vec<u8>> = q.terms.iter().map(|t| t.to_ascii_lowercase()).collect();
        let chains: Vec<Vec<Vec<u8>>> = q
            .chains
            .iter()
            .map(|c| c.iter().map(|w| w.to_ascii_lowercase()).collect())
            .collect();
        let mut out = BTreeMap::new();
        for i in 0..es.len() {
            let path = path_in(es, i);
            if !kept.contains(&path) {
                continue;
            }
            let name = es[i].name.to_ascii_lowercase();
            let Some(typos) = terms.iter().map(|t| loose(&name, t)).sum::<Option<u32>>() else {
                continue;
            };
            let up = above(es, i);
            let all =
                |fits: &dyn Fn(&[u8], &[u8]) -> bool| chains.iter().all(|c| placed(&up, c, fits));
            let exact_folders = all(&|n, w| contains(n, w));
            let near = all(&|n, w| loose(n, w) == Some(0));
            let typo = all(&|n, w| loose(n, w).is_some());
            let exact_name = terms.iter().all(|t| contains(&name, t));
            if !typo || (exact_name && exact_folders) {
                continue;
            }
            out.insert(path, typos + !near as u32);
        }
        out
    }

    const QUERIES: [&str; 27] = [
        "abc",
        "aab",
        "bca",
        "ab",
        "a b",
        "abc ext:rs",
        "aab file:",
        "aab folder:",
        "bab size:<1000",
        "abc !c",
        "a abc",
        "ab aba",
        "cab type:code",
        "abb *.txt",
        "aaaa",
        "ABC",
        // Typos from five letters.
        "aabba",
        "abbab ext:rs",
        "bacab.txt",
        // Folder words match loosely too; the name word the same way.
        "a/abc",
        "b/a/aab ext:rs",
        "c/bca !b",
        "aabab/",
        "abab/bba/",
        "baaba/abc",
        "ab ab/ba",
        "baaba/ in:r",
    ];
    /// The hit of entry `i` of `es`, found by its path.
    pub(crate) fn hit_of(snap: &Snapshot, es: &[crate::tests::E], i: usize) -> Hit {
        let mut comps = Vec::new();
        let mut at = es[i].parent;
        while at != index_core::NO_PARENT {
            comps.push(es[at as usize].name.as_slice());
            at = es[at as usize].parent;
        }
        comps.reverse();
        let folder = snap.folder_by_path(&comps).expect("the parent is a folder");
        snap.lookup(folder, &es[i].name)
            .expect("every entry can be looked up")
    }

    fn check(engine: &Engine, es: &[crate::tests::E], label: &str) -> usize {
        let mut found = 0;
        for text in QUERIES {
            let h = engine.search(text, Sort::default()).unwrap();
            let similar = engine.similar(&h, 100_000);
            let got: BTreeMap<PathBuf, u32> = similar
                .iter()
                .map(|r| (r.row.path.clone(), r.tier))
                .collect();
            found += got.len();
            assert_eq!(got.len(), similar.len(), "no duplicates: {text:?} {label}");
            let want = naive_similar(es, h.query());
            assert_eq!(got, want, "{text:?} {label}");
            let exact: BTreeSet<PathBuf> = h.rows(0, 100_000).into_iter().map(|r| r.path).collect();
            assert!(got.keys().all(|p| !exact.contains(p)), "{text:?} {label}");
            assert!(
                similar
                    .windows(2)
                    .all(|w| (w[0].tier, -(w[0].score + w[0].usage))
                        <= (w[1].tier, -(w[1].score + w[1].usage))),
                "best first: {text:?}"
            );
            // One entry at a time, every entry, as the section takes them.
            let one_by_one: BTreeMap<PathBuf, u32> = match h.similar_test() {
                None => BTreeMap::new(),
                Some(test) => {
                    let snap = test.snapshot();
                    let mut s = Scratch::default();
                    (0..es.len())
                        .filter(|&i| es[i].parent != index_core::NO_PARENT)
                        .filter_map(|i| {
                            let hit = hit_of(snap, es, i);
                            let score = test.score(hit, &mut s);
                            let with_name = test.name_may_hold(&es[i].name, &mut s);
                            assert!(score.is_none() || with_name, "{text:?}");
                            score.map(|(tier, _)| (path_in(es, i), tier))
                        })
                        .collect()
                }
            };
            assert_eq!(
                one_by_one,
                naive_similar(es, h.query()),
                "one by one: {text:?} {label}"
            );
            // A cap keeps the best.
            let few = engine.similar(&h, 3);
            assert_eq!(few.len(), similar.len().min(3));
            let scores: Vec<(u32, i32)> =
                similar.iter().take(3).map(|r| (r.tier, r.score)).collect();
            assert_eq!(
                few.iter().map(|r| (r.tier, r.score)).collect::<Vec<_>>(),
                scores,
                "{text:?}"
            );
        }
        found
    }

    #[test]
    fn similar_rows_are_the_fuzzy_names_the_exact_list_lacks() {
        for seed in [3u64, 11, 64] {
            let es = tree(seed, 500);
            let engine = engine_of(&es);
            let found = check(&engine, &es, &format!("seed {seed}"));
            assert!(found > 50, "the queries find similar rows: {found}");
        }
    }

    #[test]
    fn the_queries_reach_every_tier_and_kind() {
        // Preconditions of the test above: its queries find typo rows, rows whose folders
        // need typos, and exact names beneath folders found only loosely.
        let mut typo_names = 0;
        let mut typo_folders = 0;
        let mut exact_names = 0;
        for seed in [3u64, 11, 64] {
            let es = tree(seed, 500);
            for text in QUERIES {
                let q = crate::parse(text, 0).unwrap();
                let want = naive_similar(&es, &q);
                let terms: Vec<Vec<u8>> = q.terms.clone();
                for (path, &tier) in &want {
                    let name = path.file_name().unwrap().to_string_lossy().to_lowercase();
                    let name_typos: u32 = terms
                        .iter()
                        .map(|t| loose(name.as_bytes(), t).unwrap())
                        .sum();
                    typo_names += (name_typos > 0) as usize;
                    typo_folders += (tier > name_typos) as usize;
                    exact_names += (!q.chains.is_empty()
                        && terms.iter().all(|t| contains(name.as_bytes(), t)))
                        as usize;
                }
            }
        }
        assert!(typo_names > 10, "{typo_names}");
        assert!(typo_folders > 10, "{typo_folders}");
        assert!(exact_names > 10, "{exact_names}");
    }

    #[test]
    fn a_path_typed_with_gaps_and_typos_finds_the_file() {
        // /r/Projects/FolderName1/x/FolderName3/HalfNamed Stuff/my thing.txt, and a decoy
        // whose folders do not fit.
        // The folders of `/r` alone, then the test's own.
        let mut es = tree(1, 1);
        let top = es.len() - 1;
        let mut push = |parent: usize, name: &str, is_dir: bool| {
            es.push(crate::tests::E {
                parent: parent as u32,
                name: name.as_bytes().to_vec(),
                is_dir,
                size: 1,
                modified: 0,
            });
            es.len() - 1
        };
        let p = push(top, "Projects", true);
        let f1 = push(p, "FolderName1", true);
        let x = push(f1, "x", true);
        let f3 = push(x, "FolderName3", true);
        let half = push(f3, "HalfNamed Stuff", true);
        push(half, "my thing.txt", false);
        let other = push(p, "Elsewhere", true);
        push(other, "my thing.txt", false);
        let engine = engine_of(&es);
        let names = |text: &str| -> Vec<(String, u32)> {
            let h = engine.search(text, Sort::default()).unwrap();
            assert!(h.rows(0, 10).is_empty(), "no exact match: {text:?}");
            engine
                .similar(&h, 10)
                .into_iter()
                .map(|r| (r.row.path.to_string_lossy().into_owned(), r.tier))
                .collect()
        };
        let found = names("/Foldrname1/foldername3/halfnam/ my thing.txt");
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].0.ends_with("HalfNamed Stuff/my thing.txt")
                || found[0].0.ends_with("HalfNamed Stuff\\my thing.txt")
        );
        // The folder words found it with no typo (letters in order): tier 0.
        assert_eq!(found[0].1, 0);
        // A real typo in a folder word costs a tier; one in the name word costs its edits.
        assert_eq!(names("/Fodlername1/halfnam/ my thing.txt")[0].1, 1);
        assert_eq!(names("/Fodlername1/halfnam/ my thnig.txt")[0].1, 2);
        // Folders out of order do not fit.
        assert!(names("/halfnam/foldername1/ my thing.txt").is_empty());
    }

    /// `/r`'s folders, then `/r/Projects`, and what `build` adds beneath it (`push(parent,
    /// name, is_dir)`).
    fn projects(build: impl FnOnce(&mut dyn FnMut(usize, &str, bool) -> usize, usize)) -> Engine {
        let mut es = tree(1, 1);
        let top = es.len() - 1;
        let mut push = |parent: usize, name: &str, is_dir: bool| {
            es.push(crate::tests::E {
                parent: parent as u32,
                name: name.as_bytes().to_vec(),
                is_dir,
                size: 1,
                modified: 0,
            });
            es.len() - 1
        };
        let p = push(top, "Projects", true);
        build(&mut push, p);
        engine_of(&es)
    }

    #[test]
    fn folders_found_only_with_typos_are_not_starved_by_names_elsewhere() {
        // `/Fodlername1/ thng`: only `FolderName1` holds the folder word, and only with a
        // typo, while thousands of names elsewhere hold t-h-n-g in order and come first.
        // With no folder found without typos, and with one that holds no such name.
        let engines = [false, true].map(|near| {
            projects(|push, p| {
                let f1 = push(p, "FolderName1", true);
                push(f1, "thing.txt", false);
                let other = push(p, "Elsewhere", true);
                for i in 0..4000 {
                    push(other, &format!("thing {i:04}.txt"), false);
                }
                if near {
                    push(p, "Fodlername1 old", true);
                }
            })
        });
        let pat = Pattern::new(&[b"thng"], index_core::Fold::Bare);
        let mut s = Scratch::default();
        let decoy = pat.close(b"thing 0000.txt", &mut s, &|_| true).unwrap();
        assert_eq!(decoy.typos, 0);
        assert!(!decoy.exact);
        for (engine, text) in engines
            .iter()
            .flat_map(|e| ["/Fodlername1/ thng", "/Fodlername1/ thng ext:txt"].map(|t| (e, t)))
        {
            let h = engine.search(text, Sort::default()).unwrap();
            assert!(h.rows(0, 10).is_empty(), "no exact match: {text:?}");
            let all = engine.similar(&h, 100_000);
            assert_eq!(all.len(), 1, "{text:?}");
            let few = engine.similar(&h, 10);
            assert_eq!(few, all, "{text:?}");
            assert!(few[0].row.path.ends_with("Projects/FolderName1/thing.txt"));
            assert_eq!(few[0].tier, 1);
        }
    }

    #[test]
    fn exact_names_beneath_loose_folders_are_cut_by_score() {
        // `/fldrnm/ report`: every name beneath `FolderName` is exact, the folder loose. Many
        // names before the best by name order must not push it out.
        let engine = projects(|push, p| {
            let f = push(p, "FolderName", true);
            for i in 0..2500 {
                push(f, &format!("a{i:04} old report.txt"), false);
            }
            push(f, "report", false);
        });
        let pat = Pattern::new(&[b"report"], index_core::Fold::Bare);
        let mut s = Scratch::default();
        let best = pat.close(b"report", &mut s, &|_| true).unwrap();
        let other = pat
            .close(b"a0000 old report.txt", &mut s, &|_| true)
            .unwrap();
        assert!(best.exact && other.exact);
        assert!(best.score > other.score, "{best:?} {other:?}");
        let h = engine.search("/fldrnm/ report", Sort::default()).unwrap();
        assert!(h.rows(0, 10).is_empty());
        let all = engine.similar(&h, 100_000);
        assert_eq!(all.len(), 2501);
        assert_eq!(all[0].row.name, "report");
        let few = engine.similar(&h, 3);
        assert_eq!(few[0].row.name, "report");
        let rank = |rs: &[SimilarRow]| -> Vec<(u32, i32)> {
            rs.iter().take(3).map(|r| (r.tier, r.score)).collect()
        };
        assert_eq!(rank(&few), rank(&all));
    }

    #[test]
    fn compressed_names_and_packed_lists_give_the_same_similar_rows() {
        let es = tree(17, 500);
        let plain = engine_of(&es);
        let base = crate::tests::base_of(&es);
        let packed = {
            let inputs: Vec<index_core::EntryInput<'_>> = es
                .iter()
                .map(|e| index_core::EntryInput {
                    parent: e.parent,
                    name: &e.name,
                    is_dir: e.is_dir,
                    size: e.size,
                    modified: e.modified,
                })
                .collect();
            let mut opt = index_core::BuildOptions::default();
            opt.segment_rows = 16;
            opt.block_rows = 4;
            opt.packed = true;
            index_core::Base::build(&inputs, &opt).unwrap()
        };
        for other in [base.with_compressed_names(), packed] {
            let engine = Engine::new(vec![PathBuf::from("/r")]);
            drop(engine.install(other));
            check(&engine, &es, "compressed or packed");
            for text in QUERIES {
                let a = plain.search(text, Sort::default()).unwrap();
                let b = engine.search(text, Sort::default()).unwrap();
                assert_eq!(plain.similar(&a, 50), engine.similar(&b, 50), "{text:?}");
            }
        }
    }

    #[test]
    fn short_words_alone_give_no_similar_rows() {
        let es = tree(5, 300);
        let engine = engine_of(&es);
        for text in ["ab", "a b", "ab ba", "c", ""] {
            let h = engine.search(text, Sort::default()).unwrap();
            assert!(engine.similar(&h, 100).is_empty(), "{text:?}");
        }
    }

    #[test]
    fn new_names_are_found_too() {
        let es = tree(9, 300);
        let engine = Engine::new(vec![PathBuf::from("/r")]);
        let feed = engine.install(crate::tests::base_of(&es));
        let v0 = engine.search("", Sort::default()).unwrap().version();
        let root = crate::tests::under_r(&[]);
        feed.send(Box::new(move |w: &mut Writer| {
            let root: Vec<&[u8]> = root.iter().map(Vec::as_slice).collect();
            let root = w.resolve(&root).expect("the root folder");
            w.put_file(root, b"Report final.txt", 1, 0).unwrap();
            w.put_file(root, b"repo.txt", 1, 0).unwrap();
        }))
        .unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        while engine.search("", Sort::default()).unwrap().version() == v0 {
            assert!(Instant::now() < end, "the change is published");
            std::thread::sleep(Duration::from_millis(5));
        }
        let h = engine.search("rprt", Sort::default()).unwrap();
        let names: Vec<String> = engine
            .similar(&h, 10)
            .into_iter()
            .map(|r| r.row.name)
            .collect();
        assert_eq!(names, ["Report final.txt"]);
        // The other conditions hold: not a folder, and the sort does not matter.
        let h = engine
            .search(
                "rprt folder:",
                Sort {
                    by: SortBy::Size,
                    descending: true,
                },
            )
            .unwrap();
        assert!(engine.similar(&h, 10).is_empty());
    }

    #[test]
    fn a_cancelled_handle_gives_nothing() {
        let es = tree(3, 300);
        let engine = engine_of(&es);
        let h = engine.search("abc", Sort::default()).unwrap();
        h.cancel();
        assert!(engine.similar(&h, 100).is_empty());
    }
}
