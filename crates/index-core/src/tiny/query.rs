//! Answering queries: the plans, and the choice among them.

use super::cursor::CopyCursor;
use super::format::{gram_key, COPY_DIR, NAME_VALS, PAGE};
use super::grams::Cands;
use super::names::{NameCache, NameRec};
use super::{reads, PackSec, Rec, Tiny, TinyCount, TinyHits, TinyPlan};
use crate::attr::{Attr, Attrs, Ranges};
use crate::error::QueryError;
use crate::ext::extension_of;
use crate::fold::{contains_ascii_folded, fold_byte, fold_name, Fold};
use crate::needle::Needle;
use crate::rows::{check_ext, folded_words, Kind, Labels, Order, QueryWatch, RowQuery, SortKey};
use crate::search::split_lanes;
use std::collections::BinaryHeap;
use std::ops::{ControlFlow, Range};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};

/// The name conditions of a query besides its text (as `rows::More`).
pub(super) struct More {
    pub(super) also: Vec<(Vec<u8>, bool)>,
    not: Vec<(Vec<u8>, bool)>,
    exts: Option<(Vec<Vec<u8>>, bool)>,
    matches: Option<crate::rows::NameMatch>,
    pub(super) fold: Fold,
}

/// A query checked and prepared.
pub(super) struct Prep<'a> {
    pub(super) needle: Option<Needle>,
    /// The extension asked for, folded.
    pub(super) ext: Option<Vec<u8>>,
    pub(super) more: Option<More>,
    /// The rows in scope: all, or a folder's subtree.
    lo: u64,
    hi: u64,
    scoped: bool,
    kind: Kind,
    ranges: Ranges,
    flags: Option<(u8, u8)>,
    order: Order,
    offset: usize,
    limit: usize,
    want_total: bool,
    plan: TinyPlan,
    /// Whether tree order may come from the blocks of names (`TinyPlan::Blocks`).
    blocks: bool,
    /// Whether a range's stretch of a sorted copy answers whenever it can
    /// (`TinyPlan::Stretch`).
    stretch: bool,
    /// The plan running stops once this thread's `reads` pass this (`u64::MAX`: never), and
    /// says so in `over`.
    budget: AtomicU64,
    over: AtomicBool,
    watch: Option<&'a QueryWatch>,
    /// Row ranges to leave out, sorted and apart: rows a live layer answers for instead.
    hidden: &'a [(u64, u64)],
}

/// Whether `r` is in one of the sorted, disjoint `ranges`.
fn hidden_in(ranges: &[(u64, u64)], r: u64) -> bool {
    let i = ranges.partition_point(|&(lo, _)| lo <= r);
    i > 0 && r < ranges[i - 1].1
}

/// `ranges` sorted, with overlapping and touching ranges joined and empty ones dropped.
pub(super) fn tidy(mut ranges: Vec<(u64, u64)>) -> Vec<(u64, u64)> {
    ranges.retain(|&(lo, hi)| lo < hi);
    ranges.sort_unstable();
    let mut out: Vec<(u64, u64)> = Vec::with_capacity(ranges.len());
    for (lo, hi) in ranges {
        match out.last_mut() {
            Some(last) if lo <= last.1 => last.1 = last.1.max(hi),
            _ => out.push((lo, hi)),
        }
    }
    out
}

fn folded_ext(name: &[u8]) -> Option<Vec<u8>> {
    extension_of(name).map(|e| e.iter().map(|&b| fold_byte(b)).collect())
}

impl Prep<'_> {
    /// Whether the query is no longer wanted, or the plan running has spent its budget.
    pub(super) fn stopped(&self) -> bool {
        self.watch.is_some_and(QueryWatch::stopped) || self.spent()
    }

    /// Whether the plan running has read more pages than its budget (then `over` is set).
    fn spent(&self) -> bool {
        let b = self.budget.load(Relaxed);
        if b != u64::MAX && reads() > b {
            self.over.store(true, Relaxed);
            return true;
        }
        false
    }

    /// The size and modified columns of `S_NAME_VALS` the query tests or sorts by.
    pub(super) fn vals_needed(&self) -> [bool; 2] {
        NAME_VALS.map(|a| self.ranges[a.index()].is_some() || self.order.key == SortKey::Attr(a))
    }

    /// `done` of `of` of the longest stretch read.
    pub(super) fn tell(&self, done: u64, of: u64) {
        if let Some(w) = self.watch {
            w.tell(done, of);
        }
    }

    fn names_any(&self) -> bool {
        self.needle.is_some() || self.ext.is_some() || self.more.is_some()
    }

    fn hidden(&self, r: u64) -> bool {
        hidden_in(self.hidden, r)
    }

    fn ranged(&self) -> bool {
        self.ranges.iter().any(Option::is_some) || self.flags.is_some()
    }

    pub(super) fn name_ok(&self, name: &[u8]) -> bool {
        if let Some(e) = &self.ext {
            if folded_ext(name).as_deref() != Some(e.as_slice()) {
                return false;
            }
        }
        if let Some(nd) = &self.needle {
            if !nd.matches(name) {
                return false;
            }
        }
        if let Some(m) = &self.more {
            if let Some((set, outside)) = &m.exts {
                let x = folded_ext(name);
                let inside = x.is_some_and(|x| set.contains(&x));
                if inside == *outside {
                    return false;
                }
            }
            // Folded once, for the first word that needs it.
            let mut folded = None;
            let mut has = |(w, plain): &(Vec<u8>, bool)| {
                if *plain || name.is_ascii() {
                    return contains_ascii_folded(name, w);
                }
                let f = folded.get_or_insert_with(|| fold_name(name, m.fold));
                f.windows(w.len()).any(|x| x == w)
            };
            if !(m.also.iter().all(&mut has) && !m.not.iter().any(has)) {
                return false;
            }
            if m.matches.as_ref().is_some_and(|x| !x.holds(name)) {
                return false;
            }
        }
        true
    }

    #[inline]
    pub(super) fn kind_ok(&self, is_dir: bool) -> bool {
        match self.kind {
            Kind::Any => true,
            Kind::Files => !is_dir,
            Kind::Folders => is_dir,
        }
    }

    #[inline]
    pub(super) fn in_scope(&self, r: u64) -> bool {
        self.lo <= r && r < self.hi
    }

    /// Whether the names' size and time columns (`S_NAME_VALS`) answer everything a record
    /// would: no flag test or order, ranges and order on size and modified time only.
    fn values_do(&self) -> bool {
        self.flags.is_none()
            && Attr::ALL
                .into_iter()
                .zip(&self.ranges)
                .all(|(a, r)| r.is_none() || NAME_VALS.contains(&a))
            && match self.order.key {
                SortKey::Attr(a) => NAME_VALS.contains(&a),
                SortKey::Flags => false,
                SortKey::Tree | SortKey::Name | SortKey::Label(_) => true,
            }
    }

    /// Whether a match's record (or its values) is read: to test it, or for its sort key.
    fn needs_rec(&self) -> bool {
        self.ranged() || matches!(self.order.key, SortKey::Attr(_) | SortKey::Flags)
    }

    /// The tests on a row's record: kind, flags, ranges.
    fn rec_ok(&self, rec: &Rec) -> bool {
        self.kind_ok(rec.is_dir)
            && self
                .flags
                .is_none_or(|(mask, want)| rec.flags & mask == want)
            && Attr::ALL.into_iter().zip(&self.ranges).all(|(a, r)| {
                r.is_none_or(|(lo, hi)| {
                    let v = rec.stored(a);
                    lo <= v && v <= hi
                })
            })
    }

    /// The sort key: smaller comes first. An order by label has keys of its own (`ByLabel`).
    fn key(&self, row: u64, name: u32, rec: Option<&Rec>) -> u128 {
        let d = self.order.descending;
        let value = |v: u64| ((if d { !v } else { v }) as u128) << 64 | row as u128;
        match self.order.key {
            SortKey::Tree => (if d { !row } else { row }) as u128,
            SortKey::Name => {
                let n = if d { !name } else { name };
                (n as u128) << 64 | row as u128
            }
            SortKey::Attr(a) => value(rec.expect("a record for an attribute order").stored(a)),
            SortKey::Flags => {
                let flags = rec.expect("a record for an order by flags").flags;
                value((flags & Attrs::FLAG_BITS) as u64)
            }
            SortKey::Label(_) => unreachable!("rows by label are kept by `ByLabel`"),
        }
    }

    fn row_of(&self, key: u128) -> u64 {
        match self.order.key {
            SortKey::Tree if self.order.descending => !(key as u64),
            _ => key as u64,
        }
    }

    fn scope_len(&self) -> u64 {
        self.hi - self.lo
    }
}

/// How many rows a walk passes between looks at whether to stop.
const CHECK_ROWS: u64 = 1024;

/// How many entries of a sorted copy a pass reads between looks at whether to stop.
const CHECK_COPY: u64 = 256;

/// The pages a plan may read before a range's stretch of a sorted copy is looked up
/// (`Tiny::bounded`): about what a first screen reads.
pub(super) const FIRST_PAGES: u64 = 64;

/// What a name read by itself costs, in pages the lists plan reads. Those are mostly the page it
/// just had, and each name page is unpacked once for all its names: 0.3 us a page against 3.5 us
/// for a name (4-core virtual machine, all cached).
const LABEL_PAGES: u64 = 8;

impl Tiny {
    /// Check `q` as `Snapshot::query` checks it, refusing the same queries with the same
    /// errors. A scope is a folder number of this file (`folder_by_path`).
    /// A folder set (`RowQuery::within`) is refused: it names folders of a snapshot.
    pub(super) fn prep<'a>(&self, q: &RowQuery<'a>) -> Result<Prep<'a>, QueryError> {
        if q.names.is_some() {
            return Err(QueryError::NamesUnsupported);
        }
        if q.within.is_some() {
            return Err(QueryError::NoFolderSet);
        }
        let needle = match q.text {
            Some(text) => Some(Needle::with_fold(
                text,
                &crate::dict::Dictionary::unsorted(),
                q.fold,
            )?),
            None => None,
        };
        let ext = match q.ext {
            Some(e) => {
                check_ext(e)?;
                Some(e.iter().map(|&b| fold_byte(b)).collect())
            }
            None => None,
        };
        let also = folded_words(q.also, q.fold)?;
        let not = folded_words(q.not, q.fold)?;
        let exts = match q.exts {
            None => None,
            Some(set) => {
                let mut v = Vec::new();
                for e in set.exts {
                    check_ext(e)?;
                    v.push(e.iter().map(|&b| fold_byte(b)).collect::<Vec<u8>>());
                }
                Some((v, set.outside))
            }
        };
        let matches = q.matches.cloned();
        let more = (!(also.is_empty() && not.is_empty() && exts.is_none() && matches.is_none()))
            .then_some(More {
                also,
                not,
                exts,
                matches,
                fold: q.fold,
            });
        q.check_attrs(self.attrs)?;
        let (lo, hi, scoped) = match q.scope {
            Some(f) if f as u64 >= self.folders as u64 => return Err(QueryError::UnknownScope),
            Some(0) | None => (0, self.rows, false),
            Some(f) => {
                let (start, end, _, _, _) = self.folder(f);
                (start, end, true)
            }
        };
        Ok(Prep {
            needle,
            ext,
            more,
            lo,
            hi,
            scoped,
            kind: q.kind,
            ranges: q.ranges(),
            flags: q.flag_test(),
            order: q.order,
            offset: q.offset,
            limit: q.limit,
            want_total: q.want_total,
            plan: TinyPlan::Auto,
            blocks: true,
            stretch: false,
            budget: AtomicU64::new(u64::MAX),
            over: AtomicBool::new(false),
            watch: q.watch,
            hidden: &[],
        })
    }

    /// The entries matching `q`, counted, ordered and cut to the window asked for: the rows
    /// `Snapshot::query` returns for the snapshot this was written from, by their place in
    /// tree order. A scope is a folder number of this file (`folder_by_path`).
    pub fn query(&self, q: &RowQuery<'_>) -> Result<TinyHits, QueryError> {
        self.query_planned(q, TinyPlan::Auto)
    }

    /// `query` answered the way `plan` says: for tests.
    #[doc(hidden)]
    pub fn query_planned(&self, q: &RowQuery<'_>, plan: TinyPlan) -> Result<TinyHits, QueryError> {
        self.query_hiding(q, plan, &[])
    }

    /// `query` with the rows of `hidden` (ranges, sorted and apart) left out, as if they were
    /// not there: for the live layer, which answers for them itself (`TinyLive`).
    pub(crate) fn query_hiding(
        &self,
        q: &RowQuery<'_>,
        plan: TinyPlan,
        hidden: &[(u64, u64)],
    ) -> Result<TinyHits, QueryError> {
        let mut p = self.prep(q)?;
        p.blocks = matches!(plan, TinyPlan::Auto | TinyPlan::Blocks);
        p.stretch = plan == TinyPlan::Stretch;
        p.plan = if matches!(plan, TinyPlan::Blocks | TinyPlan::Stretch) {
            TinyPlan::Auto
        } else {
            plan
        };
        p.hidden = hidden;
        let nothing = TinyHits {
            total: p.want_total.then_some(0),
            rows: Vec::new(),
        };
        if p.limit == 0 && !p.want_total {
            return Ok(nothing);
        }
        if p.ranges.iter().flatten().any(|(lo, hi)| lo > hi) {
            return Ok(nothing);
        }
        let c = self.cands(&p);
        let rows = if p.limit == 0 {
            Vec::new()
        } else {
            self.window(&p, &c)
        };
        let total = p.want_total.then(|| self.count(&p, &c));
        Ok(TinyHits { total, rows })
    }

    /// The count of `q`, exact when it comes without testing names one by one, else an upper
    /// bound: show it first and the exact count (`query` with `want_total`) when it comes.
    pub fn quick_count(&self, q: &RowQuery<'_>) -> Result<TinyCount, QueryError> {
        self.quick_count_hiding(q, &[])
    }

    /// `quick_count` with the rows of `hidden` left out (`query_hiding`).
    pub(crate) fn quick_count_hiding(
        &self,
        q: &RowQuery<'_>,
        hidden: &[(u64, u64)],
    ) -> Result<TinyCount, QueryError> {
        let mut p = self.prep(q)?;
        p.hidden = hidden;
        if p.ranges.iter().flatten().any(|(lo, hi)| lo > hi) {
            return Ok(TinyCount::Exact(0));
        }
        let c = self.cands(&p);
        if let Some(n) = self.free_count(&p, &c) {
            return Ok(TinyCount::Exact(
                n.saturating_sub(self.hidden_matches(&p, &c)),
            ));
        }
        Ok(TinyCount::AtMost(c.bound.min(p.scope_len())))
    }

    /// The total of `q` and, in the same pass, its folders and its files in each set: what
    /// `query` counts with `kind` folders, or files with `exts` the set. `None` when `q` is not
    /// one this answers (a scope, a range or flags, a kind, its own extensions): count each.
    /// Free for no words and for a word of at most four bytes compared without accents, when
    /// the sets are `CLASSES`; otherwise one pass over the candidate names.
    pub fn query_tabs(
        &self,
        q: &RowQuery<'_>,
        sets: &[&[&[u8]]],
    ) -> Result<Option<crate::rows::TabTotals>, QueryError> {
        let p = self.prep(q)?;
        if p.scoped || p.ranged() || p.kind != Kind::Any || q.exts.is_some() {
            return Ok(None);
        }
        // `query_tabs` is never asked with rows hidden (its callers count each tab then).
        let mut t = crate::rows::TabTotals {
            all: 0,
            folders: 0,
            files: vec![0; sets.len()],
        };
        if p.ranges.iter().flatten().any(|(lo, hi)| lo > hi) {
            return Ok(Some(t));
        }
        let c = self.cands(&p);
        if c.bound == 0 {
            return Ok(Some(t));
        }
        let classes = sets.len() == crate::classes::CLASSES.len()
            && sets
                .iter()
                .zip(crate::classes::CLASSES)
                .all(|(a, b)| *a == b);
        if classes && !p.names_any() {
            t.all = self.rows;
            t.folders = self.dirs;
            t.files.copy_from_slice(&self.classes);
            return Ok(Some(t));
        }
        if classes && p.ext.is_none() && p.more.is_none() {
            if let Some(nd) = p
                .needle
                .as_ref()
                .filter(|nd| !nd.plain() && nd.fold() == Fold::Bare && nd.folded().len() <= 4)
            {
                if let Some(g) = self.gram(&self.grams, gram_key(nd.folded())) {
                    t.all = g.rows[2];
                    t.folders = g.tabs[0];
                    t.files.copy_from_slice(&g.tabs[1..]);
                }
                return Ok(Some(t));
            }
        }
        let folded: Vec<Vec<Vec<u8>>> = sets
            .iter()
            .map(|set| {
                set.iter()
                    .map(|e| e.iter().map(|&b| fold_byte(b)).collect())
                    .collect()
            })
            .collect();
        let (all, folders, files) = self.tally(&p, &c, &folded);
        t.all = all;
        t.folders = folders;
        t.files = files;
        Ok(Some(t))
    }

    /// The rows, folders and files in each set of the names that pass, on several threads.
    fn tally(&self, p: &Prep, c: &Cands, sets: &[Vec<Vec<u8>>]) -> (u64, u64, Vec<u64>) {
        let none = || (0u64, 0u64, vec![0u64; sets.len()]);
        let parts = self.over_names(p, c, none, |(all, folders, files), nr, name| {
            *all += nr.weight;
            *folders += nr.dirs;
            if let Some(e) = folded_ext(name) {
                for (n, set) in files.iter_mut().zip(sets) {
                    if set.contains(&e) {
                        *n += nr.weight - nr.dirs;
                    }
                }
            }
        });
        parts.into_iter().fold(none(), |mut out, (a, f, x)| {
            out.0 += a;
            out.1 += f;
            for (o, v) in out.2.iter_mut().zip(x) {
                *o += v;
            }
            out
        })
    }

    /// `each` with every name that passes the name conditions, the candidate pages shared out
    /// among several threads, each adding to its own `init()`: what each thread made. A query
    /// no longer wanted stops at the pages in flight; what comes back then means nothing.
    pub(super) fn over_names<A: Send>(
        &self,
        p: &Prep,
        c: &Cands,
        init: impl Fn() -> A + Sync,
        each: impl Fn(&mut A, &NameRec, &[u8]) + Sync,
    ) -> Vec<A> {
        let pages = self.cand_pages(c);
        let threads = split_lanes().min(pages.len().div_ceil(8).max(1));
        let per = pages.len().div_ceil(threads).max(1);
        let lane = |pages: &[u32]| {
            let mut acc = init();
            for run in pages.chunks(16) {
                // Without this a cancelled count of a long word read every candidate page
                // (found with faultfs on a stalled disk).
                if p.watch.is_some_and(QueryWatch::stopped) {
                    break;
                }
                let run_pages: Vec<u64> = run.iter().map(|&x| x as u64).collect();
                self.fetch(self.names_at, &run_pages);
                for &pg in run {
                    let np = self.name_page(pg);
                    for nr in &np.names {
                        let name = np.name(nr);
                        if p.name_ok(name) {
                            each(&mut acc, nr, name);
                        }
                    }
                }
            }
            acc
        };
        let lane = &lane;
        crate::par::run_all(pages.chunks(per).map(|run| move || lane(run)))
    }

    /// The count when it is known without a pass over names or rows.
    fn free_count(&self, p: &Prep, c: &Cands) -> Option<u64> {
        if c.bound == 0 {
            return Some(0);
        }
        if p.ranged() {
            return None;
        }
        if !p.names_any() {
            return match (p.kind, p.scoped) {
                (Kind::Any, _) => Some(p.scope_len()),
                (Kind::Folders, false) => Some(self.dirs),
                (Kind::Files, false) => Some(self.rows.saturating_sub(self.dirs)),
                _ => None,
            };
        }
        (!p.scoped && p.kind == Kind::Any)
            .then_some(c.exact)
            .flatten()
    }

    fn count(&self, p: &Prep, c: &Cands) -> u64 {
        if p.hidden.is_empty() {
            return self.count_all(p, c);
        }
        self.count_all(p, c)
            .saturating_sub(self.hidden_matches(p, c))
    }

    /// The matches inside the hidden ranges (and the scope): a walk of those rows.
    fn hidden_matches(&self, p: &Prep, c: &Cands) -> u64 {
        let mut n = 0u64;
        let mut cache = NameCache::new(self, c);
        let names = p.names_any();
        for &(lo, hi) in p.hidden {
            let (lo, hi) = (lo.max(p.lo), hi.min(p.hi));
            if lo >= hi {
                continue;
            }
            self.each_row(lo, hi, false, p.watch, |_, rec| {
                if p.rec_ok(rec) && (!names || cache.ok(self, p, rec.name)) {
                    n += 1;
                }
                ControlFlow::Continue(())
            });
        }
        n
    }

    fn count_all(&self, p: &Prep, c: &Cands) -> u64 {
        if let Some(n) = self.free_count(p, c) {
            return n;
        }
        if p.names_any() && !p.scoped && !p.ranged() {
            return self.count_names(p, c);
        }
        // A count reads every match: what the lists or the walk read is known before.
        let walk = p.scope_len().div_ceil(self.row_sec.per_page());
        let cost = if p.names_any() && self.by_lists(p, c, 8) {
            self.lists_cost(p, c)
        } else {
            walk
        };
        self.bounded(
            p,
            c,
            Some(cost),
            || {
                let mut n = 0u64;
                if p.names_any() {
                    self.each_match(p, c, false, |_, _, _| {
                        n += 1;
                        ControlFlow::Continue(())
                    });
                } else {
                    self.each_row(p.lo, p.hi, false, p.watch, |r, rec| {
                        if r % CHECK_ROWS == 0 && p.stopped() {
                            return ControlFlow::Break(());
                        }
                        n += p.rec_ok(rec) as u64;
                        ControlFlow::Continue(())
                    });
                }
                n
            },
            |s| {
                let mut n = 0u64;
                self.stretch_each(p, c, s, |_, _, _| {
                    n += 1;
                    ControlFlow::Continue(())
                });
                n
            },
        )
    }

    /// The rows of the matching names, of the kind asked for: a pass over the candidate pages,
    /// on several threads.
    fn count_names(&self, p: &Prep, c: &Cands) -> u64 {
        let of = |n: &NameRec| match p.kind {
            Kind::Any => n.weight,
            Kind::Folders => n.dirs,
            Kind::Files => n.weight - n.dirs,
        };
        self.over_names(p, c, || 0u64, |n, nr, _| *n += of(nr))
            .into_iter()
            .sum()
    }

    /// Whether the matching rows are few enough to take from the names' lists.
    fn by_lists(&self, p: &Prep, c: &Cands, share: u64) -> bool {
        match p.plan {
            TinyPlan::Lists => p.names_any(),
            TinyPlan::Scan => false,
            TinyPlan::Auto | TinyPlan::Blocks | TinyPlan::Stretch => {
                p.names_any() && c.bound.saturating_mul(share) < p.scope_len()
            }
        }
    }

    /// Whether a scan in the window's order (a sorted copy, or the rows in tree order, with
    /// `per_page` entries a page, over `region` entries) should read fewer pages than the
    /// lists: the scan passes over about `region / matches` entries per row of the window and reads the name page of each
    /// candidate name it meets; the lists read every candidate name page, the lists, and a
    /// record page per match when the order needs records.
    fn scan_cheaper(&self, p: &Prep, c: &Cands, per_page: u64, region: u64) -> bool {
        if !p.names_any() {
            return true;
        }
        let n = self.rows.max(1);
        let scope = p.scope_len();
        // The matches expected inside the scope, if they spread like the whole index.
        let matches = (c.bound as u128 * scope as u128 / n as u128).min(scope as u128) as u64;
        let want = (p.offset as u64).saturating_add(p.limit as u64).max(1);
        let entries =
            (region as u128 * want as u128 / matches.max(1) as u128).min(region as u128) as u64;
        let cand_pages = c.pages.as_ref().map_or(self.name_fences.len(), Vec::len) as u64;
        let scan = entries / per_page + 1 + entries.min(cand_pages);
        scan < self.lists_cost(p, c)
    }

    /// About the pages the lists read for every match of `p`.
    fn lists_cost(&self, p: &Prep, c: &Cands) -> u64 {
        let n = self.rows.max(1);
        let scope = p.scope_len();
        let matches = (c.bound as u128 * scope as u128 / n as u128).min(scope as u128) as u64;
        let cand_pages = c.pages.as_ref().map_or(self.name_fences.len(), Vec::len) as u64;
        let records = if !p.needs_rec() {
            0
        } else if p.values_do() {
            // The names' value stretches instead, of the columns needed: about a page a
            // candidate name page each (neighbouring names' values neighbour), plus 8 bytes a
            // match.
            let cols = p.vals_needed().iter().filter(|&&x| x).count() as u64;
            cols * (matches * 8 / PAGE as u64 + cand_pages)
        } else {
            matches.min(n.div_ceil(self.row_sec.per_page()))
        };
        cand_pages + matches * 3 / PAGE as u64 + records
    }

    /// Call `f` with each matching row, its name and its record when one was read, in no
    /// particular order: from the lists when the matches are few, else a walk of the scope.
    fn each_match(
        &self,
        p: &Prep,
        c: &Cands,
        lists: bool,
        mut f: impl FnMut(u64, u32, Option<&Rec>) -> ControlFlow<()>,
    ) {
        if lists || self.by_lists(p, c, 8) {
            self.each_name(p, c, false, |_, nr| {
                self.each_of_name(p, nr, |r, _, rec| f(r, nr.id, rec))
            });
            return;
        }
        let mut cache = NameCache::new(self, c);
        self.each_row(p.lo, p.hi, false, p.watch, |r, rec| {
            if r % CHECK_ROWS == 0 && p.stopped() {
                return ControlFlow::Break(());
            }
            if p.rec_ok(rec) && cache.ok(self, p, rec.name) {
                return f(r, rec.name, Some(rec));
            }
            ControlFlow::Continue(())
        });
    }

    /// Call `f` with each matching row of name `nr`, which passes the name conditions, in tree
    /// order: whether it is a folder, and its record when one was read, until it breaks.
    fn each_of_name(
        &self,
        p: &Prep,
        nr: &NameRec,
        mut f: impl FnMut(u64, bool, Option<&Rec>) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        if p.stopped() {
            return ControlFlow::Break(());
        }
        let need_rec = p.needs_rec();
        if need_rec && p.values_do() {
            // The name's sizes and times beside its list: no record pages.
            for (r, rec) in self.value_rows(p, nr) {
                if p.rec_ok(&rec) {
                    f(r, rec.is_dir, Some(&rec))?;
                }
            }
            return ControlFlow::Continue(());
        }
        let rows: Vec<(u64, bool)> = self
            .list(nr)
            .into_iter()
            .filter(|&(r, d)| p.in_scope(r) && p.kind_ok(d))
            .collect();
        if need_rec {
            let rs: Vec<u64> = rows.iter().map(|x| x.0).collect();
            self.rec_pages(&rs);
        }
        for (r, d) in rows {
            if need_rec {
                let rec = self.record(r);
                if p.rec_ok(&rec) {
                    f(r, d, Some(&rec))?;
                }
            } else {
                f(r, d, None)?;
            }
        }
        ControlFlow::Continue(())
    }

    /// The window of `p`.
    fn window(&self, p: &Prep, c: &Cands) -> Vec<u64> {
        if matches!(p.order.key, SortKey::Attr(_)) {
            // A sorted copy in the order asked for already stops at its own budget.
            return self.plan_window(p, c);
        }
        self.bounded(
            p,
            c,
            None,
            || self.plan_window(p, c),
            |s| self.stretch_window(p, c, s),
        )
    }

    /// `plan` when `p` has no range a sorted copy bounds. Else `plan` with a few pages to
    /// spend, then again with that stretch's pages, and `stretch` with it when even those run
    /// out (at once for `TinyPlan::Stretch`, or when `plan_cost`, what `plan` reads when it
    /// cannot stop early, is more). The cost is then at most about twice the cheaper way's,
    /// however the names and the range meet; a window that fills at once does not look the
    /// stretch up.
    fn bounded<T>(
        &self,
        p: &Prep,
        c: &Cands,
        plan_cost: Option<u64>,
        plan: impl Fn() -> T,
        stretch: impl FnOnce(Stretch) -> T,
    ) -> T {
        let copied = Attr::ALL
            .into_iter()
            .any(|a| p.ranges[a.index()].is_some() && self.copies[a.index()].is_some());
        if !(copied
            && matches!(
                p.plan,
                TinyPlan::Auto | TinyPlan::Blocks | TinyPlan::Stretch
            ))
        {
            return plan();
        }
        if !p.stretch && plan_cost.is_none() {
            if let Some(out) = self.within(p, FIRST_PAGES, &plan) {
                return out;
            }
        }
        let Some(s) = self.stretch(p) else {
            return plan();
        };
        if p.stretch {
            return stretch(s);
        }
        let cost = self.stretch_cost(p, c, s, plan_cost.is_none());
        // What the plan has read already, or would read in all.
        if plan_cost.unwrap_or(FIRST_PAGES) > cost {
            return stretch(s);
        }
        // The pages read before count again (from the cache).
        let again = if plan_cost.is_none() { FIRST_PAGES } else { 0 };
        match self.within(p, cost.saturating_add(again), &plan) {
            Some(out) => out,
            None => stretch(s),
        }
    }

    /// `plan`, unless it reads more than `budget` pages: then it stops early and gives `None`.
    fn within<T>(&self, p: &Prep, budget: u64, plan: &impl Fn() -> T) -> Option<T> {
        p.over.store(false, Relaxed);
        p.budget.store(reads().saturating_add(budget), Relaxed);
        let out = plan();
        p.budget.store(u64::MAX, Relaxed);
        (!p.over.load(Relaxed)).then_some(out)
    }

    /// The narrowest stretch of a sorted copy that holds every row in the query's ranges.
    fn stretch(&self, p: &Prep) -> Option<Stretch> {
        let mut best: Option<Stretch> = None;
        for a in Attr::ALL {
            let (Some((lo, hi)), Some(_)) = (p.ranges[a.index()], &self.copies[a.index()]) else {
                continue;
            };
            let mut cur = CopyCursor::new(self, a, false);
            let from = cur.lower(lo);
            let to = if hi == u64::MAX {
                self.rows
            } else {
                cur.lower(hi + 1)
            }
            .max(from);
            if best.is_none_or(|b| to - from < b.to - b.from) {
                best = Some(Stretch { attr: a, from, to });
            }
        }
        best
    }

    /// About the pages a pass over `s` reads: its copy pages, the candidate name pages its
    /// rows' names fall on, and a record page per row when the record is needed. The copy holds
    /// neither the names nor the flags that a `window` in their order is sorted by. A label's
    /// name is unpacked from its page for each row, which costs `LABEL_PAGES` of the lists'.
    fn stretch_cost(&self, p: &Prep, c: &Cands, s: Stretch, window: bool) -> u64 {
        let n = s.to - s.from;
        let cand_pages = c.pages.as_ref().map_or(self.name_fences.len(), Vec::len) as u64;
        let by_label = window && matches!(p.order.key, SortKey::Label(_));
        let names = if by_label {
            n.min(p.scope_len()).saturating_mul(LABEL_PAGES)
        } else if p.names_any() {
            n.min(cand_pages)
        } else {
            0
        };
        let by_flags = window && p.order.key == SortKey::Flags;
        let recs = if Self::stretch_recs(p, s) || by_flags {
            n.min(self.rows.div_ceil(self.row_sec.per_page()))
        } else {
            0
        };
        let per = self.copies[s.attr.index()]
            .as_ref()
            .map_or(1, PackSec::per_page);
        n / per + 1 + names + recs
    }

    /// Whether a row of stretch `s` needs its record: for ranges besides `s`'s, and flags.
    fn stretch_recs(p: &Prep, s: Stretch) -> bool {
        let mut others = p.ranges;
        others[s.attr.index()] = None;
        others.iter().any(Option::is_some) || p.flags.is_some()
    }

    /// `f` with each match in stretch `s` (by value, ties in tree order), its name, and whether
    /// it is a folder, until it breaks.
    fn stretch_each(
        &self,
        p: &Prep,
        c: &Cands,
        s: Stretch,
        mut f: impl FnMut(u64, u32, bool) -> ControlFlow<()>,
    ) {
        let mut cur = CopyCursor::new(self, s.attr, false);
        cur.bounds(s.from, s.to);
        let mut cache = NameCache::new(self, c);
        let names = p.names_any();
        let recs = Self::stretch_recs(p, s);
        for i in s.from..s.to {
            if i % CHECK_COPY == 0 {
                if p.stopped() {
                    return;
                }
                p.tell(i - s.from, s.to - s.from);
            }
            let (_, row, nid) = cur.get(i);
            let is_dir = nid & COPY_DIR != 0;
            let nid = (nid & !COPY_DIR).min(self.names.saturating_sub(1));
            if row >= self.rows || !p.in_scope(row) || !p.kind_ok(is_dir) {
                continue;
            }
            if names && !cache.ok(self, p, nid) {
                continue;
            }
            if recs && !p.rec_ok(&self.record(row)) {
                continue;
            }
            if f(row, nid, is_dir).is_break() {
                return;
            }
        }
    }

    /// The window of `p`, in an order but an attribute's, from every match in stretch `s`.
    fn stretch_window(&self, p: &Prep, c: &Cands, s: Stretch) -> Vec<u64> {
        if let SortKey::Label(labels) = p.order.key {
            let mut best = ByLabel::new(p, labels);
            self.stretch_each(p, c, s, |r, name, is_dir| {
                if !p.hidden(r) {
                    if !is_dir {
                        best.set_file(&self.name_bytes(name));
                    }
                    best.offer(is_dir, r);
                }
                ControlFlow::Continue(())
            });
            return best.rows();
        }
        let want = p.offset.saturating_add(p.limit);
        let mut heap: BinaryHeap<u128> = BinaryHeap::new();
        self.stretch_each(p, c, s, |r, name, _| {
            if !p.hidden(r) {
                let rec = (p.order.key == SortKey::Flags).then(|| self.record(r));
                keep_best(&mut heap, want, p.key(r, name, rec.as_ref()));
            }
            ControlFlow::Continue(())
        });
        best_rows(p, heap)
    }

    /// The window of `p` the way its plan picks.
    fn plan_window(&self, p: &Prep, c: &Cands) -> Vec<u64> {
        let mut w = Window {
            offset: p.offset,
            limit: p.limit,
            skipped: 0,
            out: Vec::new(),
            hidden: p.hidden,
        };
        let names = p.names_any();
        let small_scope = p.scoped && p.scope_len().saturating_mul(64) < self.rows;
        match p.order.key {
            SortKey::Name
                if p.plan == TinyPlan::Lists || (p.plan == TinyPlan::Auto && !small_scope) =>
            {
                self.names_in_order(p, c, &mut w);
                return w.out;
            }
            SortKey::Label(labels) => {
                let lists = match p.plan {
                    TinyPlan::Lists => true,
                    TinyPlan::Scan => false,
                    TinyPlan::Auto | TinyPlan::Blocks | TinyPlan::Stretch => {
                        !small_scope || self.by_lists(p, c, 8)
                    }
                };
                return self.label_window(p, c, labels, lists);
            }
            SortKey::Tree if names && p.blocks => {
                if let Some(bs) = self.block_cands(p) {
                    self.blocks_in_order(p, bs.as_deref(), &mut w);
                    return w.out;
                }
            }
            _ => {}
        }
        match p.order.key {
            SortKey::Tree
                if !names
                    || match p.plan {
                        TinyPlan::Scan => true,
                        TinyPlan::Lists => false,
                        TinyPlan::Auto | TinyPlan::Blocks | TinyPlan::Stretch => {
                            self.scan_cheaper(p, c, self.row_sec.per_page(), p.scope_len())
                        }
                    } =>
            {
                let mut cache = NameCache::new(self, c);
                self.each_row(p.lo, p.hi, p.order.descending, p.watch, |r, rec| {
                    if r % CHECK_ROWS == 0 && p.stopped() {
                        return ControlFlow::Break(());
                    }
                    if p.rec_ok(rec) && (!names || cache.ok(self, p, rec.name)) {
                        return w.take(r);
                    }
                    ControlFlow::Continue(())
                });
                return w.out;
            }
            SortKey::Attr(a)
                if self.copies[a.index()].is_some()
                    && match p.plan {
                        TinyPlan::Scan => true,
                        TinyPlan::Lists => !names,
                        TinyPlan::Auto | TinyPlan::Blocks | TinyPlan::Stretch => {
                            !small_scope
                                && self.scan_cheaper(
                                    p,
                                    c,
                                    self.copies[a.index()].as_ref().map_or(1, PackSec::per_page),
                                    self.rows,
                                )
                        }
                    } =>
            {
                let budget = (p.plan == TinyPlan::Auto && names).then(|| self.lists_cost(p, c));
                if self.copy_scan(p, c, a, &mut w, budget).is_some() {
                    return w.out;
                }
                return self.heap_window(p, c, true);
            }
            _ => {}
        }
        self.heap_window(p, c, false)
    }

    /// The window from every match, the best `offset + limit` kept; from the lists when
    /// `lists`, else as `each_match` chooses.
    fn heap_window(&self, p: &Prep, c: &Cands, lists: bool) -> Vec<u64> {
        let want = p.offset.saturating_add(p.limit);
        let mut heap: BinaryHeap<u128> = BinaryHeap::new();
        self.each_match(p, c, lists, |r, name, rec| {
            if !p.hidden(r) {
                keep_best(&mut heap, want, p.key(r, name, rec));
            }
            ControlFlow::Continue(())
        });
        best_rows(p, heap)
    }

    /// The window in the order of `labels`, from every match. A label is made from a name's
    /// bytes, and the file has no table of them, so the rows are taken where the bytes are at
    /// hand: from the lists beside the names when `lists`, else from the blocks of the scope,
    /// which hold its rows' names in tree order.
    ///
    /// Equivalence: every match is offered but for the names passed over without reading their
    /// list. All files of a name have one label and all folders another, and the row a name
    /// is judged by is before any of its own, so none of them could enter either.
    fn label_window(&self, p: &Prep, c: &Cands, labels: &'static Labels, lists: bool) -> Vec<u64> {
        let mut best = ByLabel::new(p, labels);
        if lists {
            self.each_name(p, c, false, |np, nr| {
                best.set_file(np.name(nr));
                let may = |is_dir, n| n > 0 && p.kind_ok(is_dir) && best.takes(is_dir, p.lo);
                if !may(false, nr.weight - nr.dirs) && !may(true, nr.dirs) {
                    return ControlFlow::Continue(());
                }
                self.each_of_name(p, nr, |r, is_dir, _| {
                    if !p.hidden(r) {
                        best.offer(is_dir, r);
                    }
                    ControlFlow::Continue(())
                })
            });
            return best.rows();
        }
        let blocks: Vec<u32> = self.blocks_of(p).collect();
        self.each_page(p, self.blocks_at, &blocks, false, |b| {
            let page = self.page(self.blocks_at, b as u64);
            self.each_in_block(b, &page[..], &mut |r, is_dir, name| {
                if !p.in_scope(r) || !p.kind_ok(is_dir) || p.hidden(r) || !p.name_ok(name) {
                    return;
                }
                if !is_dir {
                    best.set_file(name);
                }
                // Its record last: only of a row that would enter.
                if best.takes(is_dir, r) && (!p.ranged() || p.rec_ok(&self.record(r))) {
                    best.offer(is_dir, r);
                }
            });
            ControlFlow::Continue(())
        });
        best.rows()
    }

    /// Names in dictionary order (or backwards), each name's rows in tree order.
    fn names_in_order(&self, p: &Prep, c: &Cands, w: &mut Window) {
        let whole = !p.scoped && !p.ranged();
        self.each_name(p, c, p.order.descending, |_, nr| {
            if whole {
                let n = match p.kind {
                    Kind::Any => nr.weight,
                    Kind::Folders => nr.dirs,
                    Kind::Files => nr.weight - nr.dirs,
                };
                // Pass over a whole name before the window without reading its list.
                if w.skip_whole(n) {
                    return ControlFlow::Continue(());
                }
            }
            if !p.ranged() {
                return self.list_each(nr, |r, d| {
                    if p.in_scope(r) && p.kind_ok(d) {
                        return w.take(r);
                    }
                    ControlFlow::Continue(())
                });
            }
            self.each_of_name(p, nr, |r, _, _| w.take(r))
        });
    }

    /// The blocks that hold the rows of the scope.
    fn blocks_of(&self, p: &Prep) -> Range<u32> {
        let fences = &self.block_fences;
        let from = fences
            .partition_point(|&f| f as u64 <= p.lo)
            .saturating_sub(1) as u32;
        from..fences.partition_point(|&f| (f as u64) < p.hi) as u32
    }

    /// The window of `p` in tree order (or backwards) from the candidate blocks `blocks`
    /// (`None`: all).
    fn blocks_in_order(&self, p: &Prep, blocks: Option<&[u32]>, w: &mut Window) {
        let Range {
            start: from,
            end: to,
        } = self.blocks_of(p);
        let all: Vec<u32>;
        let blocks = match blocks {
            Some(b) => &b[b.partition_point(|&x| x < from)..b.partition_point(|&x| x < to)],
            None => {
                all = (from..to).collect();
                &all
            }
        };
        let back = p.order.descending;
        let ranged = p.ranged();
        let mut hits: Vec<u64> = Vec::new();
        self.each_page(p, self.blocks_at, blocks, back, |b| {
            if ranged && p.stopped() {
                return ControlFlow::Break(());
            }
            let page = self.page(self.blocks_at, b as u64);
            hits.clear();
            self.each_in_block(b, &page[..], &mut |r, d, name| {
                if p.in_scope(r) && p.kind_ok(d) && p.name_ok(name) {
                    hits.push(r);
                }
            });
            if back {
                hits.reverse();
            }
            if ranged {
                self.rec_pages(&hits);
                hits.retain(|&r| p.rec_ok(&self.record(r)));
            }
            hits.iter().try_for_each(|&r| w.take(r))
        });
    }

    /// Rows from the sorted copy of `a`: by value, ties in tree order, both ways.
    /// `None` when it read more than `budget` pages (copy and name pages) before the window
    /// filled; `w` is then partly filled and should be dropped.
    fn copy_scan(
        &self,
        p: &Prep,
        c: &Cands,
        a: Attr,
        w: &mut Window,
        budget: Option<u64>,
    ) -> Option<()> {
        let n = self.rows;
        let mut cur = CopyCursor::new(self, a, p.order.descending);
        // The stretch of the copy inside the attribute's own range.
        let (from, to) = match p.ranges[a.index()] {
            None => (0, n),
            Some((lo, hi)) => (
                cur.lower(lo),
                if hi == u64::MAX { n } else { cur.lower(hi + 1) },
            ),
        };
        cur.bounds(from, to);
        let mut cache = NameCache::new(self, c);
        let names = p.names_any();
        // Ranges other than this attribute's, and the flags, need the record.
        let mut others = p.ranges;
        others[a.index()] = None;
        let rec_needed = others.iter().any(Option::is_some) || p.flags.is_some();
        let mut visit = |cur: &mut CopyCursor, cache: &mut NameCache, i: u64| -> ControlFlow<()> {
            let (_, row, nid) = cur.get(i);
            let is_dir = nid & COPY_DIR != 0;
            let nid = (nid & !COPY_DIR).min(self.names.saturating_sub(1));
            if row >= self.rows || !p.in_scope(row) || !p.kind_ok(is_dir) {
                return ControlFlow::Continue(());
            }
            if names && !cache.ok(self, p, nid) {
                return ControlFlow::Continue(());
            }
            if rec_needed && !p.rec_ok(&self.record(row)) {
                return ControlFlow::Continue(());
            }
            w.take(row)
        };
        // Past this many pages read, the lists are the cheaper way after all (the matches lie
        // deeper in the copy than their number suggested): give up and let the caller use them.
        let over = |cur: &CopyCursor, cache: &NameCache| {
            budget.is_some_and(|b| cur.spent + cache.decoded > b)
        };
        if !p.order.descending {
            for i in from..to {
                if i % CHECK_COPY == 0 {
                    if over(&cur, &cache) {
                        return None;
                    }
                    if p.stopped() {
                        return Some(());
                    }
                    p.tell(i - from, to - from);
                }
                if visit(&mut cur, &mut cache, i).is_break() {
                    return Some(());
                }
            }
            return Some(());
        }
        // Backwards by value, each run of equal values forwards (ties in tree order).
        let mut hi = to;
        while hi > from {
            if p.stopped() {
                return Some(());
            }
            let k = cur.get(hi - 1).0;
            // The run's start: step back a while, then search.
            let mut lo = hi - 1;
            let mut steps = 0;
            while lo > from && steps < 4096 && cur.get(lo - 1).0 == k {
                lo -= 1;
                steps += 1;
            }
            if lo > from && cur.get(lo - 1).0 == k {
                lo = cur.lower(k).max(from);
            }
            for i in lo..hi {
                if visit(&mut cur, &mut cache, i).is_break() {
                    return Some(());
                }
            }
            if over(&cur, &cache) {
                return None;
            }
            p.tell(to - lo, to - from);
            hi = lo;
        }
        Some(())
    }
}

/// Entries `from..to` of the sorted copy of `attr`: every row in the query's range on it.
#[derive(Clone, Copy, Debug)]
struct Stretch {
    attr: Attr,
    from: u64,
    to: u64,
}

/// Keep `k` in `heap` if it is among the `want` smallest seen.
fn keep_best(heap: &mut BinaryHeap<u128>, want: usize, k: u128) {
    if heap.len() < want {
        heap.push(k);
    } else if heap.peek().is_some_and(|&top| k < top) {
        heap.pop();
        heap.push(k);
    }
}

/// The window of `p` from the best keys kept in `heap`.
fn best_rows(p: &Prep, heap: BinaryHeap<u128>) -> Vec<u64> {
    let mut keys = heap.into_vec();
    keys.sort_unstable();
    keys.into_iter()
        .skip(p.offset)
        .take(p.limit)
        .map(|k| p.row_of(k))
        .collect()
}

/// The best rows of a window ordered by label (`SortKey::Label`), in a heap as `keep_best`
/// keeps numbers: by the bytes of the label, which are copied only for a row that enters.
struct ByLabel<'p> {
    p: &'p Prep<'p>,
    labels: &'static Labels,
    want: usize,
    heap: BinaryHeap<(Vec<u8>, u64)>,
    /// The keys of a file of the name at hand (`set_file`) and of any folder.
    keys: [Vec<u8>; 2],
}

impl<'p> ByLabel<'p> {
    fn new(p: &'p Prep<'p>, labels: &'static Labels) -> ByLabel<'p> {
        let mut best = ByLabel {
            p,
            labels,
            want: p.offset.saturating_add(p.limit),
            heap: BinaryHeap::new(),
            keys: Default::default(),
        };
        best.set(true, &[]);
        best
    }

    /// The files offered next are named `name`.
    fn set_file(&mut self, name: &[u8]) {
        self.set(false, name);
    }

    /// Make the key of a label: its bytes folded, so that keys compare as `cmp_labels` does.
    /// For a descending order each byte is turned over and 0xFF put after the last, so that
    /// "b" comes before "a", and "ab" before "a" as well: no turned byte is 0xFF, since no
    /// label holds a zero byte.
    fn set(&mut self, is_dir: bool, name: &[u8]) {
        let label = self.labels.of_name(is_dir, name).iter();
        let key = &mut self.keys[is_dir as usize];
        key.clear();
        if self.p.order.descending {
            key.extend(label.map(|&b| !fold_byte(b)));
            key.push(0xFF);
        } else {
            key.extend(label.map(|&b| fold_byte(b)));
        }
    }

    /// Whether `row`, a folder or a file of the name at hand, would enter the window.
    fn takes(&self, is_dir: bool, row: u64) -> bool {
        self.heap.len() < self.want
            || self.heap.peek().is_some_and(|(key, r)| {
                (self.keys[is_dir as usize].as_slice(), row) < (key.as_slice(), *r)
            })
    }

    fn offer(&mut self, is_dir: bool, row: u64) {
        if self.takes(is_dir, row) {
            if self.heap.len() == self.want {
                self.heap.pop();
            }
            self.heap.push((self.keys[is_dir as usize].clone(), row));
        }
    }

    fn rows(self) -> Vec<u64> {
        let best = self.heap.into_sorted_vec();
        best.into_iter()
            .skip(self.p.offset)
            .map(|(_, row)| row)
            .collect()
    }
}

/// A window being filled in order: the first `offset` rows passed over, then `limit` taken.
struct Window<'a> {
    offset: usize,
    limit: usize,
    skipped: usize,
    out: Vec<u64>,
    hidden: &'a [(u64, u64)],
}

impl Window<'_> {
    fn take(&mut self, r: u64) -> ControlFlow<()> {
        if !self.hidden.is_empty() && hidden_in(self.hidden, r) {
            return ControlFlow::Continue(());
        }
        if self.skipped < self.offset {
            self.skipped += 1;
        } else {
            self.out.push(r);
        }
        if self.out.len() >= self.limit {
            ControlFlow::Break(())
        } else {
            ControlFlow::Continue(())
        }
    }

    /// Pass over `n` rows at once if they all fall before the window.
    fn skip_whole(&mut self, n: u64) -> bool {
        if self.hidden.is_empty() && (self.skipped as u64).saturating_add(n) <= self.offset as u64 {
            self.skipped += n as usize;
            true
        } else {
            false
        }
    }
}
