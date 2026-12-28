//! Folders: stable IDs, positions, the folder directory and the order map.
//!
//! Every folder has an ID that never changes while it exists, and a position: the place where it
//! is written (a segment of the base, or the table of folders created since the last merge) and
//! its number there. The directory maps an ID to the folder's position, parent and name. The
//! order map lists the positions in tree order as pieces, each a contiguous range of positions in
//! one place. Everything that depends on tree order goes through the order map's two questions:
//! which ranges of positions make up a stretch of tree order (`ranges`), and where in tree order a
//! position is (`locate`).

use crate::packed::{bits_for, Fixed};
use std::sync::Arc;

/// A folder's stable ID. The root is `ROOT`.
pub type FolderId = u32;

/// "None" for a parent, a name or a folder.
pub(crate) const NONE: u32 = u32::MAX;

/// The place of the table of folders created since the last merge. Segments are places
/// `0..segments`.
pub(crate) const NEW: u32 = u32::MAX - 1;
/// The position of a folder created in the batch being applied, not yet given one.
pub(crate) const UNPLACED: u64 = u64::MAX - 1;
/// The position of an ID whose folder no longer exists.
pub(crate) const FREE: u64 = u64::MAX;

/// A position: the place in the high 32 bits, the number in the low 32.
#[inline]
pub(crate) const fn pos(place: u32, number: u32) -> u64 {
    (place as u64) << 32 | number as u64
}

#[inline]
pub(crate) const fn place_of(pos: u64) -> u32 {
    (pos >> 32) as u32
}

#[inline]
pub(crate) const fn number_of(pos: u64) -> u32 {
    pos as u32
}

/// One folder's record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DirEntry {
    pub(crate) pos: u64,
    pub(crate) parent: FolderId,
    pub(crate) name: u32,
}

impl DirEntry {
    pub(crate) const FREE: DirEntry = DirEntry {
        pos: FREE,
        parent: NONE,
        name: NONE,
    };

    pub(crate) fn exists(&self) -> bool {
        self.pos != FREE
    }
}

/// ID -> position, parent, name, in chunks by ID, and how many folders carry each name.
#[derive(Clone, Debug)]
pub(crate) struct Directory {
    entries: DirChunks,
    /// The changes `set` made to the folder counts, `(name, ±1)`, until `take_journal`.
    journal: Vec<(u32, i32)>,
    /// Living folders per name ID, the root left out: kept by `set`, so it always agrees with
    /// the entries. Lets a count split entries into files and folders name by name, without a
    /// pass over every folder.
    named: FolderNames,
}

/// Two directories are equal when their entries are: the folder counts follow from them.
impl PartialEq for Directory {
    fn eq(&self, other: &Directory) -> bool {
        self.entries == other.entries
    }
}

impl Directory {
    /// A directory of `len` free IDs, to fill in with `fill` and then `count_names`.
    pub(crate) fn free(len: usize, chunk: usize) -> Directory {
        Directory {
            entries: DirChunks::filled(len, chunk),
            journal: Vec::new(),
            named: FolderNames::default(),
        }
    }

    #[cfg(test)]
    pub(crate) fn new(entries: Vec<DirEntry>, chunk: usize) -> Directory {
        let mut d = Directory {
            entries: DirChunks::from_vec(entries, chunk),
            journal: Vec::new(),
            named: FolderNames::default(),
        };
        d.count_names();
        d
    }

    /// A directory as saved, with its folder counts. Checks only the counts' shape; the audit
    /// checks that they are the entries' (`check_named`), and the entries themselves in the
    /// tree of the snapshot over them.
    pub(crate) fn from_saved(
        entries: Vec<DirEntry>,
        chunk: usize,
        named: FolderNames,
    ) -> Directory {
        Directory {
            entries: DirChunks::from_vec(entries, chunk),
            journal: Vec::new(),
            named,
        }
    }

    /// As `from_saved`, with the `len` records that `entry` gives, every chunk packed as it is
    /// made: no plain copy of the directory is ever held (at 20M entries that copy was 107 MB
    /// in 64 KiB pieces, freed by the packing that followed, which glibc kept).
    pub(crate) fn from_saved_packed(
        len: usize,
        entry: impl Fn(usize) -> DirEntry,
        chunk: usize,
        named: FolderNames,
    ) -> Directory {
        assert!(chunk > 0, "a chunk holds at least one record");
        let mut part = Vec::with_capacity(chunk.min(len));
        let chunks = (0..len.div_ceil(chunk))
            .map(|k| {
                part.clear();
                part.extend((k * chunk..len.min((k + 1) * chunk)).map(&entry));
                Arc::new(DirChunk::Packed(PackedEntries::new(&part)))
            })
            .collect();
        Directory {
            entries: DirChunks { chunks, chunk, len },
            journal: Vec::new(),
            named,
        }
    }

    /// Whether some chunk is packed.
    pub(crate) fn is_packed(&self) -> bool {
        self.entries
            .chunks
            .iter()
            .any(|c| matches!(**c, DirChunk::Packed(_)))
    }

    /// Every packed chunk plain, as outside the packed profile.
    pub(crate) fn unpack(&mut self) {
        for c in &mut self.entries.chunks {
            if let DirChunk::Packed(_) = **c {
                Arc::make_mut(c).plain();
            }
        }
    }

    /// Every record, a free one included, by ID.
    pub(crate) fn entries(&self) -> impl Iterator<Item = DirEntry> + '_ {
        self.entries.iter()
    }

    /// Set the record at an ID below `ids()` without counting it: for filling a directory that
    /// `count_names` counts once it is full.
    pub(crate) fn fill(&mut self, id: FolderId, e: DirEntry) {
        self.entries.set(id as usize, e);
    }

    /// Count the folders per name from the entries, replacing what `set` kept.
    pub(crate) fn count_names(&mut self) {
        self.named = FolderNames::count(self.counted_names());
    }

    fn counted_names(&self) -> impl Iterator<Item = u32> + '_ {
        self.entries
            .iter()
            .enumerate()
            .filter(|(id, e)| counted(*id as FolderId, e))
            .map(|(_, e)| e.name)
    }

    /// The record of a folder that exists.
    #[inline]
    pub(crate) fn get(&self, id: FolderId) -> Option<DirEntry> {
        self.entries.get(id as usize).filter(|e| e.exists())
    }

    /// The record at `id` as it is stored, a free one included.
    pub(crate) fn raw(&self, id: FolderId) -> Option<DirEntry> {
        self.entries.get(id as usize)
    }

    /// Puts every chunk of records in its packed form. A chunk a write lands in later goes
    /// back to the plain form, and only that chunk.
    pub(crate) fn pack(&mut self) {
        self.entries.pack();
    }

    /// Let go of the records of folders that no longer exist, where whole chunks hold no other.
    pub(crate) fn drop_free(&mut self) {
        self.entries.drop_free();
    }

    /// One past the highest ID ever given.
    pub(crate) fn ids(&self) -> u32 {
        self.entries.len() as u32
    }

    #[inline]
    pub(crate) fn set(&mut self, id: FolderId, e: DirEntry) {
        while self.entries.len() <= id as usize {
            self.entries.push(DirEntry::FREE);
        }
        let was = self.entries.get(id as usize).expect("grown to hold it");
        let (before, after) = (
            counted(id, &was).then_some(was.name),
            counted(id, &e).then_some(e.name),
        );
        if before != after {
            if let Some(n) = before {
                self.named.add(n, -1);
                self.journal.push((n, -1));
            }
            if let Some(n) = after {
                self.named.add(n, 1);
                self.journal.push((n, 1));
            }
        }
        self.entries.set(id as usize, e);
    }

    /// Living folders named `name`, the root left out.
    #[inline]
    pub(crate) fn folders_named(&self, name: u32) -> u32 {
        self.named.get(name)
    }

    /// The folder counts per name with no changes since they were counted: these, or a
    /// recount when they have changes.
    pub(crate) fn frozen_named(&self) -> std::borrow::Cow<'_, FolderNames> {
        if self.named.delta.is_empty() {
            std::borrow::Cow::Borrowed(&self.named)
        } else {
            std::borrow::Cow::Owned(FolderNames::count(self.counted_names()))
        }
    }

    /// The folder counts per name.
    pub(crate) fn named(&self) -> &FolderNames {
        &self.named
    }

    /// The net change of living folders per name since the last call, in name order, without
    /// zeros.
    pub(crate) fn take_journal(&mut self) -> Vec<(u32, i64)> {
        let mut j = std::mem::take(&mut self.journal);
        j.sort_unstable_by_key(|&(n, _)| n);
        let mut net: Vec<(u32, i64)> = Vec::new();
        for (n, d) in j {
            match net.last_mut() {
                Some(last) if last.0 == n => last.1 += d as i64,
                _ => net.push((n, d as i64)),
            }
        }
        net.retain(|&(_, d)| d != 0);
        net
    }

    /// Living folders, the root left out.
    pub(crate) fn folders(&self) -> u64 {
        self.named.total
    }

    /// Whether the folder counts are those of the entries, as a recount gives them.
    pub(crate) fn check_named(&self) -> Result<(), String> {
        let fresh = FolderNames::count(self.counted_names());
        if fresh.total != self.named.total {
            return Err("the directory's folder total is wrong".to_string());
        }
        let top = fresh.names().max(self.named.names());
        if let Some(n) = (0..top).find(|&n| fresh.get(n) != self.named.get(n)) {
            return Err(format!(
                "the directory's count of folders named {n} is wrong"
            ));
        }
        Ok(())
    }

    pub(crate) fn sections<'a>(&'a self, s: &mut crate::pages::Sections<'a>) {
        self.entries.sections("folder directory", s);
        let n = &self.named;
        s.push("folder names", &n.present);
        s.push("folder names", &n.rank);
        s.push("folder names", &n.counts);
        for d in n.delta.iter().flatten() {
            s.push("folder names", d);
        }
    }

    pub(crate) fn bytes(&self) -> usize {
        self.entries.bytes() + self.named.bytes()
    }

    /// `bytes` with every chunk plain, as outside the packed profile.
    pub(crate) fn plain_bytes(&self) -> usize {
        self.entries.plain_bytes() + self.named.bytes()
    }

    /// Heap bytes held that `other`, the directory this one was copied from, does not share.
    pub(crate) fn bytes_beyond(&self, other: &Directory) -> usize {
        self.entries.bytes_beyond(&other.entries) + self.named.bytes_beyond(&other.named)
    }
}

/// The directory's records in chunks of `chunk` IDs, each plain or packed, shared between
/// copies: a write copies only the chunk it lands in, and unpacks it.
#[derive(Clone, Debug)]
struct DirChunks {
    chunks: Vec<Arc<DirChunk>>,
    chunk: usize,
    len: usize,
}

#[derive(Clone, Debug)]
enum DirChunk {
    /// This many IDs of folders that no longer exist. IDs are never given again, so a program
    /// that makes and deletes folders all day leaves whole chunks of them.
    Free(usize),
    Plain(Vec<DirEntry>),
    Packed(PackedEntries),
}

impl DirChunk {
    #[inline]
    fn len(&self) -> usize {
        match self {
            DirChunk::Free(n) => *n,
            DirChunk::Plain(v) => v.len(),
            DirChunk::Packed(p) => p.len,
        }
    }

    #[inline]
    fn get(&self, i: usize) -> DirEntry {
        match self {
            DirChunk::Free(n) => {
                assert!(i < *n, "index {i} past the end {n}");
                DirEntry::FREE
            }
            DirChunk::Plain(v) => v[i],
            DirChunk::Packed(p) => p.get(i),
        }
    }

    fn plain(&mut self) -> &mut Vec<DirEntry> {
        match self {
            DirChunk::Free(n) => *self = DirChunk::Plain(vec![DirEntry::FREE; *n]),
            DirChunk::Packed(p) => {
                *self = DirChunk::Plain((0..p.len).map(|i| p.get(i)).collect());
            }
            DirChunk::Plain(_) => {}
        }
        match self {
            DirChunk::Plain(v) => v,
            _ => unreachable!("made plain above"),
        }
    }

    fn bytes(&self, chunk: usize) -> usize {
        match self {
            DirChunk::Free(_) => std::mem::size_of::<DirChunk>(),
            DirChunk::Plain(_) => chunk * std::mem::size_of::<DirEntry>(),
            DirChunk::Packed(p) => p.bytes(),
        }
    }
}

/// A chunk of records, each of its four numbers (place, number, parent, name) at the fixed
/// width the chunk needs after subtracting the chunk's least value. The number is stored less
/// the record's index in the chunk, so the consecutive positions of a fresh build take no bits.
/// The values are shifted by 2 first (wrapping), so `NONE`, `NEW` and `FREE`'s place become
/// small. A free record is told by its place alone and does not widen the other fields. The
/// other position there, `UNPLACED`, ends with its batch and is never packed.
#[derive(Clone, Debug)]
struct PackedEntries {
    len: usize,
    min: [u32; 4],
    fields: [Fixed; 4],
}

impl PackedEntries {
    #[inline]
    fn shift(v: u32) -> u32 {
        v.wrapping_add(2)
    }

    fn new(v: &[DirEntry]) -> PackedEntries {
        debug_assert!(v.iter().all(|e| e.pos != UNPLACED));
        let field = |k: usize, i: usize, e: &DirEntry| -> u32 {
            match k {
                0 => Self::shift(place_of(e.pos)),
                1 => Self::shift(number_of(e.pos)).wrapping_sub(i as u32),
                2 => Self::shift(e.parent),
                _ => Self::shift(e.name),
            }
        };
        let mut min = [0u32; 4];
        let fields = std::array::from_fn(|k| {
            let values = || {
                v.iter()
                    .enumerate()
                    .map(|(i, e)| (k == 0 || e.exists()).then(|| field(k, i, e)))
            };
            let lo = values().flatten().min().unwrap_or(0);
            let hi = values().flatten().max().unwrap_or(0);
            min[k] = lo;
            Fixed::with_width(
                values().map(|x| (x.unwrap_or(lo) - lo) as u64),
                bits_for((hi - lo) as u64),
            )
        });
        PackedEntries {
            len: v.len(),
            min,
            fields,
        }
    }

    #[inline]
    fn get(&self, i: usize) -> DirEntry {
        assert!(i < self.len, "index {i} past the end {}", self.len);
        let at = |k: usize| (self.fields[k].get(i) as u32).wrapping_add(self.min[k]);
        let un = |v: u32| v.wrapping_sub(2);
        let place = un(at(0));
        if place == place_of(FREE) {
            return DirEntry::FREE;
        }
        DirEntry {
            pos: pos(place, un(at(1).wrapping_add(i as u32))),
            parent: un(at(2)),
            name: un(at(3)),
        }
    }

    fn bytes(&self) -> usize {
        self.fields.iter().map(Fixed::bytes).sum::<usize>() + std::mem::size_of::<Self>()
    }
}

impl DirChunks {
    fn filled(len: usize, chunk: usize) -> DirChunks {
        assert!(chunk > 0, "a chunk holds at least one record");
        DirChunks {
            chunks: (0..len.div_ceil(chunk))
                .map(|k| Arc::new(DirChunk::Free(chunk.min(len - k * chunk))))
                .collect(),
            chunk,
            len,
        }
    }

    fn from_vec(values: Vec<DirEntry>, chunk: usize) -> DirChunks {
        assert!(chunk > 0, "a chunk holds at least one record");
        DirChunks {
            chunks: values
                .chunks(chunk)
                .map(|part| {
                    Arc::new(if part.iter().any(DirEntry::exists) {
                        DirChunk::Plain(part.to_vec())
                    } else {
                        DirChunk::Free(part.len())
                    })
                })
                .collect(),
            chunk,
            len: values.len(),
        }
    }

    /// Let go of the records of the chunks where no folder is left.
    fn drop_free(&mut self) {
        for c in &mut self.chunks {
            if matches!(&**c, DirChunk::Plain(v) if !v.iter().any(DirEntry::exists)) {
                *c = Arc::new(DirChunk::Free(c.len()));
            }
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.len
    }

    #[inline]
    fn get(&self, i: usize) -> Option<DirEntry> {
        if i >= self.len {
            return None;
        }
        Some(self.chunks[i / self.chunk].get(i % self.chunk))
    }

    #[inline]
    fn set(&mut self, i: usize, e: DirEntry) {
        assert!(i < self.len, "index {i} past the end {}", self.len);
        let c = self.chunk;
        let chunk = &mut self.chunks[i / c];
        // A plain chunk held by this copy alone, the common case, is written in place.
        if let Some(DirChunk::Plain(v)) = Arc::get_mut(chunk) {
            v[i % c] = e;
            return;
        }
        Self::set_shared(chunk, i % c, e);
    }

    /// `set` on a chunk shared with another copy or packed: copies or unpacks it first.
    #[cold]
    #[inline(never)]
    fn set_shared(chunk: &mut Arc<DirChunk>, i: usize, e: DirEntry) {
        Arc::make_mut(chunk).plain()[i] = e;
    }

    fn push(&mut self, e: DirEntry) {
        if self.len.is_multiple_of(self.chunk) {
            let mut v = Vec::with_capacity(self.chunk);
            v.push(e);
            self.chunks.push(Arc::new(DirChunk::Plain(v)));
        } else {
            let last = self.chunks.last_mut().expect("a chunk with room exists");
            Arc::make_mut(last).plain().push(e);
        }
        self.len += 1;
    }

    fn iter(&self) -> impl Iterator<Item = DirEntry> + '_ {
        self.chunks
            .iter()
            .flat_map(|c| (0..c.len()).map(move |i| c.get(i)))
    }

    /// Packs every chunk not packed yet. A chunk shared with another copy is left to it, and
    /// this copy gets a packed one of its own.
    fn pack(&mut self) {
        for c in &mut self.chunks {
            if let DirChunk::Plain(v) = &**c {
                *c = Arc::new(DirChunk::Packed(PackedEntries::new(v)));
            }
        }
    }

    fn sections<'a>(&'a self, name: &'static str, s: &mut crate::pages::Sections<'a>) {
        for c in &self.chunks {
            match &**c {
                DirChunk::Free(_) => {}
                DirChunk::Plain(v) => s.push(name, v),
                DirChunk::Packed(p) => {
                    for f in &p.fields {
                        f.sections(name, s);
                    }
                }
            }
        }
    }

    /// `bytes` with every chunk plain.
    fn plain_bytes(&self) -> usize {
        self.chunks.len()
            * (std::mem::size_of::<Arc<DirChunk>>() + self.chunk * std::mem::size_of::<DirEntry>())
    }

    /// Heap bytes held, counting every chunk as if this were its only holder.
    fn bytes(&self) -> usize {
        self.chunks.len() * std::mem::size_of::<Arc<DirChunk>>()
            + self
                .chunks
                .iter()
                .map(|c| c.bytes(self.chunk))
                .sum::<usize>()
    }

    /// Heap bytes held that `other` does not hold too.
    fn bytes_beyond(&self, other: &DirChunks) -> usize {
        let own: usize = self
            .chunks
            .iter()
            .enumerate()
            .filter(|(k, c)| other.chunks.get(*k).is_none_or(|o| !Arc::ptr_eq(c, o)))
            .map(|(_, c)| c.bytes(self.chunk))
            .sum();
        self.chunks.len() * std::mem::size_of::<Arc<DirChunk>>() + own
    }
}

impl PartialEq for DirChunks {
    fn eq(&self, other: &DirChunks) -> bool {
        self.len == other.len && self.iter().eq(other.iter())
    }
}

/// Whether the record at `id` is a folder the per-name counts count: a living one other than
/// the root, which has no row and no name.
#[inline]
fn counted(id: FolderId, e: &DirEntry) -> bool {
    e.exists() && id != crate::base::ROOT && e.name != NONE
}

/// Names per delta chunk of `FolderNames`.
const NAMED_CHUNK: usize = 4096;

/// Living folders per name ID: a frozen table built with the directory, and changes since
/// in chunks, an absent chunk changing nothing. Most names carry no folder, so the frozen table
/// is a bitmap of the names that do with a rank per word, and a count for each of those.
#[derive(Clone, Debug, Default)]
pub(crate) struct FolderNames {
    present: Arc<Vec<u64>>,
    rank: Arc<Vec<u32>>,
    counts: Arc<Vec<u32>>,
    delta: Vec<Option<Arc<Vec<i32>>>>,
    total: u64,
}

impl FolderNames {
    /// The counts of a list of names, one per folder.
    fn count(names: impl Iterator<Item = u32>) -> FolderNames {
        let mut names: Vec<u32> = names.collect();
        names.sort_unstable();
        let total = names.len() as u64;
        let words = names.last().map_or(0, |&n| n as usize / 64 + 1);
        let mut present = vec![0u64; words];
        let mut counts: Vec<u32> = Vec::new();
        let mut last = None;
        for n in names {
            if last == Some(n) {
                *counts.last_mut().expect("counted before") += 1;
            } else {
                present[n as usize / 64] |= 1 << (n % 64);
                counts.push(1);
                last = Some(n);
            }
        }
        let mut rank = Vec::with_capacity(words);
        let mut before = 0u32;
        for &w in &present {
            rank.push(before);
            before += w.count_ones();
        }
        FolderNames {
            present: Arc::new(present),
            rank: Arc::new(rank),
            counts: Arc::new(counts),
            delta: Vec::new(),
            total,
        }
    }

    /// The frozen table as saved: the bitmap of names that carry a folder, the rank of each
    /// word, a count for each of those names, and the total. Checks only the shape `get`
    /// relies on.
    pub(crate) fn from_saved(
        present: Vec<u64>,
        rank: Vec<u32>,
        counts: Vec<u32>,
        total: u64,
    ) -> Result<FolderNames, String> {
        let mut before = 0u64;
        for (&w, &r) in present.iter().zip(&rank) {
            if r as u64 != before {
                return Err("the folder counts have a wrong rank".into());
            }
            before += w.count_ones() as u64;
        }
        if rank.len() != present.len()
            || before != counts.len() as u64
            || counts.iter().map(|&c| c as u64).sum::<u64>() != total
        {
            return Err("the folder counts do not fit together".into());
        }
        Ok(FolderNames {
            present: Arc::new(present),
            rank: Arc::new(rank),
            counts: Arc::new(counts),
            delta: Vec::new(),
            total,
        })
    }

    /// The frozen table's parts, as `from_saved` takes them. Only for counts with no changes
    /// since they were counted (`Directory::frozen_named`).
    #[allow(clippy::type_complexity)]
    pub(crate) fn frozen(&self) -> (&[u64], &[u32], &[u32], u64) {
        assert!(self.delta.is_empty(), "counts with changes are not frozen");
        (&self.present, &self.rank, &self.counts, self.total)
    }

    #[inline]
    pub(crate) fn get(&self, name: u32) -> u32 {
        let (word, bit) = (name as usize / 64, name % 64);
        let frozen = match self.present.get(word) {
            Some(&w) if w >> bit & 1 != 0 => {
                let i = self.rank[word] + (w & ((1u64 << bit) - 1)).count_ones();
                self.counts[i as usize]
            }
            _ => 0,
        };
        match self.delta.get(name as usize / NAMED_CHUNK) {
            Some(Some(c)) => (frozen as i64 + c[name as usize % NAMED_CHUNK] as i64) as u32,
            _ => frozen,
        }
    }

    fn add(&mut self, name: u32, d: i32) {
        let c = name as usize / NAMED_CHUNK;
        if self.delta.len() <= c {
            self.delta.resize(c + 1, None);
        }
        let chunk = self.delta[c].get_or_insert_with(|| Arc::new(vec![0; NAMED_CHUNK]));
        Arc::make_mut(chunk)[name as usize % NAMED_CHUNK] += d;
        self.total = (self.total as i64 + d as i64) as u64;
    }

    /// One past the highest name ID that may have a count.
    fn names(&self) -> u32 {
        (self.present.len() * 64).max(self.delta.len() * NAMED_CHUNK) as u32
    }

    /// Heap bytes held that `other`, the counts these were copied from, does not share.
    fn bytes_beyond(&self, other: &FolderNames) -> usize {
        let frozen = if Arc::ptr_eq(&self.present, &other.present) {
            0
        } else {
            self.present.len() * 8 + self.rank.len() * 4 + self.counts.len() * 4
        };
        let changes = self
            .delta
            .iter()
            .enumerate()
            .filter(|(i, c)| match (c, other.delta.get(*i)) {
                (Some(a), Some(Some(b))) => !Arc::ptr_eq(a, b),
                (Some(_), _) => true,
                (None, _) => false,
            })
            .count();
        frozen + changes * NAMED_CHUNK * 4
    }

    fn bytes(&self) -> usize {
        self.present.len() * 8
            + self.rank.len() * 4
            + self.counts.len() * 4
            + self.delta.iter().flatten().count() * NAMED_CHUNK * 4
    }
}

/// A contiguous range of positions in one place, and the base rows of the folders in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Piece {
    pub(crate) pos: u64,
    pub(crate) len: u32,
    pub(crate) rows: u32,
}

#[derive(Clone, Debug)]
struct Leaf {
    id: u32,
    pieces: Vec<Piece>,
    /// The folders and base rows of its pieces.
    folders: u64,
    rows: u64,
}

impl Leaf {
    fn new(id: u32, pieces: Vec<Piece>) -> Leaf {
        let (folders, rows) = pieces
            .iter()
            .fold((0, 0), |(f, r), p| (f + p.len as u64, r + p.rows as u64));
        Leaf {
            id,
            pieces,
            folders,
            rows,
        }
    }
}

/// Join neighbouring pieces whose positions follow on from each other in one place.
fn coalesce(pieces: Vec<Piece>) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::with_capacity(pieces.len());
    for p in pieces {
        if p.len == 0 {
            continue;
        }
        match out.last_mut() {
            Some(q) if place_of(q.pos) == place_of(p.pos) && q.pos + q.len as u64 == p.pos => {
                q.len += p.len;
                q.rows += p.rows;
            }
            _ => out.push(p),
        }
    }
    out
}

#[derive(Clone, Copy, Debug)]
struct PosEntry {
    start: u64,
    len: u32,
    leaf: u32,
}

/// Where a position lies in tree order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Located {
    /// The folder's place: how many folders come before it in tree order.
    pub(crate) place: u64,
    /// The piece holding it.
    pub(crate) piece: Piece,
    /// The place of the piece's first folder.
    pub(crate) piece_place: u64,
    /// The tree index of the piece's first base row: how many base rows come before it.
    pub(crate) piece_g: u64,
}

/// Part of a piece, as handed out by `ranges`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PosRange {
    /// The first position of the part and how many follow.
    pub(crate) pos: u64,
    pub(crate) len: u32,
    /// The place of its first folder.
    pub(crate) place: u64,
    /// The whole piece and the tree index of its first base row.
    pub(crate) piece: Piece,
    pub(crate) piece_g: u64,
}

/// Heap bytes of one leaf of the order map.
fn leaf_bytes(l: &Leaf) -> usize {
    l.pieces.capacity() * std::mem::size_of::<Piece>() + 32
}

/// Heap bytes of one leaf of the order map's position lists.
#[allow(clippy::ptr_arg)] // its capacity is what it holds
fn pos_bytes(l: &Vec<PosEntry>) -> usize {
    l.capacity() * std::mem::size_of::<PosEntry>() + 24
}

/// Tree order: pieces in leaves under a spine, and the same pieces sorted by position.
#[derive(Clone, Debug)]
pub(crate) struct OrderMap {
    /// Leaves in tree order.
    leaves: Vec<Arc<Leaf>>,
    /// Folders and base rows before each leaf, and one extra pair with the totals.
    before: Arc<Vec<(u64, u64)>>,
    /// Leaf ID -> its index in `leaves`; `NONE` for an ID no longer used.
    index: Arc<Vec<u32>>,
    /// Leaf IDs no longer used, for new leaves to take, so that the index does not grow with
    /// every edit.
    free: Arc<Vec<u32>>,
    /// `(start, len, leaf ID)` of every piece, sorted by start, in leaves.
    by_pos: Vec<Arc<Vec<PosEntry>>>,
    /// The first start of each leaf of `by_pos`.
    first: Arc<Vec<u64>>,
    leaf_pieces: usize,
}

impl OrderMap {
    /// The order map of pieces given in tree order.
    pub(crate) fn new(pieces: Vec<Piece>, leaf_pieces: usize) -> OrderMap {
        assert!(leaf_pieces > 0, "a leaf holds at least one piece");
        let mut map = OrderMap {
            leaves: Vec::new(),
            before: Arc::new(vec![(0, 0)]),
            index: Arc::new(Vec::new()),
            free: Arc::new(Vec::new()),
            by_pos: Vec::new(),
            first: Arc::new(Vec::new()),
            leaf_pieces,
        };
        let mut index = Vec::new();
        for (i, part) in pieces.chunks(leaf_pieces).enumerate() {
            map.leaves
                .push(Arc::new(Leaf::new(i as u32, part.to_vec())));
            index.push(i as u32);
        }
        map.index = Arc::new(index);
        map.respine_from(0);
        let mut entries: Vec<PosEntry> = Vec::new();
        for leaf in &map.leaves {
            for p in &leaf.pieces {
                entries.push(PosEntry {
                    start: p.pos,
                    len: p.len,
                    leaf: leaf.id,
                });
            }
        }
        entries.sort_unstable_by_key(|e| e.start);
        map.set_by_pos(entries);
        map
    }

    /// Recompute the running totals of the spine from leaf `li` on; the totals before it are
    /// unchanged.
    fn respine_from(&mut self, li: usize) {
        let before = Arc::make_mut(&mut self.before);
        before.truncate(li + 1);
        let (mut f, mut r) = before[li];
        for leaf in &self.leaves[li..] {
            f += leaf.folders;
            r += leaf.rows;
            before.push((f, r));
        }
    }

    fn set_by_pos(&mut self, entries: Vec<PosEntry>) {
        self.by_pos = entries
            .chunks(self.leaf_pieces)
            .map(|c| Arc::new(c.to_vec()))
            .collect();
        self.first = Arc::new(self.by_pos.iter().map(|l| l[0].start).collect());
    }

    /// Replace leaves `li..lj` with leaves holding `pieces`, in tree order, and keep the
    /// spine, the leaf index and the by-position index right. The pieces are shared out evenly
    /// among as few leaves as hold them, and a result under half a leaf takes in a neighbouring
    /// leaf, so that every leaf an edit touches is at least half full and the number of leaves
    /// stays near the number of pieces over the leaf size.
    fn replace(&mut self, mut li: usize, mut lj: usize, mut pieces: Vec<Piece>) {
        let lp = self.leaf_pieces;
        if pieces.len() < lp.div_ceil(2) {
            if lj < self.leaves.len() {
                pieces.extend(self.leaves[lj].pieces.iter().copied());
                lj += 1;
            } else if li > 0 {
                li -= 1;
                pieces.splice(0..0, self.leaves[li].pieces.iter().copied());
            }
            pieces = coalesce(pieces);
        }
        let old: Vec<Arc<Leaf>> = self.leaves.drain(li..lj).collect();
        let index = Arc::make_mut(&mut self.index);
        let free = Arc::make_mut(&mut self.free);
        for leaf in &old {
            index[leaf.id as usize] = NONE;
        }
        // The new leaves take the old leaves' IDs in order, so that a piece that stays in the
        // leaf of the same rank keeps its by-position entry as it is.
        let mut ids = old.iter().map(|l| l.id);
        let mut fresh: Vec<Arc<Leaf>> = Vec::new();
        let k = pieces.len().div_ceil(lp);
        let mut at = 0;
        for i in 0..k {
            let size = pieces.len() / k + usize::from(i < pieces.len() % k);
            let part = &pieces[at..at + size];
            at += size;
            let id = ids.next().or_else(|| free.pop()).unwrap_or_else(|| {
                index.push(NONE);
                index.len() as u32 - 1
            });
            fresh.push(Arc::new(Leaf::new(id, part.to_vec())));
        }
        free.extend(ids);
        self.leaves.splice(li..li, fresh.iter().cloned());
        // The leaves after the edit move only when the number of leaves changed.
        let end = if fresh.len() == old.len() {
            li + fresh.len()
        } else {
            self.leaves.len()
        };
        for (k, leaf) in self.leaves.iter().enumerate().take(end).skip(li) {
            index[leaf.id as usize] = k as u32;
        }
        self.respine_from(li);
        // Only the by-position entries that differ are removed and added.
        let entries = |leaves: &[Arc<Leaf>]| {
            let mut v: Vec<(u64, u32, u32)> = leaves
                .iter()
                .flat_map(|l| l.pieces.iter().map(move |p| (p.pos, p.len, l.id)))
                .collect();
            v.sort_unstable();
            v
        };
        let (gone, came) = (entries(&old), entries(&fresh));
        let (mut i, mut j) = (0, 0);
        let mut add: Vec<(u64, u32, u32)> = Vec::new();
        while i < gone.len() || j < came.len() {
            match (gone.get(i), came.get(j)) {
                (Some(g), Some(c)) if g == c => {
                    i += 1;
                    j += 1;
                }
                (Some(g), c) if c.is_none_or(|c| g < c) => {
                    self.pos_remove(g.0);
                    i += 1;
                }
                (_, Some(&c)) => {
                    add.push(c);
                    j += 1;
                }
                _ => unreachable!("one of the two lists has an entry left"),
            }
        }
        for (start, len, leaf) in add {
            self.pos_insert(PosEntry { start, len, leaf });
        }
    }

    /// Remove the by-position entry of the piece starting at `start`.
    fn pos_remove(&mut self, start: u64) {
        let j = self.first.partition_point(|&s| s <= start) - 1;
        let leaf = Arc::make_mut(&mut self.by_pos[j]);
        let k = leaf
            .binary_search_by_key(&start, |e| e.start)
            .expect("the piece has a by-position entry");
        leaf.remove(k);
        let first = Arc::make_mut(&mut self.first);
        if leaf.is_empty() {
            self.by_pos.remove(j);
            first.remove(j);
        } else {
            first[j] = leaf[0].start;
        }
    }

    /// Add a by-position entry, splitting a leaf that grows to twice the leaf size.
    fn pos_insert(&mut self, e: PosEntry) {
        if self.by_pos.is_empty() {
            self.by_pos.push(Arc::new(vec![e]));
            self.first = Arc::new(vec![e.start]);
            return;
        }
        let j = self
            .first
            .partition_point(|&s| s <= e.start)
            .saturating_sub(1);
        let leaf = Arc::make_mut(&mut self.by_pos[j]);
        let k = leaf.partition_point(|x| x.start < e.start);
        leaf.insert(k, e);
        let first = Arc::make_mut(&mut self.first);
        first[j] = leaf[0].start;
        if leaf.len() > 2 * self.leaf_pieces {
            let tail = leaf.split_off(leaf.len() / 2);
            first.insert(j + 1, tail[0].start);
            self.by_pos.insert(j + 1, Arc::new(tail));
        }
    }

    /// Take places `a..b` out of tree order. Returns their pieces in tree order; a piece that
    /// crosses either end is split, and `rows` gives the base rows of the part of a piece that
    /// starts at a position and runs for a length.
    pub(crate) fn cut(&mut self, a: u64, b: u64, rows: &dyn Fn(u64, u32) -> u32) -> Vec<Piece> {
        let b = b.min(self.folders());
        if a >= b {
            return Vec::new();
        }
        // The leaves holding the places just before `a` and at `b` as well, so that the pieces
        // left on either side of the cut can join.
        let n = self.folders();
        let li = self.leaf_of_place(a.saturating_sub(1));
        let lj = self.leaf_of_place(b.min(n - 1)) + 1;
        let mut place = self.before[li].0;
        let (mut keep, mut out) = (Vec::new(), Vec::new());
        for leaf in &self.leaves[li..lj] {
            for p in &leaf.pieces {
                let (s, e) = (place, place + p.len as u64);
                place = e;
                if e <= a || s >= b {
                    keep.push(*p);
                    continue;
                }
                let part = |lo: u64, hi: u64| {
                    let pos = p.pos + (lo - s);
                    let len = (hi - lo) as u32;
                    let rows = if len == p.len { p.rows } else { rows(pos, len) };
                    Piece { pos, len, rows }
                };
                let (lo, hi) = (s.max(a), e.min(b));
                if s < lo {
                    keep.push(part(s, lo));
                }
                out.push(part(lo, hi));
                if hi < e {
                    keep.push(part(hi, e));
                }
            }
        }
        self.replace(li, lj, coalesce(keep));
        coalesce(out)
    }

    /// Put pieces into tree order so that the first of them is at place `at`. A piece that
    /// spans `at` is split; a piece that continues a neighbour is joined to it.
    pub(crate) fn paste(&mut self, at: u64, pieces: Vec<Piece>, rows: &dyn Fn(u64, u32) -> u32) {
        let n = self.folders();
        assert!(at <= n, "a paste at place {at} past the end {n}");
        if pieces.is_empty() {
            return;
        }
        if self.leaves.is_empty() {
            self.replace(0, 0, coalesce(pieces));
            return;
        }
        // The leaves holding the places just before and at `at`, so that the pasted pieces can
        // join a neighbour on either side.
        let li = self.leaf_of_place(at.saturating_sub(1).min(n - 1));
        let lj = if at < n {
            self.leaf_of_place(at) + 1
        } else {
            self.leaves.len()
        };
        let mut place = self.before[li].0;
        let mut all: Vec<Piece> = Vec::new();
        let mut pasted = false;
        for leaf in &self.leaves[li..lj] {
            for p in &leaf.pieces {
                let (s, e) = (place, place + p.len as u64);
                place = e;
                if !pasted && at <= s {
                    all.extend(pieces.iter().copied());
                    pasted = true;
                }
                if !pasted && s < at && at < e {
                    let cut = (at - s) as u32;
                    all.push(Piece {
                        pos: p.pos,
                        len: cut,
                        rows: rows(p.pos, cut),
                    });
                    all.extend(pieces.iter().copied());
                    pasted = true;
                    let rest = p.pos + cut as u64;
                    all.push(Piece {
                        pos: rest,
                        len: p.len - cut,
                        rows: rows(rest, p.len - cut),
                    });
                    continue;
                }
                all.push(*p);
            }
        }
        if !pasted {
            all.extend(pieces);
        }
        self.replace(li, lj, coalesce(all));
    }

    /// Living folders.
    pub(crate) fn folders(&self) -> u64 {
        self.before.last().expect("the spine has a total").0
    }

    /// Base rows, living or dead, of the folders in the map.
    pub(crate) fn rows(&self) -> u64 {
        self.before.last().expect("the spine has a total").1
    }

    /// Number of pieces.
    pub(crate) fn pieces(&self) -> usize {
        self.leaves.iter().map(|l| l.pieces.len()).sum()
    }

    /// Every piece in tree order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = Piece> + '_ {
        self.leaves.iter().flat_map(|l| l.pieces.iter().copied())
    }

    /// The index of the leaf holding place `p`, which must be below `folders()`.
    fn leaf_of_place(&self, p: u64) -> usize {
        self.before.partition_point(|b| b.0 <= p) - 1
    }

    /// The position of the folder at place `p`.
    pub(crate) fn at(&self, p: u64) -> u64 {
        debug_assert!(p < self.folders());
        let li = self.leaf_of_place(p);
        let mut off = p - self.before[li].0;
        for piece in &self.leaves[li].pieces {
            if off < piece.len as u64 {
                return piece.pos + off;
            }
            off -= piece.len as u64;
        }
        unreachable!("place {p} lies in leaf {li}")
    }

    /// Where the folder at `pos` lies in tree order. `None` when no piece holds `pos`.
    pub(crate) fn locate(&self, pos: u64) -> Option<Located> {
        let j = self.first.partition_point(|&s| s <= pos).checked_sub(1)?;
        let leaf = &self.by_pos[j];
        let k = leaf.partition_point(|e| e.start <= pos) - 1;
        let e = leaf[k];
        if pos >= e.start + e.len as u64 {
            return None;
        }
        let li = self.index[e.leaf as usize] as usize;
        let (mut place, mut g) = self.before[li];
        for piece in &self.leaves[li].pieces {
            if piece.pos == e.start {
                return Some(Located {
                    place: place + (pos - e.start),
                    piece: *piece,
                    piece_place: place,
                    piece_g: g,
                });
            }
            place += piece.len as u64;
            g += piece.rows as u64;
        }
        unreachable!("the by-position index names a leaf that does not hold the piece")
    }

    /// The piece holding the base row with tree index `g`, and the tree index of its first row.
    pub(crate) fn locate_row(&self, g: u64) -> (Piece, u64) {
        debug_assert!(g < self.rows());
        let li = self.before.partition_point(|b| b.1 <= g) - 1;
        let mut at = self.before[li].1;
        for piece in &self.leaves[li].pieces {
            if g < at + piece.rows as u64 {
                return (*piece, at);
            }
            at += piece.rows as u64;
        }
        unreachable!("row {g} lies in leaf {li}")
    }

    /// The ranges of positions that make up places `a..b`, in tree order.
    pub(crate) fn ranges(&self, a: u64, b: u64) -> Ranges<'_> {
        let b = b.min(self.folders());
        let li = if a < b {
            self.leaf_of_place(a)
        } else {
            self.leaves.len()
        };
        Ranges {
            map: self,
            leaf: li,
            piece: 0,
            place: if a < b { self.before[li].0 } else { 0 },
            g: if a < b { self.before[li].1 } else { 0 },
            a,
            b,
        }
    }

    /// The ranges of `ranges(a, b)`, last first, without collecting them.
    pub(crate) fn ranges_rev(&self, a: u64, b: u64) -> RangesRev<'_> {
        let b = b.min(self.folders());
        let (leaf, piece) = if a < b {
            let li = self.leaf_of_place(b - 1);
            (li, self.leaves[li].pieces.len())
        } else {
            (0, 0)
        };
        RangesRev {
            map: self,
            leaf,
            piece,
            end: if a < b { self.before[leaf + 1].0 } else { 0 },
            end_g: if a < b { self.before[leaf + 1].1 } else { 0 },
            a,
            b,
        }
    }

    /// Adds this structure's large arrays to `s`, for prefaulting.
    /// The map's tables; its leaves and position lists are many small vectors, left out.
    pub(crate) fn sections<'a>(&'a self, s: &mut crate::pages::Sections<'a>) {
        s.push("order map", &self.before);
        s.push("order map", &self.index);
        s.push("order map", &self.first);
    }

    /// Heap bytes held.
    pub(crate) fn bytes(&self) -> usize {
        self.leaves.iter().map(|l| leaf_bytes(l)).sum::<usize>()
            + self.by_pos.iter().map(|l| pos_bytes(l)).sum::<usize>()
            + self.before.len() * 16
            + self.index.len() * 4
            + self.first.len() * 8
    }

    /// Heap bytes held that `other`, the map this one was copied from, does not share: the
    /// leaves and position lists written since, and the tables replaced since.
    pub(crate) fn bytes_beyond(&self, other: &OrderMap) -> usize {
        let theirs: std::collections::HashSet<*const Leaf> =
            other.leaves.iter().map(Arc::as_ptr).collect();
        let their_pos: std::collections::HashSet<*const Vec<PosEntry>> =
            other.by_pos.iter().map(Arc::as_ptr).collect();
        let arcs = std::mem::size_of::<Arc<Leaf>>();
        (self.leaves.len() + self.by_pos.len()) * arcs
            + self
                .leaves
                .iter()
                .filter(|l| !theirs.contains(&Arc::as_ptr(l)))
                .map(|l| leaf_bytes(l))
                .sum::<usize>()
            + self
                .by_pos
                .iter()
                .filter(|l| !their_pos.contains(&Arc::as_ptr(l)))
                .map(|l| pos_bytes(l))
                .sum::<usize>()
            + if Arc::ptr_eq(&self.before, &other.before) {
                0
            } else {
                self.before.len() * 16
            }
            + if Arc::ptr_eq(&self.index, &other.index) {
                0
            } else {
                self.index.len() * 4
            }
            + if Arc::ptr_eq(&self.first, &other.first) {
                0
            } else {
                self.first.len() * 8
            }
    }

    /// Whether no piece continues the one before it. Cuts and pastes keep this; a map built
    /// from pieces given by hand need not.
    #[cfg(test)]
    pub(crate) fn joined(&self) -> bool {
        !self
            .iter()
            .zip(self.iter().skip(1))
            .any(|(p, q)| p.pos + p.len as u64 == q.pos)
    }

    /// Check the map against itself: the running totals, the leaf index and the by-position
    /// index all agree with the pieces, no piece is empty and no two overlap.
    pub(crate) fn check(&self) -> Result<(), String> {
        let mut map = self.clone();
        map.before = Arc::new(vec![(0, 0)]);
        map.respine_from(0);
        if map.before != self.before {
            return Err("the order map's running totals do not match its pieces".to_string());
        }
        let mut entries: Vec<PosEntry> = Vec::new();
        for (i, leaf) in self.leaves.iter().enumerate() {
            if leaf.pieces.is_empty() || leaf.pieces.len() > self.leaf_pieces {
                return Err(format!(
                    "order-map leaf {i} has {} pieces",
                    leaf.pieces.len()
                ));
            }
            if self.index.get(leaf.id as usize) != Some(&(i as u32)) {
                return Err(format!("order-map leaf {i} is not found by its ID"));
            }
            for p in &leaf.pieces {
                if p.len == 0 {
                    return Err("the order map holds an empty piece".to_string());
                }
                if place_of(p.pos) != place_of(p.pos + p.len as u64 - 1) {
                    return Err("an order-map piece runs past its place".to_string());
                }
                entries.push(PosEntry {
                    start: p.pos,
                    len: p.len,
                    leaf: leaf.id,
                });
            }
        }
        let used = self.index.iter().filter(|&&i| i != NONE).count();
        if used != self.leaves.len() {
            return Err("the order map's leaf index names leaves that are gone".to_string());
        }
        if used + self.free.len() != self.index.len()
            || self
                .free
                .iter()
                .any(|&id| self.index.get(id as usize) != Some(&NONE))
        {
            return Err("the order map's free leaf IDs are wrong".to_string());
        }
        entries.sort_unstable_by_key(|e| e.start);
        if entries
            .windows(2)
            .any(|w| w[0].start + w[0].len as u64 > w[1].start)
        {
            return Err("two order-map pieces overlap".to_string());
        }
        let held: Vec<(u64, u32, u32)> = self
            .by_pos
            .iter()
            .flat_map(|l| l.iter().map(|e| (e.start, e.len, e.leaf)))
            .collect();
        let want: Vec<(u64, u32, u32)> = entries.iter().map(|e| (e.start, e.len, e.leaf)).collect();
        if held != want {
            return Err("the order map's by-position index does not match its pieces".to_string());
        }
        if self.by_pos.iter().any(|l| l.is_empty()) {
            return Err("the order map's by-position index has an empty leaf".to_string());
        }
        let firsts: Vec<u64> = self.by_pos.iter().map(|l| l[0].start).collect();
        if *self.first != firsts {
            return Err("the order map's by-position spine is wrong".to_string());
        }
        Ok(())
    }
}

/// The iterator of `OrderMap::ranges`.
pub(crate) struct Ranges<'a> {
    map: &'a OrderMap,
    leaf: usize,
    piece: usize,
    /// Place and tree row index of the piece at `(leaf, piece)`.
    place: u64,
    g: u64,
    a: u64,
    b: u64,
}

impl Iterator for Ranges<'_> {
    type Item = PosRange;

    fn next(&mut self) -> Option<PosRange> {
        loop {
            if self.place >= self.b || self.leaf >= self.map.leaves.len() {
                return None;
            }
            let leaf = &self.map.leaves[self.leaf];
            let piece = leaf.pieces[self.piece];
            let (start, g) = (self.place, self.g);
            self.place += piece.len as u64;
            self.g += piece.rows as u64;
            self.piece += 1;
            if self.piece == leaf.pieces.len() {
                self.leaf += 1;
                self.piece = 0;
            }
            let end = start + piece.len as u64;
            if end <= self.a {
                continue;
            }
            let lo = start.max(self.a);
            let hi = end.min(self.b);
            return Some(PosRange {
                pos: piece.pos + (lo - start),
                len: (hi - lo) as u32,
                place: lo,
                piece,
                piece_g: g,
            });
        }
    }
}

/// The iterator of `OrderMap::ranges_rev`.
pub(crate) struct RangesRev<'a> {
    map: &'a OrderMap,
    /// The piece before `(leaf, piece)` is the next to hand out; `piece == 0` with `leaf == 0`
    /// means none is left.
    leaf: usize,
    piece: usize,
    /// Place and tree row index just after that piece.
    end: u64,
    end_g: u64,
    a: u64,
    b: u64,
}

impl Iterator for RangesRev<'_> {
    type Item = PosRange;

    fn next(&mut self) -> Option<PosRange> {
        loop {
            if self.end <= self.a {
                return None;
            }
            if self.piece == 0 {
                if self.leaf == 0 {
                    return None;
                }
                self.leaf -= 1;
                self.piece = self.map.leaves[self.leaf].pieces.len();
                continue;
            }
            self.piece -= 1;
            let piece = self.map.leaves[self.leaf].pieces[self.piece];
            let end = self.end;
            let start = end - piece.len as u64;
            self.end = start;
            self.end_g -= piece.rows as u64;
            if start >= self.b {
                continue;
            }
            let lo = start.max(self.a);
            let hi = end.min(self.b);
            return Some(PosRange {
                pos: piece.pos + (lo - start),
                len: (hi - lo) as u32,
                place: lo,
                piece,
                piece_g: self.end_g,
            });
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn a_position_packs_a_place_and_a_number() {
        let p = pos(7, 123);
        assert_eq!((place_of(p), number_of(p)), (7, 123));
        assert!(pos(NEW, 0) > pos(u32::MAX - 2, u32::MAX));
        const { assert!(pos(NEW, u32::MAX) < UNPLACED) };
        const { assert!(UNPLACED < FREE) };
    }

    #[test]
    fn the_directory_reads_back_what_was_set() {
        for chunk in [1, 3] {
            let mut d = Directory::new(Vec::new(), chunk);
            let e = |n: u32| DirEntry {
                pos: pos(0, n),
                parent: n.saturating_sub(1),
                name: n * 10,
            };
            d.set(4, e(4));
            assert_eq!(d.ids(), 5);
            assert_eq!(d.get(4), Some(e(4)));
            for id in 0..4 {
                assert_eq!(d.get(id), None, "never set is free");
            }
            d.set(1, e(1));
            assert_eq!(d.get(1), Some(e(1)));
            d.set(1, DirEntry::FREE);
            assert_eq!(d.get(1), None);
            let unplaced = DirEntry {
                pos: UNPLACED,
                ..e(2)
            };
            d.set(2, unplaced);
            assert_eq!(d.get(2), Some(unplaced), "an unplaced folder exists");
            assert_eq!(d.get(9), None);
        }
    }

    #[test]
    fn a_free_record_does_not_widen_its_packed_chunk() {
        let mut v: Vec<DirEntry> = (0..512)
            .map(|i| DirEntry {
                pos: pos(i / 300, 1_000_000 + i),
                parent: if i == 7 { NONE } else { 5_000_000 + i / 9 },
                name: 9_000_000 + i % 40,
            })
            .collect();
        let read = |p: &PackedEntries| (0..p.len).map(|i| p.get(i)).collect::<Vec<_>>();
        let full = PackedEntries::new(&v);
        assert_eq!(read(&full), v);
        v[100] = DirEntry::FREE;
        let holed = PackedEntries::new(&v);
        assert_eq!(read(&holed), v);
        // One more bit a record for the place, of 512 records, rounded up to whole words.
        assert!(holed.bytes() <= full.bytes() + 512 / 8 + 8);
        let free = vec![DirEntry::FREE; 3];
        assert_eq!(read(&PackedEntries::new(&free)), free);
    }

    /// Pieces over two segments and the new-folder table, in a jumbled tree order.
    pub(crate) fn jumbled() -> Vec<Piece> {
        vec![
            Piece {
                pos: pos(0, 0),
                len: 3,
                rows: 10,
            },
            Piece {
                pos: pos(1, 2),
                len: 2,
                rows: 4,
            },
            Piece {
                pos: pos(NEW, 0),
                len: 4,
                rows: 0,
            },
            Piece {
                pos: pos(0, 3),
                len: 1,
                rows: 0,
            },
            Piece {
                pos: pos(1, 0),
                len: 2,
                rows: 7,
            },
            Piece {
                pos: pos(NEW, 9),
                len: 1,
                rows: 0,
            },
            Piece {
                pos: pos(0, 4),
                len: 5,
                rows: 6,
            },
        ]
    }

    #[test]
    fn at_and_locate_are_inverse_over_every_place() {
        for leaf in [1, 2, 3, 64] {
            let pieces = jumbled();
            let map = OrderMap::new(pieces.clone(), leaf);
            assert_eq!(map.check(), Ok(()));
            assert_eq!(map.folders(), 18);
            assert_eq!(map.rows(), 27);
            assert_eq!(map.pieces(), 7);
            let flat: Vec<u64> = pieces
                .iter()
                .flat_map(|p| (0..p.len as u64).map(move |i| p.pos + i))
                .collect();
            for (place, &ps) in flat.iter().enumerate() {
                assert_eq!(map.at(place as u64), ps);
                let loc = map.locate(ps).unwrap();
                assert_eq!(loc.place, place as u64);
                assert!(loc.piece.pos <= ps && ps < loc.piece.pos + loc.piece.len as u64);
            }
            // Rows before each piece.
            let mut g = 0;
            let mut place = 0;
            for p in &pieces {
                let loc = map.locate(p.pos).unwrap();
                assert_eq!((loc.piece_g, loc.piece_place), (g, place));
                for r in g..g + p.rows as u64 {
                    assert_eq!(map.locate_row(r), (*p, g));
                }
                g += p.rows as u64;
                place += p.len as u64;
            }
            // Positions that no piece holds.
            for ps in [
                pos(0, 9),
                pos(1, 4),
                pos(NEW, 4),
                pos(NEW, 8),
                pos(2, 0),
                pos(0, 10),
            ] {
                assert_eq!(map.locate(ps), None, "{ps:x}");
            }
        }
    }

    #[test]
    fn ranges_cover_exactly_the_places_asked_for() {
        for leaf in [1, 2, 64] {
            let map = OrderMap::new(jumbled(), leaf);
            let n = map.folders();
            for a in 0..=n {
                for b in a..=n + 2 {
                    let got: Vec<PosRange> = map.ranges(a, b).collect();
                    let mut place = a;
                    for r in &got {
                        assert_eq!(r.place, place);
                        assert!(r.len > 0);
                        for i in 0..r.len as u64 {
                            assert_eq!(map.at(place + i), r.pos + i);
                        }
                        let loc = map.locate(r.pos).unwrap();
                        assert_eq!((loc.piece, loc.piece_g), (r.piece, r.piece_g));
                        place += r.len as u64;
                    }
                    assert_eq!(place, b.min(n).max(a), "{a}..{b}");
                    let mut back: Vec<PosRange> = map.ranges_rev(a, b).collect();
                    back.reverse();
                    assert_eq!(back, got, "{a}..{b} backwards");
                }
            }
        }
    }

    #[test]
    fn an_empty_map_has_no_folders_and_no_ranges() {
        let map = OrderMap::new(Vec::new(), 4);
        assert_eq!(map.check(), Ok(()));
        assert_eq!(map.folders(), 0);
        assert_eq!(map.ranges(0, 5).count(), 0);
        assert_eq!(map.locate(pos(0, 0)), None);
    }

    /// Base rows of one position in the tests below: some in segments, none in the new-folder
    /// table.
    fn rows_at(p: u64) -> u32 {
        if place_of(p) == NEW {
            0
        } else {
            number_of(p) % 3
        }
    }

    fn rows_of(p: u64, len: u32) -> u32 {
        (0..len as u64).map(|i| rows_at(p + i)).sum()
    }

    /// The map against a plain list of positions in tree order.
    fn agrees(map: &OrderMap, plain: &[u64]) {
        assert_eq!(map.check(), Ok(()));
        assert_eq!(map.folders(), plain.len() as u64);
        let mut g = 0u64;
        for (i, &p) in plain.iter().enumerate() {
            assert_eq!(map.at(i as u64), p, "place {i}");
            let loc = map.locate(p).expect("a position in the map");
            assert_eq!(loc.place, i as u64);
            let into = rows_of(loc.piece.pos, (p - loc.piece.pos) as u32) as u64;
            assert_eq!(loc.piece_g + into, g, "rows before place {i}");
            g += rows_at(p) as u64;
        }
        assert_eq!(map.rows(), g);
        let ranged: Vec<u64> = map
            .ranges(0, map.folders())
            .flat_map(|r| (0..r.len as u64).map(move |k| r.pos + k))
            .collect();
        assert_eq!(ranged, plain);
    }

    #[test]
    fn cuts_and_pastes_agree_with_a_plain_list() {
        for leaf in [1, 2, 3, 64] {
            let mut plain: Vec<u64> = Vec::new();
            let mut pieces = Vec::new();
            for (place, len) in [(0, 40u32), (1, 25), (2, 30)] {
                pieces.push(Piece {
                    pos: pos(place, 0),
                    len,
                    rows: rows_of(pos(place, 0), len),
                });
                plain.extend((0..len).map(|i| pos(place, i)));
            }
            let mut map = OrderMap::new(pieces, leaf);
            agrees(&map, &plain);
            let mut s = 0x9E37_79B9_7F4A_7C15u64 ^ leaf as u64;
            let mut next = || {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                s
            };
            let mut new_pos = 0u32;
            let mut most_leaves = map.leaves.len();
            for step in 0..2000 {
                let n = plain.len() as u64;
                if step % 7 == 6 || n == 0 {
                    // New folders: a run of fresh positions in the new-folder table.
                    let len = 1 + (next() % 4) as u32;
                    let at = if n == 0 { 0 } else { next() % (n + 1) };
                    let piece = Piece {
                        pos: pos(NEW, new_pos),
                        len,
                        rows: 0,
                    };
                    map.paste(at, vec![piece], &rows_of);
                    let fresh: Vec<u64> = (0..len).map(|i| pos(NEW, new_pos + i)).collect();
                    plain.splice(at as usize..at as usize, fresh);
                    new_pos += len;
                } else {
                    let a = next() % n;
                    let b = a + 1 + next() % (n - a).min(9);
                    let cut = map.cut(a, b, &rows_of);
                    let moved: Vec<u64> = plain.drain(a as usize..b as usize).collect();
                    let flat: Vec<u64> = cut
                        .iter()
                        .flat_map(|p| (0..p.len as u64).map(move |k| p.pos + k))
                        .collect();
                    assert_eq!(flat, moved);
                    for p in &cut {
                        assert_eq!(p.rows, rows_of(p.pos, p.len));
                    }
                    if step % 5 != 4 {
                        // A move: paste the stretch back somewhere, often where it was.
                        let m = plain.len() as u64;
                        let at = if step % 3 == 0 { a } else { next() % (m + 1) };
                        map.paste(at, cut, &rows_of);
                        plain.splice(at as usize..at as usize, moved);
                    }
                }
                agrees(&map, &plain);
                assert!(
                    map.joined(),
                    "pieces left side by side by a cut or paste are joined"
                );
                most_leaves = most_leaves.max(map.leaves.len());
            }
            // Leaf IDs are reused: the index is no longer than the most leaves ever held.
            assert!(
                map.index.len() <= most_leaves,
                "{} > {most_leaves}",
                map.index.len()
            );
            // A stretch moved out and back is joined to its neighbours again.
            let before = map.pieces();
            let n = map.folders();
            if n > 4 {
                let cut = map.cut(1, 3, &rows_of);
                map.paste(1, cut, &rows_of);
                assert!(map.pieces() <= before);
                agrees(&map, &plain);
            }
        }
    }

    #[test]
    fn everything_cut_and_pasted_into_an_empty_map() {
        let mut map = OrderMap::new(jumbled(), 2);
        let all = map.folders();
        let rows = |p: u64, len: u32| -> u32 {
            jumbled()
                .iter()
                .find(|q| q.pos <= p && p + len as u64 <= q.pos + q.len as u64)
                .map_or(0, |q| if len == q.len { q.rows } else { 0 })
        };
        let cut = map.cut(0, all, &rows);
        assert_eq!(map.folders(), 0);
        assert_eq!(map.check(), Ok(()));
        assert_eq!(cut, jumbled());
        map.paste(0, cut, &rows);
        assert_eq!(map.check(), Ok(()));
        assert_eq!(map.iter().collect::<Vec<_>>(), jumbled());
    }

    #[test]
    fn check_reports_a_map_that_disagrees_with_itself() {
        let mut map = OrderMap::new(jumbled(), 2);
        Arc::make_mut(&mut map.before)[1].0 += 1;
        assert!(map.check().unwrap_err().contains("running totals"));

        let mut map = OrderMap::new(jumbled(), 2);
        Arc::make_mut(&mut map.by_pos[0])[0].leaf += 1;
        assert!(map.check().unwrap_err().contains("by-position"));

        let mut map = OrderMap::new(jumbled(), 2);
        Arc::make_mut(&mut map.leaves[0]).pieces[1].pos = pos(0, 1);
        assert!(map.check().unwrap_err().contains("overlap"));
    }
}

#[cfg(test)]
mod timing {
    use super::*;

    /// Not a test: the cost of the order map's cut and paste alone, as moves add pieces.
    /// `cargo test -p index-core --release --lib order_map_edit_cost -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn order_map_edit_cost() {
        let folders = 664_404u32;
        let pieces: Vec<Piece> = (0..5)
            .map(|s| Piece {
                pos: pos(s, 0),
                len: folders / 5,
                rows: folders / 5 * 7,
            })
            .collect();
        let mut map = OrderMap::new(pieces, 64);
        let rows = |_: u64, len: u32| len * 7;
        let mut s = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        for round in 0..4 {
            let t = std::time::Instant::now();
            let (mut cut_ns, mut paste_ns) = (0u128, 0u128);
            for _ in 0..10_000 {
                let n = map.folders();
                let a = next() % n;
                let b = (a + 1 + next() % 8).min(n);
                let t1 = std::time::Instant::now();
                let cut = map.cut(a, b, &rows);
                cut_ns += t1.elapsed().as_nanos();
                let at = next() % (map.folders() + 1);
                let t2 = std::time::Instant::now();
                map.paste(at, cut, &rows);
                paste_ns += t2.elapsed().as_nanos();
            }
            println!(
                "round {round}: {:.2} us per move (cut {:.2}, paste {:.2}), {} pieces, {} leaves",
                t.elapsed().as_secs_f64() * 1e6 / 10_000.0,
                cut_ns as f64 / 1e7,
                paste_ns as f64 / 1e7,
                map.pieces(),
                map.leaves.len()
            );
        }
    }
}
