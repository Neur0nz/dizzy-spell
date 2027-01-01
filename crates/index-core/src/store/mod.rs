//! Files on disk: a saved state of one source that start-up reads back instead of indexing again.
//!
//! The state on disk is the files a manifest names (the names file, one file per segment, and a
//! delta file for the snapshot over its base), plus the log files from the manifest's first log
//! on. Each log record is one published batch, appended before the snapshot is published.
//! Start-up reads the manifest's files, replays the log through a writer, and saves the result
//! as a new checkpoint. There is no separate recovery path: after a crash, whatever prefix of the
//! log reached the disk is replayed. After a clean end there is nothing to replay: the files are
//! taken as they are and nothing is written, as each checkpoint waits for the disk five times
//! before the index can be searched.
//!
//! Every write that a manifest will name is made durable, and its directory entry too, before
//! the manifest that names it replaces the old one; files are removed only after that. So the
//! manifest on disk always names files that are there and whole.
//!
//! Files are untrusted input. A file with a page that fails its checksum, or that does not
//! parse, or whose parts do not fit together (a length, a bound, a position out of range)
//! makes `open` return `Damaged`, never panic: reading runs under `catch_unwind` as a last
//! line. Opening checks only that much, so that it reads the derived parts instead of deriving
//! them again and stays well under a second at 20M entries; every other invariant, and that
//! each derived part is what its data derives, is checked by `audit`, which the engine runs in
//! the background after opening. A state that fails the audit is rebuilt. Before replaying a
//! log, which applies changes to the state read, opening runs the audit itself.

mod audit;
mod disk;
mod patient;
pub(crate) use disk::sync_folder;
mod file;
#[cfg(any(test, feature = "fuzzing"))]
pub(crate) mod fuzzing;
mod log;
pub(crate) mod parts;
#[cfg(test)]
mod tests;

pub use audit::{audit, AuditError};
/// The container, for the tiny profile's file.
pub(crate) mod container {
    pub(crate) use super::file::{head_len, header, nonce, page_sum, Kind, Reader};
    pub(crate) use crate::source::open_source;
}

use crate::base::{Base, BuildOptions, Segment};
use crate::budget::{Budget, Charge, Tag};
use crate::pager::Pager;
use crate::search::NameIndex;
use crate::snapshot::Snapshot;
use crate::source::Source;
use crate::tree::{pos, Piece};
use crate::writer::{Change, Writer, WriterOptions};
use disk::{Disk, Folder};
use file::{Kind, Reader};
use parts::Manifest;
use std::collections::{HashSet, VecDeque};
use std::fmt;
use std::fs::File;
use std::io;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

/// When the store writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct StoreOptions {
    /// Once the current log file holds this many bytes, a checkpoint is written and a new log
    /// file started.
    pub checkpoint_bytes: u64,
    /// The longest time a logged batch stays only in the operating system's cache.
    pub sync_interval: Duration,
    /// After a failed write, the least time before the store tries again.
    pub retry_interval: Duration,
    /// The index's memory budget in bytes, or none. With `RowPlace::Auto`, a saved index
    /// larger than this opens with its row side on disk.
    pub memory_limit: Option<u64>,
    /// Where the row side of a saved index lives when opened.
    pub rows: RowPlace,
    /// Open the index in the packed profile (`BuildOptions::packed`): it is not saved, so the
    /// opener chooses. An index created from a base keeps that base's choice.
    pub packed: bool,
    /// How the names of a saved index are held when opened, or of a new one when created.
    pub names: NamePlace,
    /// Under a memory limit, open a saved index in the packed profile when, as `rows` and
    /// `names` place it, it holds more than the limit leaves (`Snapshot::bytes_when_full`
    /// against the limit less `MIN_CACHE` for the page cache when its rows are on disk). The last rung of Auto's layout before the
    /// tiny profile; whether it was taken shows in `Base::is_packed`.
    pub pack_to_fit: bool,
    /// The folder is on a hard drive: opening reads one file at a time, each front to back in
    /// long reads (a seek costs about as much as reading 1.2 MB there), and builds the
    /// segments' name-to-entries lists again from their name IDs rather than read them (about
    /// 6 bytes an entry, a fifth of the index) when the row side stays in RAM.
    pub hard_drive: bool,
    /// The folder is on a network drive, whose server may stop answering: what is saved there is
    /// then given up in time, rather than holding up the index (`patient`).
    pub network: bool,
}

impl Default for StoreOptions {
    fn default() -> StoreOptions {
        StoreOptions {
            checkpoint_bytes: 64 << 20,
            sync_interval: Duration::from_secs(1),
            retry_interval: Duration::from_secs(10),
            packed: false,
            memory_limit: None,
            rows: RowPlace::Auto,
            names: NamePlace::Auto,
            pack_to_fit: false,
            hard_drive: false,
            network: false,
        }
    }
}

/// Where the row side of each segment (its name IDs and its name-to-entries lists, about 8
/// bytes per entry) is kept. The folder tables, flags, sizes and times stay in RAM either way,
/// so scopes, filters and sorts read no row pages to rule rows out (rows-on-disk.md, `navf`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum RowPlace {
    /// On disk when a memory limit is set and the saved index is larger than it.
    #[default]
    Auto,
    /// In RAM.
    Ram,
    /// On disk, read through the page cache.
    Disk,
}

/// How the dictionary's names are held (compressed when a memory limit asks for it): raw, in
/// one arena the byte scan reads at about 15 GB/s, or as compressed pages decoded as a search
/// reaches them (0.06 to 0.43 of the raw bytes; a letter typed still paints
/// within 30 ms at the 95th percentile at 20M-35M). An index whose names are compressed keeps them so through merges, and
/// saves the pages with them so that the next opening reads them instead of compressing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum NamePlace {
    /// Compressed when a memory limit is set and the index, its row side on disk when that
    /// is, would not fit in it otherwise.
    #[default]
    Auto,
    /// Raw.
    Ram,
    /// Compressed.
    Compressed,
}

impl NamePlace {
    /// Whether an index holding `resident` bytes in RAM with raw names compresses them under
    /// `limit`.
    pub fn compressed(self, limit: Option<u64>, resident: u64) -> bool {
        match self {
            NamePlace::Ram => false,
            NamePlace::Compressed => true,
            NamePlace::Auto => limit.is_some_and(|l| resident > l),
        }
    }

    /// For a first index (`FirstIndex::compress_names_over`): the bytes of names, with their
    /// helpers, past which they are compressed before the rest of the base is built. The
    /// names alone are a part of what stays in RAM, so past `limit` the save would compress
    /// them anyway; an index whose names are under it is left to the save to decide.
    pub fn first_build_over(self, limit: Option<u64>) -> Option<u64> {
        match self {
            NamePlace::Ram => None,
            NamePlace::Compressed => Some(0),
            NamePlace::Auto => limit,
        }
    }
}

impl RowPlace {
    /// For a first index (`FirstIndex::page_rows_over`): the bytes of names, as held, past
    /// which the build puts the rows on disk as it goes. An index whose names alone pass
    /// `limit` has its rows paged (`Auto`); one under it is left to the save to decide.
    pub fn first_build_over(self, limit: Option<u64>) -> Option<u64> {
        match self {
            RowPlace::Ram => None,
            RowPlace::Disk => Some(0),
            RowPlace::Auto => limit,
        }
    }

    /// Whether an index whose files hold `bytes` keeps its rows on disk under `limit`.
    fn paged(self, limit: Option<u64>, bytes: u64) -> bool {
        match self {
            RowPlace::Ram => false,
            RowPlace::Disk => true,
            RowPlace::Auto => limit.is_some_and(|l| bytes > l),
        }
    }
}

/// Where a first build written as it goes puts its files (`Store::create_first`).
pub(crate) struct FirstFiles {
    dir: PathBuf,
}

impl FirstFiles {
    /// Write the names file.
    pub(crate) fn names(&self, plan: file::Plan<'_>) -> io::Result<()> {
        put_plan(&mut Folder::new(self.dir.clone()), &names_file(0), plan)
    }

    /// Writes each segment's file, for `Finisher::write_out`.
    pub(crate) fn segments(&self) -> crate::base::WriteSegment {
        let mut disk = Folder::new(self.dir.clone());
        Box::new(move |seg| {
            put_plan(
                &mut disk,
                &segment_file(seg.generation),
                parts::segment_plan(seg),
            )
        })
    }
}

/// What a first build written as it goes hands back for the rest of the files: its
/// directory, the generation, folders and rows of each segment written, in order, the
/// generation after the last, and its options.
pub(crate) struct FirstParts {
    pub(crate) dir: crate::tree::Directory,
    pub(crate) segments: Vec<(u64, u32, u32)>,
    pub(crate) next_generation: u64,
    pub(crate) opt: BuildOptions,
}

/// Why nothing saved was opened. All but `Locked` mean: build the index afresh and `create`.
#[derive(Debug)]
#[non_exhaustive]
pub enum OpenError {
    /// The folder holds no saved index.
    Missing,
    /// Another process owns the folder.
    Locked,
    /// The saved index is of another format or another source.
    Incompatible(String),
    /// A saved file is damaged or does not describe a valid index.
    Damaged(String),
    Io(io::Error),
}

impl fmt::Display for OpenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OpenError::Missing => write!(f, "no saved index"),
            OpenError::Locked => write!(f, "another process owns the saved index"),
            OpenError::Incompatible(w) => write!(f, "the saved index does not apply: {w}"),
            OpenError::Damaged(w) => write!(f, "the saved index is damaged: {w}"),
            OpenError::Io(e) => write!(f, "the saved index could not be read: {e}"),
        }
    }
}

impl std::error::Error for OpenError {}

impl From<io::Error> for OpenError {
    fn from(e: io::Error) -> OpenError {
        OpenError::Io(e)
    }
}

const MANIFEST: &str = "manifest";
const LOCK: &str = "lock";

fn names_file(g: u64) -> String {
    format!("names-{g:016x}.dz")
}
fn segment_file(g: u64) -> String {
    format!("seg-{g:016x}.dz")
}
fn tree_file(t: u64) -> String {
    format!("tree-{t:016x}.dz")
}
fn delta_file(v: u64) -> String {
    format!("delta-{v:016x}.dz")
}
fn log_file(n: u64) -> String {
    format!("log-{n:016x}.dz")
}

/// The number in one of the store's file names, by its prefix.
fn numbered(name: &str, prefix: &str) -> Option<u64> {
    let hex = name.strip_prefix(prefix)?.strip_suffix(".dz")?;
    (hex.len() == 16)
        .then(|| u64::from_str_radix(hex, 16).ok())
        .flatten()
}

/// Whether a file name is one the store writes, and so one it may remove.
fn ours(name: &str) -> bool {
    name == MANIFEST
        || (name.ends_with(".tmp") && !name.starts_with(crate::spill::SCRATCH_NAME))
        || ["names-", "seg-", "tree-", "delta-", "log-"]
            .iter()
            .any(|p| numbered(name, p).is_some())
}

/// Write a whole file under its final name in one step: a temporary file, synced, then renamed.
/// Its directory entry is durable after the next `sync_dir`.
fn put(disk: &mut dyn Disk, name: &str, data: &[u8]) -> io::Result<()> {
    let tmp = format!("{name}.tmp");
    let r = disk
        .write_synced(&tmp, data)
        .and_then(|()| disk.rename(&tmp, name));
    not_left(disk, &tmp, r)
}

/// `r`, the file `tmp` removed when it failed: on a full drive, what a failed write leaves is
/// the room the next one needs.
fn not_left(disk: &mut dyn Disk, tmp: &str, r: io::Result<()>) -> io::Result<()> {
    if r.is_err() {
        let _ = disk.remove(tmp);
    }
    r
}

/// `put` of the file `plan` makes, written as it is made.
fn put_plan(disk: &mut dyn Disk, name: &str, plan: file::Plan<'_>) -> io::Result<()> {
    let tmp = format!("{name}.tmp");
    let mut plan = Some(plan);
    let r = disk
        .write_with(&tmp, &mut |out| match plan.take() {
            Some(p) => p.write(out),
            None => Err(io::Error::other("a plan is written once")),
        })
        .and_then(|()| disk.rename(&tmp, name));
    not_left(disk, &tmp, r)
}

/// Write the file of `seg` unless it is among those `saved`, and count it as one of them. Its
/// name is durable once a checkpoint syncs the folder, before the manifest that names it.
fn put_segment(disk: &mut dyn Disk, saved: &mut HashSet<u64>, seg: &Segment) -> io::Result<()> {
    if !saved.contains(&seg.generation) {
        let name = segment_file(seg.generation);
        put_plan(disk, &name, parts::segment_plan(seg))?;
        saved.insert(seg.generation);
    }
    Ok(())
}

/// Whether `saved` is `base`. A base let go of is no other: its place in memory is not given
/// out again while `saved` refers to it.
fn is(saved: &Option<Weak<Base>>, base: &Arc<Base>) -> bool {
    saved
        .as_ref()
        .is_some_and(|w| std::ptr::eq(w.as_ptr(), Arc::as_ptr(base)))
}

/// Remove what a first save that failed wrote: gigabytes no manifest names, on a drive that is
/// likely full, which nothing would remove before the next save. For a folder whose old
/// manifest is durably gone. One there now is the new save's, whole but for a last step that
/// failed (making its name durable, say): its files stay, as it opens.
fn remove_unsaved(disk: &mut dyn Disk) {
    if disk
        .list()
        .is_ok_and(|names| names.iter().all(|n| n != MANIFEST))
    {
        remove_all(disk);
    }
}

/// Remove the store's files.
fn remove_all(disk: &mut dyn Disk) {
    for name in disk.list().unwrap_or_default() {
        if ours(&name) {
            let _ = disk.remove(&name);
        }
    }
}

fn not_found(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound
}

/// Read the state a manifest names, checked as far as opening checks (the module's doc): each
/// file's pages as they are read, and the shape of what they hold. With `paging`, the
/// segments' row side is left on disk, read through its pager, when `opt.rows` says so for the
/// files' size under the limit, and the names are compressed when `opt.names` says so for what
/// stays in RAM. Returns, with the state, whether the names were compressed now (the file did
/// not hold their pages).
fn load(
    disk: &mut dyn Disk,
    m: &Manifest,
    paging: Option<(&StoreOptions, &Pager)>,
) -> Result<(Snapshot, bool), OpenError> {
    let missing = |name: &str, e: io::Error| {
        if not_found(&e) {
            OpenError::Damaged(format!("{name} is missing"))
        } else {
            OpenError::Io(e)
        }
    };
    let delta_name = delta_file(m.version);
    let delta = disk
        .read(&delta_name)
        .map_err(|e| missing(&delta_name, e))?;
    let mut source = |name: String| -> Result<Box<dyn Source>, OpenError> {
        disk.source(&name).map_err(|e| missing(&name, e))
    };
    let names_src = source(names_file(m.names))?;
    let tree_src = source(tree_file(m.tree))?;
    let mut bytes = delta.len() as u64 + names_src.len() + tree_src.len();
    let mut seg_srcs = Vec::with_capacity(m.segments.len());
    for &g in &m.segments {
        let src = source(segment_file(g))?;
        bytes += src.len();
        seg_srcs.push((g, src));
    }
    let pager = paging.and_then(|(o, pager)| o.rows.paged(o.memory_limit, bytes).then_some(pager));
    let hard_drive = paging.is_some_and(|(o, _)| o.hard_drive);
    // Each segment's header now, for the size of the row sides when they are paged; the
    // segments are read below. From a hard drive with the rows in RAM, each header is read
    // with its segment instead, saving a seek a file.
    let mut row_bytes = 0u64;
    let mut seg_readers = Vec::with_capacity(seg_srcs.len());
    for (g, src) in seg_srcs {
        if hard_drive && pager.is_none() {
            seg_readers.push((g, Err(src)));
            continue;
        }
        let r = guarded(|| Reader::open(src, Kind::Segment))?;
        row_bytes += parts::row_side_bytes(&r);
        seg_readers.push((g, Ok(r)));
    }
    let read_segment = |(g, r)| {
        let mut r = match r {
            Ok(r) => r,
            Err(src) => guarded(|| Reader::open(src, Kind::Segment))?,
        };
        if hard_drive {
            r.sequential();
        }
        decode_segment(r, g, &m.opt, pager, hard_drive)
    };
    let compressed = paging.is_some_and(|(o, _)| {
        let rows_away = if pager.is_some() { row_bytes } else { 0 };
        o.names
            .compressed(o.memory_limit, bytes.saturating_sub(rows_away))
    });
    // Auto's last rung before the tiny profile (`StoreOptions::pack_to_fit`): what the index
    // holds once read, its cache of decoded names counted full, weighed against the limit.
    let fit = paging
        .filter(|(o, _)| o.pack_to_fit && !m.opt.packed)
        .and_then(|(o, _)| o.memory_limit);
    // The directory is read packed whenever it may end up so, and unpacked below in the rare
    // case it then fits plain: reading it plain and packing it after held a plain copy (107 MB
    // at 20M entries) only to free it, and the allocator kept what it freed.
    let pack_tree = m.opt.packed || fit.is_some();
    let read_names = || {
        guarded(|| {
            let mut r = Reader::open(names_src, Kind::Names)?;
            if hard_drive {
                r.sequential();
            }
            let fresh = compressed && !parts::has_pages(&r);
            Ok((parts::read_names(r, compressed)?, fresh))
        })
    };
    let read_tree = || {
        guarded(|| {
            let mut r = Reader::open(tree_src, Kind::Tree)?;
            if hard_drive {
                r.sequential();
            }
            parts::read_tree(r, m.folder_ids, m.opt.dir_chunk, pack_tree)
        })
    };
    let ((names, fresh), dir, segments) =
        read_files(hard_drive, read_names, read_tree, seg_readers, read_segment)?;
    let names = Arc::new(names);
    // The directory costs 16 bytes per ID whether or not the ID is in use, so its length is
    // bounded by what the files hold: a small hostile file cannot make reading allocate
    // gigabytes. IDs are not reused, so a real directory can be longer than its folders,
    // but not by this much.
    let id_limit = (bytes / 2).max(1 << 20);
    if m.folder_ids as u64 > id_limit {
        return Err(OpenError::Damaged(
            "the directory is longer than the files can describe".into(),
        ));
    }
    let paged = pager.is_some();
    guarded(|| {
        let base = Base::from_saved(names, segments, dir, m.next_generation, m.opt)?;
        let mut s = parts::read_delta(&delta, Arc::new(base), id_limit)?;
        if let Some(limit) = fit {
            s = pack_to_fit(s, &delta, limit, paged, id_limit)?;
        }
        if s.version != m.version {
            return Err("the delta file is of another version".into());
        }
        Ok((s, fresh))
    })
}

/// Read an index's files, each section by section straight into its final buffers: the names,
/// the tree and the `segments`, by `names`, `tree` and `segment`. From a hard drive one file at
/// a time, so that the disk reads one stream: in parallel, its head would move between the
/// files at every read. Else each file by a thread of its own with a handle of its own, at most
/// `MAX_LANES` segments at once.
fn read_files<N: Send, T: Send, S: Send>(
    hard_drive: bool,
    names: impl FnOnce() -> Result<N, OpenError> + Send,
    tree: impl FnOnce() -> Result<T, OpenError> + Send,
    segments: Vec<S>,
    segment: impl Fn(S) -> Result<Segment, OpenError> + Sync,
) -> Result<(N, T, Vec<Arc<Segment>>), OpenError> {
    let mut read = Vec::with_capacity(segments.len());
    if hard_drive {
        let (names, tree) = (names()?, tree()?);
        for s in segments {
            read.push(Arc::new(segment(s)?));
        }
        return Ok((names, tree, read));
    }
    let lanes = (crate::search::split_lanes() - 1).clamp(1, MAX_LANES);
    std::thread::scope(|sc| {
        let names = Lane::start(sc, names);
        let tree = Lane::start(sc, tree);
        let mut pending = VecDeque::new();
        for s in segments {
            if pending.len() >= lanes {
                let lane: Lane<'_, _> = pending.pop_front().expect("a segment is pending");
                read.push(Arc::new(lane.join()?));
            }
            pending.push_back(Lane::start(sc, || segment(s)));
        }
        for lane in pending {
            read.push(Arc::new(lane.join()?));
        }
        Ok((names.join()?, tree.join()?, read))
    })
}

/// `s`, just read with its changes from `delta`, with its directory packed when it does not
/// fit under `limit` plain, and plain when it does.
fn pack_to_fit(
    s: Snapshot,
    delta: &[u8],
    limit: u64,
    paged: bool,
    id_limit: u64,
) -> Result<Snapshot, String> {
    // Weighed as if the directory had been read plain, as the base is outside the packed
    // profile.
    let d = &s.base.tree.dir;
    let plain = s.bytes_when_full() + (d.plain_bytes() - d.bytes()) as u64;
    let pack = !crate::budget::fits(plain, paged, limit);
    if !pack && !d.is_packed() {
        return Ok(s);
    }
    // Held here alone: packed in place, its segments one by one (or its directory unpacked),
    // and the changes since read again over it.
    let base = s.base.clone();
    drop(s);
    let base = match Arc::try_unwrap(base) {
        Ok(b) if pack => Arc::new(b.into_packed()),
        Ok(mut b) => {
            b.tree.dir.unpack();
            Arc::new(b)
        }
        Err(b) => b,
    };
    parts::read_delta(delta, base, id_limit)
}

/// `base`, its names compressed when `opt.names` says so for a new index: for the bytes it
/// will hold in RAM once opened (its row side on disk when `opt.rows` would page it).
fn with_names_for(base: Arc<Base>, opt: &StoreOptions) -> Arc<Base> {
    if base.names.dictionary().is_compressed() {
        return base;
    }
    let b = base.bytes();
    let total = b.total() as u64;
    let rows = (b.name_ids + b.postings) as u64;
    let resident = if opt.rows.paged(opt.memory_limit, total) {
        total - rows
    } else {
        total
    };
    if !opt.names.compressed(opt.memory_limit, resident) {
        return base;
    }
    // Held by the caller alone: the raw names go as soon as their pages are made, so that
    // what follows (writing the files) holds the pages only.
    let mut base = base;
    if let Some(ix) = Arc::get_mut(&mut base).and_then(|b| Arc::get_mut(&mut b.names)) {
        ix.compress_names(true);
        return base;
    }
    Arc::new(base.with_names(Arc::new(base.names.compressed_copy())))
}

/// The most segment files opening reads at once.
const MAX_LANES: usize = 4;

/// Read a segment file, which must hold generation `g`.
fn decode_segment(
    r: Reader,
    g: u64,
    opt: &BuildOptions,
    pager: Option<&Pager>,
    rebuild_lists: bool,
) -> Result<Segment, OpenError> {
    let seg = guarded(|| parts::read_segment(r, opt, pager, rebuild_lists))?;
    if seg.generation != g {
        return Err(OpenError::Damaged(format!(
            "{} holds another generation",
            segment_file(g)
        )));
    }
    Ok(seg)
}

/// A job on a scoped thread of its own, or its result when the OS refused the thread (a thread,
/// process or memory limit) and it ran on the calling thread instead.
enum Lane<'scope, T> {
    Thread(std::thread::ScopedJoinHandle<'scope, T>),
    Done(T),
}

impl<'scope, T: Send + 'scope> Lane<'scope, T> {
    fn start<'env, F: FnOnce() -> T + Send + 'scope>(
        sc: &'scope std::thread::Scope<'scope, 'env>,
        job: F,
    ) -> Lane<'scope, T> {
        // The job stays in its slot when its thread does not start: `spawn_scoped` then drops
        // the closure it was given, which holds only the slot's other handle.
        let slot = Arc::new(Mutex::new(Some(job)));
        let theirs = slot.clone();
        let take = |slot: &Mutex<Option<F>>| {
            let job = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
            job.expect("the job runs once")
        };
        #[cfg(test)]
        let watch = crate::par::panic_watch::current();
        let thread = std::thread::Builder::new().spawn_scoped(sc, move || {
            #[cfg(test)]
            crate::par::panic_watch::set(watch);
            take(&theirs)()
        });
        match thread {
            Ok(t) => Lane::Thread(t),
            Err(_) => Lane::Done(take(&slot)()),
        }
    }

    fn join(self) -> T {
        match self {
            Lane::Thread(t) => t.join().unwrap_or_else(|p| std::panic::resume_unwind(p)),
            Lane::Done(v) => v,
        }
    }
}

/// Decode untrusted bytes: a refusal or a panic is damage, never a crash.
fn guarded<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, OpenError> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(why)) => Err(OpenError::Damaged(why)),
        Err(_) => Err(OpenError::Damaged("reading the files panicked".into())),
    }
}

/// `seg` with its row side (name IDs, list rows) moved to a scratch file in `dir`, read
/// through `pager`: the same segment, as a first build hands it on when its rows will be
/// paged, so that the build does not hold them. The file has no name from the start (removed
/// at once on Unix, deleted on close on Windows, as a spill file), so a crash leaves nothing
/// behind, and it is gone once the segment is dropped. Fails when it cannot be written or
/// read back.
pub(crate) fn segment_to_scratch(
    dir: &Path,
    pager: &Pager,
    opt: &BuildOptions,
    seg: &Segment,
) -> io::Result<Segment> {
    let mut f = crate::spill::scratch_file(dir)?;
    parts::segment_plan(seg).write(&mut f)?;
    let src = crate::source::scratch_source(f)?;
    let read = guarded(|| {
        let r = Reader::open(src, Kind::Segment)?;
        parts::read_segment(r, opt, Some(pager), false)
    })
    .map_err(|e| io::Error::other(e.to_string()))?;
    if read.name_ids.disk().is_none() {
        return Err(io::Error::other("the rows were not left on disk"));
    }
    Ok(read)
}

/// The log files on disk from `first` on, by number.
fn logs_from(disk: &mut dyn Disk, first: u64) -> io::Result<Vec<u64>> {
    let mut v: Vec<u64> = disk
        .list()?
        .iter()
        .filter_map(|n| numbered(n, "log-"))
        .filter(|&n| n >= first)
        .collect();
    v.sort_unstable();
    Ok(v)
}

/// Replay the log from `first` on over `s`: every batch whose version follows the last one,
/// file by file, each file up to its first bad record. Stops for good at a version that does not
/// follow or a change that does not apply as it did. Returns the last snapshot, and whether the
/// log is as a checkpoint leaves it: the one file `first`, whole and with nothing in it.
///
/// The changes are applied to the state as read, so if there is any batch to replay, the state
/// is audited first (`audit`): a state that fails is `Damaged`.
fn replay(
    disk: &mut dyn Disk,
    first: u64,
    s: Snapshot,
) -> Result<(Arc<Snapshot>, bool), OpenError> {
    // The log records the optional attributes the index keeps, which are fixed for its life.
    let attrs = s.base.opt.attrs;
    let mut logs = Vec::new();
    let on_disk = logs_from(disk, first)?;
    let mut empty = on_disk == [first];
    for n in on_disk {
        let bytes = match disk.read(&log_file(n)) {
            Ok(b) => b,
            Err(e) if not_found(&e) => continue,
            Err(e) => return Err(e.into()),
        };
        empty &= bytes == log::header(first);
        // A log file whose header did not reach the disk holds nothing.
        if let Some(log) = log::read(&bytes, attrs) {
            logs.push((n, log));
        }
    }
    if logs.iter().any(|(_, log)| !log.batches.is_empty()) {
        match catch_unwind(AssertUnwindSafe(|| audit(&s, &mut || true))) {
            Ok(Ok(())) => {}
            Ok(Err(AuditError::Damaged(why))) => return Err(OpenError::Damaged(why)),
            Ok(Err(AuditError::Stopped)) => unreachable!("the audit is never stopped here"),
            Err(_) => return Err(OpenError::Damaged("auditing the files panicked".into())),
        }
    }
    let mut w = Writer::new(&s, WriterOptions::default());
    'files: for (n, log) in logs {
        if log.number != n {
            break;
        }
        for (version, changes) in log.batches {
            let at = w.last().version;
            if version != at + 1 {
                break 'files;
            }
            let applied = catch_unwind(AssertUnwindSafe(|| {
                if changes.is_empty() {
                    w.replay_part();
                }
                for c in &changes {
                    w.replay(c)?;
                }
                match w.publish() {
                    Some(s) if s.version == version => Ok(()),
                    _ => Err("the batch did not publish its version".to_string()),
                }
            }));
            if !matches!(applied, Ok(Ok(()))) {
                w = w.restart();
                break 'files;
            }
        }
    }
    Ok((w.last().clone(), empty))
}

/// Report kept by the store and read through the writer thread's feed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Saving {
    /// The last version written to disk, in the log or a checkpoint. Not necessarily synced.
    pub version: u64,
    /// The version of the last checkpoint.
    pub checkpoint: u64,
    /// The last write that failed, while writing is failing; `None` once a write succeeds.
    pub error: Option<String>,
}

/// The saved index of one source: owns its folder while it exists.
pub struct Store {
    disk: Box<dyn Disk>,
    /// The page cache of the row side when it is on disk, and the budget it shares.
    pager: Pager,
    /// The last checkpointed state's resident bytes, under the budget's `Resident` tag.
    resident: Option<Charge>,
    /// Held for the store's lifetime.
    _lock: Option<FolderLock>,
    manifest: Manifest,
    /// The name index and segments the manifest's files hold.
    saved_names: Option<Arc<NameIndex>>,
    /// The segments whose files are on disk: those, and those written since to read their rows
    /// from there (`rehome`).
    saved_segments: HashSet<u64>,
    /// The base of the state saved last, in a checkpoint or the log. Not held: a merge lets go
    /// of each base it replaces as it goes, and the store must not be what keeps one.
    saved_base: Option<Weak<Base>>,
    /// The base the manifest's tree file was written for.
    saved_tree: Option<Weak<Base>>,
    /// The log file being appended to; `None` while writing is failing, until a checkpoint
    /// succeeds.
    log: Option<u64>,
    log_bytes: u64,
    /// Whether the log holds bytes not yet synced, and when it was last synced.
    unsynced: bool,
    synced: Instant,
    failed_at: Option<Instant>,
    /// When a segment could last not be written for its rows to be read from there (`rehome`).
    rehome_failed_at: Option<Instant>,
    saving: Saving,
    /// The full listing the last checkpoint saved (`Snapshot::full_listing`): one set since,
    /// which the log does not carry, makes `finish` write a checkpoint.
    saved_listing: Option<crate::FullListing>,
    opt: StoreOptions,
}

/// Own the save folder `dir` as `Store::open` does, without opening what is saved there: for a
/// client that reads another file of the folder (the tiny profile's). Held until dropped;
/// `OpenError::Locked` when another process owns it.
pub fn lock_folder(dir: &Path) -> Result<FolderLock, OpenError> {
    lock(dir)
}

/// The lock on a save folder, let go when dropped. It unlocks before closing the file: on
/// Windows closing alone lets go of the lock only when the system gets to it (`UnlockFileEx`'s
/// docs), and under load an engine started right after another one closed found the folder
/// still owned ("another process owns the saved index").
#[derive(Debug)]
pub struct FolderLock {
    file: Option<File>,
    /// On a network drive, whose server may not answer.
    network: bool,
}

impl FolderLock {
    fn of(mut self, opt: &StoreOptions) -> FolderLock {
        self.network = opt.network;
        self
    }
}

impl Drop for FolderLock {
    fn drop(&mut self) {
        let Some(file) = self.file.take() else {
            return;
        };
        let (gone, let_go) = std::sync::mpsc::channel::<()>();
        let unlock = move || {
            let _ = file.unlock();
            drop((file, gone));
        };
        if !self.network {
            return unlock();
        }
        // A server that does not answer forgets the lock with the connection.
        let thread = std::thread::Builder::new().name("dizzy-unlock".into());
        if thread.spawn(unlock).is_ok() {
            let _ = let_go.recv_timeout(patient::PATIENCE);
        }
    }
}

/// The save folder as `opt` has it used.
fn disk_of(dir: &Path, opt: &StoreOptions) -> std::io::Result<Box<dyn Disk>> {
    Ok(match opt.network {
        true => Box::new(patient::Patient::new(dir.to_path_buf())?),
        false => Box::new(Folder::new(dir.to_path_buf())),
    })
}

fn lock(dir: &Path) -> Result<FolderLock, OpenError> {
    std::fs::create_dir_all(dir)?;
    let f = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join(LOCK))?;
    match f.try_lock() {
        Ok(()) => Ok(FolderLock {
            file: Some(f),
            network: false,
        }),
        Err(std::fs::TryLockError::WouldBlock) => Err(OpenError::Locked),
        Err(std::fs::TryLockError::Error(e)) => Err(e.into()),
    }
}

fn read_manifest(disk: &mut dyn Disk, identity: &[u8]) -> Result<Manifest, OpenError> {
    let m = read_any_manifest(disk)?;
    if m.identity != identity {
        return Err(OpenError::Incompatible(
            "the index was saved for another source".into(),
        ));
    }
    Ok(m)
}

/// The manifest, whatever source it names.
fn read_any_manifest(disk: &mut dyn Disk) -> Result<Manifest, OpenError> {
    let bytes = match disk.read(MANIFEST) {
        Ok(b) => b,
        Err(e) if not_found(&e) => return Err(OpenError::Missing),
        Err(e) => return Err(e.into()),
    };
    if let Some(why) = file::other_format(&bytes) {
        return Err(OpenError::Incompatible(why));
    }
    parts::read_manifest(&bytes).map_err(OpenError::Damaged)
}

impl Store {
    /// Open the saved index in `dir` for the source named by `identity`: read it, replay its
    /// log, and save the result as a checkpoint if there was anything to replay. The snapshot is
    /// the state the last run left on disk; ingest then brings it up to date. Holds the folder
    /// until the store is dropped.
    pub fn open(
        dir: &Path,
        identity: &[u8],
        opt: StoreOptions,
    ) -> Result<(Store, Arc<Snapshot>), OpenError> {
        let lock = lock(dir)?.of(&opt);
        let mut st = Store::open_on(disk_of(dir, &opt)?, identity, opt)?;
        st.0._lock = Some(lock);
        Ok(st)
    }

    /// Save a fresh base in `dir` for the source named by `identity`, replacing whatever the
    /// store had saved there. Holds the folder until the store is dropped.
    pub fn create(
        dir: &Path,
        identity: &[u8],
        base: Arc<Base>,
        opt: StoreOptions,
    ) -> Result<(Store, Arc<Snapshot>), OpenError> {
        let lock = lock(dir)?.of(&opt);
        let mut st = Store::create_on(disk_of(dir, &opt)?, identity, base, opt)?;
        st.0._lock = Some(lock);
        Ok(st)
    }

    /// Save a first index whose files are written as it is built, never held whole in
    /// memory (`FirstIndex::save`): the same files `create` writes of the base it would have
    /// built. Takes the folder, clears what was saved there, then `build` writes the names
    /// and the segments through `FirstFiles` and hands back the rest; the tree, the delta and
    /// the manifest follow. A failure leaves nothing to open, and none of the files written.
    pub(crate) fn create_first<E: From<io::Error> + From<OpenError>>(
        dir: &Path,
        identity: &[u8],
        opt: StoreOptions,
        build: impl FnOnce(&FirstFiles) -> Result<FirstParts, E>,
    ) -> Result<(), E> {
        let _lock = lock(dir)?;
        let mut st = Store::empty(Box::new(Folder::new(dir.to_path_buf())), identity, opt);
        st.disk.remove(MANIFEST)?;
        st.disk.sync_dir()?;
        remove_all(st.disk.as_mut());
        let saved = st.write_first(dir, build);
        if saved.is_err() {
            remove_unsaved(st.disk.as_mut());
        }
        saved
    }

    /// The files of `create_first`, in a folder cleared for them.
    fn write_first<E: From<io::Error> + From<OpenError>>(
        &mut self,
        dir: &Path,
        build: impl FnOnce(&FirstFiles) -> Result<FirstParts, E>,
    ) -> Result<(), E> {
        let st = self;
        let parts = build(&FirstFiles {
            dir: dir.to_path_buf(),
        })?;
        let disk = st.disk.as_mut();
        let mut m = st.manifest.clone();
        m.names = 0;
        m.tree = 0;
        put_plan(disk, &tree_file(0), parts::tree_plan_of(&parts.dir))?;
        m.segments = parts.segments.iter().map(|s| s.0).collect();
        let pieces: Vec<Piece> = parts
            .segments
            .iter()
            .enumerate()
            .map(|(k, &(_, len, rows))| Piece {
                pos: pos(k as u32, 0),
                len,
                rows,
            })
            .collect();
        m.version = 0;
        put(
            disk,
            &delta_file(0),
            &parts::fresh_delta(0, parts.dir.ids(), &pieces, &parts.opt),
        )?;
        let n = logs_from(disk, 0)?
            .last()
            .map_or(m.log_first, |&l| l.max(m.log_first))
            + 1;
        disk.write_synced(&log_file(n), &log::header(n))?;
        m.log_first = n;
        m.folder_ids = parts.dir.ids();
        m.next_generation = parts.next_generation;
        m.opt = parts.opt;
        disk.sync_dir()?;
        put(disk, MANIFEST, &parts::write_manifest(&m))?;
        disk.sync_dir()?;
        Ok(())
    }

    /// The identity the saved index in `dir` was saved for, reading only its manifest and
    /// taking no lock: for a caller that knows several identities it might be under.
    pub fn saved_identity(dir: &Path) -> Result<Vec<u8>, OpenError> {
        let mut disk = Folder::new(dir.to_path_buf());
        Ok(read_any_manifest(&mut disk)?.identity)
    }

    /// Read the saved index in `dir` without owning it, for a second process such as the
    /// command-line tool while the app runs: the last checkpoint and whatever of the log is on
    /// disk. Writes nothing. Tries again if the owner replaces files while they are read.
    pub fn open_read(dir: &Path, identity: &[u8]) -> Result<Arc<Snapshot>, OpenError> {
        let mut disk = Folder::new(dir.to_path_buf());
        let mut last = OpenError::Missing;
        for _ in 0..5 {
            let m = read_manifest(&mut disk, identity)?;
            match load(&mut disk, &m, None) {
                Ok((s, _)) => return Ok(replay(&mut disk, m.log_first, s)?.0),
                // A file named by a manifest the owner has since replaced.
                Err(e @ OpenError::Damaged(_)) => last = e,
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }

    /// Remove the saved index in `dir`, if any: for a caller that owns the folder and keeps the
    /// index there another way from now on. The manifest goes first, so that nothing half
    /// removed opens.
    pub fn clear(dir: &Path) {
        let mut disk = Folder::new(dir.to_path_buf());
        let _ = disk.remove(MANIFEST);
        remove_all(&mut disk);
    }

    fn empty(disk: Box<dyn Disk>, identity: &[u8], opt: StoreOptions) -> Store {
        Store {
            disk,
            pager: Pager::new(Budget::new(opt.memory_limit)),
            resident: None,
            _lock: None,
            manifest: Manifest {
                identity: identity.to_vec(),
                names: 0,
                segments: Vec::new(),
                tree: 0,
                version: 0,
                log_first: 0,
                folder_ids: 0,
                next_generation: 0,
                opt: Default::default(),
            },
            saved_names: None,
            saved_segments: HashSet::new(),
            saved_base: None,
            saved_tree: None,
            log: None,
            log_bytes: 0,
            unsynced: false,
            synced: Instant::now(),
            failed_at: None,
            rehome_failed_at: None,
            saving: Saving::default(),
            saved_listing: None,
            opt,
        }
    }

    pub(crate) fn open_on(
        mut disk: Box<dyn Disk>,
        identity: &[u8],
        opt: StoreOptions,
    ) -> Result<(Store, Arc<Snapshot>), OpenError> {
        let mut m = read_manifest(disk.as_mut(), identity)?;
        m.opt.packed = opt.packed;
        let pager = Pager::new(Budget::new(opt.memory_limit));
        let (s, fresh) = load(disk.as_mut(), &m, Some((&opt, &pager)))?;
        // Packed to fit the limit: merges go on packed.
        m.opt.packed = s.base.opt.packed;
        let read = s.base.clone();
        let (s, empty_log) = replay(disk.as_mut(), m.log_first, s)?;
        let mut st = Store::empty(disk, identity, opt);
        st.pager = pager;
        // Names compressed now are saved again, with their pages, by the checkpoint below.
        st.saved_names = (!fresh).then(|| s.base.names.clone());
        st.saved_segments = m.segments.iter().copied().collect();
        if Arc::ptr_eq(&read, &s.base) {
            st.saved_tree = Some(Arc::downgrade(&read));
        }
        st.manifest = m;
        // The files just read are those of the last manifest; a checkpoint now removes the
        // log just replayed and anything a crash left, and starts a fresh log. After a clean end
        // there is neither, and what is on disk is that checkpoint already. The state has not
        // been audited yet, so writing it is guarded like reading it.
        let clean = empty_log && !fresh && st.saved_tree.is_some() && st.left_over().is_empty();
        let saved = catch_unwind(AssertUnwindSafe(|| match clean {
            true => {
                st.go_on(&s);
                Ok(())
            }
            false => st.checkpoint(&s),
        }));
        match saved {
            // What was read is whole whether or not it can be saved anew (a full drive, say):
            // the manifest still names it. The error is told and the save tried again, as
            // while running, rather than the index taken for unreadable and built afresh.
            Ok(Err(e)) => st.failed(&e),
            Ok(Ok(())) => {}
            Err(_) => return Err(OpenError::Damaged("saving the state read panicked".into())),
        }
        Ok((st, s))
    }

    pub(crate) fn create_on(
        disk: Box<dyn Disk>,
        identity: &[u8],
        base: Arc<Base>,
        opt: StoreOptions,
    ) -> Result<(Store, Arc<Snapshot>), OpenError> {
        Store::create_owned(disk, identity, base, opt).map_err(|(e, _)| e)
    }

    /// `create_on`, giving the base back when it fails, as it was or with its names
    /// compressed.
    fn create_owned(
        disk: Box<dyn Disk>,
        identity: &[u8],
        base: Arc<Base>,
        opt: StoreOptions,
    ) -> Result<(Store, Arc<Snapshot>), (OpenError, Arc<Base>)> {
        let base = with_names_for(base, &opt);
        let mut st = Store::empty(disk, identity, opt);
        // Remove the old manifest first, so that a crash part way leaves nothing to open.
        if let Err(e) = st.disk.remove(MANIFEST).and_then(|()| st.disk.sync_dir()) {
            return Err((e.into(), base));
        }
        remove_all(st.disk.as_mut());
        let saved = Snapshot::new(base);
        if let Err(e) = st.checkpoint(&saved) {
            remove_unsaved(st.disk.as_mut());
            let base = saved.base.clone();
            drop((saved, st));
            return Err((e.into(), base));
        }
        // A first index under a limit it does not fit goes on with its rows on disk, read from
        // the files just saved: in place when the base is held here alone.
        let mut base = saved.base.clone();
        if st.rows_to_move(&saved) {
            drop(saved);
            st.saved_base = None;
            st.saved_tree = None;
            if let Some(b) = Arc::get_mut(&mut base) {
                st.rehome_in_place(b);
            }
            st.saved_base = Some(Arc::downgrade(&base));
            st.saved_tree = Some(Arc::downgrade(&base));
        }
        let mut s = Arc::new(Snapshot::new(base));
        if let Some(b) = st.rehome(&s) {
            s = Arc::new(Snapshot::new(b));
        }
        st.held(&s);
        Ok((st, s))
    }

    /// `create` from a snapshot of a first index with nothing changed since it was built
    /// (`FirstIndex::snapshot`), handed over: held here alone, its base is not kept beside
    /// what the save makes of it (names compressed, rows read from disk), so that the save
    /// holds the index once. The snapshot returned keeps the folders' listed times
    /// (`Writer::set_listed`). On failure the snapshot comes back, to go on with in memory. A
    /// snapshot with changes is saved as `create` saves its base, keeping its listed times
    /// only if the base comes back as it was.
    pub fn create_from(
        dir: &Path,
        identity: &[u8],
        s: Arc<Snapshot>,
        opt: StoreOptions,
    ) -> Result<(Store, Arc<Snapshot>), (OpenError, Arc<Snapshot>)> {
        let unchanged = s.runs.is_empty()
            && s.tree.new_folders.len() == 0
            && s.dead.iter().all(|d| d.count() == 0)
            && s.names.len() == 0;
        if !unchanged {
            return match Store::create(dir, identity, s.base.clone(), opt) {
                Ok((st, mut saved)) => {
                    Arc::make_mut(&mut saved).keep_listed_from(&s);
                    Ok((st, saved))
                }
                Err(e) => Err((e, s)),
            };
        }
        let (version, mark, listed) = (s.version, s.mark.clone(), s.listed.clone());
        let base = match Arc::try_unwrap(s) {
            Ok(own) => own.base,
            Err(shared) => shared.base.clone(),
        };
        let back = |e: OpenError, base: Arc<Base>| {
            let mut s = Snapshot::new(base);
            s.version = version;
            s.mark = mark.clone();
            s.listed = listed.clone();
            Err((e, Arc::new(s)))
        };
        let lock = match lock(dir) {
            Ok(l) => l.of(&opt),
            Err(e) => return back(e, base),
        };
        let disk = match disk_of(dir, &opt) {
            Ok(d) => d,
            Err(e) => return back(e.into(), base),
        };
        match Store::create_owned(disk, identity, base, opt) {
            Ok((mut st, mut saved)) => {
                st._lock = Some(lock);
                Arc::make_mut(&mut saved).listed = listed.clone();
                Ok((st, saved))
            }
            Err((e, base)) => back(e, base),
        }
    }

    /// Go on from the checkpoint just read, `s`, whose log holds nothing yet: the next batch is
    /// added to that log.
    fn go_on(&mut self, s: &Snapshot) {
        self.log = Some(self.manifest.log_first);
        self.saved_base = Some(Arc::downgrade(&s.base));
        self.saving = Saving {
            version: s.version,
            checkpoint: s.version,
            error: None,
        };
        self.saved_listing = s.full_listing();
        self.held(s);
    }

    /// What has been saved, and the last failure while failures last.
    pub fn saving(&self) -> &Saving {
        &self.saving
    }

    /// The page cache of the row side, and through it the index's memory budget: a client
    /// keeps a clone to read the budget and the cache after handing the store to the writer.
    pub fn pager(&self) -> &Pager {
        &self.pager
    }

    fn failed(&mut self, e: &io::Error) {
        if let Some(n) = self.log.take() {
            self.disk.close(&log_file(n));
        }
        self.failed_at = Some(Instant::now());
        self.saving.error = Some(e.to_string());
    }

    /// Save a published snapshot and the changes of its batch, before it is handed to readers.
    /// The batch goes to the log, unless it cannot be logged (its base differs from the one
    /// saved, as after a merge) or logging has failed; then a checkpoint is written instead.
    /// Failures are kept in `saving` and never stop the writer: the state on disk is then the
    /// last one saved, which is still a whole, earlier state.
    pub(crate) fn save(&mut self, s: &Arc<Snapshot>, changes: &[Change]) {
        let batch = is(&self.saved_base, &s.base) && !changes.is_empty();
        self.log_or_checkpoint(s, changes, batch);
    }

    /// Save `s`, a part of a merge with more to come (`Writer::merge_part`), before it is handed
    /// to readers. Its entries are those of the state saved last, so the log only says that a
    /// version came: the merge is not written out part by part, but by the checkpoint after its
    /// last one (`save`). A crash before that replays the log over the old files.
    pub(crate) fn save_part(&mut self, s: &Arc<Snapshot>) {
        self.log_or_checkpoint(s, &[], true);
    }

    fn log_or_checkpoint(&mut self, s: &Arc<Snapshot>, changes: &[Change], may_log: bool) {
        let logged = match self.log {
            // A batch is logged only if it follows the last one saved: an item that published
            // or merged on its own would otherwise leave a version the log cannot replay.
            Some(n) if may_log && s.version == self.saving.version + 1 => {
                let rec = log::record(s.version, changes, s.base.opt.attrs);
                match self.disk.append(&log_file(n), &rec) {
                    Ok(()) => {
                        self.log_bytes += rec.len() as u64;
                        self.unsynced = true;
                        self.saving.version = s.version;
                        self.saved_base = Some(Arc::downgrade(&s.base));
                        true
                    }
                    Err(e) => {
                        self.failed(&e);
                        false
                    }
                }
            }
            _ => false,
        };
        let due = if logged {
            self.log_bytes >= self.opt.checkpoint_bytes
        } else {
            // A batch missing from the log ends what the log can replay: stop appending until a
            // checkpoint holds this state.
            if let Some(n) = self.log.take() {
                self.disk.close(&log_file(n));
            }
            self.failed_at
                .is_none_or(|t| t.elapsed() >= self.opt.retry_interval)
        };
        if due {
            if let Err(e) = self.checkpoint(s) {
                self.failed(&e);
            }
        } else if self.unsynced && self.synced.elapsed() >= self.opt.sync_interval {
            self.sync();
        }
    }

    /// Sync the log, if anything is waiting. The writer thread calls this when idle.
    pub(crate) fn sync(&mut self) {
        if let (true, Some(n)) = (self.unsynced, self.log) {
            match self.disk.sync(&log_file(n)) {
                Ok(()) => {
                    self.unsynced = false;
                    self.synced = Instant::now();
                }
                Err(e) => self.failed(&e),
            }
        }
    }

    /// Whether the log holds bytes not yet synced.
    pub(crate) fn unsynced(&self) -> bool {
        self.unsynced && self.log.is_some()
    }

    pub(crate) fn sync_interval(&self) -> Duration {
        self.opt.sync_interval
    }

    /// Write a checkpoint of `s`: the files it needs that are not on disk yet, a new log file,
    /// and a manifest naming them; then remove what no longer belongs.
    pub fn checkpoint(&mut self, s: &Snapshot) -> io::Result<()> {
        let disk = self.disk.as_mut();
        let base = &s.base;
        let mut m = self.manifest.clone();
        let names_saved = self
            .saved_names
            .as_ref()
            .is_some_and(|n| Arc::ptr_eq(n, &base.names));
        if !names_saved {
            // Never the number of a names file already on disk: a manifest that reached the
            // disk without the store knowing (a failed sync after its rename) may name it.
            let on_disk = disk
                .list()?
                .iter()
                .filter_map(|n| numbered(n, "names-"))
                .max();
            m.names = on_disk.map_or(0, |g| g.max(m.names) + 1);
            put_plan(disk, &names_file(m.names), parts::names_plan(&base.names))?;
        }
        if !is(&self.saved_tree, base) {
            // As for the names file: never the number of a tree file already on disk.
            let on_disk = disk
                .list()?
                .iter()
                .filter_map(|n| numbered(n, "tree-"))
                .max();
            m.tree = on_disk.map_or(0, |t| t.max(m.tree) + 1);
            put_plan(disk, &tree_file(m.tree), parts::tree_plan(base))?;
        }
        m.segments = base.segments.iter().map(|g| g.generation).collect();
        for seg in &base.segments {
            put_segment(disk, &mut self.saved_segments, seg)?;
        }
        m.version = s.version;
        put(disk, &delta_file(s.version), &parts::write_delta(s))?;
        let n = logs_from(disk, 0)?
            .last()
            .map_or(self.manifest.log_first, |&l| l.max(self.manifest.log_first))
            + 1;
        disk.write_synced(&log_file(n), &log::header(n))?;
        m.log_first = n;
        m.folder_ids = base.tree.dir.ids();
        m.next_generation = base.next_generation;
        m.opt = base.opt;
        disk.sync_dir()?;
        put(disk, MANIFEST, &parts::write_manifest(&m))?;
        disk.sync_dir()?;
        // The new state is the one on disk from here.
        if let Some(old) = self.log {
            disk.close(&log_file(old));
        }
        self.log = Some(n);
        self.log_bytes = 0;
        self.unsynced = false;
        self.synced = Instant::now();
        self.failed_at = None;
        self.saved_names = Some(base.names.clone());
        self.saved_segments = m.segments.iter().copied().collect();
        self.saved_base = Some(Arc::downgrade(base));
        self.saved_tree = Some(Arc::downgrade(base));
        self.manifest = m;
        self.saving = Saving {
            version: s.version,
            checkpoint: s.version,
            error: None,
        };
        self.saved_listing = s.full_listing();
        self.held(s);
        self.remove_unnamed();
        Ok(())
    }

    /// The base of `s`, with its segments that are in RAM moved to disk (their row side read
    /// through the pager, as at opening), when the rows belong on disk: some segment already
    /// is, or `RowPlace` says so for the limit now. For after `s` was saved: segments a merge
    /// or a first build wrote otherwise stay in RAM until the next start. After a part of a
    /// merge their files are written here, for the checkpoint to come to name.
    /// `None` when there is nothing to move, `s` is not the state saved last, or a segment
    /// cannot be written or read back (it then stays in RAM, and writing is not tried again for
    /// `retry_interval`). The base returned is recorded as
    /// saved, for the caller to go on with (`Writer::swap_base`).
    pub(crate) fn rehome(&mut self, s: &Snapshot) -> Option<Arc<Base>> {
        let base = &s.base;
        let failed = |t: Instant| t.elapsed() < self.opt.retry_interval;
        if !is(&self.saved_base, base)
            || !self.rows_to_move(s)
            || self.rehome_failed_at.is_some_and(failed)
        {
            return None;
        }
        let away: Vec<usize> = (0..base.segments.len())
            .filter(|&i| self.not_home(&base.segments[i]))
            .collect();
        let mut segments = base.segments.clone();
        for i in away {
            let slot = &mut segments[i];
            if put_segment(self.disk.as_mut(), &mut self.saved_segments, slot).is_err() {
                self.rehome_failed_at = Some(Instant::now());
                return None;
            }
            let g = slot.generation;
            let src = self.disk.source(&segment_file(g)).ok()?;
            let seg = catch_unwind(AssertUnwindSafe(|| {
                let r = guarded(|| Reader::open(src, Kind::Segment))?;
                decode_segment(r, g, &base.opt, Some(&self.pager), false)
            }))
            .ok()?
            .ok()?;
            *slot = Arc::new(seg);
        }
        let new = Arc::new(Base {
            names: base.names.clone(),
            segments,
            tree: base.tree.clone(),
            rows: base.rows,
            opt: base.opt,
            next_generation: base.next_generation,
        });
        self.went_on(base, &new);
        Some(new)
    }

    /// Whether segment `g` has rows that are not read from this store's files: in RAM, or in
    /// other files (a first build's scratch files).
    fn not_home(&self, g: &Segment) -> bool {
        g.rows() > 0
            && g.name_ids
                .disk()
                .is_none_or(|d| !d.file.pager().same(&self.pager))
    }

    /// Whether some segment of `s` has rows to move to this store's files: rows not read from
    /// them, when the rows belong on disk (`rehome`).
    fn rows_to_move(&self, s: &Snapshot) -> bool {
        let base = &s.base;
        if !base.segments.iter().any(|g| self.not_home(g)) {
            return false;
        }
        let some_on_disk = base.segments.iter().any(|g| g.name_ids.disk().is_some());
        let limit = self.pager.budget().limit();
        self.opt.rows != RowPlace::Ram
            && (some_on_disk || self.opt.rows.paged(limit, s.bytes().total() as u64))
    }

    /// `rehome` for a base this store alone holds, just saved: each segment's rows are read
    /// from its saved file in place of where they are, the rest of the segment kept as it is,
    /// so that nothing of it is held twice. Segments it cannot change so (shared, or a file
    /// that does not read) are left for `rehome`.
    fn rehome_in_place(&mut self, base: &mut Base) {
        for slot in &mut base.segments {
            if !self.not_home(slot) {
                continue;
            }
            let Some(seg) = Arc::get_mut(slot) else {
                continue;
            };
            let Ok(src) = self.disk.source(&segment_file(seg.generation)) else {
                continue;
            };
            let pager = &self.pager;
            let rows = guarded(|| {
                let r = Reader::open(src, Kind::Segment)?;
                parts::paged_rows(r, seg, pager)
            });
            if let Ok((name_ids, list_rows)) = rows {
                seg.name_ids = name_ids;
                seg.postings.rows = list_rows;
            }
        }
    }

    /// The writer did not go on with the base `rehome` gave: `s`, which it was made from,
    /// stays the state saved.
    pub(crate) fn rehome_refused(&mut self, refused: &Arc<Base>, s: &Snapshot) {
        self.went_on(refused, &s.base);
    }

    /// The state saved is on `new` instead of `old`: the same but for where its rows are.
    fn went_on(&mut self, old: &Arc<Base>, new: &Arc<Base>) {
        for saved in [&mut self.saved_base, &mut self.saved_tree] {
            if is(saved, old) {
                *saved = Some(Arc::downgrade(new));
            }
        }
    }

    /// Charge what `s` holds in RAM as resident, in place of the last charge: with its cache of
    /// decoded name pages full (`Snapshot::bytes_when_full`), which no other charge covers.
    pub(crate) fn held(&mut self, s: &Snapshot) {
        let held = s.bytes_when_full();
        match &mut self.resident {
            Some(c) => c.set(held),
            None => self.resident = Some(self.pager.budget().charge(Tag::Resident, held)),
        }
    }

    /// The files of the store's the manifest does not name.
    fn left_over(&mut self) -> Vec<String> {
        let mut names = self.disk.list().unwrap_or_default();
        let m = &self.manifest;
        let segments = &self.saved_segments;
        names.retain(|name| {
            let named = name == MANIFEST
                || *name == names_file(m.names)
                || *name == tree_file(m.tree)
                || *name == delta_file(m.version)
                || numbered(name, "seg-").is_some_and(|g| segments.contains(&g))
                || numbered(name, "log-").is_some_and(|n| n >= m.log_first);
            ours(name) && !named
        });
        names
    }

    /// Remove every file of the store's the manifest does not name, once it is durable. One that
    /// cannot be removed now (a virus scanner holds it open on Windows, say) only takes room: the
    /// next checkpoint tries again.
    fn remove_unnamed(&mut self) {
        for name in self.left_over() {
            let _ = self.disk.remove(&name);
        }
    }

    /// Save `s` as a checkpoint if the log holds anything since the last one, or its full
    /// listing is not the one saved, and sync. For a clean shutdown, so that the next start
    /// replays nothing and finds the listed times.
    pub fn close(mut self, s: &Snapshot) -> io::Result<()> {
        self.finish(s)
    }

    pub(crate) fn finish(&mut self, s: &Snapshot) -> io::Result<()> {
        if s.version != self.manifest.version
            || self.log.is_none()
            || s.full_listing() != self.saved_listing
        {
            return self.checkpoint(s);
        }
        self.sync();
        match &self.saving.error {
            Some(e) => Err(io::Error::other(e.clone())),
            None => Ok(()),
        }
    }
}
