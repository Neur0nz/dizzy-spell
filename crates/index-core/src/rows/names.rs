//! The conditions tested on names, and the sets of names that pass them.

use super::exec::span;
use super::prepare::Prepared;
use super::query::{check_ext, folded_words, ExtSet, NameMatch, QueryWatch, RowOptions, RowQuery};
use crate::base::Segment;
use crate::chunks::{has_id, ids_in, IdSet};
use crate::delta::dict_rank;
use crate::error::QueryError;
use crate::fold::{contains_ascii_folded, contains_folded, Fold};
use crate::needle::Needle;
use crate::search::Options;
use crate::tree::Directory;
use crate::view::View;
use std::borrow::Cow;
use std::cell::{Cell, OnceCell};

/// With `direct_names`, how many rows a walk tests against the query itself before it scans
/// the dictionary instead: the dictionary's name count divided by this. A direct test reads
/// the name from the dictionary, which is a cache miss, so the budget is kept to a fraction of
/// what scanning for a one- or two-byte query costs. When the budget runs out that fraction
/// was wasted, and that is the most this switch can lose.
const DIRECT_SHARE_SHORT: usize = 64;
/// The same for a query of three bytes or more, whose scan the pre-filter makes much cheaper.
const DIRECT_SHARE_LONG: usize = 512;

/// The name conditions of a query.
#[derive(Clone, Copy)]
pub(super) struct NameTest<'a> {
    pub(super) view: View<'a>,
    pub(super) needle: Option<&'a Needle>,
    pub(super) ext: Option<u32>,
    /// The conditions tested name by name after the scan.
    pub(super) more: Option<&'a More<'a>>,
    pub(super) opt: &'a Options,
    /// Once it is stopped no name passes `more_holds`.
    pub(super) watch: Option<&'a QueryWatch>,
}

/// Name conditions that are not scanned for: tested on each name the scan and the extension
/// leave, once per distinct name rather than once per row.
pub(super) struct More<'q> {
    /// Folded words the name contains, each with whether it is compared with ASCII folding
    /// only (when it is not UTF-8).
    also: Vec<(Vec<u8>, bool)>,
    /// Folded words the name does not contain, likewise.
    not: Vec<(Vec<u8>, bool)>,
    /// `RowQuery::exts`.
    exts: Option<ExtIds>,
    /// `RowQuery::names`: one bit per name ID allowed.
    names: Option<Cow<'q, [u64]>>,
    /// `RowQuery::matches`.
    matches: Option<NameMatch>,
    fold: Fold,
}

impl<'q> More<'q> {
    pub(super) fn new(view: &View<'_>, q: &RowQuery<'q>) -> Result<Option<More<'q>>, QueryError> {
        let more = More {
            also: folded_words(q.also, q.fold)?,
            not: folded_words(q.not, q.fold)?,
            exts: q.exts.map(|set| ExtIds::new(view, &set)).transpose()?,
            names: q.names.map(Cow::Borrowed),
            matches: q.matches.cloned(),
            fold: q.fold,
        };
        let any = more.exts.is_some() || more.names.is_some() || more.tests_bytes();
        Ok(any.then_some(more))
    }

    /// The same conditions with a copy of the set of names, for a holder that outlives the query.
    pub(super) fn into_owned(self) -> More<'static> {
        More {
            also: self.also,
            not: self.not,
            exts: self.exts,
            names: self.names.map(|names| Cow::Owned(names.into_owned())),
            matches: self.matches,
            fold: self.fold,
        }
    }

    /// Whether the sets rule out every name.
    pub(super) fn empty(&self) -> bool {
        self.exts
            .as_ref()
            .is_some_and(|set| !set.outside && set.ids.is_empty())
            || self
                .names
                .as_ref()
                .is_some_and(|names| names.iter().all(|&w| w == 0))
    }

    /// Whether a name's bytes are tested, and not its extension alone.
    #[inline]
    fn tests_bytes(&self) -> bool {
        !self.also.is_empty() || !self.not.is_empty() || self.matches.is_some()
    }

    #[inline]
    pub(super) fn holds(&self, view: &View<'_>, id: u32) -> bool {
        if self.names.as_ref().is_some_and(|names| !has_id(names, id)) {
            return false;
        }
        if self
            .exts
            .as_ref()
            .is_some_and(|set| !set.admits(view.ext_of(id)))
        {
            return false;
        }
        if !self.tests_bytes() {
            return true;
        }
        let name = view.name(id);
        let has = |(w, plain): &(Vec<u8>, bool)| {
            if *plain {
                contains_ascii_folded(&name, w)
            } else {
                contains_folded(&name, w, self.fold)
            }
        };
        self.also.iter().all(has)
            && !self.not.iter().any(has)
            && self.matches.as_ref().is_none_or(|m| m.holds(&name))
    }
}

impl<'a> NameTest<'a> {
    /// How many rows a walk tests against the query itself before it scans the dictionary.
    pub(super) fn direct_budget(&self) -> usize {
        self.view.base.names.dictionary().names()
            / if self.needle.is_some_and(|nd| nd.len() > 2) {
                DIRECT_SHARE_LONG
            } else {
                DIRECT_SHARE_SHORT
            }
    }

    pub(super) fn any(&self) -> bool {
        self.needle.is_some() || self.ext.is_some() || self.more.is_some()
    }

    /// The set of names the query is limited to, if any (`RowQuery::names`).
    fn chosen(&self) -> Option<&'a [u64]> {
        self.more.and_then(|m| m.names.as_deref())
    }

    /// Whether the query is no longer wanted.
    #[inline]
    pub(super) fn stopped(&self) -> bool {
        self.watch.is_some_and(QueryWatch::stopped)
    }

    /// Whether name `id` passes the conditions tested after the scan.
    #[inline]
    fn more_holds(&self, id: u32) -> bool {
        self.more
            .is_none_or(|m| !self.stopped() && m.holds(&self.view, id))
    }

    /// Whether name `id` satisfies the conditions, by the plain definition.
    pub(super) fn matches(&self, id: u32) -> bool {
        self.ext.is_none_or(|e| self.view.ext_of(id) == e)
            && self.needle.is_none_or(|nd| nd.matches(&self.view.name(id)))
            && self.more_holds(id)
    }

    /// The new names that satisfy the conditions, in rank order.
    pub(super) fn new_matches(&self) -> Vec<u32> {
        self.fresh_names().collect()
    }

    /// The new names that satisfy the conditions, in rank order, read lazily from the order
    /// the settled new names keep, so that a stream stopped early pays only for what it read.
    /// With a needle the new names are scanned first; a few matches are sorted by rank, many
    /// are read through the order with a bitset. Equivalence: both give the matches sorted by
    /// rank.
    fn fresh_names(&self) -> Box<dyn Iterator<Item = u32> + '_> {
        let Some(names) = self.view.names.filter(|n| n.len() > 0) else {
            return Box::new(std::iter::empty());
        };
        debug_assert!(names.is_settled(names.first + names.len() - 1));
        let ext = self.ext;
        let this = *self;
        let wanted =
            move |id: u32| ext.is_none_or(|e| names.ext_of(id) == e) && this.more_holds(id);
        let Some(nd) = self.needle else {
            return Box::new(names.in_order().filter(move |&id| wanted(id)));
        };
        let mut ids = names.matching(nd, self.opt);
        ids.retain(|&id| wanted(id));
        if ids.len() < names.len() as usize / 16 {
            ids.sort_unstable_by_key(|&id| names.rank(id));
            return Box::new(ids.into_iter());
        }
        let first = names.first;
        let mut hit = IdSet::with_ids(names.len() as usize);
        hit.extend(ids.into_iter().map(|id| id - first));
        Box::new(names.in_order().filter(move |&id| hit.contains(id - first)))
    }

    /// Call `f` with every name that satisfies the conditions and has a living entry, and the
    /// number of its living entries, in rank order, until it returns `false`. Dictionary names
    /// come from the scan, new names from scanning their chunks, merged by rank.
    pub(super) fn for_each(&self, f: &mut impl FnMut(u32, u64) -> bool) {
        self.each(false, f)
    }

    /// As `for_each`, for a caller that reads every name: a long dictionary scan may be split
    /// across cores.
    pub(super) fn for_each_whole(&self, f: &mut impl FnMut(u32, u64) -> bool) {
        self.each(true, f)
    }

    fn each(&self, whole: bool, f: &mut impl FnMut(u32, u64) -> bool) {
        let names = &self.view.base.names;
        // Generic rather than `dyn`, so the scan inlines the callback.
        fn scan<G: FnMut(u32) -> bool>(
            names: &crate::NameIndex,
            opt: &Options,
            whole: bool,
            nd: &Needle,
            g: &mut G,
        ) {
            if whole {
                names.for_each_match_whole(nd, opt, g)
            } else {
                names.for_each_match(nd, opt, 0, g)
            }
        }
        let exts = names.extensions();
        let dict_names = names.dictionary().names() as u32;
        let mut fresh = self.fresh_names().peekable();
        let view = self.view;
        if fresh.peek().is_none() {
            // No new name matches: the dictionary's names alone, as a plain loop.
            let wrong_ext =
                |id: u32| self.ext.is_some_and(|e| exts.of_name(id) != e) || !self.more_holds(id);
            match self.needle {
                Some(nd) => scan(names, self.opt, whole, nd, &mut |id| {
                    wrong_ext(id) || {
                        let w = view.weight(id);
                        w == 0 || f(id, w)
                    }
                }),
                None => {
                    let mut one = |id: u32| {
                        if !self.more_holds(id) {
                            return true;
                        }
                        let w = view.weight(id);
                        w == 0 || f(id, w)
                    };
                    match self.chosen() {
                        // A chosen set of names: only its members, not every name.
                        Some(chosen) => {
                            ids_in(chosen).take_while(|&id| id < dict_names).all(|id| {
                                self.ext.is_some_and(|e| exts.of_name(id) != e) || one(id)
                            });
                        }
                        // The names with the extension, found by scanning the extension IDs.
                        None => exts.each_name_with(self.ext, one),
                    }
                }
            }
            return;
        }
        let mut stopped = false;
        let emit = |id: u32, f: &mut dyn FnMut(u32, u64) -> bool| {
            let w = view.weight(id);
            w == 0 || f(id, w)
        };
        let mut dict_name = |id: u32| -> bool {
            if self.ext.is_some_and(|e| exts.of_name(id) != e) || !self.more_holds(id) {
                return true;
            }
            while let Some(&n) = fresh.peek().filter(|&&n| view.rank(n) < dict_rank(id)) {
                if !emit(n, f) {
                    stopped = true;
                    return false;
                }
                fresh.next();
            }
            if !emit(id, f) {
                stopped = true;
                return false;
            }
            true
        };
        match self.needle {
            Some(nd) => scan(names, self.opt, whole, nd, &mut dict_name),
            None => {
                match self.chosen() {
                    Some(chosen) => ids_in(chosen)
                        .take_while(|&id| id < dict_names)
                        .all(dict_name),
                    None => (0..dict_names).all(dict_name),
                };
            }
        }
        if stopped {
            return;
        }
        for id in fresh {
            if !emit(id, f) {
                return;
            }
        }
    }

    /// Every matching name with a living entry, in rank order, and the entries behind them.
    /// A stop is not looked for here, only where a name is tested (`more_holds`): the scan
    /// alone is short, and a look at each name it finds made it 3% longer.
    pub(super) fn all(&self) -> (Vec<u32>, u64) {
        let mut ids: Vec<u32> = Vec::new();
        let mut weight = 0u64;
        self.for_each_whole(&mut |id, w| {
            weight += w;
            ids.push(id);
            true
        });
        (ids, weight)
    }

    /// The names in `ids` as a set, with room for every name.
    pub(super) fn set(&self, ids: &[u32]) -> IdSet {
        let mut set = IdSet::with_ids(self.view.name_count() as usize);
        set.extend(ids.iter().copied());
        set
    }
}

/// A set of extensions (`ExtSet`) by their IDs.
pub(super) struct ExtIds {
    ids: IdSet,
    /// Whether the set is the names outside it.
    outside: bool,
}

impl ExtIds {
    pub(super) fn new(view: &View<'_>, set: &ExtSet<'_>) -> Result<ExtIds, QueryError> {
        let mut ids = IdSet::default();
        for e in set.exts {
            check_ext(e)?;
            ids.extend(view.find_ext(e));
        }
        Ok(ExtIds {
            ids,
            outside: set.outside,
        })
    }

    /// Whether a name whose extension has this ID (`NO_EXT` without one) is in the set.
    #[inline]
    pub(super) fn admits(&self, ext: u32) -> bool {
        self.ids.contains(ext) != self.outside
    }
}

/// Which names match, for testing rows as they are walked.
pub(super) enum Names<'a> {
    All,
    /// These.
    Set(IdSet),
    /// These, borrowed: what each lane of a walk split across threads tests.
    Shared(&'a IdSet),
    /// Test each row's name against the query itself, for at most `left` more rows. When that
    /// runs out the dictionary is scanned once into `found`, which answers from then on; a walk
    /// then becomes `Set`. The count is a cell so that rows tested through a shared reference,
    /// run rows among them, are counted too.
    Direct {
        test: NameTest<'a>,
        left: Cell<usize>,
        found: OnceCell<IdSet>,
    },
}

impl<'a> Names<'a> {
    pub(super) fn direct(test: NameTest<'a>, left: usize) -> Names<'a> {
        Names::Direct {
            test,
            left: Cell::new(left),
            found: OnceCell::new(),
        }
    }

    /// The names of a `Direct` whose budget has run out.
    fn scanned<'b>(test: &NameTest<'_>, found: &'b OnceCell<IdSet>) -> &'b IdSet {
        found.get_or_init(|| test.set(&test.all().0))
    }

    /// Turn a `Direct` into the `Set` it stands for, scanning unless that is done.
    pub(super) fn settle(&mut self) {
        if let Names::Direct { test, found, .. } = self {
            Names::scanned(test, found);
            *self = Names::Set(found.take().expect("just scanned"));
        }
    }

    /// Run rows and base rows each get a whole budget: called between the two, whichever comes
    /// first. The rows of one say nothing about how many of the other will be tested, and a
    /// budget's worth of direct tests costs a fraction of a scan; so at most two budgets are
    /// spent before a scan.
    pub(super) fn refill(&mut self) {
        if let Names::Direct { test, left, found } = self {
            if found.get().is_none() {
                left.set(test.direct_budget());
            }
        }
    }

    /// Keep the rows of `sel` whose name matches. `folders` is the base's directory when every
    /// row of `sel` is a folder row: then, with the row side on disk, each name comes from
    /// the directory (resident) instead of a page of name IDs.
    pub(super) fn retain(
        &mut self,
        seg: &Segment,
        sel: &mut Vec<u32>,
        folders: Option<&Directory>,
    ) {
        if let Some(ids) = seg.name_ids.ram() {
            // In RAM: the name of a row is one load.
            return self.retain_by(sel, |r| ids[r as usize]);
        }
        if let Some(ids) = seg.name_ids.fixed() {
            // Packed in RAM: a word read and a shift.
            return self.retain_by(sel, |r| ids.get(r as usize));
        }
        let mut c = seg.name_ids.cursor();
        match folders {
            // On disk, and every row a folder row: names from the resident directory.
            Some(dir) => self.retain_by(sel, |r| match seg.dir_id_at(r).and_then(|f| dir.get(f)) {
                Some(e) => e.name,
                None => c.get(r as usize),
            }),
            None => self.retain_by(sel, |r| c.get(r as usize)),
        }
    }

    #[inline(always)]
    fn retain_by(&mut self, sel: &mut Vec<u32>, mut name: impl FnMut(u32) -> u32) {
        if let Names::Direct { test, left, found } = self {
            if found.get().is_none() && sel.len() <= left.get() {
                left.set(left.get() - sel.len());
                sel.retain(|&r| test.matches(name(r)));
                return;
            }
            self.settle();
        }
        match self {
            Names::All => {}
            Names::Set(set) => sel.retain(|&r| set.contains(name(r))),
            Names::Shared(set) => sel.retain(|&r| set.contains(name(r))),
            Names::Direct { .. } => unreachable!("settled above"),
        }
    }

    /// Whether one name matches.
    pub(super) fn test(&self, id: u32) -> bool {
        match self {
            Names::All => true,
            Names::Set(set) => set.contains(id),
            Names::Shared(set) => set.contains(id),
            Names::Direct { test, left, found } => {
                if found.get().is_none() && left.get() > 0 {
                    left.set(left.get() - 1);
                    return test.matches(id);
                }
                Names::scanned(test, found).contains(id)
            }
        }
    }
}

/// The matching name IDs, for expanding through the lists, in rank order.
pub(super) enum Ids {
    /// Every name: the dictionary's `0..n` with these new names merged in by rank.
    All(u32, Vec<u32>),
    /// These.
    Some(Vec<u32>),
}

impl Ids {
    /// Call `f` for each ID, in rank order or its reverse, until it returns `false`.
    pub(super) fn each(&self, view: &View<'_>, backwards: bool, f: &mut impl FnMut(u32) -> bool) {
        match self {
            Ids::All(n, fresh) => {
                // Merge the two rank-ordered lists, from either end.
                let (mut i, mut j) = (0usize, 0usize);
                let (n, m) = (*n as usize, fresh.len());
                while i < n || j < m {
                    let (d, x) = if backwards {
                        (
                            (i < n).then(|| (n - 1 - i) as u32),
                            (j < m).then(|| fresh[m - 1 - j]),
                        )
                    } else {
                        ((i < n).then_some(i as u32), (j < m).then(|| fresh[j]))
                    };
                    let take_dict = match (d, x) {
                        (Some(d), Some(x)) => (dict_rank(d) < view.rank(x)) != backwards,
                        (Some(_), None) => true,
                        _ => false,
                    };
                    let id = if take_dict {
                        i += 1;
                        d.expect("a dictionary name is left")
                    } else {
                        j += 1;
                        x.expect("a new name is left")
                    };
                    if !f(id) {
                        return;
                    }
                }
            }
            Ids::Some(v) => {
                for i in span(0, v.len(), backwards) {
                    if !f(v[i]) {
                        return;
                    }
                }
            }
        }
    }
}

/// The IDs of the names that hold `word` and have a living entry (a bench probe's question).
pub(crate) fn names_holding(
    view: &View<'_>,
    word: &[u8],
    fold: Fold,
    opt: &RowOptions,
) -> Result<Vec<u32>, QueryError> {
    let part = crate::needle::needle_part(word, fold);
    let entire = [word];
    let q = RowQuery {
        text: Some(part),
        fold,
        also: if part.len() < word.len() {
            &entire
        } else {
            &[]
        },
        ..RowQuery::default()
    };
    let prepared = Prepared::new(view, &q)?;
    Ok(prepared.test(view, &opt.names).all().0)
}

/// Which names match, for `filtered_tab_totals`'s lanes: like `Names::Direct`, each row's name
/// is tested against the query itself while a budget shared by the lanes lasts, and then the
/// dictionary is scanned once into a set that every lane reads.
pub(super) struct SharedNames<'a> {
    pub(super) test: NameTest<'a>,
    /// Off when every name matches.
    pub(super) any: bool,
    pub(super) left: std::sync::atomic::AtomicUsize,
    pub(super) found: std::sync::OnceLock<IdSet>,
}

impl SharedNames<'_> {
    fn found(&self) -> &IdSet {
        self.found.get_or_init(|| self.test.set(&self.test.all().0))
    }

    /// Take `n` direct tests from the budget, if it holds them and no set is built yet.
    fn take(&self, n: usize) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        self.found.get().is_none()
            && self
                .left
                .try_update(Relaxed, Relaxed, |left| left.checked_sub(n))
                .is_ok()
    }

    /// Keep the rows of `sel` whose name matches.
    pub(super) fn retain(&self, seg: &Segment, sel: &mut Vec<u32>) {
        if !self.any || sel.is_empty() {
            return;
        }
        if self.take(sel.len()) {
            let mut c = seg.name_ids.cursor();
            sel.retain(|&r| self.test.matches(c.get(r as usize)));
        } else {
            let found = self.found();
            let mut c = seg.name_ids.cursor();
            sel.retain(|&r| found.contains(c.get(r as usize)));
        }
    }

    pub(super) fn test(&self, id: u32) -> bool {
        if !self.any {
            true
        } else if self.take(1) {
            self.test.matches(id)
        } else {
            self.found().contains(id)
        }
    }
}
