//! A snapshot: the base, the tree and the delta as one immutable value that queries read.
//!
//! Every part of a snapshot is held in reference-counted chunks or is immutable, so a copy is
//! cheap and shares everything; the writer copies only the chunks a batch touches.

use crate::attr::AttrSet;
use crate::base::{Base, Tree};
use crate::chunks::Bits;
use crate::delta::{Counts, NewNames, Run};
use crate::dict::Name;
use crate::error::QueryError;
use crate::rows::{RowHits, RowOptions, RowQuery};
use crate::tree::{FolderId, NONE};
use crate::view::{Entry, Found, Hit, RowRef, View};
use std::sync::Arc;

/// Sizes of a snapshot's parts, for measurement.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SnapshotStats {
    pub version: u64,
    pub living_rows: u64,
    pub living_folders: u64,
    /// Pieces in the order map, and its heap bytes.
    pub pieces: usize,
    pub order_bytes: usize,
    /// Heap bytes of the folder directory, and positions in the new-folder table.
    pub directory_bytes: usize,
    pub new_folders: usize,
    /// Runs, their rows living or dead, and their heap bytes with their bitmaps.
    pub runs: usize,
    pub run_rows: u64,
    pub run_bytes: usize,
    /// Dead base rows and dead run rows.
    pub dead_base_rows: u64,
    pub dead_run_rows: u64,
    /// New names, and the heap bytes of the new names and of the counts.
    pub new_names: u32,
    pub name_bytes: usize,
    pub count_bytes: usize,
    /// Heap bytes of the folders' listed times (`Writer::set_listed`).
    pub listed_bytes: usize,
    /// Heap bytes of the folders' total sizes (`Snapshot::folder_size`); 0 before they are
    /// counted.
    pub size_bytes: usize,
}

/// Heap bytes a snapshot holds, for accounting: its base by part, and what the changes since
/// the base hold beyond it. Parts shared with the base are counted once, in the base.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SnapshotBytes {
    pub base: crate::base::BaseBytes,
    /// The folder directory, order map and new-folder table where they no longer share
    /// chunks with the base's.
    pub tree: usize,
    /// The runs of changed entries with their dead-row bitmaps, and the base's dead-row
    /// bitmaps.
    pub runs: usize,
    /// New names, and the living-entry counts kept beside the base's tables.
    pub names: usize,
    pub counts: usize,
    /// The folders' listed times (`Snapshot::listed`): the client's, not a change.
    pub listed: usize,
    /// The folders' total sizes (`Snapshot::folder_size`): derived from the entries, about 4
    /// bytes a folder.
    pub sizes: usize,
}

impl SnapshotBytes {
    /// What the changes since the base hold.
    pub fn changes(&self) -> usize {
        self.tree + self.runs + self.names + self.counts
    }

    pub fn total(&self) -> usize {
        self.base.total() + self.changes() + self.listed + self.sizes
    }
}

/// An immutable state of the index: the base and everything changed since it was built.
#[derive(Clone)]
pub struct Snapshot {
    pub(crate) base: Arc<Base>,
    pub(crate) tree: Tree,
    /// One bitmap of dead rows per segment.
    pub(crate) dead: Vec<Bits>,
    /// The runs, oldest first, each with its own dead rows.
    pub(crate) runs: Vec<(Arc<Run>, Bits)>,
    pub(crate) names: NewNames,
    pub(crate) counts: Counts,
    pub(crate) version: u64,
    /// Bytes the client keeps with this state: saved and restored with it, never read by the
    /// index. Ingest keeps where a volume's change journal stood when this state was current.
    pub(crate) mark: Option<Arc<[u8]>>,
    /// When the client last listed each folder itself (`Writer::set_listed`), and its last
    /// full listing (`Writer::set_full_listing`). Saved with the state.
    pub(crate) listed: crate::listed::ListedTimes,
    /// Every folder's total size (`Snapshot::folder_size`), once counted: `None` until a writer
    /// starts from this state or `count_folder_sizes` runs. See `sizes`.
    pub(crate) sizes: Option<crate::sizes::FolderSizes>,
}

impl Snapshot {
    /// The snapshot of a base with nothing changed.
    pub fn new(base: Arc<Base>) -> Snapshot {
        let opt = base.opt;
        let dead = base
            .segments
            .iter()
            .map(|s| Bits::new(s.rows(), opt.bitmap_rows))
            .collect();
        let ix = &base.names;
        Snapshot {
            tree: base.tree.clone(),
            dead,
            runs: Vec::new(),
            names: NewNames::new(ix.dictionary(), ix.extensions(), opt.name_chunk_bytes),
            counts: Counts::new(
                ix.dictionary(),
                &ix.counts,
                ix.extensions(),
                &base.tree.dir,
                opt.count_chunk,
            ),
            base,
            version: 0,
            mark: None,
            listed: Default::default(),
            sizes: None,
        }
    }

    /// The total size of every file beneath a living folder, at every depth, as the index
    /// holds them: links are not followed and count as themselves. `None` for a folder that
    /// does not exist, and for every folder while this state's totals are not counted (see
    /// `has_folder_sizes`).
    pub fn folder_size(&self, folder: FolderId) -> Option<u64> {
        let sizes = self.sizes.as_ref()?;
        self.tree.dir.get(folder)?;
        Some(sizes.get(folder))
    }

    /// Whether this state's folder totals are counted. A writer counts them when it starts and
    /// keeps them from then on, so every snapshot it publishes has them; a stage of a first
    /// index and a saved index just read have none until `count_folder_sizes`.
    pub fn has_folder_sizes(&self) -> bool {
        self.sizes.is_some()
    }

    /// Count every folder's total, if not counted yet: one pass over the living rows and one
    /// over the folders (about 10 ms a million entries), reading only what stays in RAM.
    pub fn count_folder_sizes(&mut self) {
        if self.sizes.is_none() {
            self.sizes = Some(crate::sizes::count(&self.view()));
        }
    }

    /// How much of what lies beneath each folder is online only, for the calls that say what
    /// takes up space, which leave it out: one pass over the flags of every entry. `None` when
    /// nothing is, which is known at once in an index without `AttrSet::ONLINE`, and once
    /// `watch` is stopped.
    pub fn online_space(&self, watch: &crate::rows::QueryWatch) -> Option<crate::OnlineSpace> {
        let kept = self.attrs().contains(crate::AttrSet::ONLINE);
        kept.then(|| crate::space::online(&self.view(), watch))?
    }

    /// The living children of `folder` with what each takes up, the largest first, into `out`
    /// (cleared first), so that a pass over many folders reuses one allocation. `online` is
    /// this state's `online_space`. False, with
    /// nothing in `out`, for a folder that is not there and while the folder totals are not
    /// counted (`has_folder_sizes`).
    pub fn sized_children(
        &self,
        folder: FolderId,
        online: Option<&crate::OnlineSpace>,
        out: &mut Vec<crate::SizedChild>,
    ) -> bool {
        match &self.sizes {
            Some(sizes) => crate::space::children(&self.view(), sizes, online, folder, out),
            None => {
                out.clear();
                false
            }
        }
    }

    /// How many files lie beneath a living folder, at every depth: a few searches of the
    /// order map, whatever the size of the folder.
    pub fn files_beneath(&self, folder: FolderId) -> Option<u64> {
        crate::space::files_beneath(&self.view(), folder)
    }

    /// `files_beneath` for every child folder of `folder`, in no order.
    pub fn files_beneath_children(&self, folder: FolderId) -> Option<Vec<(FolderId, u64)>> {
        crate::space::files_beneath_children(&self.view(), folder)
    }

    /// The files beneath `folder` by extension, the largest total first: one pass over the
    /// rows beneath it, which tells `watch` how far it got. `None` for a folder that is not
    /// there and once `watch` is stopped.
    pub fn space_by_extension(
        &self,
        folder: FolderId,
        watch: &crate::rows::QueryWatch,
    ) -> Option<Vec<crate::ExtSpace>> {
        crate::space::by_extension(&self.view(), folder, watch)
    }

    /// One past the highest extension ID of this state.
    pub fn extension_count(&self) -> u32 {
        self.view().ext_count()
    }

    /// The bytes of extension `id`, without the dot, ASCII letters lowercase; empty for
    /// `NO_EXT`. IDs are this state's own.
    pub fn extension(&self, id: u32) -> &[u8] {
        match id {
            crate::NO_EXT => &[],
            _ => self.view().ext_name(id),
        }
    }

    /// How much of every folder the entries matching `q` take up. The order and the window of
    /// `q` are ignored, and `online` is this state's `online_space`. `None` while the folder
    /// totals are not counted, and once `q.watch` is stopped.
    pub fn matched_space(
        &self,
        q: &RowQuery<'_>,
        opt: &RowOptions,
        online: Option<&crate::OnlineSpace>,
    ) -> Result<Option<crate::MatchedSpace>, QueryError> {
        match &self.sizes {
            Some(sizes) => crate::space::matched(&self.view(), sizes, online, q, opt),
            None => Ok(None),
        }
    }

    /// `space_by_extension` of what the entries matching `q` take up, `m` being this state's
    /// `matched_space` of `q`: a folder that matches counts with everything beneath it.
    pub fn matched_by_extension(
        &self,
        q: &RowQuery<'_>,
        opt: &RowOptions,
        m: &crate::MatchedSpace,
        folder: FolderId,
        watch: &crate::rows::QueryWatch,
    ) -> Result<Option<Vec<crate::ExtSpace>>, QueryError> {
        crate::space::matched_by_extension(&self.view(), q, opt, m, folder, watch)
    }

    /// Drop the folder totals, so that `count_folder_sizes` counts them again. For
    /// measurement.
    #[doc(hidden)]
    pub fn forget_folder_sizes(&mut self) {
        self.sizes = None;
    }

    /// Build what the index otherwise builds on first use; see `NameIndex::warm`.
    pub fn warm(&self) {
        self.base.names.warm();
        let ix = &self.base.names;
        self.counts.classes.warm(ix.dictionary(), ix.extensions());
    }

    /// The index's memory as sections, in the order to touch them back in after the
    /// operating system trimmed it (see `pages`): the kinds a first screen (rows and type-tab
    /// counts) reads the most of per byte first, each kind across every segment
    /// (`pages::TOUCH_ORDER`), then what a first screen does not read (`Section::first`).
    /// The changes since the base (new names, changed entries) are left out: they are small
    /// and recently written.
    pub fn sections(&self) -> Vec<crate::pages::Section<'_>> {
        let mut s = crate::pages::Sections::new();
        self.tree.dir.sections(&mut s);
        self.base.segment_sections(&mut s);
        self.base.names.sections(&mut s);
        self.counts.sections(&mut s);
        self.tree.order.sections(&mut s);
        s.in_touch_order()
    }

    /// How many publishes led to this snapshot.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// The bytes last given to `Writer::set_mark`, if any.
    pub fn mark(&self) -> Option<&[u8]> {
        self.mark.as_deref()
    }

    /// The time last given to `set_listed` for a living folder: when the client last listed
    /// it itself. Kept while the folder keeps its ID (through renames, merges and dictionary
    /// rewrites), dropped when it leaves the index, saved with the state (a checkpoint; the log
    /// does not carry it, so a time set since the last checkpoint can be lost, which only means
    /// listing again).
    pub fn listed(&self, folder: FolderId) -> Option<i64> {
        self.listed.get(folder)
    }

    /// Keep `time` as when the client last listed `folder` itself, or with `None` forget it.
    /// Does nothing for a folder that does not exist. For a snapshot a writer will start from
    /// (a first index); a running index takes it through `Writer::set_listed`. A time outside
    /// 1..=u32::MAX seconds is forgotten instead.
    pub fn set_listed(&mut self, folder: FolderId, time: Option<i64>) {
        if self.tree.dir.get(folder).is_some_and(|e| e.exists()) {
            self.listed.set(folder, time);
        }
    }

    /// The client's last listing of every share folder, as last given to
    /// `Writer::set_full_listing`: saved with the listed times.
    pub fn full_listing(&self) -> Option<crate::FullListing> {
        self.listed.full
    }

    /// Record the client's last full listing, for a snapshot a writer will start from (a first
    /// index); a running index takes it through `Writer::set_full_listing`.
    pub fn set_full_listing(&mut self, full: Option<crate::FullListing>) {
        self.listed.full = full;
    }

    /// Take the listed times of `from` (`set_listed`), when both stand on the same base and
    /// nothing changed since: a first index saved and reopened as a new snapshot of the same
    /// base. Otherwise nothing is taken, which only means listing again.
    pub fn keep_listed_from(&mut self, from: &Snapshot) {
        let unchanged = |s: &Snapshot| {
            s.runs.is_empty()
                && s.tree.new_folders.len() == 0
                && s.dead.iter().all(|d| d.count() == 0)
        };
        if Arc::ptr_eq(&self.base, &from.base) && unchanged(self) && unchanged(from) {
            self.listed = from.listed.clone();
        }
    }

    /// The base this snapshot was built on.
    pub fn base(&self) -> &Arc<Base> {
        &self.base
    }

    /// The optional attributes this index keeps: what its queries may filter and sort by
    /// beyond size and modified time, and what `entry` reads back.
    pub fn attrs(&self) -> AttrSet {
        self.base.attrs()
    }

    pub(crate) fn view(&self) -> View<'_> {
        View {
            base: &self.base,
            tree: &self.tree,
            dead: &self.dead,
            runs: &self.runs,
            names: Some(&self.names),
            counts: Some(&self.counts),
        }
    }

    /// The entries matching `q`, counted, ordered and cut to the window asked for.
    ///
    /// Sorted by size, a folder sorts by its total (`folder_size`) once totals are counted, as
    /// the window shows it; before, and in every filter, by its own row's size, which is 0
    /// for a folder a walk listed. See `sizes::query`.
    pub fn query(&self, q: &RowQuery<'_>, opt: &RowOptions) -> Result<RowHits, QueryError> {
        if let (Some(sizes), crate::rows::SortKey::Attr(crate::attr::Attr::Size)) =
            (&self.sizes, q.order.key)
        {
            if q.kind != crate::rows::Kind::Files && q.limit > 0 {
                return crate::sizes::query(&self.view(), sizes, q, opt);
            }
        }
        crate::rows::run(&self.view(), q, opt)
    }

    /// Every name with a living entry that `pat` finds close (`Pattern::close`) and, unless
    /// `exact` is set, that the exact words do not match: its ID, its score, the edits its
    /// typo words took, whether the exact words match it, and how many living entries carry
    /// it, in ID order. Nothing when no word of `pat` is long enough to match loosely
    /// (`Pattern::any`). Typo words are tested only on names
    /// holding one of their pieces (`Pattern::typo_pieces`), found by the name scan first. The
    /// pass is split across cores for a large dictionary and reads compressed names a page at
    /// a time. When `watch` is stopped it returns soon, with what it found so far, which means
    /// nothing.
    pub fn similar_names(
        &self,
        pat: &crate::fuzzy::Pattern,
        watch: Option<&crate::rows::QueryWatch>,
        exact: bool,
    ) -> Vec<SimilarName> {
        if !pat.any() {
            return Vec::new();
        }
        let view = self.view();
        let cands = crate::rows::typo_candidates(&view, pat, &RowOptions::default());
        let cands = &cands;
        let ok = |id: u32| {
            move |i: usize| {
                let cand = cands.get(i).and_then(Option::as_ref);
                cand.is_none_or(|names| names.contains(id))
            }
        };
        let dict = self.base.names.dictionary();
        let dict_names = dict.names() as u32;
        let stopped = || watch.is_some_and(|w| w.stopped());
        let keep = |id: u32, name: &[u8], s: &mut crate::fuzzy::Scratch| -> Option<SimilarName> {
            let c = pat.close(name, s, &ok(id)).filter(|c| exact || !c.exact)?;
            let weight = view.weight(id);
            (weight > 0).then_some(SimilarName {
                id,
                score: c.score,
                typos: c.typos,
                exact: c.exact,
                weight,
            })
        };
        // Lanes take pieces of the dictionary in turn, so that a stretch of long names (they
        // cluster, being sorted) does not fall to one lane; small enough to notice a stop.
        const PIECE: u32 = 1 << 12;
        let next = std::sync::atomic::AtomicU32::new(0);
        let lane = || -> Vec<SimilarName> {
            let mut s = crate::fuzzy::Scratch::default();
            let mut out = Vec::new();
            loop {
                let at = next.fetch_add(PIECE, std::sync::atomic::Ordering::Relaxed);
                if at >= dict_names || stopped() {
                    break;
                }
                dict.for_names(at, (at + PIECE).min(dict_names), |id, name| {
                    out.extend(keep(id, name, &mut s));
                });
            }
            out
        };
        let lanes = if dict_names >= 16 * PIECE {
            crate::search::split_lanes()
        } else {
            1
        };
        let found = crate::par::run_all((0..lanes).map(|_| &lane));
        let mut out: Vec<SimilarName> = found.into_iter().flatten().collect();
        out.sort_unstable_by_key(|n| n.id);
        let mut s = crate::fuzzy::Scratch::default();
        for id in dict_names..view.name_count() {
            out.extend(keep(id, &view.name(id), &mut s));
        }
        out
    }

    /// The folders whose paths hold the words of every chain loosely, in order, as a query's
    /// close matches take folder words: each word in a folder's name as `Pattern::close` says
    /// (a substring, its letters in order, or within its typo budget). Chains of whole names
    /// (`in:`) stay exact. The first set takes no typos, the second takes them too; both hold
    /// `folder_set_of`'s set for the same chains.
    pub fn close_folder_sets(
        &self,
        chains: &[crate::within::Chain<'_>],
        fold: crate::fold::Fold,
        opt: &RowOptions,
    ) -> Result<(crate::within::FolderSet, crate::within::FolderSet), QueryError> {
        crate::rows::close_folder_sets(&self.view(), chains, fold, opt)
    }

    /// Bench probe (`perf search-cost`): `f` with each base dictionary name of IDs `a..b`, as
    /// passes over every name read them.
    #[doc(hidden)]
    pub fn probe_for_names(&self, a: u32, b: u32, f: impl FnMut(u32, &[u8])) {
        self.base.names.dictionary().for_names(a, b, f)
    }

    /// Every folder ID's parent and name ID, by ID: `u32::MAX` for both of a free ID and for
    /// the root's parent; a top folder's parent is `ROOT`. For a pass over the folders,
    /// parents first (a parent's ID may be higher than its child's).
    pub fn folder_parents_and_names(&self) -> (Vec<u32>, Vec<u32>) {
        let f = crate::within::Folders::read(&self.view());
        (f.parent, f.name)
    }

    /// The IDs of the names that hold `word`, compared as `fold` says, and have a living
    /// entry, found by the scan a query's word uses (prefilter and kernel), in no set order:
    /// for a `RowQuery::names` set of names holding any of several words.
    pub fn names_holding(
        &self,
        word: &[u8],
        fold: crate::fold::Fold,
    ) -> Result<Vec<u32>, QueryError> {
        crate::rows::names_holding(&self.view(), word, fold, &RowOptions::default())
    }

    /// The bytes of name `id`, as `similar_names` gives IDs.
    pub fn name_of(&self, id: u32) -> Name<'_> {
        self.view().name(id)
    }

    /// One more than the highest name ID: the size of a `RowQuery::names` set.
    pub fn name_count(&self) -> u32 {
        self.view().name_count()
    }

    /// `query` with every folder by its own row's size, totals counted or not: for the tiny
    /// profile's shadow, which holds only part of the tree and so no true totals.
    pub(crate) fn query_own_sizes(
        &self,
        q: &RowQuery<'_>,
        opt: &RowOptions,
    ) -> Result<RowHits, QueryError> {
        crate::rows::run(&self.view(), q, opt)
    }

    /// The folders beneath every chain of folder words, for `RowQuery::within`: those whose
    /// path, from the top down to the folder itself, holds folders whose names contain the
    /// words of each chain in order, with any folders between, or are the words of the chain,
    /// next to one another (`Chain::whole`). Words are compared with names as a query's `text`
    /// is, by `fold`. Fails as a `text` would for a word that is empty once folded or holds
    /// the separator byte.
    pub fn folder_set_of(
        &self,
        chains: &[crate::within::Chain<'_>],
        fold: crate::fold::Fold,
        opt: &RowOptions,
    ) -> Result<crate::within::FolderSet, QueryError> {
        crate::rows::folder_set(&self.view(), chains, fold, opt)
    }

    /// `q` prepared to test entries one at a time (see `RowTest`). Refuses what `query`
    /// refuses.
    pub fn row_test(&self, q: &RowQuery<'_>) -> Result<crate::rows::RowTest<'_>, QueryError> {
        crate::rows::RowTest::new(self.view(), q)
    }

    /// The total of `q`, of its folders, and of its files in each of `sets`, in one pass:
    /// what `query` answers with `want_total` for each. `None` when `q` is not one that can be
    /// answered this way (see `rows::tab_totals`); ask `query` for each total then.
    pub fn query_tabs(
        &self,
        q: &RowQuery<'_>,
        sets: &[crate::rows::ExtSet<'_>],
        opt: &RowOptions,
    ) -> Result<Option<crate::rows::TabTotals>, QueryError> {
        crate::rows::tab_totals(&self.view(), q, sets, opt)
    }

    /// Living entries.
    pub fn rows(&self) -> u64 {
        self.view().living()
    }

    /// Living folders, the root included.
    pub fn folders(&self) -> u64 {
        self.tree.order.folders()
    }

    /// Sizes of the parts, for measurement.
    pub fn stats(&self) -> SnapshotStats {
        SnapshotStats {
            version: self.version,
            living_rows: self.rows(),
            living_folders: self.folders(),
            pieces: self.tree.order.pieces(),
            order_bytes: self.tree.order.bytes(),
            directory_bytes: self.tree.dir.bytes() + self.tree.new_folders.bytes(),
            new_folders: self.tree.new_folders.len(),
            runs: self.runs.len(),
            run_rows: self.runs.iter().map(|(r, _)| r.len() as u64).sum(),
            run_bytes: self.runs.iter().map(|(r, d)| r.bytes() + d.bytes()).sum(),
            dead_base_rows: self.dead.iter().map(|d| d.count() as u64).sum(),
            dead_run_rows: self.runs.iter().map(|(_, d)| d.count() as u64).sum(),
            new_names: self.names.len(),
            name_bytes: self.names.bytes(),
            count_bytes: self.counts.bytes(),
            listed_bytes: self.listed.bytes(),
            size_bytes: self.sizes.as_ref().map_or(0, |s| s.bytes()),
        }
    }

    /// Heap bytes held, for accounting: the base by part and the changes beyond it. Costs a
    /// walk over the segments and the tree's chunks, not over the entries.
    pub fn bytes(&self) -> SnapshotBytes {
        let (t, b) = (&self.tree, &self.base.tree);
        SnapshotBytes {
            base: self.base.bytes(),
            tree: t.dir.bytes_beyond(&b.dir)
                + t.order.bytes_beyond(&b.order)
                + t.new_folders.bytes_beyond(&b.new_folders),
            runs: self
                .runs
                .iter()
                .map(|(r, d)| r.bytes() + d.bytes())
                .sum::<usize>()
                + self.dead.iter().map(Bits::bytes).sum::<usize>(),
            names: self.names.bytes(),
            counts: self.counts.bytes(),
            listed: self.listed.bytes(),
            sizes: self.sizes.as_ref().map_or(0, |s| s.bytes()),
        }
    }

    /// Heap bytes this index holds once its cache of decoded name pages is full: `bytes` and
    /// the room that cache has left. With compressed names the cache starts empty at opening
    /// and fills to about 18 MB at 20M names as queries run, so this, not `bytes`, is what the
    /// memory budget charges as resident and what Auto weighs against a limit (`fits`): the
    /// layout chosen at opening then still fits once the cache has filled.
    pub fn bytes_when_full(&self) -> u64 {
        let room = self.base.names.dictionary().name_cache_room();
        (self.bytes().total() + room) as u64
    }

    /// The places of a folder's stretch of tree order, found with or without the build's
    /// hint. For measurement.
    #[doc(hidden)]
    pub fn stretch_of(&self, folder: FolderId, use_hint: bool) -> Option<(u64, u64)> {
        self.view().layout().stretch(folder, use_hint)
    }

    /// Read the entry a hit names. `None` for a handle that names no living row here.
    pub fn entry(&self, hit: Hit) -> Option<Entry<'_>> {
        self.view().entry(hit)
    }

    /// The names from the root down to the entry, its own name last.
    pub fn path(&self, hit: Hit) -> Option<Vec<Name<'_>>> {
        self.view().path(hit)
    }

    /// Read the entry a hit names, and write its full path into `out` (cleared first), as the
    /// engine's `path_of` joins `path`'s names: `/a/b/name`, or `C:\a\b\name` on Windows.
    /// `stack` is scratch for the parents' name IDs. Once `out` and `stack` are large enough
    /// this allocates only for a name that is not kept as bytes (a compressed dictionary).
    pub fn write_path(
        &self,
        hit: Hit,
        out: &mut Vec<u8>,
        stack: &mut Vec<u32>,
    ) -> Option<Entry<'_>> {
        self.view().write_path(hit, out, stack)
    }

    /// The living entry with this parent and name: an entry's lasting identity, looked up.
    pub fn lookup(&self, parent: FolderId, name: &[u8]) -> Option<Hit> {
        self.view().lookup(parent, name)
    }

    /// A folder's children, in name order. `None` for a folder that does not exist.
    pub fn children(&self, folder: FolderId) -> Option<Vec<Hit>> {
        self.view().children(folder)
    }

    /// The folder reached from the root through these names, compared byte for byte.
    pub fn folder_by_path(&self, components: &[&[u8]]) -> Option<FolderId> {
        self.view().folder_by_path(components)
    }

    /// The folder a folder is in. `None` for the root and for a folder that does not exist.
    pub fn parent_of(&self, folder: FolderId) -> Option<FolderId> {
        self.tree
            .dir
            .get(folder)
            .map(|e| e.parent)
            .filter(|&p| p != NONE)
    }

    /// The names from the root down to a folder, its own last; none for the root and for a
    /// folder that does not exist.
    pub fn folder_names(&self, folder: FolderId) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let mut at = self.tree.dir.get(folder);
        while let Some(e) = at.filter(|e| e.parent != NONE) {
            out.push(self.name_of(e.name).to_vec());
            at = self.tree.dir.get(e.parent);
        }
        out.reverse();
        out
    }

    /// Every living row of a folder, with its name ID, in name order.
    pub(crate) fn living_rows(&self, folder: FolderId) -> Vec<(u32, RowRef)> {
        self.view().living_rows(folder)
    }

    /// A row's name ID and what it holds.
    pub(crate) fn row(&self, r: RowRef) -> (u32, Found) {
        self.view().row(r)
    }

    /// The bytes of a name.
    pub(crate) fn name(&self, id: u32) -> Name<'_> {
        self.view().name(id)
    }

    /// Mark a base row dead and count it out, for tests that do not go through the writer.
    #[cfg(test)]
    pub(crate) fn kill(&mut self, seg: usize, row: u32) {
        if self.dead[seg].set(row) {
            let id = self.base.segments[seg].name_ids.get(row as usize);
            let base = self.base.clone();
            let names = crate::delta::AllNames {
                base: &base.names,
                new: &self.names,
            };
            self.counts.apply(&[(id, -1)], &names);
        }
    }
}

/// A similar name (`Snapshot::similar_names`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SimilarName {
    pub id: u32,
    pub score: i32,
    /// Edits its typo words took (`Close::typos`).
    pub typos: u32,
    /// Whether the exact words match it (`Close::exact`).
    pub exact: bool,
    /// Its living entries.
    pub weight: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::tests::sample_base;
    use crate::base::ROOT;
    use crate::writer::{Writer, WriterOptions};

    #[test]
    fn sections_cover_the_base_and_list_the_first_rows_side_first() {
        let base = Arc::new(sample_base());
        let s = Snapshot::new(base.clone());
        s.warm();
        let sections = s.sections();
        // Once the side of the first screen ends, it does not start again.
        let firsts = sections.iter().take_while(|x| x.first()).count();
        assert!(firsts > 0);
        assert!(sections[firsts..].iter().all(|x| !x.first()));
        for kind in [
            "folder directory",
            "folder rows",
            "names",
            "name rank",
            "size",
        ] {
            assert!(
                sections[..firsts].iter().any(|x| x.name() == kind),
                "{kind}: {sections:#?}"
            );
        }
        assert!(sections[firsts..].iter().any(|x| x.name() == "signatures"));
        // Everything the snapshot counts is listed, but for the three-byte count table (a
        // hash map) and the lists of chunks.
        let listed: usize = sections.iter().map(|x| x.bytes()).sum();
        let b = s.bytes();
        let c = &base.names.counts;
        let g3 = c.bytes() - (c.g1.len() + c.g2.len()) * 16;
        let expected = b.total() - g3;
        assert!(
            listed * 100 >= expected * 95 && listed <= expected + b.base.spare,
            "sections {listed} for {expected} counted: {sections:#?} {b:?}"
        );
        for x in &sections {
            assert!(x.touch(0, usize::MAX) >= 1, "{x:?}");
        }
    }

    /// At 20M entries in 20 segments, touching segment by segment (each segment's folder
    /// tables, lists and columns, then the names layer) left most of a first screen's pages
    /// out 50 ms after the summon: the pages it reads are spread over every segment and over
    /// the names layer's rank, weight and extension tables. The sections come a kind at a
    /// time across all segments instead, the kinds a first screen reads most of per byte
    /// first, the name-to-entries lists and the names last of those.
    #[test]
    fn sections_come_a_kind_at_a_time_across_segments_densest_first() {
        use crate::base::tests::{cut, sample};
        let base = Arc::new(Base::build(&sample(), &cut(3, 1)).unwrap());
        assert!(base.segments.len() >= 3, "{}", base.segments.len());
        let s = Snapshot::new(base);
        s.warm();
        let sections = s.sections();
        let ranks: Vec<usize> = sections
            .iter()
            .map(|x| crate::pages::touch_rank(x.name()))
            .collect();
        assert!(ranks.is_sorted(), "{sections:#?}");
        // Every kind has its place: a new one is not left to go last unseen. With the names
        // compressed (the RAM limit's rung), too.
        assert!(
            sections.iter().all(|x| crate::pages::listed(x.name())),
            "{sections:#?}"
        );
        let packed = Snapshot::new(Arc::new(s.base.with_compressed_names()));
        packed.warm();
        let packed = packed.sections();
        assert!(
            packed.iter().any(|x| x.name() == "compressed names"),
            "{packed:#?}"
        );
        assert!(
            packed.iter().all(|x| crate::pages::listed(x.name())),
            "{packed:#?}"
        );
        // Each kind's sections are together, segment after segment.
        let mut seen: Vec<&str> = Vec::new();
        for x in &sections {
            if seen.last() != Some(&x.name()) {
                assert!(
                    !seen.contains(&x.name()),
                    "{} again: {sections:#?}",
                    x.name()
                );
                seen.push(x.name());
            }
        }
        let at = |kind: &str| seen.iter().position(|&n| n == kind).expect(kind);
        // The dense tables before the folder tables, those before the columns, the columns
        // before the name-to-entries lists, the lists before the names.
        assert!(at("name rank") < at("folder rows"));
        assert!(at("folder rows") < at("folder directory"));
        assert!(at("folder directory") < at("size"));
        assert!(at("size") < at("name ids"));
        assert!(at("postings present") < at("names"));
        assert!(at("names") < at("signatures"));
        let rows = sections
            .iter()
            .filter(|x| x.name() == "folder rows")
            .count();
        assert!(rows >= 3, "folder rows of every segment: {sections:#?}");
    }

    #[test]
    fn bytes_count_the_base_once_and_changes_beside_it() {
        let base = Arc::new(sample_base());
        let fresh = Snapshot::new(base.clone()).bytes();
        assert_eq!(fresh.base, base.bytes());
        assert_eq!(fresh.total(), fresh.base.total() + fresh.changes());
        // A copy of the base's tree holds only its lists of shared chunks.
        assert!(
            fresh.tree < fresh.base.tree,
            "{} >= {}",
            fresh.tree,
            fresh.base.tree
        );

        let mut w = Writer::new(&Snapshot::new(base.clone()), WriterOptions::default());
        for i in 0..50 {
            let f = w
                .put_folder(ROOT, format!("new{i}").as_bytes(), 0)
                .expect("a folder under the root");
            w.put_file(f, b"file.txt", i, 0).expect("a file");
        }
        let changed = w.publish().expect("changes publish").bytes();
        assert_eq!(changed.base, fresh.base);
        assert!(changed.tree > fresh.tree);
        assert!(changed.runs > fresh.runs);
        assert!(changed.names > fresh.names);
    }
}
