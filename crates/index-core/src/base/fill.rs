//! Segments filled row by row, and finished (their postings and packed columns) on helper
//! threads while the next one fills.

use super::{BuildOptions, Segment, FLAG_DIR};
use crate::attr::{bias, Attr, AttrSet, Attrs, Optional};
use crate::column::Column;
use crate::delta::Run;
use crate::error::BuildError;
#[cfg(test)]
use crate::par::panic_watch;
use crate::postings::Postings;
use crate::tree::{pos, DirEntry, Directory, FolderId};
use std::sync::Arc;

/// The rows of one segment while it is being filled.
#[derive(Default)]
pub(crate) struct SegmentRows {
    pub(crate) first_row: Vec<u32>,
    pub(crate) folder_ids: Vec<u32>,
    pub(crate) hint: Vec<u32>,
    pub(crate) dir_rows: Vec<u32>,
    pub(crate) dir_ids: Vec<u32>,
    pub(crate) name_ids: Vec<u32>,
    pub(crate) flags: Vec<u8>,
    pub(crate) sizes: Vec<u64>,
    /// Biased, as the column stores them.
    pub(crate) times: Vec<u64>,
    /// The values of the optional columns, in the stored form: present exactly for the
    /// attributes kept (see `SegmentRows::with_room`).
    pub(crate) extra: Optional<Vec<u64>>,
}

impl SegmentRows {
    /// No rows yet, with a column for each optional attribute of `attrs`, and room for `rows`
    /// rows and `folders` folders. The columns `finish` only reads come from `spare` when it
    /// is given, so that they are filled again rather than allocated and faulted in afresh.
    pub(crate) fn with_room(
        attrs: AttrSet,
        rows: usize,
        folders: usize,
        spare: Option<Spare>,
    ) -> SegmentRows {
        let Spare {
            mut sizes,
            mut times,
            mut extra,
        } = spare.unwrap_or_else(|| Spare {
            extra: attrs.columns(Vec::new),
            ..Spare::default()
        });
        for col in [&mut sizes, &mut times]
            .into_iter()
            .chain(extra.iter_mut().flatten())
        {
            col.clear();
            col.reserve_exact(rows);
        }
        SegmentRows {
            first_row: Vec::with_capacity(folders + 1),
            folder_ids: Vec::with_capacity(folders),
            hint: Vec::with_capacity(folders),
            dir_rows: Vec::with_capacity(folders),
            dir_ids: Vec::with_capacity(folders),
            name_ids: Vec::with_capacity(rows),
            flags: Vec::with_capacity(rows),
            sizes,
            times,
            extra,
        }
    }

    /// The optional values of one row, from its `Attrs`.
    pub(crate) fn push_attrs(&mut self, a: &Attrs) {
        for (attr, col) in Attr::OPTIONAL.into_iter().zip(&mut self.extra) {
            if let Some(col) = col {
                col.push(a.stored(attr));
            }
        }
    }

    /// The optional values of one row, as `value` reads them in the stored form by optional
    /// place. Only asked for the columns these rows have.
    pub(crate) fn push_stored(&mut self, value: impl Fn(usize) -> u64) {
        for (k, col) in self.extra.iter_mut().enumerate() {
            if let Some(col) = col {
                col.push(value(k));
            }
        }
    }

    /// Row `r` of `seg` as the next row, under the name `name` and with its flags given as
    /// `flags`. What a row stores depends only on the attributes kept, so values are copied as
    /// stored; `columns` says whether any optional column is.
    #[inline]
    pub(crate) fn copy_base(&mut self, seg: &Segment, r: u32, name: u32, flags: u8, columns: bool) {
        let i = r as usize;
        if flags & FLAG_DIR != 0 {
            self.dir_rows.push(self.name_ids.len() as u32);
            self.dir_ids
                .push(seg.dir_id_at(r).expect("a folder row stands for a folder"));
        }
        self.name_ids.push(name);
        self.flags.push(flags);
        self.sizes.push(seg.size.get(i));
        self.times.push(seg.modified.get(i));
        if columns {
            self.push_stored(|k| seg.extra[k].as_ref().expect("kept").get(i));
        }
    }

    /// Row `r` of `run` as the next row, as `copy_base` copies one of a segment.
    #[inline]
    pub(crate) fn copy_run(&mut self, run: &Run, r: u32, name: u32, columns: bool) {
        let i = r as usize;
        if run.is_dir(r) {
            self.dir_rows.push(self.name_ids.len() as u32);
            self.dir_ids.push(run.folder[i]);
        }
        self.name_ids.push(name);
        self.flags.push(run.flags[i]);
        self.sizes.push(run.size[i]);
        self.times.push(run.modified[i]);
        if columns {
            self.push_stored(|k| run.extra[k].as_ref().expect("kept").values[i]);
        }
    }

    /// The segment of these rows, and the columns it only read, emptied, to fill again.
    pub(crate) fn finish(
        mut self,
        names: usize,
        block_rows: usize,
        generation: u64,
    ) -> Result<(Segment, Spare), BuildError> {
        let _p = crate::phases::phase("segment.finish.cpu");
        self.first_row.push(self.name_ids.len() as u32);
        let mut extra: Optional<Column> = Default::default();
        for (out, values) in extra.iter_mut().zip(&self.extra) {
            if let Some(values) = values {
                *out = Some(Column::build(values, block_rows)?);
            }
        }
        // Sized exactly: a finished segment is never added to, and spare capacity is memory
        // the OS counts as committed (on Windows, against the commit limit).
        self.first_row.shrink_to_fit();
        self.folder_ids.shrink_to_fit();
        self.hint.shrink_to_fit();
        self.dir_rows.shrink_to_fit();
        self.dir_ids.shrink_to_fit();
        self.name_ids.shrink_to_fit();
        self.flags.shrink_to_fit();
        let size = Column::build(&self.sizes, block_rows)?;
        let modified = Column::build(&self.times, block_rows)?;
        let mut spare = Spare {
            sizes: self.sizes,
            times: self.times,
            extra: self.extra,
        };
        for col in [&mut spare.sizes, &mut spare.times]
            .into_iter()
            .chain(spare.extra.iter_mut().flatten())
        {
            col.clear();
        }
        let seg = Segment {
            generation,
            name_bound: names as u32,
            first_row: self.first_row.into(),
            folder_ids: self.folder_ids.into(),
            hint: self.hint.into(),
            dir_rows: self.dir_rows.into(),
            dir_ids: self.dir_ids.into(),
            size,
            modified,
            extra,
            postings: {
                let _p = crate::phases::phase("segment.postings.cpu");
                Postings::build(&self.name_ids, names)
            },
            name_ids: self.name_ids.into(),
            flags: self.flags.into(),
        };
        Ok((seg, spare))
    }
}

/// The columns of a finished segment's rows that the segment does not keep (`sizes`, `times`
/// and the optional ones: `Column::build` only reads them), emptied, for the next segment to
/// fill, so that they are not faulted in again for it (`Spares`).
#[derive(Default)]
pub(crate) struct Spare {
    sizes: Vec<u64>,
    times: Vec<u64>,
    extra: Optional<Vec<u64>>,
}

impl Spare {
    /// The rows it has room for.
    fn room(&self) -> usize {
        self.sizes.capacity()
    }
}

/// The one `Spare` a finisher keeps for the next segment's rows, shared with the threads that
/// finish segments: the first to finish puts its spare here, and a thread that finds one kept
/// already frees its own, as it would without reuse. So at most one spare is held beside the
/// rows being filled.
///
/// Only for a build (`Finisher::keep_spares`), whose peak comes before its segments are filled (the crawl, the
/// row sort, the names): there the spare lowered commit and faults alike (`FirstIndex::save`
/// and the staged builds at 20M entries). A merge or a rewrite keeps none: it holds every
/// segment to its end, and a spare held while the rows fill only added to its peak (8M
/// entries: 15-25 MB more commit for a quarter fewer faults).
#[derive(Clone, Default)]
struct Spares(Arc<std::sync::Mutex<SparesIn>>);

#[derive(Default)]
struct SparesIn {
    spare: Option<Spare>,
    /// Spares are kept; otherwise each is freed by the thread that finished its segment.
    open: bool,
}

impl Spares {
    fn lock(&self) -> std::sync::MutexGuard<'_, SparesIn> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Keep `spare` for the next rows, unless one is kept already or none come.
    fn give(&self, spare: Spare) {
        let unused = {
            let mut s = self.lock();
            if !s.open || s.spare.is_some() {
                Some(spare)
            } else {
                s.spare = Some(spare);
                None
            }
        };
        // Freed outside the lock.
        drop(unused);
    }

    fn take(&self) -> Option<Spare> {
        self.lock().spare.take()
    }

    /// Keep spares from now on.
    fn open(&self) {
        self.lock().open = true;
    }

    /// Free the spare kept and every one given from now on.
    fn close(&self) {
        let kept = {
            let mut s = self.lock();
            s.open = false;
            s.spare.take()
        };
        drop(kept);
    }
}

/// How much room each new segment's columns get, so that they are not grown by doubling
/// (a segment of `segment_rows` rows and one more would double them all): `segment_rows`
/// and an eighth, since a segment closes at the first folder boundary past `segment_rows`,
/// or the rows still to come when fewer. Folders: the last segment's and an eighth, the first
/// time in proportion to the rows. A folder at the boundary larger than the slack grows its
/// segment's columns as before.
#[derive(Clone, Copy)]
pub(crate) struct Room {
    segment_rows: usize,
    /// At most this many rows and folders are still to come.
    rows_left: usize,
    folders_left: usize,
    /// The folders of the segment given last.
    last_folders: Option<usize>,
}

impl Room {
    /// Segments of `opt.segment_rows` to come, of at most `rows` rows and `folders` folders in
    /// all.
    pub(crate) fn new(opt: &BuildOptions, rows: usize, folders: usize) -> Room {
        Room {
            segment_rows: opt.segment_rows,
            rows_left: rows,
            folders_left: folders,
            last_folders: None,
        }
    }

    /// The rows and folders the next segment gets room for.
    fn next(&self) -> (usize, usize) {
        let rows = self
            .segment_rows
            .saturating_add(self.segment_rows / 8)
            .min(self.rows_left);
        let folders = match self.last_folders {
            Some(f) => f,
            None if self.rows_left == 0 => self.folders_left,
            None => (self.folders_left as u128 * rows as u128 / self.rows_left as u128) as usize,
        };
        (
            rows,
            folders.saturating_add(folders / 8).min(self.folders_left),
        )
    }

    /// `rows` were given as a segment.
    fn given(&mut self, rows: &SegmentRows) {
        self.rows_left = self.rows_left.saturating_sub(rows.name_ids.len());
        self.folders_left = self.folders_left.saturating_sub(rows.folder_ids.len());
        self.last_folders = Some(rows.folder_ids.len());
    }
}

/// Fills segments folder by folder in ID order, each folder's rows after it, closing a
/// segment at the first folder boundary where it has enough rows, and fills the directory as
/// it goes: what a build does once its folders are numbered. Shared by `Base::build_named`,
/// a first build that writes its files as it goes (`first::save`) and a dictionary rewrite, so
/// all make the same segments.
pub(crate) struct Feed {
    dir: Directory,
    done: Finisher,
    seg: SegmentRows,
    segment_rows: usize,
}

impl Feed {
    /// A directory of `dir_len` IDs to fill, and segments finished by `done`.
    pub(crate) fn new(dir_len: usize, opt: &BuildOptions, mut done: Finisher) -> Feed {
        Feed {
            dir: Directory::free(dir_len, opt.dir_chunk),
            seg: done.rows(),
            done,
            segment_rows: opt.segment_rows,
        }
    }

    /// The next folder: its ID, its parent's (`NONE` for the root), its name, and the
    /// folders after it in its subtree, its own number left out (`hint`).
    pub(crate) fn folder(
        &mut self,
        id: FolderId,
        parent: FolderId,
        name: u32,
        hint: u32,
    ) -> Result<(), BuildError> {
        if self.seg.name_ids.len() >= self.segment_rows {
            self.done.push(std::mem::take(&mut self.seg))?;
            self.seg = self.done.rows();
        }
        let seg = &mut self.seg;
        self.dir.fill(
            id,
            DirEntry {
                pos: pos(self.done.len() as u32, seg.folder_ids.len() as u32),
                parent,
                name,
            },
        );
        seg.first_row.push(seg.name_ids.len() as u32);
        seg.folder_ids.push(id);
        seg.hint.push(hint);
        Ok(())
    }

    /// The rows of the last folder's segment, for rows copied as they are stored
    /// (`SegmentRows::copy_base`).
    pub(crate) fn rows(&mut self) -> &mut SegmentRows {
        &mut self.seg
    }

    /// The next row of the last folder: its name, the ID of the folder it is (`None` for a
    /// file), its size and time, and its attributes, only those the index keeps.
    #[inline]
    pub(crate) fn row(
        &mut self,
        name: u32,
        dir_id: Option<FolderId>,
        size: u64,
        modified: i64,
        a: &Attrs,
    ) {
        let seg = &mut self.seg;
        if let Some(d) = dir_id {
            seg.dir_rows.push(seg.name_ids.len() as u32);
            seg.dir_ids.push(d);
        }
        seg.name_ids.push(name);
        seg.flags
            .push((if dir_id.is_some() { FLAG_DIR } else { 0 }) | a.flags);
        seg.sizes.push(size);
        seg.times.push(bias(modified));
        seg.push_attrs(a);
    }

    /// The directory, counted, and the finisher with the last segment given to it.
    pub(crate) fn finish(mut self) -> Result<(Directory, Finisher), BuildError> {
        self.dir.count_names();
        self.done.push(self.seg)?;
        Ok((self.dir, self.done))
    }
}

/// Finishes filled segments on threads of their own while the caller fills the next ones, up
/// to `lanes` at a time, and hands them back in the order they were given. A segment whose
/// thread the OS refuses to start is finished on the calling thread.
pub(crate) struct Finisher {
    names: usize,
    block_rows: usize,
    generation: u64,
    attrs: AttrSet,
    /// The room the next segment's rows get (`rows`).
    room: Room,
    /// The columns of a finished segment that the next one fills again (`rows`).
    spares: Spares,
    lanes: usize,
    running: std::collections::VecDeque<Finishing>,
    done: Vec<Arc<Segment>>,
    rows_out: Option<RowsOut>,
    /// Where each finished segment goes instead of `done`, when set (`write_out`).
    out: Option<SegmentOut>,
    /// Segments handed to `out`.
    out_len: usize,
}

/// Writes one finished segment (`SegmentOut`).
pub(crate) type WriteSegment = Box<dyn FnMut(&Segment) -> std::io::Result<()>>;

/// Takes each finished segment, in order, instead of keeping it (`Finisher::write_out`):
/// packs it when `pack`, writes it, and keeps only what the tree needs of it.
pub(crate) struct SegmentOut {
    pub(crate) pack: bool,
    pub(crate) write: WriteSegment,
    /// The generation, folders and rows of each segment written.
    pub(crate) written: Vec<(u64, u32, u32)>,
    pub(crate) failed: Option<std::io::Error>,
}

/// Where a first build puts the row side of each segment as it is finished, when the rows
/// will be paged: a function that writes the segment's rows to a scratch file and hands back
/// the segment reading them from there. The store layer supplies it
/// (`store::segment_to_scratch`), since the base sits below the file format.
#[derive(Clone)]
pub(crate) struct RowsOut(pub(crate) Arc<ToScratch>);

/// Writes a segment's rows to a scratch file and gives back the segment reading them there.
pub(crate) type ToScratch = dyn Fn(&Segment) -> std::io::Result<Segment> + Send + Sync;

type Finishing = std::thread::JoinHandle<Result<Segment, BuildError>>;

impl Finisher {
    /// Segments with name-to-entries lists over `names` names, numbered from `generation`, of
    /// the rows `rows` gives: at most `rows` rows and `folders` folders in all, cut as `opt`
    /// says. Uses up to 3 threads besides the caller's, fewer on a smaller machine.
    pub(crate) fn new(
        names: usize,
        opt: &BuildOptions,
        generation: u64,
        rows: usize,
        folders: usize,
    ) -> Finisher {
        let lanes = std::thread::available_parallelism()
            .map_or(1, |t| t.get())
            .saturating_sub(1)
            .min(3);
        Finisher {
            names,
            block_rows: opt.block_rows,
            generation,
            attrs: opt.attrs,
            room: Room::new(opt, rows, folders),
            spares: Spares::default(),
            lanes,
            running: Default::default(),
            done: Vec::new(),
            rows_out: None,
            out: None,
            out_len: 0,
        }
    }

    /// Hand each segment to `out` as it is finished, in order, instead of keeping it.
    pub(crate) fn write_out(mut self, out: SegmentOut) -> Finisher {
        self.out = Some(out);
        self
    }

    /// Keep the columns each finished segment only read for the next segment's rows
    /// (`Spares`).
    pub(crate) fn keep_spares(self) -> Finisher {
        self.spares.open();
        self
    }

    /// What `write_out` was given back, once every segment given so far is finished and
    /// written (or the first write failed: `failed`).
    pub(crate) fn written(mut self) -> Result<SegmentOut, BuildError> {
        self.join_all()?;
        Ok(self.out.take().expect("a finisher that writes out"))
    }

    /// Joins every segment still running. No rows come after, so no spare is kept: each is
    /// freed as its segment is finished rather than held to the end.
    fn join_all(&mut self) -> Result<(), BuildError> {
        self.spares.close();
        while !self.running.is_empty() {
            self.join_oldest()?;
        }
        Ok(())
    }

    /// Keep `seg` as the next segment done, or write it out.
    fn hand_on(&mut self, mut seg: Segment) -> Result<(), BuildError> {
        let Some(out) = &mut self.out else {
            let seg = self.place(seg)?;
            self.done.push(seg);
            return Ok(());
        };
        if out.failed.is_none() {
            if out.pack {
                seg.pack();
            }
            match (out.write)(&seg) {
                Ok(()) => out
                    .written
                    .push((seg.generation, seg.folders(), seg.rows())),
                Err(e) => out.failed = Some(e),
            }
        }
        // Counted as done, so that the next segment gets the next number.
        self.out_len += 1;
        Ok(())
    }

    /// Hand each segment on with its row side in a scratch file (`RowsOut`). A segment whose
    /// file cannot be made fails the build: keeping its rows in memory would pass the limit
    /// unseen.
    pub(crate) fn with_rows_out(mut self, out: Option<RowsOut>) -> Finisher {
        self.rows_out = out;
        self
    }

    /// `seg` as it is handed on: its rows moved to a scratch file when asked.
    fn place(&self, seg: Segment) -> Result<Arc<Segment>, BuildError> {
        Ok(Arc::new(match &self.rows_out {
            Some(out) if seg.rows() > 0 => (out.0)(&seg)
                .map_err(|e| BuildError::Scratch(format!("the rows of a segment: {e}")))?,
            _ => seg,
        }))
    }

    /// How many segments were given so far: the number of the next one.
    pub(crate) fn len(&self) -> usize {
        self.done.len() + self.out_len + self.running.len()
    }

    fn join_oldest(&mut self) -> Result<(), BuildError> {
        if let Some(t) = self.running.pop_front() {
            let seg = t.join().unwrap_or_else(|p| std::panic::resume_unwind(p))?;
            self.hand_on(seg)?;
        }
        Ok(())
    }

    /// Empty rows for the next segment, with room for it (`Room`), in the columns of a
    /// finished one when there is one.
    pub(crate) fn rows(&mut self) -> SegmentRows {
        let (rows, folders) = self.room.next();
        // A spare far larger than the rows to come (the last segment's) is let go.
        let spare = self
            .spares
            .take()
            .filter(|s| s.room() <= rows.saturating_mul(2));
        SegmentRows::with_room(self.attrs, rows, folders, spare)
    }

    /// Finish `rows` as the next segment.
    pub(crate) fn push(&mut self, rows: SegmentRows) -> Result<(), BuildError> {
        let (names, block_rows) = (self.names, self.block_rows);
        let g = self.generation + self.len() as u64;
        self.room.given(&rows);
        let spares = self.spares.clone();
        let finish = move |rows: SegmentRows| -> Result<Segment, BuildError> {
            let (seg, spare) = rows.finish(names, block_rows, g)?;
            spares.give(spare);
            Ok(seg)
        };
        // The segments already finished are handed on now, in order, so that they are written
        // and let go of as soon as they can be.
        while self.running.front().is_some_and(|t| t.is_finished()) {
            self.join_oldest()?;
        }
        while self.running.len() >= self.lanes.max(1) {
            self.join_oldest()?;
        }
        if self.lanes > 0 {
            // The rows stay here when the thread does not start: the closure holds only a
            // shared slot.
            let slot = Arc::new(std::sync::Mutex::new(Some(rows)));
            let theirs = slot.clone();
            #[cfg(test)]
            let watch = panic_watch::current();
            let thread = std::thread::Builder::new().name("dizzy-segment".into());
            let started = thread.spawn(move || {
                #[cfg(test)]
                panic_watch::set(watch);
                let rows = theirs.lock().unwrap_or_else(|e| e.into_inner()).take();
                finish(rows.expect("a segment is finished once"))
            });
            match started {
                Ok(t) => {
                    self.running.push_back(t);
                    return Ok(());
                }
                Err(_) => {
                    let rows = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
                    let rows = rows.expect("the thread did not start");
                    while !self.running.is_empty() {
                        self.join_oldest()?;
                    }
                    let (seg, spare) = rows.finish(names, block_rows, g)?;
                    self.spares.give(spare);
                    self.hand_on(seg)?;
                    return Ok(());
                }
            }
        }
        let (seg, spare) = rows.finish(names, block_rows, g)?;
        self.spares.give(spare);
        self.hand_on(seg)?;
        Ok(())
    }

    /// Every segment given, in order, once all are finished.
    pub(crate) fn segments(mut self) -> Result<Vec<Arc<Segment>>, BuildError> {
        self.join_all()?;
        Ok(self.done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::tests::cut;
    use crate::base::ROOT;

    #[test]
    fn segment_rows_have_room_and_refill_the_columns_a_finished_segment_read() {
        let opt = cut(8, 4);
        let out = || SegmentOut {
            pack: false,
            write: Box::new(|_| Ok(())),
            written: Vec::new(),
            failed: None,
        };
        let fill = |rows: &mut SegmentRows| {
            rows.first_row.push(0);
            rows.folder_ids.push(ROOT);
            rows.hint.push(0);
            for r in 0..9u32 {
                rows.name_ids.push(r % 4);
                rows.flags.push(0);
                rows.sizes.push(r as u64);
                rows.times.push(r as u64);
            }
        };
        let finished = |f: &mut Finisher| {
            while !f.running.is_empty() {
                f.join_oldest().unwrap();
            }
        };
        let mut f = Finisher::new(4, &opt, 0, 30, 6)
            .write_out(out())
            .keep_spares();
        // Room for 8 rows and an eighth (9); folders in proportion to the rows, and an eighth.
        let mut rows = f.rows();
        assert_eq!((rows.name_ids.capacity(), rows.sizes.capacity()), (9, 9));
        assert!(rows.folder_ids.capacity() >= 1);
        fill(&mut rows);
        let (sizes, times) = (rows.sizes.as_ptr(), rows.times.as_ptr());
        f.push(rows).unwrap();
        finished(&mut f);
        // The next segment fills the same size and time columns again, emptied.
        let mut next = f.rows();
        assert_eq!((next.sizes.as_ptr(), next.times.as_ptr()), (sizes, times));
        assert!(next.sizes.is_empty() && next.times.is_empty());
        assert_eq!(next.name_ids.capacity(), 9);
        // The last rows to come get only their own room, and a far larger spare is let go.
        fill(&mut next);
        f.push(next).unwrap();
        f.room.rows_left = 2;
        finished(&mut f);
        let last = f.rows();
        assert_eq!((last.name_ids.capacity(), last.sizes.capacity()), (2, 2));
        assert_eq!(f.written().unwrap().written.len(), 2);

        // A finisher not asked to keep spares (a merge's) keeps none.
        let mut f = Finisher::new(4, &opt, 0, 30, 6);
        let mut rows = f.rows();
        fill(&mut rows);
        f.push(rows).unwrap();
        finished(&mut f);
        assert!(f.spares.take().is_none());
        assert_eq!(f.segments().unwrap().len(), 1);
    }
}
