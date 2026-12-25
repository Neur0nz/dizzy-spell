//! A first index saved as a store while it is built, its base never in memory.
//!
//! `FirstIndex::snapshot` builds the whole base in memory and `Store::create` then writes it:
//! the build peaks at the base plus its working tables, about 3.8 GB at 50M entries even with
//! the names compressed and the rows on disk. `FirstIndex::save` writes the same files from
//! the chunks instead, holding at any time only what one step needs:
//!
//! 1. The chunks' sorted names are merged into a scratch file of raw names and one of their
//!    entry counts; each chunk's map from ranks to dictionary IDs goes to a third.
//! 2. One pass over the raw names lays out the compressed pages and counts the one- and
//!    two-byte sequences and the extensions; the pages are then coded a batch at a time into
//!    a scratch file, and the names file is written from all of these, its signatures a band
//!    of rows at a time.
//! 3. One pass over the entries numbers the folders depth first, holding only the folders
//!    (about 24 bytes each while numbering, 20 after).
//! 4. A second pass cuts every entry into sorted runs by its folder's number and its name
//!    (one run in memory at a time), and a merge of the runs fills the segments in tree order
//!    (`base::Feed`, as a build fills them); each is written as it is finished and dropped.
//! 5. The tree, the delta and the manifest follow (`Store::create_first`).
//!
//! The files are byte for byte those `Store::create` writes of `snapshot`'s base with its
//! names compressed (`store::tests`).

use super::merge::{Merged, Remap};
use super::rows::{get_attrs, get_values, put_attrs, put_values, Entry, ATTRS, VALUES};
use super::{FirstIndex, Held};
use crate::attr::Attrs;
use crate::base::{BuildOptions, Feed, Finisher, SegmentOut, NO_PARENT};
use crate::compress::PageMaker;
use crate::counts::ShortCounts;
use crate::dict::{ArenaSource, NameSource, OrderedNames};
use crate::error::BuildError;
use crate::ext::ExtCounter;
use crate::fold::{fold_byte, SEP};
use crate::keep_free::Meter;
use crate::spill::{self, Reader, Scratch, Spill, Stream, Writer};
use crate::store::{FirstFiles, FirstParts, NamePlace, OpenError, Store, StoreOptions};
use crate::tree::{FolderId, NONE};
use std::cmp::Reverse;
use std::collections::binary_heap::{BinaryHeap, PeekMut};
use std::fmt;
use std::fs::File;
use std::io;
use std::path::Path;

/// Why a first index was not saved (`FirstIndex::save`).
#[derive(Debug)]
#[non_exhaustive]
pub enum SaveError {
    /// The entries do not make an index, as `snapshot` would have refused them.
    Build(BuildError),
    /// The files could not be written.
    Save(OpenError),
}

impl fmt::Display for SaveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SaveError::Build(e) => e.fmt(f),
            SaveError::Save(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for SaveError {}

impl From<BuildError> for SaveError {
    fn from(e: BuildError) -> SaveError {
        SaveError::Build(e)
    }
}

impl From<OpenError> for SaveError {
    fn from(e: OpenError) -> SaveError {
        SaveError::Save(e)
    }
}

impl From<io::Error> for SaveError {
    fn from(e: io::Error) -> SaveError {
        SaveError::Save(OpenError::Io(e))
    }
}

/// Threads for the steps that use several.
fn lanes() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(8))
}

impl FirstIndex {
    /// Save everything added so far as a store in `dir`, under `identity`, without building
    /// its base in memory: the files `Store::create` writes of the base `snapshot(opt)`
    /// builds, with its names compressed unless `store.names` keeps them raw. For a first
    /// index too large for its memory limit; open the store afterwards (`Store::open`).
    ///
    /// `grant` is about the most bytes any one step holds beyond the folders (about 20 bytes
    /// each) and the directory (16 bytes per folder): the band of signatures, the run of rows
    /// being sorted. Scratch files go beside the spill file (or in the system's temporary
    /// folder) and are gone when this returns. On failure the folder holds no saved index.
    pub fn save(
        &mut self,
        dir: &Path,
        identity: &[u8],
        opt: &BuildOptions,
        store: StoreOptions,
        grant: usize,
    ) -> Result<(), SaveError> {
        crate::base::check_options(opt);
        self.ready_to_build(self.allowance());
        let n = self.len();
        if n >= u32::MAX as usize {
            return Err(BuildError::TooLarge.into());
        }
        let scratch = self
            .spill
            .as_ref()
            .map_or_else(std::env::temp_dir, |s| s.dir.clone());
        // Tests cut tiny runs and bands.
        let grant = if cfg!(test) {
            grant.max(1)
        } else {
            grant.max(1 << 20)
        };
        let compress = store.names != NamePlace::Ram;
        Store::create_first(dir, identity, store, |files| -> Result<_, SaveError> {
            use crate::phases::phase;
            let p = phase("save.1_merge_names");
            let mut remap = DiskRemap::new(&scratch, &self.chunks)?;
            let names = self.merge_names(&scratch, &mut remap)?;
            drop(p);
            let p = phase("save.2_write_names");
            write_names(&names, &scratch, compress, grant, files)?;
            drop(p);
            let count = names.names;
            drop(names);
            let p = phase("save.3_number_folders");
            let mut folders = self.number_folders(&remap)?;
            drop(p);
            let p = phase("save.4a_sort_rows");
            let rows = self.sort_rows(&scratch, &remap, &folders, grant)?;
            drop(p);
            drop(remap);
            // Only the sort looks folders up by ID.
            folders.number_of = Vec::new();
            let p = phase("save.4b_merge_and_write_segments");
            let parts = self.write_segments(rows, folders, count, opt, files);
            drop(p);
            parts
        })?;
        Ok(())
    }

    /// Step 1: the chunks' names merged into raw names on disk, with each chunk's ranks
    /// mapped to dictionary IDs in `remap`. Refuses what `Dictionary::from_ordered` refuses.
    fn merge_names(&self, dir: &Path, remap: &mut DiskRemap) -> Result<RawNames, SaveError> {
        let mut raw = RawNames {
            arena: Scratch::create(dir)?,
            weights: Scratch::create(dir)?,
            names: 0,
            len: 0,
            hist: [0; 256],
        };
        let mut last: Vec<u8> = Vec::new();
        let mut weight: Option<u32> = None;
        let mut too_large = false;
        let mut failed: Option<io::Error> = None;
        {
            let merged = Merged::new(self.spill_file(), &self.chunks, remap)?;
            merged.each_name(&mut |name, w| {
                if name.is_empty() {
                    return Err(BuildError::EmptyName);
                }
                if name.contains(&SEP) {
                    return Err(BuildError::SeparatorInName);
                }
                if too_large || failed.is_some() {
                    return Ok(());
                }
                if let Some(last_w) = weight.as_mut().filter(|_| last == name) {
                    match last_w.checked_add(w) {
                        Some(sum) => *last_w = sum,
                        None => too_large = true,
                    }
                    return Ok(());
                }
                if raw.len + name.len() + 1 > u32::MAX as usize {
                    too_large = true;
                    return Ok(());
                }
                let put = |raw: &mut RawNames| -> io::Result<()> {
                    if let Some(w) = weight {
                        raw.weights.append(&w.to_le_bytes())?;
                    }
                    raw.arena.append(name)?;
                    raw.arena.append(&[SEP])
                };
                if let Err(e) = put(&mut raw) {
                    failed = Some(e);
                    return Ok(());
                }
                raw.len += name.len() + 1;
                raw.names += 1;
                for &b in name {
                    raw.hist[fold_byte(b) as usize] += 1;
                }
                last.clear();
                last.extend_from_slice(name);
                weight = Some(w);
                Ok(())
            })?;
        }
        if too_large {
            return Err(BuildError::TooLarge.into());
        }
        if let Some(e) = failed.or_else(|| remap.failed.take()) {
            return Err(e.into());
        }
        if let Some(w) = weight {
            raw.weights.append(&w.to_le_bytes())?;
        }
        raw.arena.flush()?;
        raw.weights.flush()?;
        remap.flush()?;
        Ok(raw)
    }

    /// Every entry in order, with its size, time and attributes when `values`.
    fn each_entry(
        &self,
        remap: &DiskRemap,
        values: bool,
        mut f: impl FnMut(&Entry) -> Result<(), SaveError>,
    ) -> Result<(), SaveError> {
        let mut ids = Vec::new();
        for c in 0..self.chunks.len() {
            remap.read(c, &mut ids)?;
            self.each_of(c, &ids, values, &mut f)?;
        }
        Ok(())
    }

    /// The folder number (its index in `entry_of`) of the folder entry `e`.
    fn folder_of(&self, e: u32) -> u32 {
        if e == NO_PARENT {
            return 0;
        }
        match self.entry_of[1..].binary_search(&e) {
            Ok(at) => at as u32 + 1,
            Err(_) => unreachable!("a parent is a folder entry"),
        }
    }

    /// Step 3: the folders numbered depth first, children in name order, as
    /// `Base::build_named` numbers them.
    fn number_folders(&self, remap: &DiskRemap) -> Result<Folders, SaveError> {
        let f = self.entry_of.len();
        let mut parent = vec![NONE; f];
        let mut name = vec![NONE; f];
        let mut next = 1usize;
        self.each_entry(remap, false, |e| {
            if e.is_dir {
                parent[next] = self.folder_of(e.parent);
                name[next] = e.name;
                next += 1;
            }
            Ok(())
        })?;
        debug_assert_eq!(next, f, "every folder entry has an ID");
        // The children of each folder, in name order (then in the order added).
        let mut child_start = vec![0u32; f + 1];
        for &p in &parent[1..] {
            child_start[p as usize + 1] += 1;
        }
        for k in 1..child_start.len() {
            child_start[k] += child_start[k - 1];
        }
        let mut children = vec![0u32; f.saturating_sub(1)];
        {
            let mut at: Vec<u32> = child_start[..f].to_vec();
            for (k, &p) in parent.iter().enumerate().skip(1) {
                let slot = &mut at[p as usize];
                children[*slot as usize] = k as u32;
                *slot += 1;
            }
        }
        for k in 0..f {
            children[child_start[k] as usize..child_start[k + 1] as usize]
                .sort_unstable_by_key(|&c| (name[c as usize], c));
        }
        // Depth first, as `Base::build_named`: a folder's number when it is reached, its
        // subtree's end when its children are done.
        let mut order = Vec::with_capacity(f);
        let mut number_of = vec![NONE; f];
        let mut subtree_end = vec![0u32; f];
        order.push(0u32);
        number_of[0] = 0;
        let mut stack: Vec<(u32, u32)> = vec![(0, child_start[0])];
        while let Some(top) = stack.last_mut() {
            let folder = top.0;
            let end = child_start[order[folder as usize] as usize + 1];
            if top.1 == end {
                subtree_end[folder as usize] = order.len() as u32;
                stack.pop();
                continue;
            }
            let k = children[top.1 as usize];
            top.1 += 1;
            let number = order.len() as u32;
            order.push(k);
            number_of[k as usize] = number;
            stack.push((number, child_start[k as usize]));
        }
        Ok(Folders {
            parent,
            name,
            order,
            number_of,
            subtree_end,
        })
    }

    /// Step 4: every entry as a row keyed by its folder's number and its name, in sorted runs
    /// of about `grant` bytes.
    fn sort_rows(
        &self,
        dir: &Path,
        remap: &DiskRemap,
        folders: &Folders,
        grant: usize,
    ) -> Result<SortedRows, SaveError> {
        let with_extra = !self.extra.is_empty()
            || self
                .chunks
                .iter()
                .any(|c| matches!(c.held, Held::Disk { extra: true, .. }));
        // Each row in the buffer costs its own bytes and its place in the sort.
        let cap = (grant / (size_of::<Row>() + size_of::<Place>())).max(if cfg!(test) {
            1
        } else {
            1024
        });
        let mut buf: Vec<Row> = Vec::with_capacity(cap.min(self.len()));
        let mut order: Vec<Place> = Vec::with_capacity(cap.min(self.len()));
        let mut runs: Option<(Spill, Vec<Stream>)> = None;
        let mut rec = Vec::with_capacity(ROW + ATTRS);
        let mut next_folder = 1u32;
        let mut cut = |buf: &mut Vec<Row>,
                       order: &mut Vec<Place>,
                       runs: &mut Option<(Spill, Vec<Stream>)>|
         -> Result<(), SaveError> {
            let p = crate::phases::phase("save.4a_sort_rows.sort");
            sort_places(buf, order);
            drop(p);
            let _p = crate::phases::phase("save.4a_sort_rows.write");
            if runs.is_none() {
                *runs = Some((Spill::create(dir, spill::BLOCK)?, Vec::new()));
            }
            let (file, streams) = runs.as_mut().expect("made");
            let mut w = Writer::default();
            for p in order.iter() {
                rec.clear();
                buf[p.at as usize].put(&mut rec, with_extra);
                w.record(file, &rec)?;
            }
            streams.push(w.finish(file)?);
            buf.clear();
            Ok(())
        };
        self.each_entry(remap, true, |e| {
            let dir = if e.is_dir {
                next_folder += 1;
                next_folder - 1
            } else {
                NONE
            };
            let parent = folders.number_of[self.folder_of(e.parent) as usize];
            buf.push(Row {
                key: (parent as u64) << 32 | e.name as u64,
                entry: e.index as u32,
                dir,
                size: e.size,
                modified: e.modified,
                extra: e.extra,
            });
            if buf.len() == cap {
                cut(&mut buf, &mut order, &mut runs)?;
            }
            Ok(())
        })?;
        Ok(match &runs {
            None => {
                sort_places(&buf, &mut order);
                arrange(&mut buf, &mut order);
                SortedRows::Ram(buf)
            }
            Some(_) => {
                if !buf.is_empty() {
                    cut(&mut buf, &mut order, &mut runs)?;
                }
                drop(buf);
                drop(order);
                let (file, runs) = runs.expect("made");
                SortedRows::Disk {
                    file,
                    runs,
                    with_extra,
                }
            }
        })
    }

    /// Steps 4 and 5: the rows merged in tree order into segments, each written as it is
    /// finished; the directory and what the manifest needs.
    fn write_segments(
        &self,
        rows: SortedRows,
        folders: Folders,
        names: usize,
        opt: &BuildOptions,
        files: &FirstFiles,
    ) -> Result<FirstParts, SaveError> {
        let n = self.len();
        // As `Base::packed_as_asked`: in this crate's tests, half the bases are packed.
        let pack = opt.packed || (cfg!(test) && n % 2 == 1);
        let f = folders.order.len();
        let done = Finisher::new(names, opt, self.generation, n, f)
            .keep_spares()
            .write_out(SegmentOut {
                pack,
                write: files.segments(),
                written: Vec::new(),
                failed: None,
            });
        let mut feed = Feed::new(f, opt, done);
        let mut rows = rows.merged()?;
        let mut row = rows.next()?;
        let mut duplicate: Option<usize> = None;
        let mut prev: Option<u64> = None;
        for (number, &k) in folders.order.iter().enumerate() {
            let k = k as usize;
            feed.folder(
                k as FolderId,
                folders.parent[k],
                folders.name[k],
                folders.subtree_end[number] - number as u32,
            )?;
            while let Some(r) = row.take_if(|r| r.key >> 32 == number as u64) {
                if prev == Some(r.key) {
                    duplicate =
                        Some(duplicate.map_or(r.entry as usize, |d| d.min(r.entry as usize)));
                }
                prev = Some(r.key);
                feed.row(
                    r.key as u32,
                    (r.dir != NONE).then_some(r.dir),
                    r.size,
                    r.modified,
                    &r.extra.kept(opt.attrs),
                );
                row = rows.next()?;
            }
        }
        if row.is_some() {
            return Err(BuildError::Damaged("a row of no folder".into()).into());
        }
        drop(rows);
        drop(folders);
        if let Some(i) = duplicate {
            return Err(BuildError::DuplicateName(i).into());
        }
        let (dir, done) = feed.finish()?;
        let mut out = done.written()?;
        if let Some(e) = out.failed.take() {
            return Err(e.into());
        }
        Ok(FirstParts {
            dir,
            next_generation: self.generation + out.written.len() as u64,
            segments: out.written,
            opt: *opt,
        })
    }
}

/// Step 2: the names file, written through `files`.
fn write_names(
    raw: &RawNames,
    dir: &Path,
    compress: bool,
    grant: usize,
    files: &FirstFiles,
) -> Result<(), SaveError> {
    let mut pages = compress.then(|| PageMaker::new(raw.len));
    let mut counts = ShortCounts::new();
    let mut exts = ExtCounter::default();
    raw.each_name(&mut |id, start, name, w| {
        if let Some(p) = &mut pages {
            p.name(id, start, name);
        }
        counts.add(id, name, w);
        exts.add(name, w);
        Ok(())
    })?;
    let counts = counts.finish();
    let ext = exts.finish();
    let made = match pages {
        Some(p) => {
            let mut data = Scratch::create(dir)?;
            let made = p.code(raw.names, raw, lanes(), grant.min(64 << 20), &mut |d| {
                data.append(d)
            })?;
            data.flush()?;
            Some((made, data))
        }
        None => None,
    };
    let plan = crate::store::parts::streamed_names_plan(
        raw,
        made.as_ref().map(|(m, d)| (m, d)),
        &counts,
        &ext,
        lanes(),
        grant,
    );
    files.names(plan)?;
    Ok(())
}

/// The merged names in scratch files: the raw names, each followed by `SEP`, and the entry
/// count of each as a little-endian u32.
struct RawNames {
    arena: Scratch,
    weights: Scratch,
    names: usize,
    len: usize,
    hist: [u64; 256],
}

/// Bytes read at a time from the scratch files.
const PIECE: usize = 4 << 20;

impl ArenaSource for RawNames {
    fn len(&self) -> usize {
        self.len
    }

    fn read<'a>(&'a self, a: usize, b: usize, buf: &'a mut Vec<u8>) -> io::Result<&'a [u8]> {
        buf.clear();
        buf.resize(b - a, 0);
        self.arena.read_at(buf, a as u64)?;
        Ok(buf)
    }
}

impl NameSource for RawNames {
    fn names(&self) -> usize {
        self.names
    }

    fn hist(&self) -> [u64; 256] {
        self.hist
    }

    fn weights(&self, f: &mut dyn FnMut(&[u32]) -> io::Result<()>) -> io::Result<()> {
        let mut bytes = vec![0u8; PIECE];
        let mut words = Vec::with_capacity(PIECE / 4);
        let total = self.names as u64 * 4;
        let mut at = 0u64;
        while at < total {
            let k = (total - at).min(PIECE as u64) as usize;
            self.weights.read_at(&mut bytes[..k], at)?;
            words.clear();
            let (w, _) = bytes[..k].as_chunks::<4>();
            words.extend(w.iter().map(|b| u32::from_le_bytes(*b)));
            f(&words)?;
            at += k as u64;
        }
        Ok(())
    }

    fn each_name(
        &self,
        f: &mut dyn FnMut(u32, usize, &[u8], u32) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut buf = Vec::new();
        let mut weights: Vec<u32> = Vec::new();
        let mut wat = 0usize;
        let mut wread = 0u64;
        let mut id = 0u32;
        let mut pos = 0usize;
        let mut weight = || -> io::Result<u32> {
            if wat == weights.len() {
                let total = self.names as u64 * 4;
                let k = (total - wread).min(PIECE as u64) as usize;
                let mut bytes = vec![0u8; k];
                self.weights.read_at(&mut bytes, wread)?;
                wread += k as u64;
                weights.clear();
                let (w, _) = bytes.as_chunks::<4>();
                weights.extend(w.iter().map(|b| u32::from_le_bytes(*b)));
                wat = 0;
            }
            wat += 1;
            Ok(weights[wat - 1])
        };
        while pos < self.len {
            let end = (pos + PIECE).min(self.len);
            self.read(pos, end, &mut buf)?;
            // Only whole names: up to the last terminator read.
            let whole = match buf.iter().rposition(|&b| b == SEP) {
                Some(t) => t + 1,
                None => {
                    // A name longer than a piece: read up to its end.
                    let t = (end..self.len)
                        .step_by(PIECE)
                        .find_map(|a| {
                            let mut more = Vec::new();
                            self.read(a, (a + PIECE).min(self.len), &mut more).ok()?;
                            more.iter().position(|&b| b == SEP).map(|k| a + k)
                        })
                        .ok_or_else(|| io::Error::other("raw names end inside a name"))?;
                    self.read(pos, t + 1, &mut buf)?;
                    buf.len()
                }
            };
            let mut a = 0;
            for t in buf[..whole]
                .iter()
                .enumerate()
                .filter(|(_, &b)| b == SEP)
                .map(|(k, _)| k)
            {
                let w = weight()?;
                f(id, pos + a, &buf[a..t], w)?;
                id += 1;
                a = t + 1;
            }
            pos += whole;
        }
        Ok(())
    }
}

/// Each chunk's map from ranks to dictionary IDs, in a scratch file: chunk `c`'s IDs from
/// `at[c]`, four bytes each.
struct DiskRemap {
    file: File,
    at: Vec<u64>,
    lens: Vec<usize>,
    /// Each chunk's IDs not yet written, and how many were written.
    held: Vec<Vec<u8>>,
    written: Vec<u64>,
    failed: Option<io::Error>,
    meter: Meter,
}

/// Bytes of IDs a chunk holds before they are written.
const REMAP_RUN: usize = 64 << 10;

impl DiskRemap {
    fn new(dir: &Path, chunks: &[super::Chunk]) -> io::Result<DiskRemap> {
        let mut at = Vec::with_capacity(chunks.len());
        let mut end = 0u64;
        for c in chunks {
            at.push(end);
            end += c.len as u64 * 4;
        }
        Ok(DiskRemap {
            file: spill::scratch_file(dir)?,
            at,
            lens: chunks.iter().map(|c| c.len).collect(),
            held: vec![Vec::new(); chunks.len()],
            written: vec![0; chunks.len()],
            failed: None,
            meter: Meter::new(dir),
        })
    }

    fn put(&mut self, c: usize) -> io::Result<()> {
        let at = self.at[c] + self.written[c];
        self.meter.add(self.held[c].len())?;
        spill::write_all_at(&self.file, &self.held[c], at)?;
        self.written[c] += self.held[c].len() as u64;
        self.held[c].clear();
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        for c in 0..self.held.len() {
            self.put(c)?;
            self.held[c] = Vec::new();
        }
        Ok(())
    }

    /// Chunk `c`'s IDs, in place of what `map` held.
    fn read(&self, c: usize, map: &mut Vec<u32>) -> io::Result<()> {
        let mut bytes = vec![0u8; self.lens[c] * 4];
        spill::read_exact_at(&self.file, &mut bytes, self.at[c])?;
        map.clear();
        let (w, _) = bytes.as_chunks::<4>();
        map.extend(w.iter().map(|b| u32::from_le_bytes(*b)));
        Ok(())
    }
}

impl Remap for DiskRemap {
    fn set(&mut self, chunk: usize, rank: usize, id: u32) {
        debug_assert_eq!(
            self.written[chunk] as usize + self.held[chunk].len(),
            rank * 4,
            "each chunk's names in rank order"
        );
        self.held[chunk].extend_from_slice(&id.to_le_bytes());
        if self.held[chunk].len() >= REMAP_RUN && self.failed.is_none() {
            if let Err(e) = self.put(chunk) {
                self.failed = Some(e);
            }
        }
    }
}

/// The folders numbered: by folder ID, its parent's ID (`NONE` for the root), its name and its
/// number; by number, its ID and its subtree's end.
struct Folders {
    parent: Vec<u32>,
    name: Vec<u32>,
    order: Vec<u32>,
    number_of: Vec<u32>,
    subtree_end: Vec<u32>,
}

/// One entry as the rows are sorted: its folder's number and its name ID (`key`), its index,
/// its folder ID when it is a folder (`NONE` otherwise), and its values.
#[derive(Clone, Copy)]
struct Row {
    key: u64,
    entry: u32,
    dir: u32,
    size: u64,
    modified: i64,
    extra: Attrs,
}

/// A row's place in the sort: its key and where it is in the buffer. The rows are sorted
/// through these rather than moved: a `Row` is 56 bytes, and moving rows was most of a sort of
/// them. Saving 10M entries under a 256 MiB grant (`perf crawl ... save`, 4 cores,
/// 2026-12-07), the sorts took 0.67 s instead of 1.06 s; writing the runs in this order reads
/// the rows out of order and took 0.50 s instead of 0.43 s. A place's 12 bytes come out of the
/// grant, so the buffer holds 18% fewer rows and peak memory is unchanged.
#[derive(Clone, Copy)]
#[repr(C, packed(4))]
struct Place {
    key: u64,
    at: u32,
}

/// `order` set to the places of `buf`'s rows in `(key, entry)` order. Rows enter the buffer in
/// entry order, so a row's index orders it as its entry does among rows of one key.
fn sort_places(buf: &[Row], order: &mut Vec<Place>) {
    order.clear();
    order.extend(buf.iter().enumerate().map(|(i, r)| Place {
        key: r.key,
        at: i as u32,
    }));
    order.sort_unstable_by_key(|p| (p.key, p.at));
}

/// `buf` put in the order `order` gives, in place: each cycle of the permutation is followed
/// once, holding one row aside. Leaves `order` with every `at` spent.
fn arrange(buf: &mut [Row], order: &mut [Place]) {
    const DONE: u32 = u32::MAX;
    for start in 0..buf.len() {
        if order[start].at == DONE {
            continue;
        }
        let held = buf[start];
        let mut to = start;
        loop {
            let from = order[to].at as usize;
            order[to].at = DONE;
            if from == start {
                buf[to] = held;
                break;
            }
            buf[to] = buf[from];
            to = from;
        }
    }
}

/// Bytes of a row in a run, before its attributes.
const ROW: usize = 8 + 4 + 4 + VALUES;

impl Row {
    fn put(&self, rec: &mut Vec<u8>, with_extra: bool) {
        rec.extend_from_slice(&self.key.to_le_bytes());
        rec.extend_from_slice(&self.entry.to_le_bytes());
        rec.extend_from_slice(&self.dir.to_le_bytes());
        put_values(rec, self.size, self.modified);
        if with_extra {
            put_attrs(rec, &self.extra);
        }
    }

    fn get(r: &mut Reader<'_>, with_extra: bool) -> Result<Row, BuildError> {
        let b = r.take(ROW)?;
        let (size, modified) = get_values(&b[16..]);
        let mut row = Row {
            key: u64::from_le_bytes(b[..8].try_into().expect("8 bytes")),
            entry: u32::from_le_bytes(b[8..12].try_into().expect("4 bytes")),
            dir: u32::from_le_bytes(b[12..16].try_into().expect("4 bytes")),
            size,
            modified,
            extra: Attrs::default(),
        };
        if with_extra {
            row.extra = get_attrs(r.more(ATTRS)?);
        }
        Ok(row)
    }
}

/// The rows, sorted: in memory when they fit in one run.
enum SortedRows {
    Ram(Vec<Row>),
    Disk {
        file: Spill,
        runs: Vec<Stream>,
        with_extra: bool,
    },
}

impl SortedRows {
    fn merged(&self) -> Result<MergedRows<'_>, BuildError> {
        Ok(match self {
            SortedRows::Ram(rows) => MergedRows::Ram(rows.iter()),
            SortedRows::Disk {
                file,
                runs,
                with_extra,
            } => {
                let mut readers: Vec<Reader<'_>> =
                    runs.iter().map(|s| Reader::new(file, s)).collect();
                let mut left: Vec<u64> = runs.iter().map(|s| s.bytes).collect();
                let len = (ROW + if *with_extra { ATTRS } else { 0 }) as u64;
                let mut heads = Vec::with_capacity(runs.len());
                let mut heap = BinaryHeap::with_capacity(runs.len());
                for (k, r) in readers.iter_mut().enumerate() {
                    // No run is empty.
                    left[k] -= len;
                    let row = Row::get(r, *with_extra)?;
                    heap.push(Reverse((row.key, row.entry, k)));
                    heads.push(row);
                }
                MergedRows::Disk {
                    readers,
                    left,
                    len,
                    with_extra: *with_extra,
                    heads,
                    heap,
                }
            }
        })
    }
}

/// The sorted runs merged: every row in order of folder number, name and entry.
enum MergedRows<'a> {
    Ram(std::slice::Iter<'a, Row>),
    Disk {
        readers: Vec<Reader<'a>>,
        left: Vec<u64>,
        len: u64,
        with_extra: bool,
        /// Each run's next row, and in the heap its key, its entry and the run.
        heads: Vec<Row>,
        heap: BinaryHeap<Reverse<(u64, u32, usize)>>,
    },
}

impl MergedRows<'_> {
    fn next(&mut self) -> Result<Option<Row>, BuildError> {
        match self {
            MergedRows::Ram(it) => Ok(it.next().copied()),
            MergedRows::Disk {
                readers,
                left,
                len,
                with_extra,
                heads,
                heap,
            } => {
                let Some(mut first) = heap.peek_mut() else {
                    return Ok(None);
                };
                let k = first.0 .2;
                let row = heads[k];
                if left[k] > 0 {
                    left[k] -= *len;
                    heads[k] = Row::get(&mut readers[k], *with_extra)?;
                    *first = Reverse((heads[k].key, heads[k].entry, k));
                } else {
                    PeekMut::pop(first);
                }
                Ok(Some(row))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::FirstIndex;

    /// Rows put in place through their sorted places come out in `(key, entry)` order, each
    /// row once, for keys that repeat and for any input order.
    #[test]
    fn rows_arranged_through_places_are_sorted() {
        use super::{arrange, sort_places, Place, Row};
        let mut s = 0x9E37_79B9_7F4A_7C15u64;
        for n in [0usize, 1, 2, 7, 1000, 5000] {
            let rows: Vec<Row> = (0..n)
                .map(|i| {
                    s ^= s << 13;
                    s ^= s >> 7;
                    s ^= s << 17;
                    Row {
                        key: s % (n as u64 / 3 + 1),
                        entry: i as u32,
                        dir: 0,
                        size: s,
                        modified: 0,
                        extra: Attrs::default(),
                    }
                })
                .collect();
            let mut want = rows.clone();
            want.sort_by_key(|r| (r.key, r.entry));
            let mut got = rows.clone();
            let mut order: Vec<Place> = Vec::new();
            sort_places(&got, &mut order);
            arrange(&mut got, &mut order);
            let ids = |v: &[Row]| {
                v.iter()
                    .map(|r| (r.key, r.entry, r.size))
                    .collect::<Vec<_>>()
            };
            assert_eq!(ids(&got), ids(&want), "{n} rows");
        }
    }
    use crate::attr::{AttrSet, Attrs};
    use crate::base::BuildOptions;
    use crate::store::{NamePlace, Store, StoreOptions};
    use crate::tree::FolderId;
    use proptest::prelude::{prop_assert_eq, TestCaseError};
    use std::path::Path;

    const NAMES: [&str; 8] = [
        "a",
        "A",
        "b.txt",
        "B.TXT",
        "main.rs",
        "\u{e7}a",
        "zz.tar.gz",
        "x",
    ];

    /// The files of a saved index, by name, without the lock.
    fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
        let mut v: Vec<(String, Vec<u8>)> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap())
            .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
            .filter(|(n, _)| n != "lock")
            .map(|(n, p)| (n, std::fs::read(p).unwrap()))
            .collect();
        v.sort();
        v
    }

    struct Case {
        chunk: usize,
        bytes: usize,
        spill: Option<usize>,
        attrs: u8,
        packed: bool,
        compress: bool,
        stage: bool,
        grant: usize,
        /// Every name its own, so that no save is refused.
        distinct: bool,
        /// Names from `HARD_NAMES` of the first index's tests.
        hard: bool,
    }

    fn first(c: &Case, ops: &[(u8, u8, u8, u8)]) -> FirstIndex {
        let mut f = FirstIndex::with_chunks(c.chunk, c.bytes);
        if let Some(over) = c.spill {
            f.spill_for_test(over, 64, 4, None);
        }
        let mut folders: Vec<FolderId> = vec![crate::base::ROOT];
        for (i, &(op, p, n, aux)) in ops.iter().enumerate() {
            let parent = folders[p as usize % folders.len()];
            let mut name = if c.hard {
                super::super::tests::name_for(n, true)
            } else {
                format!("{}{}", NAMES[n as usize % NAMES.len()], n % 5).into_bytes()
            };
            if c.distinct {
                name = [i.to_string().into_bytes(), name].concat();
            }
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
            if op % 3 == 0 {
                let r = f.add_folder_with(parent, &name, i as i64, &extra);
                folders.push(r.unwrap());
            } else {
                f.add_file_with(parent, &name, aux as u64 * 977, -(i as i64), &extra)
                    .unwrap();
            }
        }
        f
    }

    /// `save` writes the files `Store::create` writes of `snapshot`'s base, or refuses as
    /// `snapshot` refuses.
    fn same_files(c: &Case, ops: &[(u8, u8, u8, u8)]) -> Result<(), TestCaseError> {
        let opt = BuildOptions {
            attrs: AttrSet::from_bits(c.attrs & 31).unwrap(),
            segment_rows: 3,
            block_rows: 2,
            packed: c.packed,
            ..BuildOptions::default()
        };
        let store = StoreOptions {
            names: if c.compress {
                NamePlace::Compressed
            } else {
                NamePlace::Ram
            },
            ..StoreOptions::default()
        };
        let (mut a, mut b) = (first(c, ops), first(c, ops));
        if c.compress {
            a.compress_names_over(Some(0));
        }
        if c.stage {
            let _ = a.snapshot(&opt);
            let _ = b.snapshot(&opt);
        }
        let (da, db) = (testkit::TempDir::new(), testkit::TempDir::new());
        let want = a
            .snapshot(&opt)
            .map(|s| Store::create(&da, b"t", s.base.clone(), store).map(drop));
        let got = b.save(&db, b"t", &opt, store, c.grant);
        match (want, got) {
            (Ok(Ok(())), Ok(())) => {
                let (fa, fb) = (files(&da), files(&db));
                let names =
                    |f: &[(String, Vec<u8>)]| f.iter().map(|x| x.0.clone()).collect::<Vec<_>>();
                prop_assert_eq!(names(&fa), names(&fb));
                for ((n, x), (_, y)) in fa.iter().zip(&fb) {
                    prop_assert!(x == y, "{} differs", n);
                }
            }
            (Err(w), Err(super::SaveError::Build(g))) => {
                prop_assert_eq!(format!("{w:?}"), format!("{g:?}"));
            }
            (w, g) => {
                prop_assert!(false, "{:?} against {:?}", w.map(|_| ()), g);
            }
        }
        Ok(())
    }

    use proptest::prelude::prop_assert;

    proptest::proptest! {
        #![proptest_config(testkit::config(96))]
        #[test]
        fn a_saved_first_index_is_the_created_one(
            chunk in 1usize..12,
            bytes in 1usize..64,
            spill in proptest::option::of(proptest::prop_oneof![proptest::strategy::Just(0usize), 0usize..2000]),
            attrs in 0u8..32,
            packed in proptest::bool::ANY,
            compress in proptest::bool::ANY,
            stage in proptest::bool::ANY,
            grant in proptest::prop_oneof![1usize..400, proptest::strategy::Just(1usize << 24)],
            ops in proptest::collection::vec(
                (0u8..3, proptest::num::u8::ANY, proptest::num::u8::ANY, proptest::num::u8::ANY),
                0..120,
            ),
        ) {
            let c = Case { chunk, bytes, spill, attrs, packed, compress, stage, grant, distinct: false, hard: false };
            same_files(&c, &ops)?;
        }

        /// The same with names that tie on their first bytes, differ only in case, are not
        /// UTF-8 or are longer than any prefix.
        #[test]
        fn a_saved_first_index_of_hard_names_is_the_created_one(
            chunk in 1usize..12,
            bytes in 1usize..64,
            spill in proptest::option::of(proptest::prop_oneof![proptest::strategy::Just(0usize), 0usize..2000]),
            attrs in 0u8..32,
            packed in proptest::bool::ANY,
            compress in proptest::bool::ANY,
            grant in proptest::prop_oneof![1usize..400, proptest::strategy::Just(1usize << 24)],
            ops in proptest::collection::vec(
                (0u8..3, proptest::num::u8::ANY, proptest::num::u8::ANY, proptest::num::u8::ANY),
                0..120,
            ),
        ) {
            let c = Case { chunk, bytes, spill, attrs, packed, compress, stage: false, grant, distinct: false, hard: true };
            same_files(&c, &ops)?;
        }
    }

    /// Distinct names in a larger tree, so that the save is not refused: many segments, runs,
    /// signature bands and pages.
    #[test]
    fn a_larger_tree_saves_the_same_files() {
        let mut ops = Vec::new();
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        for _ in 0..testkit::scaled(3000) {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            ops.push((
                (x % 3) as u8,
                (x >> 8) as u8,
                (x >> 16) as u8,
                (x >> 24) as u8,
            ));
        }
        for (packed, compress) in [(false, true), (true, false)] {
            let c = Case {
                chunk: 500,
                bytes: 4000,
                spill: Some(1000),
                attrs: 15,
                packed: false,
                compress: true,
                stage: true,
                grant: 5000,
                distinct: true,
                hard: false,
            };
            let c = Case {
                packed,
                compress,
                ..c
            };
            same_files(&c, &ops).unwrap();
        }
    }
}
