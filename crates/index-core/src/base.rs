//! The base: every entry of one source as rows grouped by folder, with the name index over them.
//!
//! A build numbers folders depth-first with each folder's children in name order; the root is
//! folder 0. That number becomes the folder's ID, which never changes afterwards. Rows are laid
//! out folder by folder in that order and cut into segments at folder boundaries. Each segment
//! holds its folders with local numbers (their positions), their rows with local numbers, its
//! own columns and its own name-to-entries list. Nothing in a segment refers to a number inside
//! another segment: a folder elsewhere is named by its ID, and tree order across segments lives
//! in the order map.

use crate::attr::{Attr, AttrSet, Attrs, Optional};
use crate::chunks::Chunked;
use crate::column::Column;
use crate::error::BuildError;
use crate::packed::{Ints, Mono, RowFlags};
use crate::paged::U32s;
use crate::postings::Postings;
use crate::search::NameIndex;
use crate::tree::{number_of, place_of, pos, Directory, FolderId, OrderMap, Piece, NEW, NONE};
use crate::view::{Entry, Hit, View};
use std::sync::Arc;

mod children;
mod fill;
mod layout;
mod names;
use children::Children;
pub(crate) use fill::{Feed, Finisher, RowsOut, SegmentOut, SegmentRows, WriteSegment};
pub(crate) use layout::{Layout, Span};
#[cfg(test)]
pub(crate) use names::name_hash;
pub(crate) use names::{dict_rank_below, SealScratch};
use names::{names_by_hash, names_by_sort};

/// The `parent` of an entry that sits directly in the root.
pub const NO_PARENT: u32 = u32::MAX;
/// The ID of the root.
pub const ROOT: FolderId = 0;

/// Bit of a row's flags that marks a folder.
pub(crate) const FLAG_DIR: u8 = 1;

/// One file or folder handed to `Base::build`.
#[derive(Clone, Copy, Debug)]
pub struct EntryInput<'a> {
    /// The position in the input of the folder this entry is in, or `NO_PARENT`.
    pub parent: u32,
    pub name: &'a [u8],
    pub is_dir: bool,
    pub size: u64,
    /// Modified time, in whatever unit the source uses. Only its order matters here.
    pub modified: i64,
}

/// How a base is cut up. Every size that hides a boundary is here, so that tests can make it
/// tiny.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BuildOptions {
    /// A segment is closed at the first folder boundary where it holds at least this many rows.
    pub segment_rows: usize,
    /// Rows per block of a compressed column.
    pub block_rows: usize,
    /// Folder records per chunk of the directory.
    pub dir_chunk: usize,
    /// Pieces per leaf of the order map.
    pub leaf_pieces: usize,
    /// Rows per chunk of a dead-row bitmap.
    pub bitmap_rows: usize,
    /// Bytes per chunk of the new names.
    pub name_chunk_bytes: usize,
    /// Entries per chunk of the counts: entries per name and the count tables.
    pub count_chunk: usize,
    /// Put the entries in name order with a comparison sort of all of them, instead of
    /// grouping equal names by hash and sorting the distinct ones. Same result; the plain way.
    pub plain_name_sort: bool,
    /// The optional attributes the index keeps, for every entry, for its whole life: each one
    /// is a column in every segment and run, or in none. Empty by default, which costs
    /// nothing per entry.
    pub attrs: AttrSet,
    /// The packed profile: hold the segments' folder tables and name-to-entries lists and the
    /// folder directory in packed forms (bit-packed and Elias-Fano), about a fifth less memory
    /// for the index, with first rows and typing as fast and whole-index passes and deep
    /// windows up to about 1.5x slower (`packed` has the measurements). Every base
    /// this index makes (a build, a merge, a dictionary rewrite, an open) is packed.
    /// Only how this process holds the index: not saved, and the same answers either way.
    pub packed: bool,
}

impl BuildOptions {
    /// Whether every size is large enough to hold something, as opening a saved index requires.
    pub(crate) fn sizes_hold_something(&self) -> bool {
        self.segment_rows > 0
            && self.block_rows > 0
            && self.dir_chunk > 0
            && self.leaf_pieces > 0
            && self.bitmap_rows > 0
            && self.count_chunk > 0
            && self.name_chunk_bytes > crate::needle::MAX_NEEDLE
    }
}

impl Default for BuildOptions {
    fn default() -> BuildOptions {
        BuildOptions {
            segment_rows: 1 << 20,
            block_rows: 256,
            dir_chunk: 4096,
            leaf_pieces: 64,
            bitmap_rows: 32_768,
            name_chunk_bytes: 65_536,
            count_chunk: 4096,
            plain_name_sort: false,
            attrs: AttrSet::EMPTY,
            packed: false,
        }
    }
}

/// Heap bytes of a base, by part.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BaseBytes {
    /// The names with each name's start and entry count.
    pub dictionary: usize,
    /// Rank table, signatures, count tables and extension table.
    pub name_helpers: usize,
    /// The folder tables of the segments: first row, ID, hint, and the folder rows with the ID
    /// each stands for.
    pub folders: usize,
    /// The folder directory and the order map.
    pub tree: usize,
    /// The name-ID column.
    pub name_ids: usize,
    /// The flags column.
    pub flags: usize,
    /// The size column with its block headers.
    pub size: usize,
    /// The modified-time column with its block headers.
    pub modified: usize,
    /// The columns of the optional attributes (created, accessed, owner) with their block
    /// headers; 0 when the index keeps none of them.
    pub extra: usize,
    /// The name-to-entries lists.
    pub postings: usize,
    /// Allocated beyond all of the above: capacity of the dictionary, folder tables, columns
    /// and lists that no value fills. Not in `total`. Windows counts it in private bytes
    /// (commit); Linux only once it is written.
    pub spare: usize,
}

impl BaseBytes {
    pub fn total(&self) -> usize {
        self.dictionary
            + self.name_helpers
            + self.folders
            + self.tree
            + self.name_ids
            + self.flags
            + self.size
            + self.modified
            + self.extra
            + self.postings
    }
}

/// A contiguous stretch of folders in the order of the build, with their rows.
#[derive(Clone)]
pub(crate) struct Segment {
    /// Which build or merge wrote this segment: unique among the segments a writer has seen,
    /// so that files on disk can be named by it and a segment a merge kept is recognised.
    pub(crate) generation: u64,
    /// One past the highest name ID this segment could hold when it was written: the
    /// dictionary's names and the new names of that moment. Its name-to-entries list covers
    /// exactly these IDs; a name added later has no rows here.
    pub(crate) name_bound: u32,
    /// For each local folder its first local row, and one extra element with the row count:
    /// local folder `i`'s rows are `first_row[i]..first_row[i + 1]`.
    ///
    /// In the packed profile (`BuildOptions::packed`) the folder tables are in their packed
    /// forms: the ascending ones in Elias-Fano, the others in the bits their largest value
    /// needs.
    pub(crate) first_row: Mono,
    /// For each local folder, its ID.
    pub(crate) folder_ids: Ints,
    /// For each local folder, the length in folders of its stretch of tree order when built,
    /// itself included. Only a hint: nothing relies on it being current.
    pub(crate) hint: Ints,
    /// The local rows that are folders, ascending, and the ID each stands for.
    pub(crate) dir_rows: Mono,
    pub(crate) dir_ids: Ints,
    /// The name of each row. In RAM, or on disk when the row side is paged.
    pub(crate) name_ids: U32s,
    /// The flags of each row (`FLAG_DIR` and those of `AttrSet::flag_bits`); packed to 1-4 bits a row
    /// in the packed profile.
    pub(crate) flags: RowFlags,
    pub(crate) size: Column,
    pub(crate) modified: Column,
    /// The columns of created time (biased), accessed time (biased) and owner, at
    /// `Attr::optional`: present exactly for the attributes the index keeps.
    pub(crate) extra: Optional<Column>,
    pub(crate) postings: Postings,
}

impl Segment {
    pub(crate) fn rows(&self) -> u32 {
        self.name_ids.len() as u32
    }

    pub(crate) fn folders(&self) -> u32 {
        self.folder_ids.len() as u32
    }

    /// This segment whole, as a piece of tree order, when it is the base's segment `place`.
    pub(crate) fn piece(&self, place: usize) -> Piece {
        Piece {
            pos: pos(place as u32, 0),
            len: self.folders(),
            rows: self.rows(),
        }
    }

    /// The local folder whose run holds local row `row`.
    #[inline]
    pub(crate) fn folder_of_row(&self, row: u32) -> usize {
        self.first_row.at_most(row) - 1
    }

    /// The ID a folder row stands for.
    pub(crate) fn dir_id_at(&self, row: u32) -> Option<FolderId> {
        let i = self.dir_rows.find(row)?;
        Some(self.dir_ids.get(i))
    }

    /// Puts the folder tables and the name-to-entries list in their packed forms.
    pub(crate) fn pack(&mut self) {
        self.first_row.pack();
        self.folder_ids.pack();
        self.hint.pack();
        self.dir_rows.pack();
        self.dir_ids.pack();
        self.postings.pack();
        self.name_ids.pack(false);
        self.flags.pack();
    }

    /// Whether `pack` has nothing left to do.
    pub(crate) fn is_packed(&self) -> bool {
        self.first_row.is_packed()
            && self.folder_ids.is_packed()
            && self.hint.is_packed()
            && self.dir_rows.is_packed()
            && self.dir_ids.is_packed()
            && self.postings.is_packed()
            && self.name_ids.is_packed()
            && self.flags.is_packed()
    }

    /// The column of an attribute. Only for an attribute the index keeps: a query on another
    /// is refused before any column is read.
    #[inline]
    pub(crate) fn column(&self, attr: Attr) -> &Column {
        match attr {
            Attr::Size => &self.size,
            Attr::Modified => &self.modified,
            Attr::Created | Attr::Accessed | Attr::Owner => attr
                .optional()
                .and_then(|k| self.extra[k].as_ref())
                .unwrap_or_else(|| not_kept(attr)),
        }
    }

    /// The optional attributes of row `i`: its hidden, read-only and system flags and its
    /// values in the optional columns; unknown where the segment has no column.
    pub(crate) fn attrs_of(&self, i: usize) -> Attrs {
        Attrs::of_row(self.flags.get(i), |k| {
            self.extra[k].as_ref().map(|c| c.get(i))
        })
    }
}

/// The folder directory, the order map and the table of folders created since the last merge:
/// everything about folders that lies outside the segments.
#[derive(Clone, Debug)]
pub(crate) struct Tree {
    pub(crate) dir: Directory,
    pub(crate) order: OrderMap,
    /// The ID at each position of the new-folder table.
    pub(crate) new_folders: Chunked<FolderId>,
}

/// An immutable base: the entries of one source and the name index over them. It is built once
/// by `Base::build` and only read afterwards. One that a part of a merge made
/// (`Writer::merge_part`) is an index only together with the snapshot over it, which holds the
/// folders the merge has not come to yet.
pub struct Base {
    pub(crate) names: Arc<NameIndex>,
    /// Shared with the bases a merge makes from this one, which keep every segment they do not
    /// rewrite.
    pub(crate) segments: Vec<Arc<Segment>>,
    /// The tree as built: one piece per segment.
    pub(crate) tree: Tree,
    pub(crate) rows: u32,
    pub(crate) opt: BuildOptions,
    /// The generation the next segment written for this source gets.
    pub(crate) next_generation: u64,
}

/// What a build reads of each entry besides its name, by position: entries handed to
/// `Base::build`, or the rows a first index keeps.
pub(crate) trait BuildRows {
    fn len(&self) -> usize;
    /// The position of the folder the entry is in, or `NO_PARENT`.
    fn parent(&self, i: usize) -> u32;
    fn is_dir(&self, i: usize) -> bool;
    /// Called once no more parents will be asked for, so that a source holding them can let
    /// them go.
    fn parents_done(&mut self) {}
    /// The size, modified time and optional attributes of entries, asked for in the order the
    /// rows are written: `order` hands every entry to its argument once, in that order, and
    /// the function returned is then called with each entry in that same order. A source that
    /// reads its rows from disk uses the order to put them in it first.
    fn values<'s>(&'s self, order: &mut Order<'_>) -> Result<RowValues<'s>, BuildError>;
}

/// See `BuildRows::values`: hands every entry to its argument once, in output order.
pub(crate) type Order<'o> = dyn FnMut(&mut dyn FnMut(u32)) + 'o;

/// See `BuildRows::values`.
pub(crate) type RowValues<'s> = Box<dyn FnMut(usize) -> Result<(u64, i64, Attrs), BuildError> + 's>;

/// Entries handed to `Base::build`, with their optional attributes when known.
struct Inputs<'a, 'n> {
    entries: &'a [EntryInput<'n>],
    extra: Option<&'a [Attrs]>,
}

impl BuildRows for Inputs<'_, '_> {
    fn len(&self) -> usize {
        self.entries.len()
    }
    #[inline]
    fn parent(&self, i: usize) -> u32 {
        self.entries[i].parent
    }
    #[inline]
    fn is_dir(&self, i: usize) -> bool {
        self.entries[i].is_dir
    }
    fn values<'s>(&'s self, _: &mut Order<'_>) -> Result<RowValues<'s>, BuildError> {
        Ok(Box::new(move |i| {
            let e = &self.entries[i];
            let a = self.extra.map_or(Attrs::default(), |x| x[i]);
            Ok((e.size, e.modified, a))
        }))
    }
}

/// Panics on build options with a size too small to hold anything.
pub(crate) fn check_options(opt: &BuildOptions) {
    assert!(
        opt.sizes_hold_something(),
        "a size in the build options is too small"
    );
}

/// Checks that segments read from files can stand beside each other in one base: the sizes in
/// its options, how many segments and rows there are, and each segment's name bound and
/// generation.
fn check_segment_list(
    segments: &[Arc<Segment>],
    dict_names: usize,
    next_generation: u64,
    opt: &BuildOptions,
) -> Result<(), &'static str> {
    if !opt.sizes_hold_something() {
        return Err("a size in the build options is too small");
    }
    if segments.is_empty() || segments.len() >= NEW as usize {
        return Err("there are no segments, or too many");
    }
    if segments
        .iter()
        .any(|seg| (seg.name_bound as usize) < dict_names)
    {
        return Err("a segment's name bound is below the dictionary's names");
    }
    let mut generations: Vec<u64> = segments.iter().map(|seg| seg.generation).collect();
    generations.sort_unstable();
    if generations.last().is_some_and(|&g| g >= next_generation) {
        return Err("a segment's generation is not below the next generation");
    }
    if generations.windows(2).any(|w| w[0] == w[1]) {
        return Err("two segments have the same generation");
    }
    if segments.iter().map(|seg| seg.rows() as u64).sum::<u64>() >= u32::MAX as u64 {
        return Err("too many rows");
    }
    Ok(())
}

/// Folder IDs handed to a build instead of the depth-first numbers: the ID of every folder
/// entry, by its position in the entries, and one past the highest ID that may be in use.
pub(crate) struct GivenIds<'a> {
    pub(crate) of_entry: OfEntry<'a>,
    pub(crate) bound: u32,
}

/// The ID of each folder entry.
pub(crate) enum OfEntry<'a> {
    /// By position: one for every entry.
    #[cfg_attr(not(test), allow(dead_code))] // the rewrite's oracle hands these
    Each(&'a [FolderId]),
    /// The position of each folder ID's entry, ascending, with the root's first (whatever it
    /// holds): a folder entry's ID is where its position is found.
    Ascending(&'a [u32]),
}

impl OfEntry<'_> {
    /// The ID of entry `e`, the `k`-th folder entry counted from one.
    fn get(&self, k: u32, e: u32) -> FolderId {
        match self {
            OfEntry::Each(of) => of[e as usize],
            OfEntry::Ascending(entry_of) => {
                assert_eq!(entry_of[k as usize], e, "a folder entry has an ID");
                k
            }
        }
    }
}

impl Base {
    /// Build from entries in any order. Each entry names its parent by position in `entries`.
    ///
    /// Fails with `BadParent` when an entry's parent is not a folder in the list or its chain of
    /// parents does not reach the root, with `DuplicateName` when two children of one folder
    /// have the same name byte for byte, and with the name errors of `Dictionary::build`.
    pub fn build(entries: &[EntryInput<'_>], opt: &BuildOptions) -> Result<Base, BuildError> {
        Base::build_with(entries, None, None, 0, opt)
    }

    /// `build`, with the optional attributes of each entry: `extra[i]` belongs to
    /// `entries[i]`. Only the attributes of `opt.attrs` are kept; the other values are
    /// ignored. Panics when the two lists differ in length.
    pub fn build_attrs(
        entries: &[EntryInput<'_>],
        extra: &[Attrs],
        opt: &BuildOptions,
    ) -> Result<Base, BuildError> {
        Base::build_with(entries, Some(extra), None, 0, opt)
    }

    /// A build whose folders keep the IDs given, and whose segments are numbered from
    /// `generation`. With `ids` absent, a folder's ID is its depth-first number. `extra`, when
    /// given, holds each entry's optional attributes, by position as `entries`; absent, they
    /// are all unknown.
    pub(crate) fn build_with(
        entries: &[EntryInput<'_>],
        extra: Option<&[Attrs]>,
        ids: Option<GivenIds<'_>>,
        generation: u64,
        opt: &BuildOptions,
    ) -> Result<Base, BuildError> {
        check_options(opt);
        let n = entries.len();
        if n >= u32::MAX as usize {
            return Err(BuildError::TooLarge);
        }
        if let Some(extra) = extra {
            assert_eq!(extra.len(), n, "one set of attributes per entry");
        }
        for (i, e) in entries.iter().enumerate() {
            let is_folder =
                e.parent == NO_PARENT || entries.get(e.parent as usize).is_some_and(|p| p.is_dir);
            if !is_folder {
                return Err(BuildError::BadParent(i));
            }
        }

        // Names. Equal names are gathered by hashing, so only the distinct names are sorted; a
        // name's ID is the number of distinct names before it. With `plain_name_sort` it is a
        // stable comparison sort of every entry instead.
        let p = crate::phases::phase("build.names");
        let (name_of, distinct) = if opt.plain_name_sort {
            names_by_sort(entries)
        } else {
            names_by_hash(entries)
        };
        drop(p);
        let p = crate::phases::phase("build.name_index");
        let bound = crate::dict::NameTotals::of(distinct.iter().map(|&(n, _)| n));
        let names = NameIndex::build_ordered(crate::dict::Bounded(distinct.into_iter(), bound))?;
        drop(p);
        Base::build_named(
            &mut Inputs { entries, extra },
            ids,
            generation,
            opt,
            names,
            name_of,
            None,
        )
    }

    /// The rest of a build once the names are known: `names` is the name index, `name_of`
    /// each entry's name ID in it. Each entry's parent must be a folder entry or `NO_PARENT`.
    pub(crate) fn build_named<R: BuildRows + ?Sized>(
        entries: &mut R,
        ids: Option<GivenIds<'_>>,
        generation: u64,
        opt: &BuildOptions,
        names: NameIndex,
        name_of: Vec<u32>,
        rows_out: Option<RowsOut>,
    ) -> Result<Base, BuildError> {
        check_options(opt);
        let n = entries.len();
        let name_count = names.dictionary().names();

        let children = Children::of(entries, &name_of);
        let p = crate::phases::phase("build.dfs");
        // Number the folders depth-first. A folder gets its number when it is first reached,
        // and its subtree ends at the next number to be given out when its children are done.
        // The number is the folder's ID.
        let mut parent = vec![NONE];
        let mut name_id = vec![NONE];
        let mut subtree_end = vec![0u32];
        let mut key_of_folder = vec![0u32];
        let mut folder_of_key = vec![NONE; children.entry_of.len()];
        let mut reached = children.of_key(0).len();
        // (folder, position in `children.list` of the next child to look at)
        let mut stack: Vec<(u32, u32)> = vec![(0, 0)];
        while let Some(top) = stack.last_mut() {
            let folder = top.0;
            let end = children.start[key_of_folder[folder as usize] as usize + 1];
            let mut at = top.1;
            while at < end && !children.is_dir(children.list[at as usize] as usize) {
                at += 1;
            }
            if at == end {
                subtree_end[folder as usize] = parent.len() as u32;
                stack.pop();
                continue;
            }
            top.1 = at + 1;
            let e = children.list[at as usize] as usize;
            let number = parent.len() as u32;
            parent.push(folder);
            name_id.push(name_of[e]);
            subtree_end.push(0);
            let k = children.key(e);
            key_of_folder.push(k);
            folder_of_key[k as usize] = number;
            reached += children.of_key(k).len();
            stack.push((number, children.start[k as usize]));
        }
        if reached != n {
            // Some folders point at each other in a loop and were never reached from the root.
            let lost = (0..n)
                .find(|&i| {
                    let p = entries.parent(i);
                    p != NO_PARENT && folder_of_key[children.key(p as usize) as usize] == NONE
                })
                .expect("an entry is unreachable");
            return Err(BuildError::BadParent(lost));
        }
        let folders = parent.len();
        // The ID of each folder number, where IDs are given; otherwise the number is the ID.
        let given: Option<Vec<FolderId>> = ids.as_ref().map(|g| {
            key_of_folder
                .iter()
                .map(|&k| {
                    if k == 0 {
                        ROOT
                    } else {
                        g.of_entry.get(k, children.entry_of[k as usize])
                    }
                })
                .collect()
        });
        let id_of = |folder: usize| given.as_ref().map_or(folder as FolderId, |v| v[folder]);
        let dir_len = ids.as_ref().map_or(folders, |g| g.bound as usize);
        debug_assert!({
            let mut seen = vec![false; dir_len];
            (0..folders).map(id_of).all(|id| {
                (id as usize) < dir_len && !std::mem::replace(&mut seen[id as usize], true)
            })
        });
        drop(p);
        let p = crate::phases::phase("build.duplicates");
        let mut duplicate: Option<usize> = None;
        for &k in &key_of_folder {
            for pair in children.of_key(k).windows(2) {
                if name_of[pair[0] as usize] == name_of[pair[1] as usize] {
                    let later = pair[1] as usize;
                    duplicate = Some(duplicate.map_or(later, |d| d.min(later)));
                }
            }
        }
        if let Some(i) = duplicate {
            return Err(BuildError::DuplicateName(i));
        }

        // Rows: folder by folder in ID order, each folder's children in name order. A segment
        // is closed at the first folder boundary where it has enough rows. The directory is
        // written chunk by chunk, so that no whole copy of it is made at the end.
        drop(p);
        entries.parents_done();
        let p = crate::phases::phase("build.values_prepare");
        let mut values = entries.values(&mut |visit| {
            for &k in &key_of_folder {
                for &e in children.of_key(k) {
                    visit(e);
                }
            }
        })?;
        drop(p);
        let p = crate::phases::phase("build.feed");
        let done = Finisher::new(name_count, opt, generation, n, folders)
            .with_rows_out(rows_out)
            .keep_spares();
        let mut feed = Feed::new(dir_len, opt, done);
        for (folder, &k) in key_of_folder.iter().enumerate() {
            feed.folder(
                id_of(folder),
                match parent[folder] {
                    NONE => NONE,
                    p => id_of(p as usize),
                },
                name_id[folder],
                subtree_end[folder] - folder as u32,
            )?;
            for &e in children.of_key(k) {
                let i = e as usize;
                let dir_id = entries
                    .is_dir(i)
                    .then(|| id_of(folder_of_key[children.key(i) as usize] as usize));
                let (size, modified, a) = values(i)?;
                feed.row(name_of[i], dir_id, size, modified, &a.kept(opt.attrs));
            }
        }
        // The working tables are done with: free them before the last segment is finished.
        drop(values);
        drop((children, name_of, folder_of_key));
        drop((parent, name_id, subtree_end, key_of_folder, given));
        drop(p);
        let p = crate::phases::phase("build.finish_wait");
        let (dir, done) = feed.finish()?;
        let segments = done.segments()?;
        drop(p);
        let next_generation = generation + segments.len() as u64;
        let base = Base::from_parts(Arc::new(names), dir, segments, next_generation, *opt);
        #[cfg(debug_assertions)]
        if let Err(why) = crate::check_base::validate_base(&base) {
            panic!("Base::build produced an invalid base: {why}");
        }
        Ok(base)
    }

    /// The base of `segments`, whole and in tree order, over `names` and the directory `dir`,
    /// in the forms `opt` asks for. Every base a build, a merge, a rewrite or an open makes is
    /// put together here.
    pub(crate) fn from_parts(
        names: Arc<NameIndex>,
        dir: Directory,
        segments: Vec<Arc<Segment>>,
        next_generation: u64,
        opt: BuildOptions,
    ) -> Base {
        let pieces: Vec<Piece> = segments
            .iter()
            .enumerate()
            .map(|(i, seg)| seg.piece(i))
            .collect();
        Base {
            names,
            tree: Tree {
                dir,
                order: OrderMap::new(pieces, opt.leaf_pieces),
                new_folders: Chunked::new(opt.dir_chunk),
            },
            rows: segments.iter().map(|seg| seg.rows()).sum(),
            segments,
            opt,
            next_generation,
        }
        .packed_as_asked()
    }

    /// A base put together from parts read back from files: a name index and segments in tree
    /// order, with the directory and the order map derived from the segments' folder rows.
    /// `folder_ids` is one past the highest folder ID that may be in use (IDs are not reused, so
    /// it can exceed the highest living one), and `next_generation` the generation the next
    /// segment written gets. Fails, without a panic, when the parts do not fit together.
    ///
    /// Segments a merge wrote may carry new names, which this cannot check the order of; check
    /// the snapshot made from it with `validate_snapshot` once the new names are restored.
    #[cfg(test)]
    pub(crate) fn assemble(
        names: Arc<NameIndex>,
        segments: Vec<Arc<Segment>>,
        folder_ids: u32,
        next_generation: u64,
        opt: BuildOptions,
    ) -> Result<Base, BuildError> {
        use crate::tree::DirEntry;
        let dict_names = names.dictionary().names();
        let bad = |why: &str| BuildError::Damaged(why.to_string());
        check_segment_list(&segments, dict_names, next_generation, &opt).map_err(bad)?;
        for (s, seg) in segments.iter().enumerate() {
            crate::check_base::check_segment(seg, &opt, &dict_rank_below(dict_names), true)
                .map_err(|e| BuildError::Damaged(format!("segment {s}: {e}")))?;
        }
        // Positions, from where each ID is written.
        let mut dir = vec![DirEntry::FREE; folder_ids as usize];
        for (s, seg) in segments.iter().enumerate() {
            for (i, id) in seg.folder_ids.iter().enumerate() {
                match dir.get_mut(id as usize) {
                    Some(e) if !e.exists() => e.pos = pos(s as u32, i as u32),
                    Some(_) => return Err(bad("a folder ID is written at two positions")),
                    None => return Err(bad("a folder ID is past the bound")),
                }
            }
        }
        if dir.get(ROOT as usize).map(|e| e.pos) != Some(pos(0, 0)) {
            return Err(bad("the root is not the first folder of the first segment"));
        }
        // Parents and names, from the row that stands for each folder.
        for seg in &segments {
            for (r, child) in seg.dir_rows.iter().zip(seg.dir_ids.iter()) {
                let parent = seg.folder_ids.get(seg.folder_of_row(r));
                match dir.get_mut(child as usize) {
                    Some(e) if e.exists() && e.parent == NONE && child != ROOT => {
                        e.parent = parent;
                        e.name = seg.name_ids.get(r as usize);
                    }
                    _ => return Err(bad("a folder row stands for no folder, or for one twice")),
                }
            }
        }
        if dir
            .iter()
            .enumerate()
            .any(|(id, e)| e.exists() && id as FolderId != ROOT && e.parent == NONE)
        {
            return Err(bad("a folder has no row that stands for it"));
        }
        let dir = Directory::new(dir, opt.dir_chunk);
        let base = Base::from_parts(names, dir, segments, next_generation, opt);
        crate::check_base::check_tree(base.layout(), &crate::check_base::base_children)
            .map_err(BuildError::Damaged)?;
        Ok(base)
    }

    /// A base from its saved parts, its directory and folder counts saved too, so that nothing
    /// is derived again. Checks the shape every read relies on, in time linear in the folders:
    /// the options, the segments' bounds and generations, and every folder's position, parent
    /// and name in range. Each segment must have passed `check_segment_shape`. Whether the
    /// directory is that of the entries is the audit's to check (`store::audit`), on the
    /// snapshot over the base: a base saved part-way through a merge lacks the folders that are
    /// not in a segment yet.
    pub(crate) fn from_saved(
        names: Arc<NameIndex>,
        segments: Vec<Arc<Segment>>,
        dir: Directory,
        next_generation: u64,
        opt: BuildOptions,
    ) -> Result<Base, String> {
        let dict_names = names.dictionary().names();
        check_segment_list(&segments, dict_names, next_generation, &opt)?;
        let ids = dir.ids();
        if segments
            .iter()
            .flat_map(|seg| seg.folder_ids.iter().chain(seg.dir_ids.iter()))
            .any(|id| id >= ids)
        {
            return Err("a segment names a folder past the directory".into());
        }
        let names_bound = segments.iter().map(|s| s.name_bound).max().unwrap_or(0);
        for (id, e) in dir.entries().enumerate() {
            if !e.exists() {
                continue;
            }
            let (place, number) = (place_of(e.pos) as usize, number_of(e.pos));
            let at_home = segments.get(place).is_some_and(|seg| {
                (number as usize) < seg.folder_ids.len()
                    && seg.folder_ids.get(number as usize) == id as u32
            });
            let root = id as FolderId == ROOT;
            if !at_home
                || (root && (e.parent != NONE || e.name != NONE))
                || (!root && (e.parent >= ids || e.name >= names_bound))
            {
                return Err(format!("folder {id} is out of place"));
            }
        }
        if dir.get(ROOT).map(|e| e.pos) != Some(pos(0, 0)) {
            return Err("the root is not the first folder of the first segment".into());
        }
        Ok(Base::from_parts(names, dir, segments, next_generation, opt))
    }

    /// This base in the forms its options ask for: with `packed`, every segment's folder
    /// tables and lists and the directory packed (each segment on a thread of up to four); a
    /// plain base as it is. Segments packed already are kept as they are, shared.
    pub(crate) fn packed_as_asked(mut self) -> Base {
        // In this crate's unit tests about half the bases are packed whatever they ask, so that
        // every test sees both forms, and mixes of them after merges. Those leave the segments
        // they share with another base as they are, as a base of the plain profile does.
        let forced = !self.opt.packed && cfg!(test) && self.rows % 2 == 1;
        if !(self.opt.packed || forced) {
            return self;
        }
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Mutex;
        let todo: Vec<Mutex<&mut Arc<Segment>>> = self
            .segments
            .iter_mut()
            .filter(|seg| !seg.is_packed() && !(forced && Arc::strong_count(seg) > 1))
            .map(Mutex::new)
            .collect();
        let next = AtomicUsize::new(0);
        // Each taker packs the next segment no one has taken; this thread takes too, so a
        // thread the OS refuses only means fewer takers.
        let take = || loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some(slot) = todo.get(i) else { break };
            let mut seg = slot.lock().unwrap_or_else(|e| e.into_inner());
            Arc::make_mut(&mut **seg).pack();
        };
        std::thread::scope(|sc| {
            for _ in 1..todo.len().min(4) {
                let _ = std::thread::Builder::new().spawn_scoped(sc, take);
            }
            take();
        });
        drop(todo);
        self.tree.dir.pack();
        self
    }

    pub(crate) fn layout(&self) -> Layout<'_> {
        Layout {
            segs: &self.segments,
            tree: &self.tree,
        }
    }

    /// Whether the index is held in the packed profile (`BuildOptions::packed`).
    pub fn is_packed(&self) -> bool {
        self.opt.packed
    }

    /// This base in the packed profile: as `packed_as_asked` with `BuildOptions::packed` set,
    /// so that the merges it goes on to make are packed too.
    pub(crate) fn into_packed(mut self) -> Base {
        self.opt.packed = true;
        self.packed_as_asked()
    }

    /// Whether some segment's row side (name IDs and list rows) is read from disk through the
    /// page cache rather than held in RAM.
    pub fn rows_on_disk(&self) -> bool {
        self.segments.iter().any(|g| g.name_ids.disk().is_some())
    }

    /// The name index over this base's names.
    pub fn names(&self) -> &NameIndex {
        &self.names
    }

    /// Number of entries.
    pub fn rows(&self) -> u32 {
        self.rows
    }

    /// Number of folders, counting the root.
    pub fn folders(&self) -> u32 {
        self.tree.order.folders() as u32
    }

    /// Number of segments.
    pub fn segments(&self) -> usize {
        self.segments.len()
    }

    pub(crate) fn view(&self) -> View<'_> {
        View::of_base(self)
    }

    /// Read the entry a hit names.
    pub fn entry(&self, hit: Hit) -> Option<Entry<'_>> {
        self.view().entry(hit)
    }

    /// A folder's children, in name order. `None` for a folder that does not exist.
    pub fn children(&self, folder: FolderId) -> Option<Vec<Hit>> {
        self.view().children(folder)
    }

    /// How many entries lie anywhere beneath a folder.
    pub fn entries_under(&self, folder: FolderId) -> Option<u32> {
        let layout = self.layout();
        let (s, e) = layout.stretch(folder, true)?;
        Some(
            self.tree
                .order
                .ranges(s, e)
                .filter_map(|r| layout.span(&r))
                .map(|sp| sp.b - sp.a)
                .sum(),
        )
    }

    /// The folder a folder is in. `None` for the root and for an ID that is not a folder.
    pub fn parent_of(&self, folder: FolderId) -> Option<FolderId> {
        self.tree
            .dir
            .get(folder)
            .map(|e| e.parent)
            .filter(|&p| p != NONE)
    }

    /// The entry with this parent and name.
    pub fn lookup(&self, parent: FolderId, name: &[u8]) -> Option<Hit> {
        self.view().lookup(parent, name)
    }

    /// The folder reached from the root through these names, compared byte for byte.
    pub fn folder_by_path(&self, components: &[&[u8]]) -> Option<FolderId> {
        self.view().folder_by_path(components)
    }

    /// The names from the root down to this entry, the entry's own name last.
    pub fn path(&self, hit: Hit) -> Option<Vec<crate::dict::Name<'_>>> {
        self.view().path(hit)
    }

    /// The entry, with its full path written into `out`: see `Snapshot::write_path`.
    pub fn write_path(
        &self,
        hit: Hit,
        out: &mut Vec<u8>,
        stack: &mut Vec<u32>,
    ) -> Option<Entry<'_>> {
        self.view().write_path(hit, out, stack)
    }

    /// Each segment's columns and lists, as sections.
    pub(crate) fn segment_sections<'a>(&'a self, s: &mut crate::pages::Sections<'a>) {
        for seg in &self.segments {
            seg.first_row.sections("folder rows", s);
            seg.folder_ids.sections("folder rows", s);
            seg.hint.sections("folder rows", s);
            seg.dir_rows.sections("folder rows", s);
            seg.dir_ids.sections("folder rows", s);
            seg.postings.sections(s);
            if let Some(v) = seg.name_ids.ram() {
                s.push("name ids", v);
            }
            seg.flags.sections("flags", s);
            seg.size.sections("size", s);
            seg.modified.sections("modified", s);
            for c in seg.extra.iter().flatten() {
                c.sections("attributes", s);
            }
        }
    }

    /// The same base with its names held as compressed pages (the RAM limit's compressed name
    /// rung). For tests and benches that compare it with this one.
    #[doc(hidden)]
    pub fn with_compressed_names(&self) -> Base {
        self.with_names(Arc::new(self.names.compressed_copy()))
    }

    /// The same base over `names`, an index of the same names (held another way).
    pub(crate) fn with_names(&self, names: Arc<NameIndex>) -> Base {
        debug_assert_eq!(names.dictionary().names(), self.names.dictionary().names());
        Base {
            names,
            segments: self.segments.clone(),
            tree: self.tree.clone(),
            rows: self.rows,
            opt: self.opt,
            next_generation: self.next_generation,
        }
    }

    /// Heap bytes by part, for measurement.
    pub fn bytes(&self) -> BaseBytes {
        let (dictionary, name_helpers) = self.names.bytes();
        let mut b = BaseBytes {
            dictionary,
            name_helpers,
            tree: self.tree.dir.bytes() + self.tree.order.bytes(),
            spare: self.names.dictionary().spare(),
            ..BaseBytes::default()
        };
        for seg in &self.segments {
            b.folders += seg.first_row.bytes()
                + seg.folder_ids.bytes()
                + seg.hint.bytes()
                + seg.dir_rows.bytes()
                + seg.dir_ids.bytes();
            b.name_ids += seg.name_ids.bytes();
            b.flags += seg.flags.bytes();
            b.size += seg.size.bytes();
            b.modified += seg.modified.bytes();
            b.extra += seg.extra.iter().flatten().map(Column::bytes).sum::<usize>();
            b.postings += seg.postings.bytes();
            b.spare += seg.first_row.spare()
                + seg.folder_ids.spare()
                + seg.hint.spare()
                + seg.dir_rows.spare()
                + seg.dir_ids.spare()
                + seg.name_ids.spare()
                + seg.flags.spare()
                + seg.size.spare()
                + seg.modified.spare()
                + seg.extra.iter().flatten().map(Column::spare).sum::<usize>()
                + seg.postings.spare();
        }
        b
    }

    /// What `bytes` would say for the same index held plain: names raw, nothing packed, the
    /// row side in RAM. The same for an index whatever its profile, so a need measured from a
    /// packed, compressed or paged index is the need of the full one (hard drive mode).
    pub fn plain_bytes(&self) -> BaseBytes {
        let (dictionary, name_helpers) = self.names.plain_bytes();
        let mut b = BaseBytes {
            dictionary,
            name_helpers,
            tree: self.tree.dir.plain_bytes() + self.tree.order.bytes(),
            ..BaseBytes::default()
        };
        for seg in &self.segments {
            b.folders += (seg.first_row.len()
                + seg.folder_ids.len()
                + seg.hint.len()
                + seg.dir_rows.len()
                + seg.dir_ids.len())
                * 4;
            b.name_ids += seg.name_ids.len() * 4;
            b.flags += seg.flags.len();
            b.size += seg.size.bytes();
            b.modified += seg.modified.bytes();
            b.extra += seg.extra.iter().flatten().map(Column::bytes).sum::<usize>();
            b.postings += seg.postings.plain_bytes();
        }
        b
    }

    /// The optional attributes this index keeps beyond size and modified time: those of its
    /// `BuildOptions`. A query on another is refused with `QueryError::NotIndexed`.
    pub fn attrs(&self) -> AttrSet {
        self.opt.attrs
    }
}

/// Reading the values of an attribute the index does not keep: a query never gets here, since
/// it is refused first.
#[cold]
#[inline(never)]
pub(crate) fn not_kept(attr: Attr) -> ! {
    unreachable!("{attr:?} is not kept, and a query on it is refused before reading values")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::attr::bias;
    use crate::check_base::validate_base;
    use crate::view::RowRef;

    #[test]
    fn a_folder_larger_than_the_room_at_a_boundary_is_cut_as_before() {
        // Folders of 3 to 40 files under the root, cut into segments of 16 rows: some folders
        // at a boundary pass the room (16 and an eighth), and their columns grow. The rows,
        // read in order across the segments, are the rows of a build in one segment.
        let names: Vec<String> = (0..2000).map(|i| format!("n{i}")).collect();
        let mut entries: Vec<EntryInput<'_>> = Vec::new();
        let mut next = 0;
        for k in 0..30usize {
            let folder = entries.len() as u32;
            entries.push(EntryInput {
                parent: NO_PARENT,
                name: names[next].as_bytes(),
                is_dir: true,
                size: 0,
                modified: 0,
            });
            next += 1;
            for i in 0..[3, 40, 17, 5][k % 4] {
                entries.push(EntryInput {
                    parent: folder,
                    name: names[next].as_bytes(),
                    is_dir: false,
                    size: (next * 7 + i) as u64,
                    modified: next as i64,
                });
                next += 1;
            }
        }
        let rows = |segment_rows: usize| {
            let base = Base::build(&entries, &cut(segment_rows, 4)).unwrap();
            validate_base(&base).unwrap();
            let mut out: Vec<(u32, u64, u64)> = Vec::new();
            for seg in &base.segments {
                let ids = seg.name_ids.ram().unwrap();
                out.extend(
                    (0..seg.rows() as usize)
                        .map(|i| (ids[i], seg.size.get(i), seg.modified.get(i))),
                );
            }
            (base.segments.len(), out)
        };
        let (one, whole) = rows(1 << 20);
        let (many, cut_rows) = rows(16);
        assert_eq!(one, 1);
        assert!(many > 10, "{many} segments");
        assert_eq!(cut_rows, whole);
    }

    #[test]
    fn stretches_with_and_without_the_hint_match_a_plain_count() {
        // A tree of 2,000 folders in random shape, cut into segments of a few rows so that
        // stretches cross segment boundaries.
        let names: Vec<String> = (0..2000).map(|i| format!("n{i}")).collect();
        let mut s = 0x2545_F491u64;
        let mut entries: Vec<EntryInput<'_>> = Vec::new();
        for (i, name) in names.iter().enumerate() {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            let parent = if i == 0 || s.is_multiple_of(7) {
                NO_PARENT
            } else {
                (s % i as u64) as u32
            };
            entries.push(EntryInput {
                parent,
                name: name.as_bytes(),
                is_dir: true,
                size: 0,
                modified: 0,
            });
        }
        for (segment_rows, leaf) in [(64, 2), (5, 1), (1 << 20, 64)] {
            let opt = BuildOptions {
                leaf_pieces: leaf,
                ..cut(segment_rows, 4)
            };
            let base = Base::build(&entries, &opt).unwrap();
            let mut wrong_hints = Base::build(&entries, &opt).unwrap();
            let layout = base.layout();
            let n = base.folders();
            for f in (0..n).step_by(37).chain([1, n - 1]) {
                let beneath = (0..n).filter(|&g| layout.beneath_plain(g, f)).count() as u64;
                let (s, e) = layout.stretch(f, true).unwrap();
                assert_eq!(e - s, beneath, "folder {f}");
                assert_eq!(layout.stretch(f, false), Some((s, e)));
                // A wrong hint costs a search and changes nothing.
                let p = base.tree.dir.get(f).unwrap().pos;
                let (ps, pn) = (place_of(p) as usize, number_of(p) as usize);
                for wrong in [1, 2, beneath as u32 + 1, beneath as u32 + 7, n + 5] {
                    let right = wrong_hints.segments[ps].hint.get(pn);
                    Arc::make_mut(&mut wrong_hints.segments[ps])
                        .hint
                        .plain_mut()[pn] = wrong;
                    assert_eq!(
                        wrong_hints.layout().stretch(f, true),
                        Some((s, e)),
                        "hint {wrong}"
                    );
                    Arc::make_mut(&mut wrong_hints.segments[ps])
                        .hint
                        .plain_mut()[pn] = right;
                }
            }
            // Plain tree order of all folders is the order map's order.
            let dict = base.names().dictionary();
            let plain = layout.plain_order(&|id| dict.name(id));
            let mapped: Vec<u32> = (0..n as u64)
                .map(|p| layout.id_at(base.tree.order.at(p)))
                .collect();
            assert_eq!(plain, mapped);
        }
    }

    fn e(
        parent: u32,
        name: &'static str,
        is_dir: bool,
        size: u64,
        modified: i64,
    ) -> EntryInput<'static> {
        EntryInput {
            parent,
            name: name.as_bytes(),
            is_dir,
            size,
            modified,
        }
    }

    /// The tree used by the tests here, in `rows.rs` and in `validate.rs`, in a jumbled order:
    ///
    /// ```text
    /// docs/            folder 1
    ///   a.txt
    ///   B.txt
    ///   sub/           folder 2
    ///     deep.rs
    /// Docs.zip
    /// empty/           folder 3
    /// main.rs
    /// README
    /// src/             folder 4
    ///   lib.rs
    ///   main.rs
    /// ```
    ///
    /// Names in dictionary order, which is their ID: a.txt 0, B.txt 1, deep.rs 2, docs 3,
    /// Docs.zip 4, empty 5, lib.rs 6, main.rs 7, README 8, src 9, sub 10.
    pub(crate) fn sample() -> Vec<EntryInput<'static>> {
        vec![
            e(8, "main.rs", false, 9, 600),
            e(NO_PARENT, "README", false, 1, -5),
            e(5, "sub", true, 0, 70),
            e(NO_PARENT, "Docs.zip", false, 1000, 300),
            e(2, "deep.rs", false, 5, 50),
            e(NO_PARENT, "docs", true, 0, 90),
            e(5, "B.txt", false, 20, 200),
            e(NO_PARENT, "main.rs", false, 7, 400),
            e(NO_PARENT, "src", true, 0, 80),
            e(5, "a.txt", false, 10, 100),
            e(NO_PARENT, "empty", true, 0, 60),
            e(8, "lib.rs", false, 8, 500),
        ]
    }

    pub(crate) fn cut(segment_rows: usize, block_rows: usize) -> BuildOptions {
        BuildOptions {
            segment_rows,
            block_rows,
            ..BuildOptions::default()
        }
    }

    pub(crate) fn sample_base() -> Base {
        Base::build(&sample(), &BuildOptions::default()).unwrap()
    }

    /// An entry's path as text, components joined by `/`.
    pub(crate) fn path_text(base: &Base, hit: Hit) -> String {
        let parts: Vec<String> = base
            .path(hit)
            .expect("the entry exists")
            .iter()
            .map(|c| String::from_utf8_lossy(c).into_owned())
            .collect();
        parts.join("/")
    }

    /// Every entry in row order: path, folder flag, size, modified time.
    fn dump(base: &Base) -> Vec<(String, bool, u64, i64)> {
        let mut out = Vec::new();
        for folder in 0..base.folders() {
            for hit in base.children(folder).unwrap() {
                let entry = base.entry(hit).unwrap();
                assert_eq!(entry.parent, folder);
                assert_eq!(base.lookup(folder, &entry.name), Some(hit));
                out.push((
                    path_text(base, hit),
                    entry.is_dir,
                    entry.size,
                    entry.modified,
                ));
            }
        }
        assert_eq!(out.len(), base.rows() as usize);
        out
    }

    fn sample_rows() -> Vec<(String, bool, u64, i64)> {
        [
            ("docs", true, 0, 90),
            ("Docs.zip", false, 1000, 300),
            ("empty", true, 0, 60),
            ("main.rs", false, 7, 400),
            ("README", false, 1, -5),
            ("src", true, 0, 80),
            ("docs/a.txt", false, 10, 100),
            ("docs/B.txt", false, 20, 200),
            ("docs/sub", true, 0, 70),
            ("docs/sub/deep.rs", false, 5, 50),
            ("src/lib.rs", false, 8, 500),
            ("src/main.rs", false, 9, 600),
        ]
        .into_iter()
        .map(|(p, d, s, t)| (p.to_string(), d, s, t))
        .collect()
    }

    #[test]
    fn folders_are_numbered_depth_first_and_rows_follow_them() {
        let base = sample_base();
        let dict = base.names().dictionary();
        let names: Vec<&[u8]> = (0..dict.names() as u32)
            .map(|id| dict.raw_name(id))
            .collect();
        let want: [&[u8]; 11] = [
            b"a.txt",
            b"B.txt",
            b"deep.rs",
            b"docs",
            b"Docs.zip",
            b"empty",
            b"lib.rs",
            b"main.rs",
            b"README",
            b"src",
            b"sub",
        ];
        assert_eq!(names, want);
        assert_eq!(dict.weight(7), 2, "main.rs occurs twice");
        assert_eq!(base.rows(), 12);
        assert_eq!(base.folders(), 5);
        assert_eq!(base.segments(), 1);
        let seg = &base.segments[0];
        assert_eq!(seg.first_row, vec![0, 6, 9, 10, 10, 12]);
        assert_eq!(seg.folder_ids, vec![0, 1, 2, 3, 4]);
        assert_eq!(seg.hint, vec![5, 2, 1, 1, 1]);
        assert_eq!(seg.dir_rows, vec![0, 2, 5, 8]);
        assert_eq!(seg.dir_ids, vec![1, 3, 4, 2]);
        let dir: Vec<(u64, u32, u32)> = (0..5)
            .map(|id| {
                let e = base.tree.dir.get(id).unwrap();
                (e.pos, e.parent, e.name)
            })
            .collect();
        assert_eq!(
            dir,
            vec![
                (pos(0, 0), NONE, NONE),
                (pos(0, 1), 0, 3),
                (pos(0, 2), 1, 10),
                (pos(0, 3), 0, 5),
                (pos(0, 4), 0, 9)
            ]
        );
        assert_eq!(base.tree.order.pieces(), 1);
        assert_eq!(base.tree.order.folders(), 5);
        assert_eq!(
            base.layout().stretch(1, true),
            Some((1, 3)),
            "docs and docs/sub"
        );
        assert_eq!(base.layout().stretch(0, false), Some((0, 5)));
        assert_eq!(
            base.segments[0].name_ids,
            vec![3u32, 4, 5, 7, 8, 9, 0, 1, 10, 2, 6, 7]
        );
        assert_eq!(
            *base.segments[0].flags.load(),
            [1, 0, 1, 0, 0, 1, 0, 0, 1, 0, 0, 0]
        );
        assert_eq!(dump(&base), sample_rows());
        assert_eq!(validate_base(&base), Ok(()));
    }

    #[test]
    fn an_entry_is_read_back_from_its_hit() {
        let base = sample_base();
        let hit = base.lookup(1, b"B.txt").unwrap();
        assert_eq!(
            base.entry(hit),
            Some(Entry {
                name: crate::dict::Name::raw(b"B.txt"),
                parent: 1,
                is_dir: false,
                size: 20,
                modified: 200,
                folder: None,
                extra: crate::attr::Attrs::default(),
            })
        );
        let sub = base.lookup(1, b"sub").unwrap();
        assert_eq!(base.entry(sub).unwrap().folder, Some(2));
        assert_eq!(base.lookup(1, b"b.txt"), None, "names are exact bytes");
        assert_eq!(base.lookup(3, b"a.txt"), None);
        assert_eq!(base.lookup(5, b"a.txt"), None, "no such folder");
        assert_eq!(base.entry(Hit::of(RowRef::Base(0, 12))), None);
        assert_eq!(base.entry(Hit::of(RowRef::Base(1, 0))), None);
        assert_eq!(base.entry(Hit::of(RowRef::Run(0, 0))), None);
        assert_eq!(base.entry(Hit(u64::MAX)), None);
    }

    #[test]
    fn folder_accessors() {
        let base = sample_base();
        let children: Vec<Option<usize>> =
            (0..6).map(|f| base.children(f).map(|c| c.len())).collect();
        assert_eq!(
            children,
            vec![Some(6), Some(3), Some(1), Some(0), Some(2), None]
        );
        let under: Vec<Option<u32>> = (0..6).map(|f| base.entries_under(f)).collect();
        assert_eq!(
            under,
            vec![Some(12), Some(4), Some(1), Some(0), Some(2), None]
        );
        let parents: Vec<Option<u32>> = (0..6).map(|f| base.parent_of(f)).collect();
        assert_eq!(
            parents,
            vec![None, Some(0), Some(1), Some(0), Some(0), None]
        );
        // Every folder's own entry leads back to the folder.
        for f in 1..base.folders() {
            let e = base.tree.dir.get(f).unwrap();
            let hit = base.lookup(e.parent, &base.names().dictionary().name(e.name));
            assert_eq!(base.entry(hit.unwrap()).unwrap().folder, Some(f));
        }
        let readme = base.lookup(0, b"README").unwrap();
        assert_eq!(base.entry(readme).unwrap().folder, None, "a file");
    }

    #[test]
    fn folders_are_found_by_path_and_entries_know_their_paths() {
        let base = sample_base();
        let by_path = |parts: &[&str]| {
            let parts: Vec<&[u8]> = parts.iter().map(|p| p.as_bytes()).collect();
            base.folder_by_path(&parts)
        };
        assert_eq!(by_path(&[]), Some(0));
        assert_eq!(by_path(&["docs"]), Some(1));
        assert_eq!(by_path(&["docs", "sub"]), Some(2));
        assert_eq!(by_path(&["empty"]), Some(3));
        assert_eq!(by_path(&["src"]), Some(4));
        assert_eq!(by_path(&["Docs"]), None, "names are compared byte for byte");
        assert_eq!(by_path(&["DOCS"]), None);
        assert_eq!(by_path(&["Docs.zip"]), None, "a file is not a folder");
        assert_eq!(by_path(&["docs", "a.txt"]), None);
        assert_eq!(by_path(&["src", "sub"]), None, "sub is not in src");
        assert_eq!(by_path(&["empty", "docs"]), None);
        assert_eq!(by_path(&["nope"]), None);
        assert_eq!(by_path(&["docs", "sub", "deep.rs", "x"]), None);

        assert_eq!(
            path_text(&base, base.lookup(2, b"deep.rs").unwrap()),
            "docs/sub/deep.rs"
        );
        assert_eq!(
            path_text(&base, base.lookup(0, b"README").unwrap()),
            "README"
        );
        assert_eq!(base.path(Hit::of(RowRef::Base(0, 99))), None);
    }

    #[test]
    fn the_input_order_does_not_change_the_base() {
        let forward = sample();
        let n = forward.len() as u32;
        let backward: Vec<EntryInput<'static>> = forward
            .iter()
            .rev()
            .map(|x| EntryInput {
                parent: if x.parent == NO_PARENT {
                    NO_PARENT
                } else {
                    n - 1 - x.parent
                },
                ..*x
            })
            .collect();
        let base = Base::build(&backward, &BuildOptions::default()).unwrap();
        assert_eq!(dump(&base), sample_rows());
        assert_eq!(
            base.segments[0].first_row,
            sample_base().segments[0].first_row
        );
        assert_eq!(base.segments[0].dir_ids, sample_base().segments[0].dir_ids);
    }

    #[test]
    fn segments_are_cut_at_the_first_folder_boundary_with_enough_rows() {
        // Each segment's folder IDs and rows.
        let spans = |base: &Base| -> Vec<(Vec<u32>, u32)> {
            base.segments
                .iter()
                .map(|s| (s.folder_ids.iter().collect(), s.rows()))
                .collect()
        };
        // Folder runs hold 6, 3, 1, 0 and 2 rows.
        let base = Base::build(&sample(), &cut(1, 2)).unwrap();
        assert_eq!(
            spans(&base),
            vec![(vec![0], 6), (vec![1], 3), (vec![2], 1), (vec![3, 4], 2)]
        );
        assert_eq!(dump(&base), sample_rows());
        assert_eq!(validate_base(&base), Ok(()));
        // The stretch of docs crosses from segment 1 into segment 2.
        assert_eq!(base.tree.order.pieces(), 4);
        assert_eq!(base.segments[1].hint, vec![2]);
        assert_eq!(base.layout().stretch(1, true), Some((1, 3)));
        assert_eq!(base.layout().stretch(1, false), Some((1, 3)));

        let base = Base::build(&sample(), &cut(4, 3)).unwrap();
        assert_eq!(
            spans(&base),
            vec![(vec![0], 6), (vec![1, 2], 4), (vec![3, 4], 2)]
        );
        assert_eq!(dump(&base), sample_rows());
        assert_eq!(validate_base(&base), Ok(()));

        let base = Base::build(&sample(), &cut(7, 1)).unwrap();
        assert_eq!(spans(&base), vec![(vec![0, 1], 9), (vec![2, 3, 4], 3)]);
        assert_eq!(dump(&base), sample_rows());

        let base = Base::build(&sample(), &cut(12, 5)).unwrap();
        assert_eq!(spans(&base), vec![(vec![0, 1, 2, 3, 4], 12)]);

        // Lookups that cross segments still work.
        let base = Base::build(&sample(), &cut(1, 2)).unwrap();
        let sub: [&[u8]; 2] = [b"docs", b"sub"];
        assert_eq!(base.folder_by_path(&sub), Some(2));
        assert_eq!(
            base.entry(base.lookup(1, b"sub").unwrap()).unwrap().folder,
            Some(2)
        );
    }

    #[test]
    fn a_folder_is_never_split_across_segments() {
        let names: Vec<String> = (0..50).map(|i| format!("f{i:02}")).collect();
        let mut entries = vec![
            e(NO_PARENT, "big", true, 0, 0),
            e(NO_PARENT, "z", true, 0, 0),
        ];
        for name in &names {
            entries.push(EntryInput {
                parent: 0,
                name: name.as_bytes(),
                is_dir: false,
                size: 1,
                modified: 1,
            });
        }
        entries.push(e(1, "last", false, 2, 2));
        let base = Base::build(&entries, &cut(8, 4)).unwrap();
        let rows: Vec<u32> = base.segments.iter().map(|s| s.rows()).collect();
        // The root's 2 rows and big's 50 make the first segment; z's single row the second.
        assert_eq!(rows, vec![52, 1]);
        assert_eq!(base.children(1).map(|c| c.len()), Some(50));
        assert_eq!(validate_base(&base), Ok(()));
    }

    #[test]
    fn a_chain_of_two_hundred_folders() {
        let names: Vec<String> = (0..200).map(|i| format!("d{i}")).collect();
        let entries: Vec<EntryInput<'_>> = names
            .iter()
            .enumerate()
            .map(|(i, name)| EntryInput {
                parent: if i == 0 { NO_PARENT } else { i as u32 - 1 },
                name: name.as_bytes(),
                is_dir: true,
                size: 0,
                modified: i as i64,
            })
            .collect();
        let base = Base::build(&entries, &cut(16, 4)).unwrap();
        assert_eq!(base.folders(), 201);
        assert_eq!(base.rows(), 200);
        let parts: Vec<&[u8]> = names.iter().map(|n| n.as_bytes()).collect();
        assert_eq!(base.folder_by_path(&parts), Some(200));
        let deepest = base.lookup(199, b"d199").unwrap();
        assert_eq!(base.path(deepest).unwrap(), parts);
        assert_eq!(base.entries_under(1), Some(199));
        assert_eq!(validate_base(&base), Ok(()));
    }

    #[test]
    fn names_that_differ_only_in_case_sit_side_by_side() {
        let entries = vec![
            e(NO_PARENT, "readme", false, 1, 1),
            e(NO_PARENT, "README", false, 2, 2),
            e(NO_PARENT, "ReadMe", true, 0, 3),
            e(2, "readme", false, 4, 4),
        ];
        let base = Base::build(&entries, &BuildOptions::default()).unwrap();
        let rows: Vec<String> = dump(&base).into_iter().map(|r| r.0).collect();
        assert_eq!(rows, vec!["README", "ReadMe", "readme", "ReadMe/readme"]);
        assert_eq!(base.names().dictionary().names(), 3);
    }

    #[test]
    fn extreme_sizes_and_times_are_kept_exactly() {
        let entries = vec![
            e(NO_PARENT, "a", false, u64::MAX, i64::MAX),
            e(NO_PARENT, "b", false, 0, i64::MIN),
            e(NO_PARENT, "c", false, 1, -1),
            e(NO_PARENT, "d", false, u64::MAX - 1, 0),
        ];
        for block_rows in [1, 2, 3, 256] {
            let base = Base::build(&entries, &cut(100, block_rows)).unwrap();
            let got: Vec<(u64, i64)> = dump(&base).into_iter().map(|r| (r.2, r.3)).collect();
            assert_eq!(
                got,
                vec![
                    (u64::MAX, i64::MAX),
                    (0, i64::MIN),
                    (1, -1),
                    (u64::MAX - 1, 0)
                ]
            );
        }
        assert_eq!(crate::attr::unbias(bias(i64::MIN)), i64::MIN);
        assert!(bias(i64::MIN) < bias(-1) && bias(-1) < bias(0) && bias(0) < bias(i64::MAX));
    }

    /// Every optional attribute.
    pub(crate) const ALL_ATTRS: AttrSet = AttrSet::CREATED
        .union(AttrSet::ACCESSED)
        .union(AttrSet::OWNER)
        .union(AttrSet::FLAGS)
        .union(AttrSet::ONLINE);

    /// Every set of optional attributes.
    pub(crate) fn attr_sets() -> impl Iterator<Item = AttrSet> {
        (0..32).map(|b| AttrSet::from_bits(b).unwrap())
    }

    #[test]
    fn extreme_attributes_are_kept_exactly_and_blocks_follow_their_order() {
        let entries = vec![
            e(NO_PARENT, "a", false, 1, 1),
            e(NO_PARENT, "b", true, 0, 2),
            e(NO_PARENT, "c", false, 3, 3),
            e(NO_PARENT, "d", false, 4, 4),
            e(1, "e", false, 5, 5),
        ];
        let extra = [
            Attrs {
                created: i64::MAX,
                accessed: i64::MIN,
                owner: u32::MAX,
                flags: Attrs::HIDDEN,
            },
            Attrs {
                created: -1,
                accessed: 0,
                owner: 0,
                flags: Attrs::FLAG_BITS | Attrs::ONLINE,
            },
            Attrs::default(),
            Attrs {
                created: 0,
                accessed: i64::MAX,
                owner: 1000,
                // Bits that are not attributes are dropped.
                flags: FLAG_DIR | 0xE0 | Attrs::READONLY,
            },
            Attrs {
                created: i64::MIN + 1,
                accessed: -5,
                owner: u32::MAX - 1,
                flags: Attrs::SYSTEM,
            },
        ];
        for attrs in attr_sets() {
            for block_rows in [1, 2, 3, 256] {
                let mut opt = cut(100, block_rows);
                opt.attrs = attrs;
                let base = Base::build_attrs(&entries, &extra, &opt).unwrap();
                assert_eq!(validate_base(&base), Ok(()), "{attrs:?}");
                assert_eq!(base.attrs(), attrs);
                for (i, (input, want)) in entries.iter().zip(&extra).enumerate() {
                    let parent = if input.parent == NO_PARENT { 0 } else { 1 };
                    let hit = base.lookup(parent, input.name).unwrap();
                    let entry = base.entry(hit).unwrap();
                    assert_eq!(entry.extra, want.kept(attrs), "entry {i} of {attrs:?}");
                    assert_eq!(entry.is_dir, input.is_dir);
                }
                let seg = &base.segments[0];
                for (attr, col) in Attr::OPTIONAL.into_iter().zip(&seg.extra) {
                    assert_eq!(col.is_some(), attrs.contains(attr.needs()));
                    let Some(col) = col else { continue };
                    // Each block's header is the least and greatest stored value, so times
                    // sort as times: the unknown time first, `i64::MAX` last.
                    for b in 0..seg.rows().div_ceil(block_rows as u32) as usize {
                        let rows = b * block_rows..((b + 1) * block_rows).min(seg.rows() as usize);
                        let vals: Vec<u64> = rows.map(|r| col.get(r)).collect();
                        let want = (*vals.iter().min().unwrap(), *vals.iter().max().unwrap());
                        assert_eq!(col.block_range(b), want);
                    }
                }
                let bytes = base.bytes();
                assert_eq!(bytes.extra != 0, attrs.has_columns());
                if !attrs.has_columns() {
                    // Flags live in the flags every row has: no byte more. Packed, the
                    // flags take the bits the rows set, so only they may differ.
                    let mut without = Base::build(&entries, &cut(100, block_rows))
                        .unwrap()
                        .bytes();
                    if seg.flags.is_packed() {
                        assert!(bytes.flags <= seg.rows().div_ceil(2) as usize);
                        without.flags = bytes.flags;
                    }
                    assert_eq!(bytes, without);
                }
            }
        }
        assert_eq!(Attrs::default().stored(Attr::Created), 0);
        assert!(bias(i64::MIN + 1) > Attrs::default().stored(Attr::Created));
    }

    #[test]
    fn a_column_or_flag_bit_an_index_does_not_keep_is_refused() {
        let extra = vec![
            Attrs {
                flags: Attrs::HIDDEN | Attrs::ONLINE,
                ..Attrs::default()
            };
            sample().len()
        ];
        let mut opt = cut(4, 2);
        opt.attrs = ALL_ATTRS;
        let base = Base::build_attrs(&sample(), &extra, &opt).unwrap();
        assert_eq!(validate_base(&base), Ok(()));
        let check = |seg: &Segment, attrs: AttrSet| {
            let mut opt = opt;
            opt.attrs = attrs;
            crate::check_base::check_segment(seg, &opt, &|_| None, true)
        };
        let seg = &base.segments[0];
        assert_eq!(check(seg, ALL_ATTRS), Ok(()));
        // Every other set: a column too many or too few, or a hidden flag where none is kept.
        for attrs in attr_sets().filter(|&a| a != ALL_ATTRS) {
            assert!(check(seg, attrs).is_err(), "{attrs:?}");
        }
        let mut bad = (**seg).clone();
        bad.extra[2] =
            Some(Column::build(&vec![u32::MAX as u64 + 1; seg.rows() as usize], 2).unwrap());
        assert!(check(&bad, ALL_ATTRS).is_err());
        let mut bad = (**seg).clone();
        bad.extra[0] = Some(Column::build(&[1], 2).unwrap());
        assert!(check(&bad, ALL_ATTRS).is_err());
        // The right values in blocks of another size than the base's.
        let mut bad = (**seg).clone();
        let values: Vec<u64> = (0..seg.rows() as usize)
            .map(|i| seg.extra[1].as_ref().unwrap().get(i))
            .collect();
        bad.extra[1] = Some(Column::build(&values, 3).unwrap());
        assert!(check(&bad, ALL_ATTRS).is_err());
        bad.extra[1] = Some(Column::build(&values, 2).unwrap());
        assert_eq!(check(&bad, ALL_ATTRS), Ok(()));
        let mut bad = (**seg).clone();
        bad.flags.vec_mut()[0] |= 0x20;
        assert!(check(&bad, ALL_ATTRS).is_err());
    }

    #[test]
    fn an_empty_base_is_valid() {
        let base = Base::build(&[], &BuildOptions::default()).unwrap();
        assert_eq!(base.rows(), 0);
        assert_eq!(base.folders(), 1);
        assert_eq!(base.segments(), 1);
        assert_eq!(base.entries_under(0), Some(0));
        assert_eq!(base.children(0), Some(Vec::new()));
        assert_eq!(base.folder_by_path(&[]), Some(0));
        let a: [&[u8]; 1] = [b"a"];
        assert_eq!(base.folder_by_path(&a), None);
        assert_eq!(validate_base(&base), Ok(()));
    }

    fn build_error(entries: &[EntryInput<'_>]) -> BuildError {
        match Base::build(entries, &BuildOptions::default()) {
            Ok(_) => panic!("the build should have been refused"),
            Err(e) => e,
        }
    }

    #[test]
    fn a_parent_must_be_a_folder_that_leads_to_the_root() {
        // A file as parent.
        let entries = [e(NO_PARENT, "a", false, 0, 0), e(0, "b", false, 0, 0)];
        assert_eq!(build_error(&entries), BuildError::BadParent(1));
        // A parent past the end of the list.
        let entries = [e(NO_PARENT, "a", true, 0, 0), e(2, "b", false, 0, 0)];
        assert_eq!(build_error(&entries), BuildError::BadParent(1));
        // A folder inside itself.
        let entries = [e(NO_PARENT, "a", true, 0, 0), e(1, "b", true, 0, 0)];
        assert_eq!(build_error(&entries), BuildError::BadParent(1));
        // Two folders inside each other, and a file inside one of them.
        let entries = [
            e(NO_PARENT, "a", true, 0, 0),
            e(2, "b", true, 0, 0),
            e(1, "c", true, 0, 0),
            e(1, "d", false, 0, 0),
        ];
        assert_eq!(build_error(&entries), BuildError::BadParent(1));
    }

    #[test]
    fn two_children_of_one_folder_cannot_share_a_name() {
        let entries = [
            e(NO_PARENT, "d", true, 0, 0),
            e(0, "x", false, 1, 1),
            e(0, "y", false, 1, 1),
            e(0, "x", true, 2, 2),
        ];
        assert_eq!(build_error(&entries), BuildError::DuplicateName(3));
        // The earliest entry that repeats a sibling is the one reported.
        let entries = [
            e(NO_PARENT, "q", false, 0, 0),
            e(NO_PARENT, "p", false, 0, 0),
            e(NO_PARENT, "q", false, 0, 0),
            e(NO_PARENT, "p", false, 0, 0),
            e(NO_PARENT, "p", false, 0, 0),
        ];
        assert_eq!(build_error(&entries), BuildError::DuplicateName(2));
        // Also when its pair is not the last one found: the pair of `b` comes later in name order.
        let entries = [
            e(NO_PARENT, "a", false, 0, 0),
            e(NO_PARENT, "a", false, 0, 0),
            e(NO_PARENT, "b", false, 0, 0),
            e(NO_PARENT, "b", false, 0, 0),
        ];
        assert_eq!(build_error(&entries), BuildError::DuplicateName(1));
        // The same name in two folders, or in two cases, is fine.
        let entries = [
            e(NO_PARENT, "d", true, 0, 0),
            e(0, "x", false, 1, 1),
            e(NO_PARENT, "x", false, 1, 1),
            e(NO_PARENT, "X", false, 1, 1),
        ];
        assert!(Base::build(&entries, &BuildOptions::default()).is_ok());
    }

    #[test]
    fn a_bad_name_is_refused() {
        assert_eq!(
            build_error(&[e(NO_PARENT, "", false, 0, 0)]),
            BuildError::EmptyName
        );
        assert_eq!(
            build_error(&[e(NO_PARENT, "a\0b", false, 0, 0)]),
            BuildError::SeparatorInName
        );
    }

    /// The parts `plain_bytes` must give the same in every form (the name helpers hold lazily
    /// built tables, so they are left out).
    pub(crate) fn plain_parts(b: &BaseBytes) -> [usize; 9] {
        [
            b.dictionary,
            b.folders,
            b.tree,
            b.name_ids,
            b.flags,
            b.size,
            b.modified,
            b.extra,
            b.postings,
        ]
    }

    #[test]
    fn plain_bytes_are_the_same_whatever_the_form() {
        let plain = Base::build(&sample(), &BuildOptions::default()).unwrap();
        let packed = Base::build(
            &sample(),
            &BuildOptions {
                packed: true,
                ..BuildOptions::default()
            },
        )
        .unwrap();
        assert!(packed.segments.iter().all(|g| g.is_packed()));
        let compressed = packed.with_compressed_names();
        assert!(compressed.names.dictionary().is_compressed());
        let want = plain_parts(&plain.plain_bytes());
        assert_eq!(plain_parts(&packed.plain_bytes()), want);
        assert_eq!(plain_parts(&compressed.plain_bytes()), want);
        if !plain.segments.iter().any(|g| g.is_packed()) {
            assert_eq!(plain_parts(&plain.bytes()), want, "plain is what it says");
        }
    }

    #[test]
    fn bytes_are_reported_by_part() {
        let base = sample_base();
        let b = base.bytes();
        assert_eq!(b.name_ids, 12 * 4);
        assert_eq!(b.flags, 12);
        // First rows (6), IDs (5), hints (5), folder rows (4) and their IDs (4).
        assert_eq!(b.folders, (6 + 5 + 5 + 4 + 4) * 4);
        assert!(b.dictionary > 0 && b.name_helpers > 0 && b.tree > 0);
        assert!(b.size > 0 && b.modified > 0 && b.postings >= 12 * 4);
        assert_eq!(
            b.total(),
            b.dictionary
                + b.name_helpers
                + b.folders
                + b.tree
                + b.name_ids
                + b.flags
                + b.size
                + b.modified
                + b.extra
                + b.postings
        );
        assert_eq!(b.extra, 0, "no optional attributes, no bytes for them");
    }
}

#[cfg(test)]
mod assemble_tests {
    use super::tests::{cut, sample};
    use super::*;

    type Parts = (Arc<NameIndex>, Vec<Arc<Segment>>, u32, u64, BuildOptions);

    fn parts(b: &Base) -> Parts {
        (
            b.names.clone(),
            b.segments.clone(),
            b.tree.dir.ids(),
            b.next_generation,
            b.opt,
        )
    }

    fn assemble(p: Parts) -> Result<Base, BuildError> {
        Base::assemble(p.0, p.1, p.2, p.3, p.4)
    }

    #[test]
    fn a_base_put_back_together_from_its_parts_is_the_same_base() {
        for rows in [1, 2, 3, 5, 100] {
            let b = Base::build(&sample(), &cut(rows, 2)).unwrap();
            let a = assemble(parts(&b)).unwrap();
            crate::check_base::validate_base(&a).unwrap();
            assert_eq!(a.rows(), b.rows());
            for id in 0..b.tree.dir.ids() {
                assert_eq!(a.tree.dir.get(id), b.tree.dir.get(id), "folder {id}");
            }
            assert!(a.tree.order.iter().eq(b.tree.order.iter()));
        }
    }

    #[test]
    fn parts_that_do_not_fit_are_refused_without_a_panic() {
        let b = Base::build(&sample(), &cut(3, 2)).unwrap();
        assert!(b.segments.len() > 2);
        let damaged = |what: &str, f: &dyn Fn(&mut Parts)| {
            let mut p = parts(&b);
            f(&mut p);
            match assemble(p) {
                Err(BuildError::Damaged(_)) => {}
                Err(e) => panic!("{what}: {e}"),
                Ok(_) => panic!("{what}: accepted"),
            }
        };
        damaged("no segments", &|p| p.1.clear());
        damaged("segments out of order", &|p| p.1.swap(1, 2));
        damaged("a segment missing", &|p| {
            p.1.remove(1);
        });
        damaged("a segment twice", &|p| {
            let s = p.1[1].clone();
            p.1.push(s);
        });
        damaged("a bound too small", &|p| p.2 = 1);
        damaged("a generation too high", &|p| p.3 = 1);
        damaged("a name past the bound", &|p| {
            Arc::make_mut(&mut p.1[0]).name_ids.vec_mut()[0] = u32::MAX;
        });
        damaged("a folder row standing for no folder", &|p| {
            let seg = Arc::make_mut(&mut p.1[0]);
            if let Some(d) = seg.dir_ids.plain_mut().first_mut() {
                *d = 1000;
            }
        });
        damaged("a column cut short", &|p| {
            Arc::make_mut(&mut p.1[0]).flags.vec_mut().pop();
        });
        damaged("zero block rows", &|p| p.4.block_rows = 0);
    }
}
