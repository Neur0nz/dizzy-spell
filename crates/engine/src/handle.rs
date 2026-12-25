//! One query over one pinned index: its matches, a window at a time.

mod count;

pub use count::{Count, TypeCounts};

use crate::rows::{file, row};
use crate::{
    components, content, copies, pattern, similar, tiny, Activity, AttrSet, ContentProgress,
    FileType, Fold, KindFilter, NotIndexed, ParseError, Query, QueryWatch, Row, Sort, SortBy,
    Unanswered,
};
use index_core::{
    Attrs, Chain, ExtSet, FolderSet, Hit, IdSet, Kind, LiveRow, Order, RowOptions, RowQuery,
    Snapshot, TinyView,
};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

#[derive(Clone, Debug)]
pub(crate) enum Scope {
    All,
    Folder(u32),
    /// A folder of the tiny profile's index, by its path.
    Path(Arc<Vec<Vec<u8>>>),
    Nothing,
}

/// What a handle reads: the installed index's snapshot, or the tiny profile's file.
#[derive(Clone)]
pub(crate) enum Pinned {
    Snap(Arc<Snapshot>),
    Tiny(Arc<TinyView>),
}

impl Pinned {
    pub(crate) fn attrs(&self) -> AttrSet {
        match self {
            Pinned::Snap(s) => s.attrs(),
            Pinned::Tiny(t) => t.tiny().attrs(),
        }
    }
}

/// The rows of a window, as the source names them.
pub(crate) enum Hits {
    Snap(Vec<Hit>),
    Tiny(Vec<LiveRow>),
}

impl Hits {
    pub(crate) fn len(&self) -> usize {
        match self {
            Hits::Snap(h) => h.len(),
            Hits::Tiny(h) => h.len(),
        }
    }
}

/// Matches kept at most by `Handle::keep` when the core streams them in name order
/// (`Handle::streams_in_name_order`): 64 MiB of handles, collected as they are.
const KEEP_MAX: usize = 8 << 20;

/// The same otherwise, when the core may collect a quarter more than the window at up to 48
/// bytes an entry while it runs: about 120 MiB at the peak, 16 MiB kept.
const KEEP_MAX_BY_KEY: usize = 2 << 20;

/// Entries of a small index at most (`Handle::is_small`).
const SMALL: u64 = 100_000;

/// One query over one pinned snapshot.
pub struct Handle {
    pub(crate) snap: Option<Pinned>,
    pub(crate) q: Query,
    /// The names on disk of folders the query's `in:` names by the names the system shows
    /// (`Engine::set_shown_names`), by the place of the word in `Query::scope_names`.
    pub(crate) scope_also: Vec<(usize, Vec<u8>)>,
    /// The word the core scans for: the longest, cut to what the scan accepts.
    pub(crate) primary: Option<Vec<u8>>,
    /// The other words, and the longest one whole when it was cut. The core tests them once
    /// per name that the scan finds. Patterns' words are among these.
    pub(crate) also: Vec<Vec<u8>>,
    /// The test of the query's patterns, `None` without any.
    pub(crate) matches: Option<index_core::NameMatch>,
    /// Words of the query's ORs that have no one word every name they admit holds
    /// (`pattern::Patterns::any_words`).
    pub(crate) any_words: Vec<Vec<Vec<u8>>>,
    /// The user ID of the query's `owner:`.
    pub(crate) owner: Option<u32>,
    pub(crate) sort: Sort,
    pub(crate) refused: Option<NotIndexed>,
    /// How words are compared with names.
    pub(crate) fold: Fold,
    /// Told of each call, so that background work makes way.
    pub(crate) activity: Arc<Activity>,
    /// How far the handle's window reads from disk have got, and their stop.
    pub(crate) watch: Arc<QueryWatch>,
    /// The same for its counts and other reads, which run beside the window's: kept apart,
    /// so that `progress` tells of the rows alone.
    pub(crate) count_watch: Arc<QueryWatch>,
    /// The scan of a `content:` search, which answers the calls below in place of the core.
    pub(crate) content: Option<content::Scan>,
    /// Whether copies are merged (`merging`): then the rows, counts and windows below are the
    /// groups', where `merged` has them.
    pub(crate) merge: bool,
    /// What is worked out on first use.
    pub(crate) memo: Memo,
}

/// What a `Handle` works out once, on first use, and keeps.
#[derive(Default)]
pub(crate) struct Memo {
    /// Where the query looks (`scope`).
    pub(crate) scope: OnceLock<Scope>,
    /// The names holding a word of each of `any_words`, for `RowQuery::names`; built on first
    /// use, `None` inside without such words or for the tiny profile, which takes no set.
    pub(crate) any_names: OnceLock<Option<Vec<u64>>>,
    /// The query's `path:` patterns, built on first use (`path_patterns`).
    pub(crate) paths: OnceLock<Result<Arc<Vec<pattern::PathPattern>>, ParseError>>,
    /// The folders and rows the `path:` patterns admit (`pattern::path_set`), with the
    /// query's folder words' set when it has one; built on first use, `None` inside without
    /// `path:` patterns or for the tiny profile.
    pub(crate) path_set: OnceLock<Option<FolderSet>>,
    /// The `path:` patterns' set alone (`paths_alone`).
    pub(crate) paths_alone: OnceLock<Option<FolderSet>>,
    pub(crate) count: OnceLock<u64>,
    /// Every match, in the window's order, once `keep` ran: then any window is a slice of
    /// it. `None` inside when there are too many to keep, or with the tiny profile.
    pub(crate) kept: OnceLock<Option<Arc<[Hit]>>>,
    /// The folders beneath the query's folder words (`Query::chains`), built on first use;
    /// `None` inside when none can be.
    pub(crate) within: OnceLock<Option<FolderSet>>,
    /// The folders beneath the folder words taken loosely, for close matches; built on first
    /// use, `None` inside without folder words or when none can be built.
    pub(crate) close: OnceLock<Option<similar::CloseSets>>,
    /// The groups of the matches, built on first use; `None` inside when there are too many
    /// matches to merge, and then the handle answers for every match.
    pub(crate) merged: OnceLock<Option<copies::Merged>>,
}

/// Which type tab a core query applies.
#[derive(Clone, Copy)]
pub(crate) enum Tab {
    /// The query's own `type:`, if any.
    Own,
    /// None at all.
    Ignore,
    /// This one, on top of the rest of the query.
    Only(FileType),
}

impl Handle {
    /// A handle for `q` over what `names` reads, matching nothing of its own: a `content:`
    /// search's, whose scan answers for it.
    pub(crate) fn over(names: &Handle, q: Query, activity: Arc<Activity>) -> Handle {
        Handle {
            snap: names.snap.clone(),
            q,
            scope_also: Vec::new(),
            primary: None,
            also: Vec::new(),
            matches: None,
            any_words: Vec::new(),
            owner: None,
            sort: names.sort,
            refused: names.refused,
            fold: names.fold,
            activity,
            watch: Arc::default(),
            count_watch: Arc::default(),
            content: None,
            merge: false,
            memo: Memo {
                scope: Scope::Nothing.into(),
                ..Memo::default()
            },
        }
    }

    pub fn query(&self) -> &Query {
        &self.q
    }

    pub fn sort(&self) -> Sort {
        self.sort
    }

    /// Stop the handle's work: for a query the user has typed past. What a stopped handle
    /// returns afterwards means nothing (no rows, a count of 0), and its count is not kept.
    pub fn cancel(&self) {
        self.watch.stop();
        self.count_watch.stop();
        if let Some(c) = &self.content {
            c.stop();
        }
    }

    pub fn cancelled(&self) -> bool {
        self.watch.stopped()
    }

    /// Thousandths of the stretch of the index a slow window of rows is reading that are
    /// done, with the tiny profile (the counts read beside it are not told of); `None` before
    /// such a read begins. For "searching… 40%".
    pub fn progress(&self) -> Option<u32> {
        if let Some(c) = &self.content {
            let p = c.progress();
            return (p.listed && p.candidates > 0)
                .then(|| (p.read.saturating_mul(1000) / p.candidates) as u32);
        }
        self.watch.progress()
    }

    /// How far a `content:` search has got; `None` for any other.
    pub fn content_progress(&self) -> Option<ContentProgress> {
        self.content.as_ref().map(|c| c.progress())
    }

    /// How long a `content:` search read files, once it has read all it was to.
    pub fn read_time(&self) -> Option<Duration> {
        self.content.as_ref()?.took()
    }

    /// How many files that was, without those an index or an earlier search told of, and the
    /// innermost folder that has them all. Goes through them, so call it off the interface
    /// thread.
    pub fn read_beneath(&self) -> Option<(u64, PathBuf)> {
        let (files, folder) = self.content.as_ref()?.read_beneath();
        (files > 0).then_some((files, folder))
    }

    /// Whether more rows may still come: a `content:` search that is still listing or reading,
    /// not held at its guard, ended nor cancelled. A short window then asks again, rather than
    /// ending the list. Always false for any other search.
    pub fn scanning(&self) -> bool {
        self.content.as_ref().is_some_and(|c| c.scanning())
    }

    /// Let a `content:` search held at its guard (`ContentProgress::held`) read on.
    pub fn consent(&self) {
        if let Some(c) = &self.content {
            c.consent();
        }
    }

    /// The hit lines of `rows(offset, limit)`'s rows, one per row: the line of each file's
    /// text that holds a `content:` word, or `None` when the file was found without reading it
    /// (`TextSource::recall`; then `read_hit_lines` reads it). Never waits; empty for any other
    /// search.
    pub fn hit_lines(&self, offset: usize, limit: usize) -> Vec<Option<String>> {
        self.content
            .as_ref()
            .map_or_else(Vec::new, |c| c.hit_lines(offset, limit))
    }

    /// `hit_lines`, reading the files whose lines are not known, for rows that are shown: takes
    /// as long as that, or until `stop`. The line of a file that has changed since and no
    /// longer matches is empty.
    pub fn read_hit_lines(
        &self,
        offset: usize,
        limit: usize,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Vec<Option<String>> {
        let Some(c) = &self.content else {
            return Vec::new();
        };
        c.read_lines(offset, limit, stop);
        c.hit_lines(offset, limit)
    }

    /// Why the query is not answered, when its words or its order need an attribute the
    /// pinned index does not keep. Such a handle has no rows and counts nothing.
    pub fn refused(&self) -> Option<NotIndexed> {
        self.refused
    }

    /// Why the query found nothing, when a `path:` pattern turned out too large to test. Known
    /// once its rows or counts were read: building the pattern may take half a second, so
    /// neither `parse` nor `search_query` does.
    pub fn too_large(&self) -> Option<ParseError> {
        let names = self.content.as_ref().map_or(self, |c| c.names());
        names.memo.paths.get()?.as_ref().err().cloned()
    }

    /// Whether the query has `path:` patterns.
    fn has_paths(&self) -> bool {
        self.q.patterns.iter().any(|p| p.path)
    }

    /// The query's `path:` patterns; `Err` when one is too large. For a worker: building them
    /// may take long.
    fn path_patterns(&self) -> &Result<Arc<Vec<pattern::PathPattern>>, ParseError> {
        self.memo.paths.get_or_init(|| {
            let paths = self.q.patterns.iter().filter(|p| p.path);
            let built: Result<Vec<_>, _> = paths
                .map(|p| {
                    pattern::PathPattern::new(p, self.fold).map_err(|reason| ParseError {
                        word: p.text.clone(),
                        reason,
                    })
                })
                .collect();
            built.map(Arc::new)
        })
    }

    /// The optional attributes the pinned index keeps, which its rows carry. Empty when
    /// nothing was indexed.
    pub fn attrs(&self) -> AttrSet {
        self.snap.as_ref().map_or(AttrSet::EMPTY, Pinned::attrs)
    }

    /// The version of the snapshot this handle reads. Zero when nothing was indexed.
    pub fn version(&self) -> u64 {
        match &self.snap {
            Some(Pinned::Snap(s)) => s.version(),
            Some(Pinned::Tiny(t)) => t.tiny().source() ^ t.shadow().version().rotate_left(32),
            None => 0,
        }
    }

    /// Run the core's form of the query with `tab` applied, or `None` when nothing can match.
    /// Every condition of the query is the core's, so its answer is the handle's.
    pub(crate) fn run(
        &self,
        offset: usize,
        limit: usize,
        want_total: bool,
        tab: Tab,
    ) -> Option<(Option<u64>, Hits)> {
        if self.cancelled() {
            return None;
        }
        let out = self
            .full_query(tab, |snap, rq| {
                let mut rq = *rq;
                rq.offset = offset;
                rq.limit = limit;
                rq.want_total = want_total;
                if limit > 0 && !want_total {
                    rq.watch = Some(&self.watch);
                }
                self.ask(snap, &rq)
            })
            .flatten();
        // Stopped part way: what it found means nothing.
        if self.cancelled() {
            return None;
        }
        out
    }

    /// What the core answers `rq`, made by `full_query`: the total, if asked for, and the window.
    fn ask(&self, snap: &Pinned, rq: &RowQuery<'_>) -> Option<(Option<u64>, Hits)> {
        match snap {
            Pinned::Snap(s) => s
                .query(rq, &RowOptions::default())
                .ok()
                .map(|h| (h.total, Hits::Snap(h.rows))),
            Pinned::Tiny(t) => t
                .query(rq, self.path_scope().as_deref())
                .ok()
                .map(|h| (h.total, Hits::Tiny(h.rows))),
        }
    }

    /// How many of the matches are files with one of `exts`, in lower case.
    pub(crate) fn files_with(&self, exts: &[&[u8]]) -> u64 {
        let count = |rq: &mut RowQuery<'_>| rq.want_total = true;
        let asked = self.ask_files(exts, count);
        asked.and_then(|(total, _)| total).unwrap_or(0)
    }

    /// Those files, in the handle's order.
    pub(crate) fn every_file_with(&self, exts: &[&[u8]]) -> Option<Hits> {
        let every = |rq: &mut RowQuery<'_>| {
            (rq.offset, rq.limit, rq.want_total) = (0, usize::MAX >> 1, false);
        };
        Some(self.ask_files(exts, every)?.1)
    }

    fn ask_files(
        &self,
        exts: &[&[u8]],
        window: impl FnOnce(&mut RowQuery<'_>),
    ) -> Option<(Option<u64>, Hits)> {
        let _busy = self.activity.enter();
        self.full_query(Tab::Own, |snap, rq| {
            if rq.kind == Kind::Folders {
                return None;
            }
            let mut exts = exts.to_vec();
            if let Some(own) = rq.exts {
                exts.retain(|e| own.exts.contains(e) != own.outside);
            }
            let mut rq = *rq;
            rq.kind = Kind::Files;
            rq.exts = Some(ExtSet {
                exts: &exts,
                outside: false,
            });
            window(&mut rq);
            self.ask(snap, &rq)
        })
        .flatten()
    }

    /// Call `f` with the pinned snapshot and the core's form of the whole query with `tab`
    /// applied: everything but the window, which `f` sets. `None` when nothing can match:
    /// the query is refused, nothing is indexed, or its conditions contradict each other.
    pub(crate) fn full_query<'s, R>(
        &'s self,
        tab: Tab,
        f: impl FnOnce(&'s Pinned, &mut RowQuery<'_>) -> R,
    ) -> Option<R> {
        self.full_query_in(tab, None, f)
    }

    /// As `full_query`, limited to the names whose bits `names` sets (`RowQuery::names`).
    fn full_query_in<'s, R>(
        &'s self,
        tab: Tab,
        names: Option<&[u64]>,
        f: impl FnOnce(&'s Pinned, &mut RowQuery<'_>) -> R,
    ) -> Option<R> {
        self.full_query_within(tab, names, None, f)
    }

    /// As `full_query_in`, beneath the folders of `within` instead of the query's folder words
    /// when given (the close matches' loose sets).
    pub(crate) fn full_query_within<'s, R>(
        &'s self,
        tab: Tab,
        names: Option<&[u64]>,
        within: Option<&'s FolderSet>,
        f: impl FnOnce(&'s Pinned, &mut RowQuery<'_>) -> R,
    ) -> Option<R> {
        if self.refused.is_some() {
            return None;
        }
        let snap = self.snap.as_ref()?;
        let scope = match self.scope() {
            Scope::All | Scope::Path(_) => None,
            Scope::Folder(id) => Some(*id),
            Scope::Nothing => return None,
        };
        let tab = match tab {
            Tab::Own => self.q.file_type,
            Tab::Ignore => None,
            Tab::Only(t) => Some(t),
        };
        let tab_kind = match tab {
            None => KindFilter::Any,
            Some(FileType::Folders) => KindFilter::Folders,
            Some(_) => KindFilter::Files,
        };
        let kind = match (self.q.kind, tab_kind) {
            (KindFilter::Any, KindFilter::Any) => Kind::Any,
            (KindFilter::Files, KindFilter::Folders) | (KindFilter::Folders, KindFilter::Files) => {
                return None
            }
            (KindFilter::Files, _) | (_, KindFilter::Files) => Kind::Files,
            _ => Kind::Folders,
        };
        // Folder words whose set cannot be built match nothing.
        self.within().ok()?;
        Some(self.with_core_query(names, within, |rq| {
            rq.exts = tab.and_then(FileType::exts);
            rq.scope = scope;
            rq.kind = kind;
            f(snap, rq)
        }))
    }

    /// Where the query looks. For a worker: a folder the index does not hold as typed (another
    /// case, a link) is looked for on the disk, which may be asleep or gone.
    pub(crate) fn scope(&self) -> &Scope {
        self.memo.scope.get_or_init(|| {
            let Some(p) = &self.q.scope else {
                return Scope::All;
            };
            if let Some(names) = &self.q.scope_names {
                // Applied as a folder set (`within`); a name of accents alone, left out,
                // leaves nothing to be beneath.
                return match names.is_empty() {
                    true => Scope::Nothing,
                    false => Scope::All,
                };
            }
            let Some(snap) = &self.snap else {
                return Scope::Nothing;
            };
            let find = |comps: Vec<Vec<u8>>| {
                let refs: Vec<&[u8]> = comps.iter().map(|c| c.as_slice()).collect();
                match snap {
                    Pinned::Snap(s) => s.folder_by_path(&refs).map(Scope::Folder),
                    Pinned::Tiny(t) => t.has_folder(&refs).then(|| Scope::Path(Arc::new(comps))),
                }
            };
            p.is_absolute()
                .then(|| find(ingest::plain_components(p)))
                .flatten()
                .or_else(|| find(components(p)))
                .unwrap_or(Scope::Nothing)
        })
    }

    /// The folder set of the query's folder words: `Ok(None)` without any, `Err` when it
    /// cannot be built (nothing matches then). Built once per handle, at the first query that
    /// needs it: a scan of the names for each word and a pass over the folders.
    pub(crate) fn within(&self) -> Result<Option<&FolderSet>, ()> {
        if !self.q.names_folders() {
            return Ok(None);
        }
        let set = self.memo.within.get_or_init(|| {
            let Some(Pinned::Snap(snap)) = &self.snap else {
                return None;
            };
            self.with_chains(|c| snap.folder_set_of(c, self.fold, &RowOptions::default()))
                .ok()
        });
        set.as_ref().map(Some).ok_or(())
    }

    /// `f` of the query's folder words: those of its `folder\name` words, then the names of
    /// its `in:`.
    fn with_chains<R>(&self, f: impl FnOnce(&[Chain<'_>]) -> R) -> R {
        fn slices(words: &[Vec<u8>]) -> Vec<&[u8]> {
            words.iter().map(Vec::as_slice).collect()
        }
        let words: Vec<Vec<&[u8]>> = self.q.chains.iter().map(|c| slices(c)).collect();
        let names = self.q.scope_names.as_deref().map(slices);
        let also: Vec<(usize, &[u8])> = self
            .scope_also
            .iter()
            .map(|(i, n)| (*i, n.as_slice()))
            .collect();
        let mut chains: Vec<Chain<'_>> = words
            .iter()
            .map(|words| Chain {
                words,
                whole: false,
                also: &[],
            })
            .collect();
        chains.extend(names.as_deref().map(|words| Chain {
            words,
            whole: true,
            also: &also,
        }));
        f(&chains)
    }

    /// The folder sets of close matches (`similar::CloseSets`): `None` without folder words,
    /// or when the sets cannot be built. Built once per handle.
    pub(crate) fn close_sets(&self) -> Option<&similar::CloseSets> {
        if self.q.chains.is_empty() {
            return None;
        }
        self.memo
            .close
            .get_or_init(|| {
                let Some(Pinned::Snap(snap)) = &self.snap else {
                    return None;
                };
                let exact = self.within().ok()??;
                let (near, typo) = self
                    .with_chains(|c| snap.close_folder_sets(c, self.fold, &RowOptions::default()))
                    .ok()?;
                Some(similar::CloseSets::new(exact, near, typo))
            })
            .as_ref()
    }

    /// The set of the query's `path:` patterns and folder words together (`path_set`).
    pub(crate) fn path_set(&self) -> Option<&FolderSet> {
        if !self.has_paths() {
            return None;
        }
        self.memo
            .path_set
            .get_or_init(|| {
                let set = self.paths_alone()?;
                Some(match self.within() {
                    Ok(Some(w)) => w.and(set),
                    _ => set.clone(),
                })
            })
            .as_ref()
    }

    /// The set of the `path:` patterns alone, for joining with another (close matches' loose
    /// folder sets). One pass over the folders, on first use.
    fn paths_alone(&self) -> Option<&FolderSet> {
        if !self.has_paths() {
            return None;
        }
        self.memo
            .paths_alone
            .get_or_init(|| {
                let Some(Pinned::Snap(snap)) = &self.snap else {
                    return None;
                };
                Some(match self.path_patterns() {
                    Ok(paths) => pattern::path_set(snap, paths.clone()),
                    // Too large: nothing is found (`too_large`).
                    Err(_) => {
                        let (parent, _) = snap.folder_parents_and_names();
                        let none = vec![0; parent.len().div_ceil(64)];
                        FolderSet::of_folders(none, &parent)
                    }
                })
            })
            .as_ref()
    }

    /// The names that hold a word of each of the query's ORs without one word of their own
    /// (`any_words`): only those can match. `None` without such ORs, with the tiny profile,
    /// and when the query has a word for the scan: that finds few names, while a set of an
    /// OR's short words can take longer to build than the query.
    fn any_names(&self) -> Option<&[u64]> {
        if self.any_words.is_empty() || self.primary.is_some() {
            return None;
        }
        self.memo
            .any_names
            .get_or_init(|| {
                let Some(Pinned::Snap(snap)) = &self.snap else {
                    return None;
                };
                let n = snap.name_count() as usize;
                let mut out: Option<IdSet> = None;
                for words in &self.any_words {
                    let mut ids = IdSet::with_ids(n);
                    for w in words {
                        ids.extend(snap.names_holding(w, self.fold).ok()?);
                    }
                    match &mut out {
                        None => out = Some(ids),
                        Some(o) => o.0.iter_mut().zip(&ids.0).for_each(|(x, y)| *x &= y),
                    }
                }
                out.map(|o| o.0)
            })
            .as_deref()
    }

    /// Call `f` with the core's form of the query's name conditions, ranges, order and folding:
    /// everything but the scope, the kind, the type tab and the window, which `f` sets.
    /// `names`, when given, limits the query to those names (`RowQuery::names`); `within`,
    /// when given, stands for the query's own folder set.
    fn with_core_query<R>(
        &self,
        names: Option<&[u64]>,
        within: Option<&FolderSet>,
        f: impl FnOnce(&mut RowQuery<'_>) -> R,
    ) -> R {
        let also: Vec<&[u8]> = self.also.iter().map(Vec::as_slice).collect();
        let not: Vec<&[u8]> = self.q.excluded.iter().map(Vec::as_slice).collect();
        let both: Option<Vec<u64>>;
        let names = match (names, self.any_names()) {
            (Some(a), Some(b)) => {
                both = Some(a.iter().zip(b).map(|(x, y)| x & y).collect());
                both.as_deref()
            }
            (a, b) => a.or(b),
        };
        let mut rq = RowQuery::default();
        rq.text = self.primary.as_deref();
        rq.ext = self.q.ext.as_deref();
        rq.also = &also;
        rq.not = &not;
        rq.size = self.q.size;
        rq.modified = self.q.modified;
        rq.created = known_times(self.q.created);
        rq.accessed = known_times(self.q.accessed);
        rq.owner = self.owner;
        rq.flags = self.q.flags.map(|f| (f.mask, f.want));
        rq.order = Order {
            key: self.sort.by.key(),
            descending: self.sort.descending,
        };
        rq.fold = self.fold;
        let joined: Option<FolderSet>;
        rq.within = match (within, self.path_set()) {
            (w, None) => w.or(self.within().ok().flatten()),
            // A set given in place of the folder words' (close matches): with the paths too.
            (Some(w), Some(_)) => {
                joined = self.paths_alone().map(|p| w.and(p));
                joined.as_ref()
            }
            (None, Some(set)) => Some(set),
        };
        rq.watch = Some(&self.count_watch);
        rq.names = names;
        rq.matches = self.matches.as_ref();
        f(&mut rq)
    }

    /// The tiny profile's scope, by path: `Some` only for a folder scope there.
    fn path_scope(&self) -> Option<Vec<&[u8]>> {
        match self.scope() {
            Scope::Path(p) => Some(p.iter().map(Vec::as_slice).collect()),
            _ => None,
        }
    }

    /// Every match, in the handle's order: read once, for a caller that goes through them all
    /// (`rows_at`, `files_at`). `None` when nothing can match, or once stopped.
    pub(crate) fn every_hit(&self) -> Option<Hits> {
        let _busy = self.activity.enter();
        Some(self.run(0, usize::MAX >> 1, false, Tab::Own)?.1)
    }

    /// The rows of the hits at `places` of `hits` (`every_hit`).
    pub(crate) fn rows_at(&self, hits: &Hits, places: impl Iterator<Item = usize>) -> Vec<Row> {
        match (hits, &self.snap) {
            (Hits::Snap(hits), Some(Pinned::Snap(snap))) => {
                places.filter_map(|i| row(snap, hits[i])).collect()
            }
            (Hits::Tiny(hits), Some(Pinned::Tiny(t))) => {
                let hits: Vec<LiveRow> = places.map(|i| hits[i]).collect();
                t.entries(&hits)
                    .into_iter()
                    .map(|e| tiny::row(t.tiny(), e))
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    /// The path, size and modified time of the files of the hits at `places`, with the place of
    /// each, until `take` says false: what a row costs is mostly the rest of it.
    pub(crate) fn files_at(
        &self,
        hits: &Hits,
        places: std::ops::Range<usize>,
        take: &mut dyn FnMut(usize, &Path, u64, i64) -> bool,
    ) {
        if let (Hits::Snap(all), Some(Pinned::Snap(snap))) = (hits, &self.snap) {
            for i in places {
                if file(snap, all[i], |p, size, time| take(i, p, size, time)) == Some(false) {
                    return;
                }
            }
            return;
        }
        for (i, r) in places.clone().zip(self.rows_at(hits, places)) {
            if !take(i, &r.path, r.size, r.modified) {
                return;
            }
        }
    }

    /// Whether the pinned index is small and in memory: then rows, counts and similar names
    /// each come within a few ms, and a client may as well wait for them all.
    pub fn is_small(&self) -> bool {
        self.content.is_none() && matches!(&self.snap, Some(Pinned::Snap(s)) if s.rows() <= SMALL)
    }

    /// Whether the pinned index holds its rows in memory, so that a row reads no disk.
    fn rows_in_memory(&self) -> bool {
        matches!(&self.snap, Some(Pinned::Snap(s)) if !s.base().rows_on_disk())
    }

    /// `rows`, or why there are none to give: for a client that says one or the other, once.
    pub fn try_rows(&self, offset: usize, limit: usize) -> Result<Vec<Row>, Unanswered> {
        if let Some(e) = self.refused() {
            return Err(Unanswered::NotIndexed(e));
        }
        let rows = self.rows(offset, limit);
        // Known only once rows were asked for.
        match self.too_large() {
            Some(e) => Err(Unanswered::TooLarge(e)),
            None => Ok(rows),
        }
    }

    /// A window of rows in the handle's order; none where the query has no answer
    /// (`try_rows`).
    pub fn rows(&self, offset: usize, limit: usize) -> Vec<Row> {
        let _busy = self.activity.enter();
        if limit == 0 {
            return Vec::new();
        }
        if let Some(c) = &self.content {
            return c.rows(offset, limit, content::ROWS_WAIT);
        }
        if let Some(m) = self.merged() {
            return self.group_rows(m, offset, limit);
        }
        if let Some(rows) = self.rows_kept(offset, limit) {
            return rows;
        }
        let Some((_, hits)) = self.run(offset, limit, false, Tab::Own) else {
            return Vec::new();
        };
        self.rows_at(&hits, 0..hits.len())
    }

    /// Keep every match, in order, so that any window is a slice of the kept list
    /// (`rows_kept`), when there are at most `KEEP_MAX` (8 bytes each; `KEEP_MAX_BY_KEY`
    /// sorted by anything but the name). Costs as much as the window at the end of the list,
    /// once per handle; call it off the interface thread. Whether the matches are kept.
    pub fn keep(&self) -> bool {
        let _busy = self.activity.enter();
        if let Some(c) = &self.content {
            return c.wait_done().done && !c.stopped();
        }
        if self.merged().is_some() {
            return true;
        }
        self.memo
            .kept
            .get_or_init(|| {
                let Some(Pinned::Snap(_)) = &self.snap else {
                    return None;
                };
                let n = usize::try_from(self.raw_count()).ok()?;
                let most = if self.streams_in_name_order() {
                    KEEP_MAX
                } else {
                    KEEP_MAX_BY_KEY
                };
                if n > most || self.cancelled() {
                    return None;
                }
                match self.run(0, n, false, Tab::Own)? {
                    (_, Hits::Snap(hits)) => Some(hits.into()),
                    _ => None,
                }
            })
            .is_some()
    }

    /// Whether the core takes this query's whole list in name order from the name lists, as
    /// they stream (`Collect::Window`), rather than collecting it in a heap: name order,
    /// ascending, with no folder, scope or range to walk instead. A conservative reading of
    /// the core's choice, for the memory `keep` may take.
    fn streams_in_name_order(&self) -> bool {
        let q = &self.q;
        self.sort.by == SortBy::Name
            && !self.sort.descending
            && q.chains.is_empty()
            && q.scope.is_none()
            && q.size.is_none()
            && q.modified.is_none()
            && q.created.is_none()
            && q.accessed.is_none()
            && q.owner.is_none()
            && q.flags.is_none()
            && !self.has_paths()
    }

    /// Whether the matches are kept (`keep`), without waiting for them.
    pub fn is_kept(&self) -> bool {
        if let Some(c) = &self.content {
            return c.progress().done && !c.stopped();
        }
        if self.merged_now().is_some() {
            return true;
        }
        matches!(self.memo.kept.get(), Some(Some(_)))
    }

    /// Whether a window's rows are kept and held in memory, so that `rows_kept` reads no
    /// disk: cheap enough for the interface thread. Rows on disk (`Profile::RowsOnDisk`) are
    /// read through the page cache, which may wait on the drive.
    pub fn kept_in_memory(&self) -> bool {
        if let Some(m) = self.merged_now() {
            return matches!(m.members, copies::Members::Rows(_)) || self.rows_in_memory();
        }
        self.is_kept() && self.rows_in_memory()
    }

    /// The rows of a window, if the matches are kept (`keep`); `None` when they are not kept
    /// yet, never waiting for them. Reads no disk when `kept_in_memory`.
    pub fn rows_kept(&self, offset: usize, limit: usize) -> Option<Vec<Row>> {
        if let Some(c) = &self.content {
            return self
                .is_kept()
                .then(|| c.rows(offset, limit, Duration::ZERO));
        }
        if let Some(m) = self.merged_now() {
            return Some(self.group_rows(m, offset, limit));
        }
        // Merging, the kept matches are not the rows until the groups say there are too many.
        if self.merge && self.memo.merged.get().is_none() {
            return None;
        }
        let (Some(Some(hits)), Some(Pinned::Snap(snap))) = (self.memo.kept.get(), &self.snap)
        else {
            return None;
        };
        let end = offset.saturating_add(limit).min(hits.len());
        Some(
            hits.get(offset.min(end)..end)
                .unwrap_or_default()
                .iter()
                .filter_map(|&h| row(snap, h))
                .collect(),
        )
    }
}

/// A date range of a query as the core tests it. An unknown time is kept as the least one, and
/// no date a query names is meant to hold it, not even "before 2020".
pub(crate) fn known_times(range: Option<(i64, i64)>) -> Option<(i64, i64)> {
    range.map(|(lo, hi)| (lo.max(Attrs::UNKNOWN_TIME + 1), hi))
}
