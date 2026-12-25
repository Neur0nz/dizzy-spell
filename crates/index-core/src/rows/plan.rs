//! Choosing between the walk and the lists, and running the query.

use super::ahead::Ahead;
use super::exec::{Exec, PlainOrder, ScopeTest};
use super::labels::LabelRanks;
use super::names::{Ids, NameTest, Names};
use super::prepare::Prepared;
use super::query::{Expand, Order, RowHits, RowOptions, RowQuery, SortKey};
use super::sink::{Best, Collect, Compact, Packed, Sink, Wide};
use super::tabs::folder_total;
use crate::base::{Layout, Span, ROOT};
use crate::error::QueryError;
use crate::tree::FolderId;
use crate::view::{Hit, View};
use crate::within::FolderSet;
use std::cell::{Cell, OnceCell};

// The cost estimates behind `Expand::Auto`, in units of one row visited by a walk. They were
// set from measurements on one machine and only choose between paths that return the same rows.

/// Finding one name's rows in one segment's list.
const LOOKUP_COST: u64 = 12;
/// Taking one row from a list when nothing else about the row is read.
const LISTED_ROW_COST: u64 = 4;
/// Taking one row from a list and reading a column for it: a random read where a walk reads
/// in sequence.
const LISTED_READ_COST: u64 = 48;
/// How much more the lists cost under a range filter than an even spread of the passing rows
/// would make them (see `Planner::name_order_pays`).
const LISTED_CLUSTER: f64 = 2.0;
/// The most subtrees a folder set may have to be walked as their stretches (see `Reach::new`):
/// each costs a search of the order map, and each of its spans a lookup per name the lists
/// expand.
const UNION_ANCHORS: usize = 4096;
/// The most subtrees walked as stretches when the lists are likely to be read (see `Reach::new`).
const UNION_SPANS_WITH_NAMES: usize = 16;

pub(crate) fn run(
    view: &View<'_>,
    q: &RowQuery<'_>,
    opt: &RowOptions,
) -> Result<RowHits, QueryError> {
    run_with(view, q, opt, None, None)
}

/// A row's sort key from its handle, for `run_ranked`.
pub(crate) type Rank<'r> = dyn Fn(Hit) -> u64 + Sync + 'r;

/// `run` in tree order with each matching row keyed by `rank` instead: the window is of the
/// rows with the smallest keys, equal keys in tree order, and the total is `run`'s. The rows
/// are offered as a walk or the lists find them and the best `offset + limit` kept, so no list of
/// every match is kept, however many there are. `q.order` must be tree order, ascending.
///
/// Equivalence: every matching row is offered with its place, which orders rows as tree
/// order does whichever way they arrive (`Collect::Best` and `Collect::Everything` sort by
/// it), so the sink keeps the best `offset + limit` by (key, place), which is the window of
/// the matching rows in tree order stably sorted by key. The total does not depend on how the
/// rows are collected.
pub(crate) fn run_ranked(
    view: &View<'_>,
    q: &RowQuery<'_>,
    opt: &RowOptions,
    rank: &Rank<'_>,
) -> Result<RowHits, QueryError> {
    debug_assert_eq!(
        q.order,
        Order {
            key: SortKey::Tree,
            descending: false
        }
    );
    run_with(view, q, opt, Some(rank), None)
}

/// What `run_visit` calls with each matching row, from any of the walk's threads.
pub(super) type Visit<'r> = dyn Fn(Hit) + Sync + 'r;

/// Call `visit` once with every row that matches `q`, in no order and possibly from several
/// threads at once, and give how many there were. The window and the order of `q` are ignored.
/// No list of the matches is kept, however many there are. Once `q.watch` is stopped the rest
/// are passed over, and the count means nothing.
///
/// Equivalence: the rows are those a query for every row collects (`Collect::Everything`),
/// each handed to `visit` where it would have been added to the list.
pub(crate) fn run_visit(
    view: &View<'_>,
    q: &RowQuery<'_>,
    opt: &RowOptions,
    visit: &Visit<'_>,
) -> Result<u64, QueryError> {
    let mut q = *q;
    q.order = Order {
        key: SortKey::Tree,
        descending: false,
    };
    q.offset = 0;
    q.limit = usize::MAX;
    q.want_total = true;
    let hits = run_with(view, &q, opt, None, Some(visit))?;
    Ok(hits.total.unwrap_or(0))
}

fn run_with(
    view: &View<'_>,
    q: &RowQuery<'_>,
    opt: &RowOptions,
    rank: Option<&Rank<'_>>,
    visit: Option<&Visit<'_>>,
) -> Result<RowHits, QueryError> {
    // Every field is checked before anything is answered, so an invalid query is an error
    // whatever else it asks for.
    let prepared = Prepared::new(view, q)?;
    let nothing = RowHits {
        total: q.want_total.then_some(0),
        rows: Vec::new(),
    };
    if q.limit == 0 && !q.want_total {
        return Ok(nothing);
    }
    let layout = view.layout();
    let Some((scope, within)) = scope_of(&layout, prepared.scope, q.within) else {
        return Ok(nothing);
    };
    if prepared.impossible() {
        return Ok(nothing);
    }
    let test = prepared.test(view, &opt.names);
    let filter = prepared.filter;
    let narrowed = scope.is_some() || within.is_some();
    if opt.folder_table && q.limit == 0 && q.want_total && !narrowed && !filter.ranged() {
        if let Some(total) = folder_total(view, &test, filter.kind) {
            return Ok(RowHits {
                total: Some(total),
                rows: Vec::new(),
            });
        }
    }
    let key = q.order.key;
    let lists_likely = test.needle.is_some() || (key == SortKey::Name && q.limit > 0);
    let reach = Reach::new(view, opt, scope, within, lists_likely);
    let scope_known = reach.test.is_none() && within.is_none();
    let labels = match key {
        SortKey::Label(labels) if q.limit > 0 => Some(LabelRanks::new(view, labels)),
        _ => None,
    };
    let exec = Exec {
        base: view.base,
        view: *view,
        layout,
        filter,
        order: q.order,
        opt,
        spans: reach.spans,
        scope_ranges: reach.ranges,
        stretch: reach.stretch,
        scope_test: reach.test,
        within,
        labels: labels.as_ref(),
        rank,
        visit,
        watch: q.watch,
        plain: (!opt.order_map).then(|| PlainOrder::new(view)),
        by_name: OnceCell::new(),
        left: OnceCell::new(),
        hints: (0..view.base.segments.len())
            .map(|_| Cell::new(0))
            .collect(),
    };
    let planner = Planner {
        exec: &exec,
        q,
        test,
        in_scope: reach.rows,
        narrowed,
        totals: Totals::new(&exec, q, &test, scope_known, narrowed),
    };
    let (candidates, name_order_pays) = planner.name_order_pays();
    // Rows arrive in tree order, name by name or in a walk, only through the order map.
    let stream = key == SortKey::Name
        && opt.early_exit
        && opt.order_map
        && !q.order.descending
        && match opt.expand {
            Expand::Lists => true,
            Expand::Rows => false,
            Expand::Auto => name_order_pays,
        };
    if stream {
        return Ok(planner.stream());
    }
    let (rows, weight) = planner.choose(candidates, name_order_pays);
    // Lists produce rows in name order and a walk produces them in tree order, when the order
    // map puts them so. Rows ranked by key arrive in any order, each with its place.
    let arrive_by = match rows {
        Rows::Ids(_) => SortKey::Name,
        Rows::Walk(_) => SortKey::Tree,
    };
    let ordered =
        opt.early_exit && opt.order_map && rank.is_none() && visit.is_none() && key == arrive_by;
    let collect = Gather {
        exec: &exec,
        rows,
        ordered,
        backwards: ordered && q.order.descending,
        skip: q.offset,
        limit: q.limit,
        can_stop: planner.totals.can_stop,
        // Every row is wanted by `visit`: none may be left out as out of the window's reach.
        top_k: opt.top_k && visit.is_none(),
        ranked: rank.is_some(),
    };
    // A base row's handle can be found again from its tree index, so with no runs and tree
    // order from the order map the sink keeps the compact element.
    let (hits, seen) = if view.runs.is_empty() && opt.order_map {
        collect.run::<Compact>(|exec, c| exec.compact_hit(c.1))
    } else {
        collect.run::<Wide>(|_, w| w.2)
    };
    Ok(RowHits {
        total: planner.total(weight, seen),
        rows: hits.into_iter().map(Hit).collect(),
    })
}

/// The scope and the folder set left to apply once a folder set of one subtree is taken as a
/// scope, with every fast path a scope has. `None` when no folder can be in both.
#[allow(clippy::type_complexity)]
fn scope_of<'q>(
    layout: &Layout<'_>,
    mut scope: Option<FolderId>,
    mut within: Option<&'q FolderSet>,
) -> Option<(Option<FolderId>, Option<&'q FolderSet>)> {
    if let Some(set) = within {
        match set.anchors() {
            [] => return None,
            &[f] if f != ROOT && set.subtrees() && layout.tree.dir.get(f).is_some() => {
                within = None;
                match scope {
                    None => scope = Some(f),
                    Some(s) if layout.beneath_plain(f, s) => scope = Some(f),
                    Some(s) if layout.beneath_plain(s, f) => {}
                    Some(_) => return None,
                }
            }
            _ => {}
        }
    }
    Some((scope, within))
}

/// The rows a query's scope lets it look at.
struct Reach {
    /// These four are `Exec`'s `spans`, `scope_ranges`, `stretch` and `scope_test`.
    spans: Vec<Span>,
    ranges: Option<Vec<(u64, u64)>>,
    stretch: Option<(u64, u64)>,
    test: Option<ScopeTest>,
    /// Living rows in scope.
    rows: u64,
}

impl Reach {
    fn new(
        view: &View<'_>,
        opt: &RowOptions,
        scope: Option<FolderId>,
        within: Option<&FolderSet>,
        lists_likely: bool,
    ) -> Reach {
        // The scope as places: the folder's stretch of tree order. With `scope_rows` it is
        // applied as the ranges the order map gives for that stretch; otherwise every range is
        // visited and each row's folder tested. With the order map off, everything comes from
        // parents and names.
        let layout = view.layout();
        let order = &layout.tree.order;
        let stretch = scope.filter(|_| opt.order_map).map(|f| {
            layout
                .stretch(f, opt.subtree_hint)
                .expect("a living folder")
        });
        let spans_of = |a: u64, b: u64| -> Vec<Span> {
            order.ranges(a, b).filter_map(|r| layout.span(&r)).collect()
        };
        // A folder set of few subtrees and no scope: the subtrees' stretches, in tree order,
        // are visited instead of every range, as a scope's stretch is. Their rows are still
        // tested against the set (run rows are merged from every piece), so this only leaves
        // out rows outside it. Equivalence: the subtrees of the anchors are exactly the set's
        // folders, and do not overlap.
        let union: Option<Vec<(u64, u64)>> = match within {
            Some(set)
                if scope.is_none()
                    && opt.order_map
                    && opt.scope_rows
                    && set.anchors().len() <= UNION_ANCHORS
                    // The root's stretch is the whole tree, in as many ranges as it has places:
                    // nothing to leave out, and every range a lookup per name.
                    && !set.anchors().contains(&ROOT) =>
            {
                let mut v: Vec<(u64, u64)> = set
                    .anchors()
                    .iter()
                    .filter_map(|&f| layout.stretch(f, opt.subtree_hint))
                    .collect();
                v.sort_unstable();
                Some(v)
            }
            _ => None,
        };
        // The lists find a name's rows at a lookup per span, so many spans cost more than
        // testing each listed row's folder: with a word to find, or a window in name order
        // (names taken in order from the lists), few stretches only. Otherwise every row in the
        // set is visited either way (extensions alone pass most names), and the stretches leave
        // out the others.
        let union = union.filter(|v| !lists_likely || v.len() <= UNION_SPANS_WITH_NAMES);
        let stretches: Option<Vec<(u64, u64)>> = stretch.map(|st| vec![st]).or(union);
        let scope_ranges: Option<Vec<(u64, u64)>> = stretches.as_ref().map(|v| {
            v.iter()
                .flat_map(|&(s, e)| order.ranges(s, e))
                .map(|r| (r.pos, r.pos + r.len as u64))
                .collect()
        });
        // Living rows of a span: its rows minus the dead ones, from the per-chunk counts or one
        // by one.
        let living = |sp: &Span| -> u64 {
            let n = (sp.b - sp.a) as u64;
            match view.dead(sp.seg) {
                None => n,
                Some(d) if opt.dead_counts => n - d.count_in(sp.a, sp.b) as u64,
                Some(d) => n - d.count_in_plain(sp.a, sp.b) as u64,
            }
        };
        let scope_spans: Option<Vec<Span>> = stretches
            .as_ref()
            .map(|v| v.iter().flat_map(|&(s, e)| spans_of(s, e)).collect());
        let rows = match (&scope_spans, &scope_ranges) {
            (Some(spans), Some(ranges)) => {
                let base_rows: u64 = spans.iter().map(living).sum();
                let run_rows: u64 = view
                    .runs
                    .iter()
                    .map(|(run, dead)| {
                        ranges
                            .iter()
                            .map(|&(a, b)| {
                                let r = run.rows_in(a, b);
                                let n = (r.end - r.start) as u64;
                                n - if opt.dead_counts {
                                    dead.count_in(r.start, r.end)
                                } else {
                                    dead.count_in_plain(r.start, r.end)
                                } as u64
                            })
                            .sum::<u64>()
                    })
                    .sum();
                base_rows + run_rows
            }
            _ => view.living(),
        };
        let spans: Vec<Span> = if !opt.order_map {
            view.base
                .segments
                .iter()
                .enumerate()
                .filter(|(_, seg)| seg.rows() > 0)
                .map(|(s, seg)| Span {
                    seg: s as u32,
                    a: 0,
                    b: seg.rows(),
                    g: 0,
                    place: 0,
                    folder: 0,
                })
                .collect()
        } else {
            match scope_spans {
                Some(spans) if opt.scope_rows => spans,
                _ => spans_of(0, order.folders()),
            }
        };
        let scope_test = match (scope, stretch) {
            (None, _) => None,
            (Some(_), Some(_)) if opt.scope_rows => None,
            (Some(_), Some((s, e))) => Some(ScopeTest::Places(s, e)),
            (Some(f), None) => Some(ScopeTest::Plain(f)),
        };
        Reach {
            spans,
            ranges: scope_ranges.filter(|_| scope_test.is_none()),
            stretch,
            test: scope_test,
            rows,
        }
    }
}

/// What is known of a query's total before any row is looked at.
struct Totals {
    /// It is every row in scope.
    by_scope: bool,
    /// It is the entry counts of the matching names.
    by_weight: bool,
    /// Whether the query may leave matching rows unseen.
    can_stop: bool,
    /// How many names match and how many entries they stand for, when a count table knows.
    table: Option<(u64, u64)>,
}

impl Totals {
    fn new(
        exec: &Exec<'_>,
        q: &RowQuery<'_>,
        test: &NameTest<'_>,
        scope_known: bool,
        narrowed: bool,
    ) -> Totals {
        // With no filter on rows: every row in scope when there is no name condition, and the
        // entry counts of the matching names when there is no scope.
        let by_scope = !exec.filter.any() && !test.any() && scope_known;
        let by_weight = !exec.filter.any() && test.any() && !narrowed;
        Totals {
            by_scope,
            by_weight,
            can_stop: exec.opt.early_exit && (!q.want_total || by_scope || by_weight),
            table: match (test.needle, test.ext, test.more) {
                (Some(nd), None, None) => exec.view.table_counts(nd, &exec.opt.names),
                _ => None,
            },
        }
    }
}

/// Choosing how one query is answered.
struct Planner<'a, 'b> {
    exec: &'b Exec<'a>,
    q: &'b RowQuery<'b>,
    test: NameTest<'a>,
    /// Living rows in scope.
    in_scope: u64,
    /// The query has a scope or a folder set.
    narrowed: bool,
    totals: Totals,
}

impl<'a> Planner<'a, '_> {
    /// The total to answer with, `seen` matching rows having been counted. `weight` is the
    /// entries behind the matching names, known once every one of them has been seen.
    fn total(&self, weight: Option<u64>, seen: u64) -> Option<u64> {
        if !self.q.want_total {
            None
        } else if !self.totals.can_stop {
            Some(seen)
        } else if self.totals.by_scope {
            Some(self.in_scope)
        } else {
            Some(weight.expect("every matching name was seen"))
        }
    }

    /// How many rows a walk visits, and whether taking names in order from the lists costs
    /// less than that walk.
    fn name_order_pays(&self) -> (u64, bool) {
        let (exec, in_scope) = (self.exec, self.in_scope);
        let rows = exec.view.living();
        let names = exec.base.names.dictionary().names();
        let keep = self.q.offset.saturating_add(self.q.limit) as u64;
        // Name order straight from the lists: names are taken in rank order and expanded one by
        // one, so the window fills without any name beyond it being looked at. Under a scope
        // only one name in `rows / in_scope` has a row to give, so it pays while that many
        // names per window row are fewer than the rows a walk of the scope would visit. A range
        // filter thins the rows by an unknown amount; under a scope the walk is then the
        // bounded choice.
        //
        // With a range filter and `zone_maps`, a walk visits only the blocks whose headers
        // overlap the ranges (`candidates` rows), while the lists read a column at random for
        // each row until `keep` rows pass, about `keep / share` rows where `share` is the part
        // of all rows that passes: `candidates / rows` times the part of the candidates that
        // passes, which a sample of candidate blocks estimates. So the lists pay while `keep /
        // share` random reads cost less than `candidates` rows walked. A filter that few blocks
        // can hold, `size:>1gb` say, is walked; before this the lists read the size of every
        // row looking for it.
        //
        // Two more terms. Each name the lists take costs a lookup in every span, and
        // `keep / share` rows come from about `names / rows` as many names. And a walk whose
        // rows need no order is split across `lanes` threads (`Exec::walk_lanes`), which
        // divides its cost. The rows a filter passes cluster by name (copies of one file share
        // a size and a date), so the lists meet them less evenly than the sample of blocks
        // suggests: at 20M `dm:2025` took 41 ms streamed against 3.6 ms walked, so the lists'
        // estimate is doubled.
        let has_ranges = exec.filter.ranges.iter().any(Option::is_some);
        let (candidates, pays) = if has_ranges && exec.opt.zone_maps {
            let (c, passing) = exec.zone_estimate();
            let walked = (c as f64) * (c as f64) * passing / exec.walk_lanes_for(c) as f64;
            let per_row = LISTED_READ_COST as f64
                + (exec.spans.len() as u64 * LOOKUP_COST) as f64 * names as f64
                    / rows.max(1) as f64;
            (
                c,
                walked > LISTED_CLUSTER * per_row * (keep as f64) * (rows as f64),
            )
        } else {
            (in_scope, keep.saturating_mul(rows) <= in_scope * in_scope)
        };
        let pays = pays && self.totals.can_stop && !(self.narrowed && exec.filter.ranged());
        (candidates, pays)
    }

    /// The window in name order, from the lists of the names taken in that order.
    fn stream(&self) -> RowHits {
        let (exec, q) = (self.exec, self.q);
        let (can_stop, table) = (self.totals.can_stop, self.totals.table);
        let mut sink =
            Sink::<Compact>::new(Collect::Window(Vec::new()), q.offset, q.limit, can_stop);
        // The total by weight has to see every matching name unless a table holds it.
        let sum_weights = can_stop && q.want_total && self.totals.by_weight && table.is_none();
        let mut weight = 0u64;
        // A sum of weights reads every name, so the scan may be split.
        let each = if sum_weights {
            NameTest::for_each_whole
        } else {
            NameTest::for_each
        };
        let mut ahead = Ahead::new(exec);
        // With no condition on rows, every living entry of a name matches, so a name whose
        // entries all fall before the window is counted by its weight, neither read ahead nor
        // expanded: a window deep in a long list passes over names instead of rows.
        let whole_names = !exec.filter.any() && !self.narrowed;
        // Expand one name; false once the scan may stop.
        let mut one = |id: u32, w: u64, sink: &mut Sink<Compact>| {
            weight += w;
            if !exec.done(sink) {
                exec.expand(id, sink);
            }
            !exec.done(sink) || sum_weights
        };
        // The weights of the names passed so far, in rank order, queued for reading ahead
        // or not: under `whole_names`, a name whose entries all fall before the window is
        // counted here, before its list is read ahead (when the lists are on disk), since
        // every name before it is before the window too.
        let mut passed = 0u64;
        let mut skipped = 0u64;
        each(&self.test, &mut |id, w| {
            if whole_names && passed.saturating_add(w) <= q.offset as u64 {
                passed += w;
                skipped += w;
                sink.count(w);
                return true;
            }
            passed = passed.saturating_add(w);
            if let Some(a) = &mut ahead {
                if sink.done() || !a.push(exec, id, w) {
                    return sink.done() && one(id, w, &mut sink) || !sink.done();
                }
                return a.take().into_iter().all(|(id, w)| one(id, w, &mut sink));
            }
            one(id, w, &mut sink)
        });
        if let Some(a) = &mut ahead {
            if !sink.done() || sum_weights {
                let _ = a.rest().into_iter().all(|(id, w)| one(id, w, &mut sink));
            }
        }
        let weight = weight + skipped;
        let total = self.total(Some(table.map_or(weight, |t| t.1)), sink.seen);
        RowHits {
            total,
            rows: sink
                .finish(|_| unreachable!("a window keeps handles"))
                .into_iter()
                .map(Hit)
                .collect(),
        }
    }

    /// Whether the lists or a walk give the rows, and the entries behind the matching names
    /// when they are known. The matching names are found first, all of them, unless a walk can
    /// start without them.
    fn choose(&self, candidates: u64, name_order_pays: bool) -> (Rows<'a>, Option<u64>) {
        let (exec, q, test, in_scope) = (self.exec, self.q, self.test, self.in_scope);
        let (can_stop, table) = (self.totals.can_stop, self.totals.table);
        let (opt, key) = (exec.opt, q.order.key);
        let rows = exec.view.living();
        let names = exec.base.names.dictionary().names();
        let mut found: Option<(Vec<u32>, u64)> = None;
        let direct_budget = test.direct_budget();
        // Not by label or flags: a listed row's key is made from its name's extension and the
        // flags that the filter reads of every row, so the lists cost what they do in name
        // order (the first rows of `con` and `lib` by type took 2.4 and 2.8 ms from them and
        // 5.4 from a walk, at 1M entries), and no header lets a walk pass over blocks.
        let by_key = matches!(key, SortKey::Attr(_));
        let lists = match opt.expand {
            Expand::Lists => true,
            Expand::Rows => false,
            Expand::Auto => {
                if key == SortKey::Name && name_order_pays {
                    // Name order, descending: expand the names from the end.
                    true
                } else if !test.any() {
                    false
                } else if opt.direct_names && in_scope <= direct_budget as u64 {
                    // A scope this small is walked with direct name tests before a scan would
                    // have finished.
                    false
                } else {
                    let (names, entries) = match table {
                        Some(counts) => counts,
                        None => {
                            let (ids, weight) = test.all();
                            let counts = (ids.len() as u64, weight);
                            found = Some((ids, weight));
                            counts
                        }
                    };
                    // Entries are assumed to be spread evenly: the scope holds its share of
                    // them.
                    let listed = entries * in_scope / rows.max(1);
                    let per_row = if exec.filter.any() || by_key {
                        LISTED_READ_COST
                    } else {
                        LISTED_ROW_COST
                    };
                    let by_lists = names
                        .saturating_mul(exec.spans.len() as u64)
                        .saturating_mul(LOOKUP_COST)
                        .saturating_add(listed.saturating_mul(per_row));
                    by_lists <= candidates
                }
            }
        };
        // A walk that can neither stop early nor pass over blocks tests the name of every row
        // in scope that the range filters leave. When that is known to be more than the budget,
        // the direct tests would all be wasted.
        let walk_may_end_early = can_stop
            && opt.order_map
            && ((opt.early_exit && key == SortKey::Tree)
                || (by_key && opt.top_k && opt.key_bounds));
        let direct = opt.direct_names
            && (exec.filter.ranged() || walk_may_end_early || in_scope <= direct_budget as u64);
        // The total by weight needs every matching name unless a table holds it; so do the
        // lists.
        let need_weight = can_stop && q.want_total && self.totals.by_weight && table.is_none();
        if test.any() && found.is_none() && (lists || need_weight || !direct) {
            found = Some(test.all());
        }
        let weight = table.map(|t| t.1).or(found.as_ref().map(|f| f.1));

        let rows = match (lists, found) {
            (true, Some((ids, _))) => Rows::Ids(Ids::Some(ids)),
            (true, None) => Rows::Ids(Ids::All(names as u32, test.new_matches())),
            (false, Some((ids, _))) => Rows::Walk(Names::Set(test.set(&ids))),
            (false, None) if test.any() => Rows::Walk(Names::direct(test, direct_budget)),
            (false, None) => Rows::Walk(Names::All),
        };
        (rows, weight)
    }
}

/// Where the rows of the lists or the walk come from.
pub(super) enum Rows<'a> {
    Ids(Ids),
    Walk(Names<'a>),
}

/// Collecting the rows of the lists or of a walk, with the element the sink keeps chosen by
/// the caller.
struct Gather<'a, 'b> {
    exec: &'b Exec<'a>,
    rows: Rows<'a>,
    ordered: bool,
    backwards: bool,
    skip: usize,
    limit: usize,
    can_stop: bool,
    top_k: bool,
    /// Rows keyed by `Exec::rank`: always kept as the best of the window, whatever `top_k` says.
    ranked: bool,
}

impl Gather<'_, '_> {
    /// The window as handles, and how many matching rows were seen.
    fn run<I: Packed>(self, hit: impl Fn(&Exec<'_>, &I) -> u64) -> (Vec<u64>, u64) {
        let collect = if self.ordered {
            Collect::Window(Vec::new())
        } else if self.top_k || self.ranked {
            Collect::Best(Best::new(self.skip.saturating_add(self.limit)))
        } else {
            Collect::Everything(Vec::new())
        };
        let mut sink = Sink::<I>::new(collect, self.skip, self.limit, self.can_stop);
        let exec = self.exec;
        match self.rows {
            Rows::Ids(ids) => {
                if let Some(mut a) = Ahead::new(exec) {
                    ids.each(&exec.view, self.backwards, &mut |id| {
                        !a.push(exec, id, 0)
                            || a.take().into_iter().all(|(id, _)| {
                                exec.expand(id, &mut sink);
                                !exec.done(&sink)
                            })
                    });
                    if !exec.done(&sink) {
                        let _ = a.rest().into_iter().all(|(id, _)| {
                            exec.expand(id, &mut sink);
                            !exec.done(&sink)
                        });
                    }
                    let seen = sink.seen;
                    return (sink.finish(|i| hit(exec, i)), seen);
                }
                ids.each(&exec.view, self.backwards, &mut |id| {
                    exec.expand(id, &mut sink);
                    !exec.done(&sink)
                })
            }
            Rows::Walk(mut names) => exec.walk(&mut names, self.backwards, &mut sink),
        }
        let seen = sink.seen;
        (sink.finish(|i| hit(exec, i)), seen)
    }
}
