//! The staged first index.
//!
//! A first index does not go through the writer: put through it one entry at a time, five
//! million entries took 63.5 s against 4.5 s for a build, and left hundreds of thousands of
//! pieces. Instead a crawl adds its entries here, and they are built into a
//! base the way a build always is. While the crawl runs, a snapshot of what has been added so far
//! can be built at stages, so that search works during indexing; the stages grow geometrically,
//! so all of them together cost about a third more than the last one alone. The last snapshot
//! starts the writer, which then applies only the changes seen after it.
//!
//! The names are kept in chunks. Entries since the last seal
//! keep their names as added; every million entries or 64 MiB of names, and at each stage, those names are
//! grouped and sorted into a chunk that holds each distinct name once, and each entry keeps
//! only its rank there. A build merges the chunks' sorted names into the dictionary, which maps
//! each chunk's ranks to dictionary IDs monotonically, so it needs no sort of all the names and
//! no copy of every entry: the same base as a build of all the entries at once, byte for byte.
//! No chunk holds more than 4 GiB of names, so a first index has no limit on name bytes.
//!
//! A first index made with `spilling` moves its sealed chunks to a spill file once what it
//! holds passes a number of bytes: each chunk's names as a sorted run, and
//! its entries' rows in three streams (name ranks; parent and kind; size, time and
//! attributes), compressed. From then on it keeps in memory only the entries since the last
//! seal and the ID table of folders, and seals smaller chunks. A build reads the runs back in
//! one k-way merge, and the rows in the order it needs them: ranks and shapes into the
//! working tables, and the values through bucket files cut by output row, so that it never
//! holds every entry's size and time. The base it builds is the same, byte for byte. If the
//! spill file cannot be made or written, the index stays in memory as before.
//!
//! Folder IDs are given here, in the order folders are added, and every stage and the final base
//! keep them. So a crawl can hold on to the ID of each folder it lists, and use it with the
//! writer afterwards.

use crate::attr::Attrs;
use crate::base::{Base, BuildOptions, GivenIds, OfEntry, RowsOut, SealScratch, NO_PARENT, ROOT};
use crate::error::BuildError;
use crate::pager::Pager;
use crate::search::NameIndex;
use crate::snapshot::Snapshot;
use crate::spill::{self, Reader, Spill, Stream};
use crate::tree::{FolderId, NONE};
use crate::writer::ChangeError;
use distinct::Sketch;
use merge::{names_of, Merged};
use pages::{Extras, Pages, PAGE};
use rows::{id_of, read_rank, write_chunks, Rows};
use std::path::PathBuf;
use std::sync::Arc;

mod distinct;
mod merge;
mod pages;
mod rows;
mod save;
mod tiny;
pub use save::SaveError;

/// The smallest number of entries for a stage, and how many times larger each stage is than the
/// one before.
const FIRST_STAGE: usize = 65_536;
const STAGE_RATIO: usize = 4;

/// Entries and name bytes after which the names added since the last seal are sealed into a
/// chunk. Sealing a million entries took about 80 MB of scratch on a real tree and up to
/// about 190 MB on one of unique names with a copy of every name's place; `SealScratch`
/// takes 8 B an entry and about 36 B a distinct name, kept from seal to seal (about 50 MB
/// for a million NAS-like names, 93% of them distinct).
const CHUNK_ENTRIES: usize = 1 << 20;
const CHUNK_BYTES: usize = 64 << 20;

/// What a first index made by `spilling` holds in memory before it moves its sealed chunks to
/// disk, when nothing smaller is asked for:
/// about six million entries of a typical tree stay in memory.
pub const SPILL_OVER: usize = 256 << 20;

/// What an index may keep in memory beside a write that keeps it whole (`write_tiny`).
const SPILL_REST: usize = 32 << 20;

/// The most bucket files a build that reads spilled rows cuts their values into.
const BUCKETS: usize = 64;

/// One entry as added: 24 bytes, the most of what a first index holds per entry.
#[derive(Clone, Copy)]
struct Added {
    size: u64,
    modified: i64,
    /// The index of the entry that stands for the parent, or `NO_PARENT` for the root.
    parent: u32,
    /// `name() << 1 | is_dir`.
    name_dir: u32,
}

/// The most a name field of `Added` holds: an open chunk is sealed before its names' bytes
/// reach it.
const NAME_FIELD: usize = 1 << 31;

impl Added {
    /// For an entry of a sealed chunk, its name's rank among the chunk's names; for one added
    /// since, the start of its name in `FirstIndex::open`.
    #[inline]
    fn name(&self) -> u32 {
        self.name_dir >> 1
    }

    #[inline]
    fn is_dir(&self) -> bool {
        self.name_dir & 1 != 0
    }

    fn set_name(&mut self, name: u32) {
        debug_assert!((name as usize) < NAME_FIELD);
        self.name_dir = name << 1 | (self.name_dir & 1);
    }
}

/// The distinct names of a run of entries, in dictionary order, each with how many of the
/// entries carry it.
struct Chunk {
    /// The first entry of the run; it ends where the next chunk starts.
    first: u32,
    /// Distinct names.
    len: usize,
    held: Held,
    /// The sketch of its names' hashes, for a chunk of `SKETCH_FROM` distinct names or more,
    /// so that a merge can tell about how many distinct names the chunks hold together.
    sketch: Option<Sketch>,
}

/// Chunks with fewer distinct names keep no sketch (4 KiB): a merge counts each of their
/// names, which over-counts at most by their size.
const SKETCH_FROM: usize = 4096;

/// Where a chunk is kept.
enum Held {
    /// In memory, with its entries' rows in `FirstIndex::added`.
    Ram {
        bytes: Vec<u8>,
        /// Where each name starts in `bytes`, and one more element at the end.
        starts: Vec<u32>,
        weights: Vec<u32>,
    },
    /// In the spill file: its names as records of weight, length and bytes; and for each of
    /// its entries, its rank, its parent and kind, and its size and time, with its attributes
    /// when `extra`.
    Disk {
        names: Stream,
        ranks: Stream,
        shapes: Stream,
        values: Stream,
        extra: bool,
    },
}

impl Chunk {
    /// Bytes it keeps in memory.
    fn held(&self) -> usize {
        (match &self.held {
            Held::Ram {
                bytes,
                starts,
                weights,
            } => bytes.len() + 4 * (starts.len() + weights.len()),
            Held::Disk { .. } => 0,
        }) + self.sketch.as_ref().map_or(0, |_| Sketch::BYTES)
    }
}

/// How a first index made by `spilling` moves to disk.
struct Spilling {
    dir: PathBuf,
    over: usize,
    /// The spill file, once made.
    file: Option<Spill>,
    /// Set when the file could not be made or written: the index stays in memory.
    failed: bool,
    /// Raw bytes per block, and rows per bucket at most: smaller in tests.
    block: usize,
    bucket_rows: usize,
    /// Blocks after which every write to the spill file fails.
    #[cfg(test)]
    fail_after: Option<usize>,
}

/// What a first index holds so far (`FirstIndex::totals`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct FirstTotals {
    pub entries: u64,
    /// About the bytes of its distinct names, each with a separator.
    pub name_bytes: u64,
    /// Bytes in its spill file, and bytes it keeps in memory.
    pub spilled: u64,
    pub held: u64,
    /// A write to the spill file failed: what comes from now on stays in memory.
    pub spill_failed: bool,
}

/// Entries of a first index, added as a crawl finds them, built into snapshots in stages.
pub struct FirstIndex {
    /// The entries added and kept in memory: those after `spilled`. In pages, so that growing
    /// never copies them all or leaves up to half the space spare.
    added: Pages<Added>,
    /// Entries whose rows are in the spill file: every entry before this one.
    spilled: usize,
    /// The names of the entries added since the last seal, one after another, and the length
    /// of each.
    open: Vec<u8>,
    open_len: Vec<u32>,
    /// The seals' scratch, kept from seal to seal while the crawl goes on, and let go when
    /// the last seal before a build is done, or when spilling makes the chunks smaller.
    seal_scratch: SealScratch,
    /// The sealed chunks, in entry order: every entry before `open_len`'s. Those whose rows
    /// are spilled come first.
    chunks: Vec<Chunk>,
    /// When to seal: entries and name bytes.
    chunk_entries: usize,
    chunk_bytes: usize,
    extra: Extras,
    /// For each folder ID, the index of the entry that stands for it; `NO_PARENT` for the root.
    /// The indexes ascend with the IDs.
    entry_of: Vec<u32>,
    /// Entries at the last stage built, how many stages were built, and the generation the
    /// next stage's first segment gets, so that no two stages name a segment alike.
    staged: usize,
    stages: u64,
    generation: u64,
    spill: Option<Spilling>,
    /// Compress the names of a snapshot once they hold more than this (`compress_names_over`).
    names_over: Option<u64>,
    /// Put the rows of a snapshot in scratch files once its names hold more than this, read
    /// through the pager (`page_rows_over`).
    rows_over: Option<(u64, Pager)>,
}

impl Default for FirstIndex {
    fn default() -> FirstIndex {
        FirstIndex {
            added: Pages::default(),
            spilled: 0,
            open: Vec::new(),
            open_len: Vec::new(),
            seal_scratch: SealScratch::default(),
            chunks: Vec::new(),
            chunk_entries: CHUNK_ENTRIES,
            chunk_bytes: CHUNK_BYTES,
            extra: Extras::default(),
            entry_of: Vec::new(),
            staged: 0,
            stages: 0,
            generation: 0,
            spill: None,
            names_over: None,
            rows_over: None,
        }
    }
}

impl FirstIndex {
    /// `new`, sealing a chunk every `entries` entries or `bytes` bytes of names: so that tests
    /// can make chunks tiny.
    #[cfg(test)]
    pub(crate) fn with_chunks(entries: usize, bytes: usize) -> FirstIndex {
        FirstIndex {
            chunk_entries: entries.max(1),
            chunk_bytes: bytes,
            ..FirstIndex::new()
        }
    }

    /// Spill from the first seal at which more than `over` bytes are held, in blocks of
    /// `block` bytes and buckets of `bucket_rows` rows; with the spill file's writes failing
    /// after `fail_after` blocks, when given. Keeps the chunk sizes as they are.
    #[cfg(test)]
    pub(crate) fn spill_for_test(
        &mut self,
        over: usize,
        block: usize,
        bucket_rows: usize,
        fail_after: Option<usize>,
    ) {
        self.spill = Some(Spilling {
            dir: std::env::temp_dir(),
            over,
            file: None,
            failed: false,
            block,
            bucket_rows: bucket_rows.max(1),
            fail_after,
        });
    }

    /// An index holding only the root, whose ID is `ROOT`.
    pub fn new() -> FirstIndex {
        FirstIndex {
            entry_of: vec![NO_PARENT],
            ..FirstIndex::default()
        }
    }

    /// `new`, moving what it holds to a spill file in the folder `dir` once it holds more than
    /// `over` bytes (`SPILL_OVER` is the usual allowance). From then on, chunks are sealed
    /// often enough that the entries since the last seal and their sealing take about `over`
    /// at most. The folder should be on a fast local disk; the file is gone when the index is.
    pub fn spilling(dir: PathBuf, over: usize) -> FirstIndex {
        FirstIndex {
            spill: Some(Spilling {
                dir,
                over,
                file: None,
                failed: false,
                block: spill::BLOCK,
                bucket_rows: usize::MAX,
                #[cfg(test)]
                fail_after: None,
            }),
            ..FirstIndex::new()
        }
    }

    /// Hold the names of each snapshot from now on as compressed pages (the compressed name
    /// rung of the RAM limit) when they, with their helpers, take more than `bytes`, before
    /// the rest of the base is built: so that the build never holds raw names and its working
    /// tables at once. For a memory limit the names alone pass: an index that holds them is
    /// over it whatever else it holds, so `Store::create` would compress them anyway
    /// (`NamePlace::Auto`); `Some(0)` always compresses (`NamePlace::Compressed`).
    pub fn compress_names_over(&mut self, bytes: Option<u64>) {
        self.names_over = bytes;
    }

    /// Put the row side of each snapshot's segments (name IDs, the name-to-entries lists' rows)
    /// in scratch files from now on, beside the spill file (in the OS temp folder without
    /// one), as the build finishes each segment, and read it through `pager`: when the
    /// snapshot's names, as held (`compress_names_over`), take more than `bytes`. So the build
    /// never holds the rows of a base whose rows will be paged: an index whose names alone
    /// pass a memory limit has its rows on disk under `RowPlace::Auto`, and `Store::create`
    /// moves them to its own files (`RowPlace::first_build_over`). The files are removed when
    /// the segments are dropped. `None` keeps them in RAM.
    pub fn page_rows_over(&mut self, bytes: Option<u64>, pager: &Pager) {
        self.rows_over = bytes.map(|b| (b, pager.clone()));
    }

    /// Bytes in the spill file; 0 while nothing is spilled.
    pub fn spilled_bytes(&self) -> u64 {
        self.spill_file().map_or(0, |f| f.len())
    }

    /// What it holds so far, for a client choosing how to finish it.
    pub fn totals(&self) -> FirstTotals {
        FirstTotals {
            entries: self.len() as u64,
            name_bytes: names_of(&self.chunks) + self.open.len() as u64,
            spilled: self.spilled_bytes(),
            held: self.held() as u64,
            spill_failed: self.spill.as_ref().is_some_and(|s| s.failed),
        }
    }

    /// Bytes this index keeps in memory, about.
    fn held(&self) -> usize {
        (self.added.len() + self.added.free_pages() * PAGE) * size_of::<Added>()
            + self.extra.bytes()
            + self.open.len()
            + 4 * (self.open_len.len() + self.entry_of.len())
            + self.chunks.iter().map(Chunk::held).sum::<usize>()
    }

    fn add(
        &mut self,
        parent: FolderId,
        name: &[u8],
        is_dir: bool,
        size: u64,
        modified: i64,
        extra: &Attrs,
    ) -> Result<FolderId, ChangeError> {
        crate::writer::check_name(name)?;
        let parent = *self
            .entry_of
            .get(parent as usize)
            .ok_or(ChangeError::NoParent)?;
        if !self.open_len.is_empty()
            && (self.open_len.len() >= self.chunk_entries
                || self.open.len() + name.len() > self.chunk_bytes.min(NAME_FIELD - 1))
        {
            self.seal();
            self.spill_past(self.allowance());
        }
        assert!(
            name.len() <= u32::MAX as usize,
            "a name is shorter than 4 GiB"
        );
        let entry = self.len() as u32;
        let folder = if is_dir {
            self.entry_of.push(entry);
            self.entry_of.len() as FolderId - 1
        } else {
            NONE
        };
        self.extra.set(self.added.len(), extra);
        let start = self.open.len() as u32;
        self.open.extend_from_slice(name);
        self.open_len.push(name.len() as u32);
        self.added.push(Added {
            size,
            modified,
            parent,
            name_dir: start << 1 | is_dir as u32,
        });
        Ok(folder)
    }

    /// Add a folder under the folder `parent` and return its ID. Each folder's children must
    /// have distinct names; a build refuses two with the same.
    pub fn add_folder(
        &mut self,
        parent: FolderId,
        name: &[u8],
        modified: i64,
    ) -> Result<FolderId, ChangeError> {
        self.add_folder_with(parent, name, modified, &Attrs::default())
    }

    /// `add_folder`, with the folder's optional attributes. Only those the build options of
    /// a snapshot keep are kept.
    pub fn add_folder_with(
        &mut self,
        parent: FolderId,
        name: &[u8],
        modified: i64,
        extra: &Attrs,
    ) -> Result<FolderId, ChangeError> {
        self.add(parent, name, true, 0, modified, extra)
    }

    /// Add a file under the folder `parent`.
    pub fn add_file(
        &mut self,
        parent: FolderId,
        name: &[u8],
        size: u64,
        modified: i64,
    ) -> Result<(), ChangeError> {
        self.add_file_with(parent, name, size, modified, &Attrs::default())
    }

    /// `add_file`, with the file's optional attributes. Only those the build options of a
    /// snapshot keep are kept.
    pub fn add_file_with(
        &mut self,
        parent: FolderId,
        name: &[u8],
        size: u64,
        modified: i64,
        extra: &Attrs,
    ) -> Result<(), ChangeError> {
        self.add(parent, name, false, size, modified, extra)
            .map(|_| ())
    }

    /// Entries added, the root not counted.
    pub fn len(&self) -> usize {
        self.spilled + self.added.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether enough has been added since the last stage for the next one: at least 65,536
    /// entries, and four times as many as the last stage held.
    pub fn stage_due(&self) -> bool {
        self.len() >= FIRST_STAGE.max(self.staged.saturating_mul(STAGE_RATIO))
    }

    /// A snapshot of everything added so far, built as a base. Its version counts the stages
    /// built, so a stage's snapshot can follow the one before it into a publishing cell. Start
    /// the writer from the last one: `Writer::new(&snapshot, options)`.
    pub fn snapshot(&mut self, opt: &BuildOptions) -> Result<Snapshot, BuildError> {
        let _whole = crate::phases::phase("first.snapshot");
        self.ready_to_build(self.allowance());
        let p = crate::phases::phase("first.snapshot.dictionary");
        let n = self.len();
        if n >= u32::MAX as usize {
            return Err(BuildError::TooLarge);
        }
        let (mut names, name_of) = self.dictionary()?;
        drop(p);
        let (dict, helpers) = names.bytes();
        if self.names_over.is_some_and(|o| (dict + helpers) as u64 > o) {
            let _p = crate::phases::phase("first.snapshot.compress_names");
            names.compress_names(true);
        }
        let (dict, helpers) = names.bytes();
        let rows_out = match &self.rows_over {
            Some((over, pager)) if (dict + helpers) as u64 > *over => {
                let dir = self
                    .spill
                    .as_ref()
                    .map_or_else(std::env::temp_dir, |s| s.dir.clone());
                let (pager, opt) = (pager.clone(), *opt);
                Some(RowsOut(std::sync::Arc::new(move |seg| {
                    crate::store::segment_to_scratch(&dir, &pager, &opt, seg)
                })))
            }
            _ => None,
        };
        let p = crate::phases::phase("first.snapshot.rows");
        let mut rows = Rows::new(self)?;
        let ids = GivenIds {
            of_entry: OfEntry::Ascending(&self.entry_of),
            bound: self.entry_of.len() as u32,
        };
        drop(p);
        let base = Base::build_named(
            &mut rows,
            Some(ids),
            self.generation,
            opt,
            names,
            name_of,
            rows_out,
        )?;
        drop(rows);
        self.generation = base.next_generation;
        debug_assert_eq!(base.tree.dir.get(ROOT).map(|e| e.parent), Some(NONE));
        self.staged = self.len();
        self.stages += 1;
        let mut s = Snapshot::new(Arc::new(base));
        s.version = self.stages;
        Ok(s)
    }

    /// Seal the names added since the last seal into a chunk: their distinct names sorted,
    /// each with its weight, and each entry's name replaced by its rank among them.
    fn seal(&mut self) {
        if self.open_len.is_empty() {
            return;
        }
        let _p = crate::phases::phase("first.seal");
        let first = self.len() - self.open_len.len();
        let seal = &mut self.seal_scratch;
        seal.group(&self.open, &self.open_len);
        let distinct = seal.distinct_len();
        let sketch = (distinct >= SKETCH_FROM).then(|| Sketch::of(seal.hashes()));
        let mut bytes = Vec::with_capacity(seal.distinct(&self.open).map(|(d, _)| d.len()).sum());
        let mut starts = Vec::with_capacity(distinct + 1);
        let mut weights = Vec::with_capacity(distinct);
        for (name, w) in seal.distinct(&self.open) {
            starts.push(bytes.len() as u32);
            bytes.extend_from_slice(name);
            weights.push(w);
        }
        starts.push(bytes.len() as u32);
        for (i, r) in (first - self.spilled..self.added.len()).zip(seal.name_ids()) {
            self.added.get_mut(i).set_name(r);
        }
        self.chunks.push(Chunk {
            first: first as u32,
            len: weights.len(),
            held: Held::Ram {
                bytes,
                starts,
                weights,
            },
            sketch,
        });
        self.open.clear();
        self.open_len.clear();
    }

    /// Before a build: seal the last entries, spill as `spill_past` does, and let go of the
    /// seals' scratch and the pages kept for the next chunk, so that the build does not hold
    /// them. A crawl that goes on after a stage grows both again.
    fn ready_to_build(&mut self, over: usize) {
        self.seal();
        self.seal_scratch = SealScratch::default();
        self.spill_past(over);
        self.added.drop_free();
    }

    /// The bytes it may hold before it spills.
    fn allowance(&self) -> usize {
        self.spill.as_ref().map_or(0, |s| s.over)
    }

    /// Move every chunk in memory, with its entries' rows, to the spill file when spilling has
    /// started, or when more than `over` bytes are held. Call only right after a seal, when
    /// every entry in memory belongs to a chunk. Nothing is lost when a write fails: the
    /// chunks stay as they were, and the index stops spilling.
    fn spill_past(&mut self, over: usize) {
        debug_assert!(self.open_len.is_empty(), "sealed first");
        let held = self.held();
        let len = self.len();
        let Some(sp) = self.spill.as_mut() else {
            return;
        };
        if sp.failed || self.added.len() == 0 || (sp.file.is_none() && held <= over) {
            return;
        }
        let _p = crate::phases::phase("first.spill");
        if sp.file.is_none() {
            match Spill::create(&sp.dir, sp.block) {
                #[allow(unused_mut)]
                Ok(mut f) => {
                    #[cfg(test)]
                    {
                        f.fail_after = sp.fail_after;
                    }
                    sp.file = Some(f);
                }
                Err(_) => {
                    sp.failed = true;
                    return;
                }
            }
            // From now on, chunks are sealed so that the entries since the last seal, about
            // 60 bytes each with their name, and the scratch of sealing them (8 B an entry and
            // about 36 B a distinct name, see `SealScratch`) stay within the allowance.
            let entries = self.chunk_entries;
            self.chunk_entries = self.chunk_entries.min((sp.over / 120).max(1));
            self.chunk_bytes = self.chunk_bytes.min((sp.over / 4).max(1));
            // The scratch was sized by the seals of larger chunks: let it go, so that it is
            // grown again to the smaller chunks' size and kept at that.
            if self.chunk_entries < entries {
                self.seal_scratch = SealScratch::default();
            }
        }
        let file = sp.file.as_mut().expect("a spill file");
        match write_chunks(
            file,
            &self.chunks,
            &self.added,
            &self.extra,
            self.spilled,
            len,
        ) {
            Ok(disk) => {
                let from = self.chunks.len() - disk.len();
                for (chunk, held) in self.chunks[from..].iter_mut().zip(disk) {
                    chunk.held = held;
                }
                self.spilled = len;
                // Once the file is made, every seal spills, so the next chunk's entries fill
                // these pages again: keep one chunk's worth.
                self.added.clear_keeping(self.chunk_entries.div_ceil(PAGE));
                self.extra = Extras::default();
            }
            Err(_) => sp.failed = true,
        }
    }

    /// The name index over every sealed chunk's names, merged, and each entry's name ID in it.
    /// The chunks' names are each in dictionary order, so a merge of them is too, and each
    /// chunk's ranks map to dictionary IDs in the same order.
    fn dictionary(&self) -> Result<(NameIndex, Vec<u32>), BuildError> {
        debug_assert!(self.open_len.is_empty(), "sealed first");
        let mut remap: Vec<Vec<u32>> = self.chunks.iter().map(|c| vec![0; c.len]).collect();
        let names = {
            let merged = Merged::new(self.spill_file(), &self.chunks, &mut remap)?;
            NameIndex::build_ordered(merged)?
        };
        let mut name_of = Vec::with_capacity(self.len());
        for (c, chunk) in self.chunks.iter().enumerate() {
            let end = self.end_of(c);
            let map = &remap[c];
            match &chunk.held {
                Held::Ram { .. } => name_of.extend(
                    self.added
                        .range(chunk.first as usize - self.spilled, end - self.spilled)
                        .map(|a| map[a.name() as usize]),
                ),
                Held::Disk { ranks, .. } => {
                    let mut r = Reader::new(self.spill_file().expect("a spill file"), ranks);
                    for _ in chunk.first as usize..end {
                        name_of.push(id_of(map, read_rank(&mut r)?)?);
                    }
                }
            }
        }
        Ok((names, name_of))
    }

    /// The entry after chunk `c`'s last.
    fn end_of(&self, c: usize) -> usize {
        self.chunks
            .get(c + 1)
            .map_or(self.len(), |next| next.first as usize)
    }

    fn spill_file(&self) -> Option<&Spill> {
        self.spill.as_ref().and_then(|s| s.file.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::FirstIndex;
    use crate::attr::{AttrSet, Attrs};
    use crate::base::{Base, BuildOptions, EntryInput, GivenIds, OfEntry, NO_PARENT, ROOT};
    use crate::error::BuildError;
    use crate::merge::tests::same_base;
    use crate::tree::{FolderId, NONE};
    use proptest::prelude::{prop_assert, prop_assert_eq, TestCaseError};

    const NAMES: [&str; 10] = [
        "a", "A", "b", "B.txt", "b.txt", "main.rs", "docs", "\u{e7}a", "zz", "Zz",
    ];

    /// Names that stress the name order: case twins that tie on their first 8 bytes, bytes
    /// that are not UTF-8, bytes either side of the ASCII letters, characters whose Unicode
    /// fold differs from their ASCII fold, and names longer than any prefix.
    pub(crate) const HARD_NAMES: [&[u8]; 24] = [
        b"IMG_20240101_0001.JPG",
        b"img_20240101_0001.jpg",
        b"IMG_20240101_0001.jpg",
        b"IMG_20240101_00010.JPG",
        b"IMG_2024",
        b"img_2024",
        b"\xFF\xFE",
        b"\xC3",
        b"\xC3\xA7a",
        b"\xC3\x87A",
        "\u{c9}cole".as_bytes(),
        "\u{e9}cole".as_bytes(),
        "\u{17f}".as_bytes(),
        "\u{212a}elvin".as_bytes(),
        b"\x01",
        b"@",
        b"[",
        b"`",
        b"{",
        b"\x7F",
        b"ab",
        b"aB",
        b"AB",
        b"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxXxxxx",
    ];

    /// Name `n` of a case: from `NAMES`, or from `HARD_NAMES` when `hard`, with a suffix
    /// that makes some of them twins and some not.
    pub(crate) fn name_for(n: u8, hard: bool) -> Vec<u8> {
        if hard {
            let mut v = HARD_NAMES[n as usize % HARD_NAMES.len()].to_vec();
            match n % 4 {
                0 => {}
                1 => v.push(b'1'),
                2 => v.extend_from_slice(b"\xE9"),
                _ => v.extend_from_slice(b"_0001"),
            }
            v
        } else {
            format!("{}{}", NAMES[n as usize % NAMES.len()], n % 3).into_bytes()
        }
    }

    /// What was added, for the oracle: each entry with its parent as an entry index.
    struct Added {
        parent: u32,
        name: Vec<u8>,
        is_dir: bool,
        size: u64,
        modified: i64,
        folder: FolderId,
        extra: Attrs,
    }

    /// The base a build of every entry at once gives, as the first index did before chunks.
    fn whole(
        all: &[Added],
        bound: u32,
        generation: u64,
        opt: &BuildOptions,
        with_extra: bool,
    ) -> Result<Base, BuildError> {
        let entries: Vec<EntryInput<'_>> = all
            .iter()
            .map(|a| EntryInput {
                parent: a.parent,
                name: &a.name,
                is_dir: a.is_dir,
                size: a.size,
                modified: a.modified,
            })
            .collect();
        let of_entry: Vec<FolderId> = all.iter().map(|a| a.folder).collect();
        let extra: Vec<Attrs> = all.iter().map(|a| a.extra).collect();
        Base::build_with(
            &entries,
            with_extra.then_some(extra.as_slice()),
            Some(GivenIds {
                of_entry: OfEntry::Each(&of_entry),
                bound,
            }),
            generation,
            opt,
        )
    }

    /// How a case spills: from which held bytes, in blocks and buckets of what size, with
    /// writes failing after how many blocks.
    #[derive(Clone, Copy, Debug)]
    struct Spills {
        over: usize,
        block: usize,
        bucket_rows: usize,
        fail_after: Option<usize>,
    }

    fn case(
        chunk: usize,
        bytes: usize,
        attrs: u8,
        spills: Option<Spills>,
        ops: &[(u8, u8, u8, u8)],
    ) -> Result<FirstIndex, TestCaseError> {
        case_with(chunk, bytes, attrs, spills, ops, false)
    }

    /// `case`, with the names of `HARD_NAMES` when `hard`.
    fn case_with(
        chunk: usize,
        bytes: usize,
        attrs: u8,
        spills: Option<Spills>,
        ops: &[(u8, u8, u8, u8)],
        hard: bool,
    ) -> Result<FirstIndex, TestCaseError> {
        let opt = BuildOptions {
            attrs: AttrSet::from_bits(attrs & 31).unwrap(),
            segment_rows: 3,
            block_rows: 2,
            ..BuildOptions::default()
        };
        let mut first = FirstIndex::with_chunks(chunk, bytes);
        // A third of the cases hold their names compressed from the first build on, which
        // must give the base a build of every entry gives once its names are compressed.
        let compress = (chunk + bytes).is_multiple_of(3);
        if compress {
            first.compress_names_over(Some(0));
        }
        // Half of them put their rows in scratch files as each segment is finished, which
        // must give the same base, read through a pager.
        let paged = (chunk + bytes).is_multiple_of(2);
        if paged {
            first.page_rows_over(
                Some(0),
                &crate::Pager::new(crate::budget::Budget::new(None)),
            );
        }
        if let Some(s) = spills {
            first.spill_for_test(s.over, s.block, s.bucket_rows, s.fail_after);
        }
        let mut all: Vec<Added> = Vec::new();
        // Folder ID -> entry index, as the first index keeps it.
        let mut entry_of: Vec<u32> = vec![NO_PARENT];
        let mut with_extra = false;
        for (i, &(op, p, n, aux)) in ops.iter().enumerate() {
            let parent = (p as usize % entry_of.len()) as FolderId;
            let name = name_for(n, hard);
            let extra = if aux % 4 == 0 {
                Attrs::default()
            } else {
                Attrs {
                    created: aux as i64,
                    accessed: -(aux as i64),
                    owner: aux as u32 % 5,
                    flags: (aux >> 4) & 0b1_1110,
                }
            };
            with_extra |= extra != Attrs::default();
            match op % 4 {
                0 => {
                    let id = first
                        .add_folder_with(parent, &name, i as i64, &extra)
                        .unwrap();
                    prop_assert_eq!(id as usize, entry_of.len());
                    all.push(Added {
                        parent: entry_of[parent as usize],
                        name,
                        is_dir: true,
                        size: 0,
                        modified: i as i64,
                        folder: id,
                        extra,
                    });
                    entry_of.push(all.len() as u32 - 1);
                }
                1 | 2 => {
                    first
                        .add_file_with(parent, &name, aux as u64, -(i as i64), &extra)
                        .unwrap();
                    all.push(Added {
                        parent: entry_of[parent as usize],
                        name,
                        is_dir: false,
                        size: aux as u64,
                        modified: -(i as i64),
                        folder: NONE,
                        extra,
                    });
                }
                _ => {
                    let generation = first.generation;
                    let want = whole(&all, entry_of.len() as u32, generation, &opt, with_extra);
                    let got = first.snapshot(&opt);
                    match (got, want) {
                        (Ok(got), Ok(mut want)) => {
                            prop_assert_eq!(got.base.names.dictionary().is_compressed(), compress);
                            for g in &got.base.segments {
                                prop_assert_eq!(g.name_ids.on_disk(), paged && g.rows() > 0);
                            }
                            if compress {
                                std::sync::Arc::get_mut(&mut want.names)
                                    .expect("not shared")
                                    .compress_names(true);
                            }
                            prop_assert_eq!(same_base(&got.base, &want), Ok(()));
                            crate::validate::validate_snapshot(&got)
                                .map_err(TestCaseError::fail)?;
                            prop_assert_eq!(bound_and_names(&first), None);
                        }
                        (Err(got), Err(want)) => {
                            prop_assert_eq!(format!("{got:?}"), format!("{want:?}"));
                            return Ok(first);
                        }
                        (got, want) => {
                            prop_assert!(false, "{:?} against {:?}", got.err(), want.err());
                        }
                    }
                }
            }
        }
        Ok(first)
    }

    proptest::proptest! {
        #![proptest_config(testkit::config(256))]
        /// Names sealed in chunks of any size give the base a build of every entry at once
        /// gives, byte for byte, at every stage: the same dictionary, segments and directory,
        /// and the same refusal of two children with one name.
        #[test]
        fn chunks_of_any_size_build_the_same_base(
            chunk in 1usize..12,
            bytes in 1usize..64,
            attrs in 0u8..32,
            ops in proptest::collection::vec(
                (0u8..4, proptest::num::u8::ANY, proptest::num::u8::ANY, proptest::num::u8::ANY),
                0..80,
            ),
        ) {
            let mut ops = ops;
            ops.push((3, 0, 0, 0));
            case(chunk, bytes, attrs, None, &ops)?;
        }

        /// Chunks moved to a spill file, from the first seal or once some bytes are held,
        /// build the same base as a build of every entry at once, at every stage, whatever the
        /// block and bucket sizes; and so do they when a write to the spill file fails part
        /// way, which leaves the rest in memory.
        #[test]
        fn spilled_chunks_build_the_same_base(
            chunk in 1usize..12,
            bytes in 1usize..64,
            attrs in 0u8..32,
            over in proptest::prop_oneof![proptest::strategy::Just(0usize), 0usize..3000],
            block in 1usize..200,
            bucket_rows in 1usize..20,
            fail_after in proptest::option::weighted(0.2, 0usize..40),
            ops in proptest::collection::vec(
                (0u8..4, proptest::num::u8::ANY, proptest::num::u8::ANY, proptest::num::u8::ANY),
                0..120,
            ),
        ) {
            let mut ops = ops;
            ops.push((3, 0, 0, 0));
            let spills = Spills { over, block, bucket_rows, fail_after };
            case(chunk, bytes, attrs, Some(spills), &ops)?;
        }

        /// Both, with names that tie on their first bytes, differ only in case (ASCII or
        /// not), are not UTF-8 or are longer than any prefix.
        #[test]
        fn hard_names_build_the_same_base(
            chunk in 1usize..12,
            bytes in 1usize..64,
            attrs in 0u8..32,
            over in proptest::option::of(proptest::prop_oneof![proptest::strategy::Just(0usize), 0usize..3000]),
            block in 1usize..200,
            bucket_rows in 1usize..20,
            ops in proptest::collection::vec(
                (0u8..4, proptest::num::u8::ANY, proptest::num::u8::ANY, proptest::num::u8::ANY),
                0..120,
            ),
        ) {
            let mut ops = ops;
            ops.push((3, 0, 0, 0));
            let spills = over.map(|over| Spills { over, block, bucket_rows, fail_after: None });
            case_with(chunk, bytes, attrs, spills, &ops, true)?;
        }
    }

    /// The bound a stage's dictionary is reserved from (`Merged::bound`) against the totals of
    /// the names the merge hands out, every chunk's names with repeats counted: `None` when
    /// they are equal, as they must be for chunks in memory and spilled alike (a spilled
    /// chunk's bound is read off its name records' length).
    fn bound_and_names(
        first: &FirstIndex,
    ) -> Option<(crate::dict::NameTotals, crate::dict::NameTotals)> {
        use crate::dict::OrderedNames;
        let mut remap: Vec<Vec<u32>> = first.chunks.iter().map(|c| vec![0; c.len]).collect();
        let merged = super::Merged::new(first.spill_file(), &first.chunks, &mut remap)
            .expect("the chunks read");
        let bound = merged.bound().expect("a merge knows its bound");
        let mut names = crate::dict::NameTotals::default();
        merged
            .each_name(&mut |n, _| {
                names.add(n.len());
                Ok(())
            })
            .expect("the chunks read");
        (bound != names).then_some((bound, names))
    }

    /// A fixed run of a few hundred adds and stages, with distinct names so that no build is
    /// refused.
    fn fixed_ops() -> Vec<(u8, u8, u8, u8)> {
        let mut x = 0x2545_f491_4f6c_dd1du64;
        let mut ops = Vec::new();
        for i in 0..600u32 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let b = x.to_le_bytes();
            let op = if i % 97 == 96 { 3 } else { b[0] % 3 };
            ops.push((op, b[1], b[2], b[3]));
        }
        ops.push((3, 0, 0, 0));
        ops
    }

    /// Rows put in scratch files are read back through the pager; the files never have a
    /// name in the folder, so nothing is left there whatever happens; a store made from the
    /// base moves the rows to its own files.
    #[test]
    fn scratch_rows_are_removed_with_their_snapshot() {
        let dir = testkit::TempDir::new();
        let scratch = || {
            std::fs::read_dir(&dir)
                .unwrap()
                .filter(|e| {
                    e.as_ref()
                        .unwrap()
                        .file_name()
                        .to_string_lossy()
                        .starts_with("dizzy-")
                })
                .count()
        };
        let mut first = FirstIndex::spilling(dir.to_path_buf(), usize::MAX);
        let pager = crate::Pager::new(crate::budget::Budget::new(None));
        first.page_rows_over(Some(0), &pager);
        let mut folders = vec![ROOT];
        for i in 0..2000u32 {
            let parent = folders[i as usize * 7 % folders.len()];
            if i % 9 == 0 {
                folders.push(
                    first
                        .add_folder(parent, format!("d{i}").as_bytes(), 0)
                        .unwrap(),
                );
            } else {
                first
                    .add_file(parent, format!("f{i}").as_bytes(), i as u64, 0)
                    .unwrap();
            }
        }
        let opt = BuildOptions {
            segment_rows: 300,
            ..BuildOptions::default()
        };
        let s = first.snapshot(&opt).unwrap();
        assert!(s.base.segments.len() > 1);
        assert!(s.base.segments.iter().all(|g| g.name_ids.on_disk()));
        #[cfg(unix)]
        assert_eq!(scratch(), 0, "scratch files have no name");
        assert!(s.lookup(folders[1], b"f1").is_some());
        let store_dir = dir.join("store");
        let so = crate::store::StoreOptions {
            rows: crate::store::RowPlace::Disk,
            ..Default::default()
        };
        let (store, saved) =
            crate::store::Store::create(&store_dir, b"t", s.base.clone(), so).unwrap();
        assert!(saved.base.segments.iter().all(|g| g
            .name_ids
            .disk()
            .unwrap()
            .file
            .pager()
            .same(store.pager())));
        drop(s);
        drop(first);
        assert_eq!(scratch(), 0);
        assert!(saved.lookup(folders[1], b"f1").is_some());
    }

    #[test]
    fn a_spilling_index_moves_its_chunks_to_disk() {
        let s = Spills {
            over: 0,
            block: 64,
            bucket_rows: 5,
            fail_after: None,
        };
        let first = case(7, 40, 15, Some(s), &fixed_ops()).unwrap();
        assert!(first.len() > 60, "{} entries", first.len());
        assert_eq!(first.spilled, first.len(), "everything sealed is on disk");
        assert!(first.spilled_bytes() > 0);
        assert!(first
            .chunks
            .iter()
            .all(|c| matches!(c.held, super::Held::Disk { .. })));
    }

    #[test]
    fn a_failed_spill_write_keeps_the_rest_in_memory() {
        let s = Spills {
            over: 0,
            block: 64,
            bucket_rows: 5,
            fail_after: Some(60),
        };
        let first = case(7, 40, 15, Some(s), &fixed_ops()).unwrap();
        assert!(
            first.spilled > 0 && first.spilled < first.len(),
            "{} of {}",
            first.spilled,
            first.len()
        );
        assert!(first.spill.as_ref().unwrap().failed);
        assert!(first
            .chunks
            .iter()
            .any(|c| matches!(c.held, super::Held::Ram { .. })));
    }

    #[test]
    fn an_index_under_its_allowance_does_not_spill() {
        let s = Spills {
            over: 1 << 30,
            block: 64,
            bucket_rows: 5,
            fail_after: None,
        };
        let first = case(7, 40, 15, Some(s), &fixed_ops()).unwrap();
        assert_eq!((first.spilled, first.spilled_bytes()), (0, 0));
    }

    /// Once spilling makes the chunks smaller, the seals keep only the smaller chunks' scratch,
    /// not that of the larger first chunk.
    #[test]
    fn spilling_lets_go_of_the_scratch_of_larger_chunks() {
        let mut first = FirstIndex::with_chunks(4000, usize::MAX);
        // 12,000 bytes: chunks of 100 entries from the first spill on.
        first.spill_for_test(12_000, 4096, usize::MAX, None);
        let add = |first: &mut FirstIndex, i: usize| {
            first
                .add_file(ROOT, format!("file {i}").as_bytes(), 0, 0)
                .unwrap()
        };
        for i in 0..4000 {
            add(&mut first, i);
        }
        let big = {
            first.seal();
            first.seal_scratch.buffers()
        };
        first.spill_past(first.allowance());
        assert_eq!(first.chunk_entries, 100);
        for i in 4000..5000 {
            add(&mut first, i);
        }
        let held = |b: &[(usize, usize)]| b.iter().map(|&(_, n)| n).sum::<usize>();
        assert!(first.spilled > 0, "spilled");
        assert!(
            held(&first.seal_scratch.buffers()) * 4 < held(&big),
            "{:?} against {big:?}",
            first.seal_scratch.buffers()
        );
        let s = first.snapshot(&BuildOptions::default()).unwrap();
        assert_eq!(s.base.rows, 5000);
    }

    /// The bound a merge reserves the dictionary at: about the distinct names of all chunks
    /// together, not one count per chunk that holds a name. Twenty copies of a tree of 50,000
    /// names in chunks of one copy each, in memory and spilled, and the same number of names
    /// all distinct.
    fn merge_bound_counts_shared_names_once(spill: bool) {
        let bound = |copies: usize, unique: bool, spill: bool, long_first: bool| {
            let n = 50_000;
            let mut f = FirstIndex::with_chunks(n + 1, usize::MAX);
            for k in 0..copies {
                let d = f
                    .add_folder(ROOT, format!("snap{k}").as_bytes(), 0)
                    .unwrap();
                for i in 0..n {
                    let i = if unique { k * n + i } else { i };
                    // With `long_first`, the first copy's names are long and its own, the
                    // others' short and shared.
                    let name = if long_first && k == 0 {
                        format!("{}{i:08}", "long name ".repeat(20))
                    } else {
                        format!("IMG_{i:08}.jpg")
                    };
                    f.add_file(d, name.as_bytes(), 0, 0).unwrap();
                }
            }
            f.seal();
            if spill {
                // Every chunk at once: spilling from the first seal would cut the chunks small.
                f.spill_for_test(0, 1 << 16, usize::MAX, None);
                f.spill_past(f.allowance());
            }
            assert_eq!(f.chunks.len(), copies, "one chunk a copy");
            assert!(f.chunks.iter().all(|c| c.sketch.is_some()));
            if spill {
                assert!(f
                    .chunks
                    .iter()
                    .all(|c| matches!(c.held, super::Held::Disk { .. })));
            }
            let b = super::merge::bound_of(&f.chunks);
            let (names, _) = f.dictionary().unwrap();
            let d = names.dictionary();
            (b, d.names(), d.len_bytes())
        };
        let (b, names, bytes) = bound(20, false, spill, false);
        assert_eq!(names, 50_020);
        assert!(b.names >= names && b.names <= names + names / 10, "{b:?}");
        assert!(
            b.bytes >= bytes && b.bytes <= bytes + bytes / 10,
            "{b:?} {bytes}"
        );
        // All distinct: the bound is the chunks' sum, at most.
        let (b, names, bytes) = bound(20, true, spill, false);
        assert_eq!(names, 1_000_020);
        assert!(
            b.names <= 1_000_020 && b.names >= names - names / 20,
            "{b:?}"
        );
        assert!(
            b.bytes <= bytes + 20 && b.bytes >= bytes - bytes / 20,
            "{b:?} {bytes}"
        );
        // Long names held by one chunk, short ones by the other nineteen: the bytes are
        // not under-counted.
        let (b, names, bytes) = bound(20, false, spill, true);
        assert_eq!(names, 100_020);
        assert!(b.names >= names, "{b:?}");
        assert!(b.bytes >= bytes, "{b:?} {bytes}");
    }

    #[test]
    fn the_merge_bound_counts_names_held_by_several_chunks_once() {
        merge_bound_counts_shared_names_once(false);
    }

    #[test]
    fn the_merge_bound_counts_names_held_by_several_spilled_chunks_once() {
        merge_bound_counts_shared_names_once(true);
    }

    #[test]
    fn an_empty_first_index_builds_the_root_alone() {
        let mut first = FirstIndex::with_chunks(1, 1);
        let s = first.snapshot(&BuildOptions::default()).unwrap();
        assert_eq!((s.base.rows, s.base.folders()), (0, 1));
        assert!(s.base.tree.dir.get(ROOT).is_some());
    }

    /// A first index saved and reopened is a new snapshot of the same base: it can take the
    /// first one's listed times. One with changes since its base cannot.
    #[test]
    fn a_reopened_first_index_keeps_its_listed_times() {
        let mut first = FirstIndex::new();
        let f = first.add_folder(ROOT, b"share", 1).unwrap();
        let mut s = first.snapshot(&BuildOptions::default()).unwrap();
        s.set_listed(f, Some(10));
        let mut saved = crate::snapshot::Snapshot::new(s.base().clone());
        assert_eq!(saved.listed(f), None);
        saved.keep_listed_from(&s);
        assert_eq!(saved.listed(f), Some(10));

        let mut w = crate::writer::Writer::new(&s, crate::writer::WriterOptions::default());
        w.put_file(f, b"x", 1, 1).unwrap();
        let changed = w.publish().unwrap();
        let mut other = crate::snapshot::Snapshot::new(s.base().clone());
        other.keep_listed_from(&changed);
        assert_eq!(other.listed(f), None, "changed since its base");
        let rebuilt = first.snapshot(&BuildOptions::default()).unwrap();
        let mut other = crate::snapshot::Snapshot::new(rebuilt.base().clone());
        other.keep_listed_from(&s);
        assert_eq!(other.listed(f), None, "another base");
    }
}
