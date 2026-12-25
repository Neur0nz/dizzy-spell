//! What a row query asks, and the switches of how it is answered.

use super::labels::Labels;
use crate::attr::{bias, Attr, AttrSet, Attrs, Ranges};
use crate::error::QueryError;
use crate::fold::{fold_byte, fold_name, Fold, SEP};
use crate::search::Options;
use crate::view::Hit;
use crate::within::FolderSet;

/// What rows are sorted by. Ties are always broken by tree order, ascending.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SortKey {
    /// Folder by folder in depth-first order, each folder's children in name order. This is the
    /// order of the parent's path and then the name.
    #[default]
    Tree,
    /// Dictionary order of the name.
    Name,
    /// The value of an attribute.
    Attr(Attr),
    /// What the entry is called by a table (`Labels`), ignoring ASCII case.
    Label(&'static Labels),
    /// The hidden, read-only and system flags (`Attrs::FLAG_BITS`), as the number their bits
    /// make: an entry with none comes first. The index must keep `AttrSet::FLAGS`.
    Flags,
}

impl SortKey {
    /// The optional attribute an index must keep to sort by this; empty for most.
    pub fn needs(self) -> AttrSet {
        match self {
            SortKey::Attr(attr) => attr.needs(),
            SortKey::Flags => AttrSet::FLAGS,
            SortKey::Tree | SortKey::Name | SortKey::Label(_) => AttrSet::EMPTY,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Order {
    pub key: SortKey,
    /// Reverses the key. Ties are still broken by tree order ascending, except for `Tree`
    /// itself, which is reversed as a whole.
    pub descending: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Kind {
    #[default]
    Any,
    Files,
    Folders,
}

/// A row query. Every condition given must hold. Build one with `RowQuery::default()` and
/// assign the fields wanted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RowQuery<'a> {
    /// The name contains this, compared as `fold` says.
    pub text: Option<&'a [u8]>,
    /// The name's extension equals this, ignoring ASCII case. Given without the dot.
    pub ext: Option<&'a [u8]>,
    /// More words the name contains, each compared as `fold` says. Unlike `text` these are not
    /// scanned for: each is tested on the names the other conditions leave, once per name.
    pub also: &'a [&'a [u8]],
    /// Words the name does not contain, compared as `fold` says. Tested like `also`.
    pub not: &'a [&'a [u8]],
    /// The name's extension is one of a set, or none of it.
    pub exts: Option<ExtSet<'a>>,
    /// The entry lies anywhere beneath this folder.
    pub scope: Option<u32>,
    /// The entry's folder is in this set (`Snapshot::folder_set_of`, of the snapshot queried):
    /// the entry lies beneath folders whose names hold the words of a query's folder chains.
    /// Holds together with `scope`.
    pub within: Option<&'a FolderSet>,
    pub kind: Kind,
    /// Size within this range, both ends included.
    pub size: Option<(u64, u64)>,
    /// Modified time within this range, both ends included.
    pub modified: Option<(i64, i64)>,
    /// Creation time within this range, both ends included. The index must keep
    /// `AttrSet::CREATED`. An unknown creation time is `Attrs::UNKNOWN_TIME`, the least time,
    /// so only a range from `i64::MIN` holds it.
    pub created: Option<(i64, i64)>,
    /// Last access time within this range, both ends included. The index must keep
    /// `AttrSet::ACCESSED`.
    pub accessed: Option<(i64, i64)>,
    /// Owned by this user ID. The index must keep `AttrSet::OWNER`.
    pub owner: Option<u32>,
    /// `(mask, want)`: the bits of `mask` among the entry's hidden, read-only and system flags
    /// (`Attrs::HIDDEN`, `READONLY`, `SYSTEM`) are exactly those of `want`. Bits of `mask`
    /// that are not these flags, and bits of `want` outside `mask`, are ignored; a mask with
    /// none of them holds every entry. The index must keep `AttrSet::FLAGS`.
    pub flags: Option<(u8, u8)>,
    pub order: Order,
    /// Matching rows to skip before the window.
    pub offset: usize,
    /// Rows in the window.
    pub limit: usize,
    /// Whether to count every matching row. Without it a window can often be returned after
    /// looking at only a few rows, and `RowHits::total` is `None`.
    pub want_total: bool,
    /// How `text`, `also` and `not` are compared with names: ignoring case, and accents too
    /// with `Fold::Bare`.
    pub fold: Fold,
    /// Where the query learns that it is no longer wanted, and where one that reads from disk
    /// (the tiny profile) tells how far it got. What a stopped query returns means nothing.
    pub watch: Option<&'a QueryWatch>,
    /// Only names whose ID has its bit set here (bit `id % 64` of word `id / 64`): a set of
    /// names chosen by the caller, such as the similar names of `Snapshot::similar_names`.
    /// Name IDs are a snapshot's own, so the set is only meaningful for the snapshot it came
    /// from. The tiny profile refuses it (`QueryError::NamesUnsupported`).
    pub names: Option<&'a [u64]>,
    /// A test of each name's bytes as stored, beyond its words: the patterns of a query
    /// (wildcards, `regex:`, `case:`). Tested like `also`, so give the words every name it
    /// admits must hold as `text` or `also`, for the scan to find them first.
    pub matches: Option<&'a NameMatch>,
}

/// A test of a name's bytes as stored (`RowQuery::matches`). Two are equal only when they are
/// the same test.
#[derive(Clone)]
pub struct NameMatch(std::sync::Arc<NameFn>);

type NameFn = dyn Fn(&[u8]) -> bool + Send + Sync;

impl NameMatch {
    pub fn new(f: impl Fn(&[u8]) -> bool + Send + Sync + 'static) -> NameMatch {
        NameMatch(std::sync::Arc::new(f))
    }

    /// Whether `name`, as stored, passes.
    #[inline]
    pub fn holds(&self, name: &[u8]) -> bool {
        (self.0)(name)
    }
}

impl std::fmt::Debug for NameMatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("NameMatch")
    }
}

impl PartialEq for NameMatch {
    fn eq(&self, other: &NameMatch) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for NameMatch {}

/// How far a query that reads from disk has got, and a way to stop it: a query told to stop
/// returns soon, with rows and counts that mean nothing.
#[derive(Debug, Default)]
pub struct QueryWatch {
    stop: std::sync::atomic::AtomicBool,
    /// Thousandths of the query's longest stretch done, plus one; 0 before it starts one.
    permille: std::sync::atomic::AtomicU32,
}

/// A watch does not change what a query means: any two are equal.
impl PartialEq for QueryWatch {
    fn eq(&self, _: &QueryWatch) -> bool {
        true
    }
}

impl Eq for QueryWatch {}

impl QueryWatch {
    /// Who sees this stopped (`stopped`) sees what was stopped before it too.
    pub fn stop(&self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Thousandths of the stretch being read that are done, once a query has begun one that
    /// takes more than a few reads.
    pub fn progress(&self) -> Option<u32> {
        match self.permille.load(std::sync::atomic::Ordering::Relaxed) {
            0 => None,
            p => Some(p - 1),
        }
    }

    /// `done` of `of` read.
    pub(crate) fn tell(&self, done: u64, of: u64) {
        let p = (done.min(of) as u128 * 1000 / of.max(1) as u128) as u32;
        self.permille
            .store(p + 1, std::sync::atomic::Ordering::Relaxed);
    }
}

impl Default for RowQuery<'_> {
    fn default() -> Self {
        RowQuery {
            text: None,
            ext: None,
            also: &[],
            not: &[],
            exts: None,
            scope: None,
            within: None,
            kind: Kind::Any,
            size: None,
            modified: None,
            created: None,
            accessed: None,
            owner: None,
            flags: None,
            order: Order::default(),
            offset: 0,
            limit: 0,
            want_total: true,
            fold: Fold::Case,
            watch: None,
            names: None,
            matches: None,
        }
    }
}

impl RowQuery<'_> {
    /// The ranges per attribute, in the stored form.
    pub(crate) fn ranges(&self) -> Ranges {
        let time = |r: Option<(i64, i64)>| r.map(|(lo, hi)| (bias(lo), bias(hi)));
        let mut ranges = [None; Attr::COUNT];
        ranges[Attr::Size.index()] = self.size;
        ranges[Attr::Modified.index()] = time(self.modified);
        ranges[Attr::Created.index()] = time(self.created);
        ranges[Attr::Accessed.index()] = time(self.accessed);
        ranges[Attr::Owner.index()] = self.owner.map(|id| (id as u64, id as u64));
        ranges
    }

    /// The optional attributes the index must keep to answer this query.
    pub fn needs(&self) -> AttrSet {
        let mut needs = AttrSet::EMPTY.with(AttrSet::FLAGS, self.flags.is_some());
        for (attr, range) in Attr::ALL.into_iter().zip(self.ranges()) {
            needs = needs.with(attr.needs(), range.is_some());
        }
        needs.union(self.order.key.needs())
    }

    /// Refuse a query that asks for more than an index with the attributes `kept` can answer.
    pub(crate) fn check_attrs(&self, kept: AttrSet) -> Result<(), QueryError> {
        let missing = self.needs().without(kept);
        if missing.is_empty() {
            Ok(())
        } else {
            Err(QueryError::NotIndexed(missing.first()))
        }
    }

    /// `flags` cut to the bits that are tested: `None` when none is.
    pub(crate) fn flag_test(&self) -> Option<(u8, u8)> {
        let (mask, want) = self.flags?;
        let mask = mask & Attrs::FLAG_BITS;
        (mask != 0).then_some((mask, want & mask))
    }
}

/// Refuse an extension that no name can have.
pub(crate) fn check_ext(ext: &[u8]) -> Result<(), QueryError> {
    if ext.is_empty() || ext.contains(&SEP) || ext.contains(&b'.') {
        return Err(QueryError::BadExtension);
    }
    Ok(())
}

/// The words of `RowQuery::also` or `not`, folded, each with whether it is compared with ASCII
/// folding only: one that is not UTF-8 is, as a needle is.
pub(crate) fn folded_words(
    words: &[&[u8]],
    fold: Fold,
) -> Result<Vec<(Vec<u8>, bool)>, QueryError> {
    let one = |w: &&[u8]| {
        if w.contains(&SEP) {
            return Err(QueryError::SeparatorInText);
        }
        let plain = std::str::from_utf8(w).is_err();
        let folded = if plain {
            w.iter().map(|&b| fold_byte(b)).collect()
        } else {
            fold_name(w, fold)
        };
        if folded.is_empty() {
            return Err(QueryError::EmptyText);
        }
        Ok((folded, plain))
    };
    words.iter().map(one).collect()
}

/// A set of extensions, each given without the dot and compared ignoring ASCII case. A name
/// without an extension is in no set, so it passes exactly the sets with `outside`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExtSet<'a> {
    pub exts: &'a [&'a [u8]],
    /// Admit the names whose extension is not in `exts` instead.
    pub outside: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct RowHits {
    /// The number of matching entries. `None` exactly when the query did not ask for it.
    pub total: Option<u64>,
    /// The window, in the order asked for.
    pub rows: Vec<Hit>,
}

/// How matching names become rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expand {
    /// Walk the rows of the scope and test each row's name. The plain path.
    Rows,
    /// Look each matching name up in the name-to-entries lists.
    Lists,
    /// Whichever is estimated to cost less.
    Auto,
}

/// One switch per optimization. Every combination returns the same results.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RowOptions {
    /// The switches of the name scan.
    pub names: Options,
    pub expand: Expand,
    /// Apply a scope as a range of rows instead of testing each row's folder.
    pub scope_rows: bool,
    /// Let a block's header accept or reject the whole block for a size or time filter.
    pub zone_maps: bool,
    /// When rows are produced in the order asked for, take the window as they come and stop
    /// once it is full, and take the total from counts already held, instead of collecting,
    /// counting and sorting everything.
    pub early_exit: bool,
    /// Keep only the rows that can be in the window while collecting, instead of sorting
    /// everything.
    pub top_k: bool,
    /// When sorting by size or time, pass over a block whose header shows that none of its
    /// rows can enter the window. Also: when the rows of runs are kept by key rather than
    /// merged in order, offer them as they come and count a row whose key cannot enter the
    /// window without building its place.
    pub key_bounds: bool,
    /// While walking rows, test names against the query directly instead of scanning the whole
    /// dictionary first, as long as few rows have needed it.
    pub direct_names: bool,
    /// While walking, decode a column a whole block at a time instead of reading each value on
    /// its own.
    pub block_decode: bool,
    /// Take tree order and scopes from the order map. Off, they come from parents and names:
    /// every folder is ranked by comparing paths and each row's folder is tested against the
    /// scope by following parents.
    pub order_map: bool,
    /// Start the search for a scope's stretch from the length the build recorded.
    pub subtree_hint: bool,
    /// Count a range's living rows as its rows minus the dead ones, from a count kept per chunk
    /// of the dead-row bitmap, instead of testing each row.
    pub dead_counts: bool,
    /// Find a run's rows of a name by searching its name ordering, instead of filtering every
    /// run row in scope once and grouping them by name.
    pub run_names: bool,
    /// Put a name's base rows in tree order by stepping through the ranges in tree order when
    /// the ranges are no more than the name's rows, and otherwise by tagging each row with its
    /// place and sorting. Off: always tag and sort.
    pub piece_steps: bool,
    /// In a walk in tree order, merge the run rows in piece by piece as the walk reaches each
    /// piece, building a row's place only when it is taken. Off: build the place of every
    /// matching run row and sort them all before the walk starts.
    pub delta_merge: bool,
    /// When run rows are kept by key, take each block of a run as a whole where its header
    /// decides it: pass over a block whose least and greatest size or time miss a range, drop
    /// the range test where they lie inside it, and, sorted by size or time, offer the blocks
    /// best first and count without offering, or pass over, a block none of whose rows can
    /// enter the window. Off: every run row in scope is tested on its own, in run order.
    pub run_headers: bool,
    /// Count "only files" or "only folders" with no scope and no range from the folder table:
    /// the folders whose name matches, and for files the entries behind the matching names
    /// less those folders. Off: every row is walked and its kind tested.
    pub folder_table: bool,
    /// In a walk, take the files or the folders of a block from the segment's list of folder
    /// rows instead of testing each row's flags. Off: the flags of every row are read.
    pub folder_rows: bool,
    /// Split a walk over many rows whose order does not matter (kept by key, or counted)
    /// across threads (`Exec::walk_lanes`).
    pub walk_lanes: bool,
}

impl Default for RowOptions {
    fn default() -> RowOptions {
        RowOptions {
            names: Options::default(),
            expand: Expand::Auto,
            scope_rows: true,
            zone_maps: true,
            early_exit: true,
            top_k: true,
            key_bounds: true,
            direct_names: true,
            block_decode: true,
            order_map: true,
            subtree_hint: true,
            dead_counts: true,
            run_names: true,
            piece_steps: true,
            delta_merge: true,
            run_headers: true,
            folder_table: true,
            folder_rows: true,
            walk_lanes: true,
        }
    }
}

impl RowOptions {
    /// Every optimization off.
    pub fn all_off() -> RowOptions {
        RowOptions {
            names: Options::all_off(),
            expand: Expand::Rows,
            scope_rows: false,
            zone_maps: false,
            early_exit: false,
            top_k: false,
            key_bounds: false,
            direct_names: false,
            block_decode: false,
            order_map: false,
            subtree_hint: false,
            dead_counts: false,
            run_names: false,
            piece_steps: false,
            delta_merge: false,
            run_headers: false,
            folder_table: false,
            folder_rows: false,
            walk_lanes: false,
        }
    }
}
