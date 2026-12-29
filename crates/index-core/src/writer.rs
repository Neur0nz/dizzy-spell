//! The writer: one object, with one owner, that applies changes to a working state and publishes
//! immutable snapshots.
//!
//! A change is a method call, applied at once. `publish` freezes the working state: whatever was
//! applied between two publishes is one batch, and a query sees all of a batch or none of it.
//! The same sequence of calls gives the same snapshots, so every test of the writer runs without
//! threads or clocks.

use crate::attr::Attrs;
use crate::base::{Layout, ROOT};
use crate::chunks::Bits;
use crate::delta::{AllNames, Run, RunRow};
use crate::fold::cmp_folded;
use crate::merge::Began;
use crate::snapshot::Snapshot;
use crate::target::ListedChild;
use crate::tree::{number_of, place_of, pos, DirEntry, FolderId, Piece, NEW, NONE, UNPLACED};
use crate::view::{Found, RowRef};
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::Arc;

/// When runs are merged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct WriterOptions {
    /// Runs with fewer living rows than this are always merged together.
    pub run_floor: usize,
    /// Above the floor, the newest run is merged into the one beneath it while it holds at
    /// least this fraction of that one's living rows: `newest * ratio >= beneath`.
    pub run_ratio: usize,
    /// A segment merge is due once the delta holds this many rows: living run rows and dead
    /// base rows. Queries were 1.5 times slower at the median at about 30,000.
    pub merge_rows: usize,
    /// A segment merge is due once the order map holds this many pieces more than there are
    /// segments: moves and new folders cut tree order into pieces, and walks pay per piece.
    pub merge_pieces: usize,
    /// About how many segments a merge writes before it hands on what it has: what it holds
    /// beside the index as it was. See `Writer::merge_part`.
    pub merge_segments: usize,
    /// A dictionary rewrite is due once there are this many new names, and they are at least
    /// a sixteenth of the dictionary. New names are scanned in full by every query with text.
    pub rewrite_names: usize,
}

impl Default for WriterOptions {
    fn default() -> WriterOptions {
        WriterOptions {
            run_floor: 4096,
            run_ratio: 4,
            merge_rows: 30_000,
            merge_pieces: 1024,
            merge_segments: 2,
            rewrite_names: 65_536,
        }
    }
}

/// Why a change was refused. A refused change leaves the working state as it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeError {
    /// The parent folder does not exist.
    NoParent,
    /// The name is empty.
    EmptyName,
    /// The name contains the separator, a zero byte.
    SeparatorInName,
    /// The entry to rename does not exist.
    NoEntry,
    /// A folder cannot be moved into itself or beneath itself.
    IntoItself,
    /// The new place holds a folder that the entry being renamed lies beneath: removing it
    /// first would remove the entry.
    OntoAncestor,
}

impl fmt::Display for ChangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ChangeError::NoParent => "the parent folder does not exist",
            ChangeError::EmptyName => "the name is empty",
            ChangeError::SeparatorInName => "the name contains a zero byte",
            ChangeError::NoEntry => "the entry does not exist",
            ChangeError::IntoItself => "a folder cannot be moved into itself",
            ChangeError::OntoAncestor => "the new place holds a folder the entry lies beneath",
        })
    }
}

impl std::error::Error for ChangeError {}

/// Whether a change did anything.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The index already said this; nothing was recorded.
    Unchanged,
    Changed,
}

/// A change that did something, as the log records it: the call and its arguments, and for a
/// new folder the ID it was given. Applying the same changes to the same snapshot gives the same
/// snapshot, so the log needs nothing else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    /// `extra` holds only what the index keeps (see `Attrs::kept`).
    File {
        parent: FolderId,
        name: Box<[u8]>,
        size: u64,
        modified: i64,
        extra: Attrs,
    },
    /// `id` is the folder's ID, new or kept.
    Folder {
        parent: FolderId,
        name: Box<[u8]>,
        modified: i64,
        id: FolderId,
        extra: Attrs,
    },
    Remove {
        parent: FolderId,
        name: Box<[u8]>,
    },
    Rename {
        parent: FolderId,
        name: Box<[u8]>,
        to: FolderId,
        to_name: Box<[u8]>,
    },
    Mark(Box<[u8]>),
}

/// The longest mark a writer keeps; see `Writer::set_mark`.
pub const MAX_MARK: usize = 1 << 20;

/// The latest state of an entry touched since the last publish.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pending {
    is_dir: bool,
    size: u64,
    modified: i64,
    /// The folder a folder entry stands for; `NONE` for a file.
    folder: FolderId,
    /// Only what the index keeps (see `Attrs::kept`), so that it compares equal to what is
    /// read back.
    extra: Attrs,
}

impl Pending {
    fn found(&self) -> Found {
        Found {
            is_dir: self.is_dir,
            size: self.size,
            modified: self.modified,
            folder: self.is_dir.then_some(self.folder),
            extra: self.extra,
        }
    }
}

/// Where an entry's living row is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Loc {
    Pending,
    Row(RowRef),
}

/// A parent's placed child folders by name, each with the least place from it on, and the end
/// of the parent's stretch.
type Destinations = (Vec<(u32, u64)>, u64);

/// Applies changes and publishes snapshots.
pub struct Writer {
    /// The next snapshot under construction.
    pub(crate) work: Snapshot,
    /// Parent ID, name ID -> the latest state of each entry touched since the last publish.
    pending: BTreeMap<(FolderId, u32), Pending>,
    /// Net change of living entries per name since the last publish.
    net: HashMap<u32, i64>,
    /// Folders created since the last placing, not yet given a position.
    unplaced: Vec<FolderId>,
    next_id: FolderId,
    /// Whether anything was recorded since the last publish.
    changed: bool,
    opt: WriterOptions,
    /// The last snapshot published, or the first: where a writer that failed starts again.
    last: Arc<Snapshot>,
    /// The changes since the last publish that did something, when they are being kept for the
    /// log.
    journal: Option<Vec<Change>>,
    /// Merges and dictionary rewrites done by this writer.
    merges: u64,
    /// What the merge under way set out to write; `None` when none is.
    merging: Option<Began>,
    /// The new names there were when a dictionary rewrite last failed: the next is due at twice
    /// as many.
    rewrite_failed: usize,
    /// Every dictionary rewrite fails; and how many were tried.
    #[cfg(test)]
    pub(crate) fail_rewrites: bool,
    #[cfg(test)]
    pub(crate) rewrites_tried: u32,
    /// Set by `restart`, and kept by the writers that continue from this one: `set_mark` is
    /// refused from then on. See `restart`.
    marks_off: bool,
    /// See `folder_epoch`.
    epoch: u64,
    /// Listed times changed since the last publish (`publish_listed`).
    listed_moved: bool,
}

/// Where each writer's `folder_epoch` comes from: never the same number twice in a process.
static EPOCHS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn next_epoch() -> u64 {
    EPOCHS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// Refuse an empty name or one holding the separator.
pub(crate) fn check_name(name: &[u8]) -> Result<(), ChangeError> {
    if name.is_empty() {
        Err(ChangeError::EmptyName)
    } else if name.contains(&crate::fold::SEP) {
        Err(ChangeError::SeparatorInName)
    } else {
        Ok(())
    }
}

impl Writer {
    /// A writer that continues from a snapshot. Everything private to a writer is rebuilt from
    /// it: the next folder ID, an empty pending table.
    pub fn new(snapshot: &Snapshot, opt: WriterOptions) -> Writer {
        assert!(
            opt.run_floor > 0 && opt.run_ratio > 0,
            "run merge sizes are positive"
        );
        let mut work = snapshot.clone();
        // The folder totals, counted once here and kept change by change from now on.
        work.count_folder_sizes();
        let last = Arc::new(work.clone());
        Writer {
            next_id: work.tree.dir.ids(),
            work,
            pending: BTreeMap::new(),
            net: HashMap::new(),
            unplaced: Vec::new(),
            changed: false,
            opt,
            last,
            journal: None,
            merges: 0,
            merging: None,
            rewrite_failed: 0,
            #[cfg(test)]
            fail_rewrites: false,
            #[cfg(test)]
            rewrites_tried: 0,
            marks_off: false,
            epoch: next_epoch(),
            listed_moved: false,
        }
    }

    /// A number that stays the same for as long as every living folder keeps its ID and its
    /// path: it changes when a folder is renamed or moved, and a new or restarted writer has a
    /// number of its own (a restarted writer gives out again the IDs given since the last
    /// publish). Folders created or removed do not change it: a folder ID is never given twice
    /// by one writer, and a removed folder's ID no longer exists. So a folder ID learned under
    /// the same epoch, if it still exists, still names the folder at the path it was learned
    /// for.
    pub fn folder_epoch(&self) -> u64 {
        self.epoch
    }

    /// A writer that starts again from the last snapshot published, dropping every change
    /// since. For a writer that failed part way through a change.
    ///
    /// The dropped changes are not sent again, so from here on the state may lack changes
    /// that a later mark (`set_mark`) would claim: this writer, and the ones that continue
    /// from it, refuse marks. The published mark stays. It was set before the dropped changes
    /// were sent, so it claims none of them, and the next start reads them from the change
    /// journal again (or walks, once the journal has moved past it).
    pub fn restart(&self) -> Writer {
        let mut w = Writer::new(&self.last, self.opt);
        w.journal = self.journal.as_ref().map(|_| Vec::new());
        w.marks_off = true;
        w
    }

    /// Start or stop keeping the changes of each batch for the log. Starting drops nothing;
    /// stopping drops what was kept.
    pub(crate) fn keep_journal(&mut self, on: bool) {
        match (on, self.journal.is_some()) {
            (true, false) => self.journal = Some(Vec::new()),
            (false, _) => self.journal = None,
            _ => {}
        }
    }

    /// The changes kept since the last call, in order.
    pub(crate) fn take_journal(&mut self) -> Vec<Change> {
        self.journal
            .as_mut()
            .map(std::mem::take)
            .unwrap_or_default()
    }

    /// The last snapshot published, or the first.
    pub(crate) fn last(&self) -> &Arc<Snapshot> {
        &self.last
    }

    fn log(&mut self, c: impl FnOnce() -> Change) {
        if let Some(j) = &mut self.journal {
            j.push(c());
        }
    }

    /// Apply a change from the log. Fails when the change does not do what it did when it was
    /// logged: a refusal, nothing changed, or another folder ID. The working state may then hold
    /// part of the batch, so the caller starts again from the last snapshot.
    pub(crate) fn replay(&mut self, c: &Change) -> Result<(), String> {
        let changed = match c {
            Change::File {
                parent,
                name,
                size,
                modified,
                extra,
            } => self.put_file_with(*parent, name, *size, *modified, extra) == Ok(Outcome::Changed),
            Change::Folder {
                parent,
                name,
                modified,
                id,
                extra,
            } => {
                let before = self.changed;
                self.changed = false;
                let r = self.put_folder_with(*parent, name, *modified, extra);
                let ok = r == Ok(*id) && self.changed;
                self.changed |= before;
                ok
            }
            Change::Remove { parent, name } => self.remove(*parent, name) == Outcome::Changed,
            Change::Rename {
                parent,
                name,
                to,
                to_name,
            } => self.rename(*parent, name, *to, to_name) == Ok(Outcome::Changed),
            Change::Mark(m) => self.set_mark(m) == Outcome::Changed,
        };
        if changed {
            Ok(())
        } else {
            Err(format!("a logged change did not apply as it did: {c:?}"))
        }
    }

    /// Apply a part of a merge from the log: the next version, with the same entries. The merge
    /// itself is not done again.
    pub(crate) fn replay_part(&mut self) {
        self.changed = true;
    }

    /// The ID of a name, when it has one.
    fn name_id(&self, name: &[u8]) -> Option<u32> {
        self.work.view().find_name(name)
    }

    /// The ID of a name, adding it as a new name if it has none.
    fn name_id_or_add(&mut self, name: &[u8]) -> u32 {
        if let Some(id) = self.name_id(name) {
            return id;
        }
        let ix = &self.work.base.names;
        self.work.names.add(name, ix.dictionary(), ix.extensions())
    }

    /// Whether a folder exists in the working state.
    pub(crate) fn exists(&self, folder: FolderId) -> bool {
        self.work.tree.dir.get(folder).is_some()
    }

    /// Where the living entry with this parent and name is, and what it holds. Looks in the
    /// pending table, then each run newest first, then the base.
    fn locate(&self, parent: FolderId, id: u32) -> Option<(Loc, Found)> {
        if let Some(p) = self.pending.get(&(parent, id)) {
            return Some((Loc::Pending, p.found()));
        }
        let e = self.work.tree.dir.get(parent)?;
        // A folder created in this batch has rows only in the pending table, and a name added
        // in this batch is in no run and not in the base.
        if e.pos == UNPLACED || !self.work.names.is_settled(id) {
            return None;
        }
        let names = &self.work.names;
        let rank = |n: u32| names.rank(n);
        for (k, (run, dead)) in self.work.runs.iter().enumerate().rev() {
            if let Some(r) = run.find(e.pos, id, &rank) {
                if !dead.get(r) {
                    let at = RowRef::Run(k as u32, r);
                    return Some((Loc::Row(at), self.work.row(at).1));
                }
            }
        }
        let (s, a, b) = self.work.view().layout().run(e.pos)?;
        let seg = &self.work.base.segments[s];
        let i = seg
            .name_ids
            .range(a as usize, b as usize)
            .binary_search_by_key(&rank(id), |&d| rank(d))
            .ok()? as u32;
        if self.work.dead[s].get(a + i) {
            return None;
        }
        let at = RowRef::Base(s as u32, a + i);
        Some((Loc::Row(at), self.work.row(at).1))
    }

    /// Mark a living row gone. A pending row is dropped.
    fn kill(&mut self, parent: FolderId, id: u32, loc: Loc) {
        match loc {
            Loc::Pending => {
                self.pending.remove(&(parent, id));
            }
            Loc::Row(RowRef::Base(s, r)) => {
                self.work.dead[s as usize].set(r);
            }
            Loc::Row(RowRef::Run(k, r)) => {
                self.work.runs[k as usize].1.set(r);
            }
        }
    }

    /// Add `delta` bytes, modulo 2^64 (see `FolderSizes::add_up`), to the total of `folder` and
    /// of every folder above it.
    fn grow(&mut self, folder: FolderId, delta: u64) {
        let dir = &self.work.tree.dir;
        if let Some(sizes) = self.work.sizes.as_mut() {
            sizes.add_up(folder, delta, |f| dir.get(f).map(|e| e.parent));
        }
    }

    /// The total of a living folder in the working state.
    fn total(&self, folder: FolderId) -> u64 {
        self.work.sizes.as_ref().map_or(0, |s| s.get(folder))
    }

    fn count(&mut self, id: u32, delta: i64) {
        *self.net.entry(id).or_insert(0) += delta;
    }

    /// Record the entry's new state. `loc` is where its living row is now, if it has one; that
    /// row is replaced, and a pending row is overwritten.
    fn record(&mut self, parent: FolderId, id: u32, loc: Option<Loc>, p: Pending) {
        match loc {
            Some(Loc::Pending) => {}
            Some(at) => self.kill(parent, id, at),
            None => self.count(id, 1),
        }
        self.pending.insert((parent, id), p);
        self.changed = true;
    }

    /// Remove an entry's living row, and for a folder everything beneath it.
    fn remove_at(&mut self, parent: FolderId, id: u32, loc: Loc, found: Found) {
        match found.folder {
            Some(f) => {
                let gone = self.total(f);
                self.remove_beneath(f);
                self.grow(parent, gone.wrapping_neg());
            }
            None => self.grow(parent, found.size.wrapping_neg()),
        }
        self.kill(parent, id, loc);
        self.count(id, -1);
        self.changed = true;
    }

    /// The segments and the working tree.
    fn layout(&self) -> Layout<'_> {
        Layout {
            segs: &self.work.base.segments,
            tree: &self.work.tree,
        }
    }

    /// Base rows of `len` positions from `p`: what the order map needs when it splits a piece.
    fn rows_fn(&self) -> impl Fn(u64, u32) -> u32 {
        let base = self.work.base.clone();
        move |p: u64, len: u32| match place_of(p) {
            NEW => 0,
            s => {
                let seg = &base.segments[s as usize];
                let i = number_of(p) as usize;
                seg.first_row.get(i + len as usize) - seg.first_row.get(i)
            }
        }
    }

    /// The stretch of tree order of a placed folder.
    fn stretch(&self, folder: FolderId) -> (u64, u64) {
        self.layout()
            .stretch(folder, true)
            .expect("a living folder with a place")
    }

    /// Remove everything beneath a folder, and the folder's own record. Its own row is the
    /// caller's. Every row beneath is marked dead range by range: the base rows of each range,
    /// in each run the rows keyed by positions in it, and the pending rows of its folders.
    fn remove_beneath(&mut self, folder: FolderId) {
        self.place_new();
        let (s, e) = self.stretch(folder);
        let ranges: Vec<(u64, u32)> = self
            .work
            .tree
            .order
            .ranges(s, e)
            .map(|r| (r.pos, r.len))
            .collect();
        let base = self.work.base.clone();
        let mut gone: Vec<u32> = Vec::new();
        for &(p, len) in &ranges {
            if place_of(p) != NEW {
                let sg = place_of(p) as usize;
                let seg = &base.segments[sg];
                let i = number_of(p) as usize;
                for r in seg.first_row.get(i)..seg.first_row.get(i + len as usize) {
                    if self.work.dead[sg].set(r) {
                        gone.push(seg.name_ids.get(r as usize));
                    }
                }
            }
            for (run, dead) in self.work.runs.iter_mut() {
                for r in run.rows_in(p, p + len as u64) {
                    if dead.set(r) {
                        gone.push(run.name[r as usize]);
                    }
                }
            }
            for k in 0..len as u64 {
                let id = self.layout().id_at(p + k);
                let keys: Vec<(FolderId, u32)> = self
                    .pending
                    .range((id, 0)..=(id, u32::MAX))
                    .map(|(&key, _)| key)
                    .collect();
                for key in keys {
                    self.pending.remove(&key);
                    gone.push(key.1);
                }
                self.work.tree.dir.set(id, DirEntry::FREE);
                self.work.listed.set(id, None);
                if let Some(sizes) = self.work.sizes.as_mut() {
                    sizes.set(id, 0);
                }
            }
        }
        for id in gone {
            self.count(id, -1);
        }
        let rows = self.rows_fn();
        self.work.tree.order.cut(s, e, &rows);
    }

    /// How many folders lie above a folder.
    fn depth(&self, mut f: FolderId) -> u32 {
        let mut d = 0;
        while let Some(e) = self.work.tree.dir.get(f).filter(|e| e.parent != NONE) {
            f = e.parent;
            d += 1;
        }
        d
    }

    /// Where a folder named `name` goes among the children of the placed folder `parent`: just
    /// before the first placed child folder whose name sorts after `name` in dictionary order,
    /// or at the end of the parent's stretch if there is none. A parent's child folders follow
    /// one another in name order, so the first of them by name is the first by place.
    fn destination(&self, parent: FolderId, name: &[u8]) -> u64 {
        let order = &self.work.tree.order;
        let placed = |f: FolderId| {
            self.work
                .tree
                .dir
                .get(f)
                .and_then(|e| order.locate(e.pos))
                .map(|l| l.place)
        };
        let after = |n: u32| cmp_folded(&self.work.name(n), name) == Ordering::Greater;
        let mut best: Option<u64> = None;
        let mut offer = |p: Option<u64>| {
            if let Some(p) = p {
                best = Some(best.map_or(p, |b| b.min(p)));
            }
        };
        let e = self.work.tree.dir.get(parent).expect("a living parent");
        if let Some((sg, a, b)) = self.layout().run(e.pos) {
            let seg = &self.work.base.segments[sg];
            let i = seg.dir_rows.below(a);
            let j = seg.dir_rows.below(b);
            let rows = seg.dir_rows.range(i, j);
            let k = rows.partition_point(|&r| !after(seg.name_ids.get(r as usize)));
            let ids = (i + k..j).map(|x| seg.dir_ids.get(x));
            for (&r, f) in rows[k..].iter().zip(ids) {
                if !self.work.dead[sg].get(r) {
                    if let Some(p) = placed(f) {
                        offer(Some(p));
                        break;
                    }
                }
            }
        }
        for (run, dead) in &self.work.runs {
            let rows = run.rows_of(e.pos);
            let names = &run.name[rows.start as usize..rows.end as usize];
            let k = rows.start + names.partition_point(|&n| !after(n)) as u32;
            for r in k..rows.end {
                if run.is_dir(r) && !dead.get(r) {
                    if let Some(p) = placed(run.folder[r as usize]) {
                        offer(Some(p));
                        break;
                    }
                }
            }
        }
        for (&(_, n), p) in self.pending.range((parent, 0)..=(parent, u32::MAX)) {
            if p.is_dir && after(n) {
                offer(placed(p.folder));
            }
        }
        best.unwrap_or_else(|| self.stretch(parent).1)
    }

    /// Every destination under `parent` at once, for placing many new folders there: the
    /// parent's placed child folders sorted by name, each with the least place among it and the
    /// folders after it, and the end of the parent's stretch. Equivalence: `dest_in` of this
    /// table and a name equals `destination(parent, name)`.
    fn destinations(&self, parent: FolderId) -> Destinations {
        let order = &self.work.tree.order;
        let placed = |f: FolderId| {
            self.work
                .tree
                .dir
                .get(f)
                .and_then(|e| order.locate(e.pos))
                .map(|l| l.place)
        };
        let mut v: Vec<(u32, u64)> = Vec::new();
        let e = self.work.tree.dir.get(parent).expect("a living parent");
        if let Some((sg, a, b)) = self.layout().run(e.pos) {
            let seg = &self.work.base.segments[sg];
            let i = seg.dir_rows.below(a);
            let j = seg.dir_rows.below(b);
            let ids = (i..j).map(|x| seg.dir_ids.get(x));
            for (&r, f) in seg.dir_rows.range(i, j).iter().zip(ids) {
                if !self.work.dead[sg].get(r) {
                    if let Some(p) = placed(f) {
                        v.push((seg.name_ids.get(r as usize), p));
                    }
                }
            }
        }
        for (run, dead) in &self.work.runs {
            for r in run.rows_of(e.pos) {
                if run.is_dir(r) && !dead.get(r) {
                    if let Some(p) = placed(run.folder[r as usize]) {
                        v.push((run.name[r as usize], p));
                    }
                }
            }
        }
        for (&(_, n), p) in self.pending.range((parent, 0)..=(parent, u32::MAX)) {
            if p.is_dir {
                if let Some(at) = placed(p.folder) {
                    v.push((n, at));
                }
            }
        }
        v.sort_by(|a, b| cmp_folded(&self.work.name(a.0), &self.work.name(b.0)));
        for i in (1..v.len()).rev() {
            v[i - 1].1 = v[i - 1].1.min(v[i].1);
        }
        (v, self.stretch(parent).1)
    }

    /// The destination of a new folder named `name` in a table from `destinations`.
    fn dest_in(&self, table: &Destinations, name: &[u8]) -> u64 {
        let k = table
            .0
            .partition_point(|&(n, _)| cmp_folded(&self.work.name(n), name) != Ordering::Greater);
        table.0.get(k).map_or(table.1, |&(_, p)| p)
    }

    /// Put a file. Refused when the parent does not exist or the name is not a name.
    pub fn put_file(
        &mut self,
        parent: FolderId,
        name: &[u8],
        size: u64,
        modified: i64,
    ) -> Result<Outcome, ChangeError> {
        self.put_file_with(parent, name, size, modified, &Attrs::default())
    }

    /// `put_file`, with the file's optional attributes. Only those the index keeps are kept
    /// (see `Snapshot::attrs`); a file whose kept values are all the same is `Unchanged`.
    pub fn put_file_with(
        &mut self,
        parent: FolderId,
        name: &[u8],
        size: u64,
        modified: i64,
        extra: &Attrs,
    ) -> Result<Outcome, ChangeError> {
        if !self.exists(parent) {
            return Err(ChangeError::NoParent);
        }
        check_name(name)?;
        let extra = self.kept(extra);
        let id = self.name_id_or_add(name);
        let p = Pending {
            is_dir: false,
            size,
            modified,
            folder: NONE,
            extra,
        };
        let mut at = self.locate(parent, id);
        let mut was = 0;
        if let Some((loc, found)) = at {
            if found.is_dir {
                self.remove_at(parent, id, loc, found);
                at = None;
            } else if found == p.found() {
                return Ok(Outcome::Unchanged);
            } else {
                was = found.size;
            }
        }
        self.record(parent, id, at.map(|a| a.0), p);
        self.grow(parent, size.wrapping_sub(was));
        self.log(|| Change::File {
            parent,
            name: name.into(),
            size,
            modified,
            extra,
        });
        Ok(Outcome::Changed)
    }

    /// Put a folder. An existing folder keeps its ID and everything beneath it. Returns the
    /// folder's ID. Refused when the parent does not exist or the name is not a name.
    pub fn put_folder(
        &mut self,
        parent: FolderId,
        name: &[u8],
        modified: i64,
    ) -> Result<FolderId, ChangeError> {
        self.put_folder_with(parent, name, modified, &Attrs::default())
    }

    /// `put_folder`, with the folder's optional attributes. Only those the index keeps are
    /// kept (see `Snapshot::attrs`); a folder whose kept values are all the same is left as
    /// it is.
    pub fn put_folder_with(
        &mut self,
        parent: FolderId,
        name: &[u8],
        modified: i64,
        extra: &Attrs,
    ) -> Result<FolderId, ChangeError> {
        if !self.exists(parent) {
            return Err(ChangeError::NoParent);
        }
        check_name(name)?;
        let extra = self.kept(extra);
        let id = self.name_id_or_add(name);
        let mut at = self.locate(parent, id);
        if let Some((loc, found)) = at {
            match found.folder {
                Some(f) => {
                    let p = Pending {
                        is_dir: true,
                        size: 0,
                        modified,
                        folder: f,
                        extra,
                    };
                    if found != p.found() {
                        self.record(parent, id, Some(loc), p);
                        self.log(|| Change::Folder {
                            parent,
                            name: name.into(),
                            modified,
                            id: f,
                            extra,
                        });
                    }
                    return Ok(f);
                }
                None => {
                    self.remove_at(parent, id, loc, found);
                    at = None;
                }
            }
        }
        debug_assert!(at.is_none());
        let f = self.create_folder(parent, id);
        let p = Pending {
            is_dir: true,
            size: 0,
            modified,
            folder: f,
            extra,
        };
        self.record(parent, id, None, p);
        self.log(|| Change::Folder {
            parent,
            name: name.into(),
            modified,
            id: f,
            extra,
        });
        Ok(f)
    }

    /// The values of `extra` the index keeps.
    fn kept(&self, extra: &Attrs) -> Attrs {
        extra.kept(self.work.base.opt.attrs)
    }

    /// Give a new folder its ID and record; it is placed in the order map later.
    fn create_folder(&mut self, parent: FolderId, name: u32) -> FolderId {
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).expect("folder IDs run out");
        self.work.tree.dir.set(
            id,
            DirEntry {
                pos: UNPLACED,
                parent,
                name,
            },
        );
        self.unplaced.push(id);
        if let Some(sizes) = self.work.sizes.as_mut() {
            sizes.set(id, 0);
        }
        id
    }

    /// Remove an entry, and for a folder everything beneath it. Never refused: removing what is
    /// not there does nothing.
    pub fn remove(&mut self, parent: FolderId, name: &[u8]) -> Outcome {
        let Some(id) = self.name_id(name) else {
            return Outcome::Unchanged;
        };
        match self.locate(parent, id) {
            None => Outcome::Unchanged,
            Some((loc, found)) => {
                self.remove_at(parent, id, loc, found);
                self.log(|| Change::Remove {
                    parent,
                    name: name.into(),
                });
                Outcome::Changed
            }
        }
    }

    /// Move or rename an entry. Whatever was at the new place is removed first. Refused when the
    /// new name is not a name, the entry does not exist, the new parent does not exist, a folder
    /// would move into itself, or the new place holds a folder the entry lies beneath.
    pub fn rename(
        &mut self,
        parent: FolderId,
        name: &[u8],
        to: FolderId,
        to_name: &[u8],
    ) -> Result<Outcome, ChangeError> {
        check_name(to_name)?;
        let id = self.name_id(name).ok_or(ChangeError::NoEntry)?;
        let (loc, found) = self.locate(parent, id).ok_or(ChangeError::NoEntry)?;
        if !self.exists(to) {
            return Err(ChangeError::NoParent);
        }
        if let Some(f) = found.folder {
            if self.layout().beneath_plain(to, f) {
                return Err(ChangeError::IntoItself);
            }
        }
        if parent == to && name == to_name {
            return Ok(Outcome::Unchanged);
        }
        let to_id = self.name_id(to_name);
        let target = to_id.and_then(|t| self.locate(to, t));
        if let Some((_, t)) = target {
            if let Some(tf) = t.folder {
                if self.layout().beneath_plain(parent, tf) {
                    return Err(ChangeError::OntoAncestor);
                }
            }
        }
        // Remove whatever is at the new place.
        if let (Some(t), Some((tloc, tfound))) = (to_id, target) {
            self.remove_at(to, t, tloc, tfound);
        }
        if let Some(f) = found.folder {
            self.epoch = next_epoch();
            // Cut the folder's stretch out of tree order, replace its own row, and paste the
            // stretch where its new name puts it under the new parent. Nothing beneath it is
            // touched.
            self.place_new();
            let (s, e) = self.stretch(f);
            let rows = self.rows_fn();
            let pieces = self.work.tree.order.cut(s, e, &rows);
            let (loc, found) = self
                .locate(parent, id)
                .expect("the folder's own row is still there");
            self.kill(parent, id, loc);
            self.count(id, -1);
            // The folder's total leaves the folders above it and joins those above its new place.
            let moved = self.total(f);
            self.grow(parent, moved.wrapping_neg());
            let to_id = self.name_id_or_add(to_name);
            let pos = self.work.tree.dir.get(f).expect("a living folder").pos;
            self.work.tree.dir.set(
                f,
                DirEntry {
                    pos,
                    parent: to,
                    name: to_id,
                },
            );
            self.grow(to, moved);
            let dest = self.destination(to, to_name);
            self.work.tree.order.paste(dest, pieces, &rows);
            let p = Pending {
                is_dir: true,
                size: found.size,
                modified: found.modified,
                folder: f,
                extra: found.extra,
            };
            self.record(to, to_id, None, p);
            self.log(|| Change::Rename {
                parent,
                name: name.into(),
                to,
                to_name: to_name.into(),
            });
            return Ok(Outcome::Changed);
        }
        self.kill(parent, id, loc);
        self.count(id, -1);
        self.grow(parent, found.size.wrapping_neg());
        self.grow(to, found.size);
        let to_id = self.name_id_or_add(to_name);
        let p = Pending {
            is_dir: false,
            size: found.size,
            modified: found.modified,
            folder: NONE,
            extra: found.extra,
        };
        self.record(to, to_id, None, p);
        self.log(|| Change::Rename {
            parent,
            name: name.into(),
            to,
            to_name: to_name.into(),
        });
        Ok(Outcome::Changed)
    }

    /// The entry with this parent and name in the working state.
    pub fn find(&self, parent: FolderId, name: &[u8]) -> Option<Found> {
        let id = self.name_id(name)?;
        self.locate(parent, id).map(|(_, f)| f)
    }

    /// A folder's children in the working state, in name order.
    pub fn children(&self, parent: FolderId) -> Option<Vec<(Vec<u8>, Found)>> {
        if !self.exists(parent) {
            return None;
        }
        let mut out: Vec<(Vec<u8>, Found)> = Vec::new();
        for (id, at) in self.work.living_rows(parent) {
            if !self.pending.contains_key(&(parent, id)) {
                out.push((self.work.name(id).to_vec(), self.work.row(at).1));
            }
        }
        for (&(_, id), p) in self.pending.range((parent, 0)..=(parent, u32::MAX)) {
            out.push((self.work.name(id).to_vec(), p.found()));
        }
        out.sort_by(|a, b| crate::fold::cmp_folded(&a.0, &b.0));
        Some(out)
    }

    /// Make folder `parent` hold exactly `listing`: put every listed child, then remove every
    /// child the listing does not have, as if by `put_folder_with` or `put_file_with` for each
    /// child in listing order and then `remove` for each other child in name order. A child
    /// refused (a name the index cannot hold) is left out, and keeps no entry of that name
    /// from removal; none can have one. Returns the folder ID of each listed child that is a
    /// folder.
    ///
    /// Only the children that differ cost a change: the listing, sorted, is compared with the
    /// folder's children in one pass, so a child already as listed costs a comparison, not a
    /// name lookup and a search. Does nothing when `parent` does not exist.
    pub fn sync_children(
        &mut self,
        parent: FolderId,
        listing: &[ListedChild<'_>],
    ) -> Vec<Option<FolderId>> {
        let mut out = vec![None; listing.len()];
        if !self.exists(parent) {
            return out;
        }
        let mut order: Vec<u32> = (0..listing.len() as u32).collect();
        order.sort_by(|&a, &b| cmp_folded(listing[a as usize].name, listing[b as usize].name));
        if order
            .windows(2)
            .any(|w| listing[w[0] as usize].name == listing[w[1] as usize].name)
        {
            // A name listed twice: put each in turn, as the definition says.
            return self.sync_each(parent, listing);
        }
        // What the folder holds now, in name order: its living rows, with pending states in
        // place of the rows they replace.
        let pending: Vec<(u32, Found)> = self
            .pending
            .range((parent, 0)..=(parent, u32::MAX))
            .map(|(&(_, id), p)| (id, p.found()))
            .collect();
        let mut held: Vec<(u32, Found)> = self
            .work
            .living_rows(parent)
            .into_iter()
            .filter(|(id, _)| pending.is_empty() || !self.pending.contains_key(&(parent, *id)))
            .map(|(id, at)| (id, self.work.row(at).1))
            .collect();
        if !pending.is_empty() {
            held.extend(pending);
            // Names added since the last publish have no rank yet: order by the bytes.
            held.sort_by(|a, b| cmp_folded(&self.work.name(a.0), &self.work.name(b.0)));
        }
        let mut put = vec![false; listing.len()];
        let mut gone: Vec<Vec<u8>> = Vec::new();
        let (mut i, mut j) = (0, 0);
        while i < order.len() || j < held.len() {
            let k = order.get(i).map(|&k| k as usize);
            let ord = match (k, held.get(j)) {
                (Some(k), Some(&(id, _))) => cmp_folded(listing[k].name, &self.work.name(id)),
                (Some(_), None) => Ordering::Less,
                _ => Ordering::Greater,
            };
            match ord {
                Ordering::Less => {
                    put[k.expect("a listed child")] = true;
                    i += 1;
                }
                Ordering::Greater => {
                    gone.push(self.work.name(held[j].0).to_vec());
                    j += 1;
                }
                Ordering::Equal => {
                    let k = k.expect("a listed child");
                    let child = &listing[k];
                    let found = held[j].1;
                    // What `put_folder_with` and `put_file_with` answer without a change: the
                    // kept attribute values count as much as the others.
                    let extra = self.kept(&child.extra);
                    let same = if child.is_dir {
                        found.folder.is_some()
                            && found.modified == child.modified
                            && found.size == 0
                            && found.extra == extra
                    } else {
                        !found.is_dir
                            && found.size == child.size
                            && found.modified == child.modified
                            && found.extra == extra
                    };
                    if same {
                        out[k] = found.folder;
                    } else {
                        put[k] = true;
                    }
                    i += 1;
                    j += 1;
                }
            }
        }
        for (k, child) in listing.iter().enumerate() {
            if put[k] {
                out[k] = self.put_child(parent, child);
            }
        }
        for name in gone {
            self.remove(parent, &name);
        }
        out
    }

    /// `sync_children` by its definition: a put for each listed child, then a removal for each
    /// child not listed.
    fn sync_each(
        &mut self,
        parent: FolderId,
        listing: &[ListedChild<'_>],
    ) -> Vec<Option<FolderId>> {
        let out: Vec<Option<FolderId>> = listing
            .iter()
            .map(|child| self.put_child(parent, child))
            .collect();
        let keep: std::collections::HashSet<&[u8]> = listing.iter().map(|c| c.name).collect();
        for (name, _) in self.children(parent).unwrap_or_default() {
            if !keep.contains(name.as_slice()) {
                self.remove(parent, &name);
            }
        }
        out
    }

    /// Put one listed child; its folder ID if it is a folder and was not refused.
    fn put_child(&mut self, parent: FolderId, c: &ListedChild<'_>) -> Option<FolderId> {
        if c.is_dir {
            self.put_folder_with(parent, c.name, c.modified, &c.extra)
                .ok()
        } else {
            let _ = self.put_file_with(parent, c.name, c.size, c.modified, &c.extra);
            None
        }
    }

    /// Keep `time` as when the client last listed `folder` itself, or with `None` forget it
    /// (see `Snapshot::listed`). Does nothing for a folder that does not exist. Not a change
    /// to what the index holds: it publishes nothing on its own, and `restart` drops it with
    /// the changes since the last publish.
    pub fn set_listed(&mut self, folder: FolderId, time: Option<i64>) {
        if self.exists(folder) {
            self.listed_moved |= self.work.listed.set(folder, time);
        }
    }

    /// Forget the listed times of `top` and of every folder beneath it.
    pub fn forget_listed_under(&mut self, top: FolderId) {
        let dir = &self.work.tree.dir;
        let beneath = |&f: &FolderId| {
            let up = |&f: &FolderId| dir.get(f).map(|e| e.parent).filter(|&p| p != NONE);
            std::iter::successors(Some(f), up).any(|f| f == top)
        };
        let all: Vec<FolderId> = self.work.listed.folders().filter(beneath).collect();
        for f in all {
            self.set_listed(f, None);
        }
    }

    /// Publish the listed times set since the last publish, if any changed, though nothing the
    /// index holds did: what a long check of a share found unchanged is then saved too, and the
    /// next start does not list it again.
    pub fn publish_listed(&mut self) {
        self.changed |= self.listed_moved;
    }

    /// Forget every listed time and record `full` as the last full listing: from here on a time
    /// kept is of a listing after `full.began`, so whoever lists the folders without one has
    /// listed every folder since then, over as many runs as that takes and whichever fail.
    pub fn restart_full_listing(&mut self, full: crate::FullListing) {
        self.work.listed = crate::listed::ListedTimes::default();
        self.set_full_listing(Some(full));
        self.changed = true;
    }

    /// Record the client's last listing of every share folder (`Snapshot::full_listing`).
    /// Unlike `set_listed` it publishes: the record is never logged, so a publish of it alone
    /// is saved as a checkpoint, and the next start finds it. Setting what is there already
    /// does nothing.
    pub fn set_full_listing(&mut self, full: Option<crate::FullListing>) {
        if self.work.listed.full != full {
            self.work.listed.full = full;
            self.changed = true;
        }
    }

    /// The client's last full listing, in the working state.
    pub fn full_listing(&self) -> Option<crate::FullListing> {
        self.work.listed.full
    }

    /// The time kept for `folder` by `set_listed`, in the working state.
    pub fn listed(&self, folder: FolderId) -> Option<i64> {
        self.work.listed.get(folder)
    }

    /// Whether `folder` is a living folder named `name` in `parent`, in the working state: a
    /// cheap check that a folder ID kept from an earlier change still means that folder.
    pub fn is_folder_at(&self, folder: FolderId, parent: FolderId, name: &[u8]) -> bool {
        self.work
            .tree
            .dir
            .get(folder)
            .is_some_and(|e| e.parent == parent && e.name != NONE && self.work.name(e.name) == name)
    }

    /// The names from the root down to living folder `folder`, in the working state.
    pub(crate) fn folder_path(&self, folder: FolderId) -> Option<Vec<Vec<u8>>> {
        self.exists(folder).then(|| self.work.folder_names(folder))
    }

    /// The folder reached from the root through these names, in the working state.
    pub fn resolve(&self, components: &[&[u8]]) -> Option<FolderId> {
        let mut folder = ROOT;
        for name in components {
            folder = self.find(folder, name)?.folder?;
        }
        Some(folder)
    }

    /// Whether changes were recorded since the last publish, so that the next `publish` makes a
    /// new snapshot. An item run on the writer thread can use it to learn whether the changes
    /// queued before it are already out.
    pub fn has_unpublished(&self) -> bool {
        self.changed
    }

    /// Freeze the working state into a snapshot. `None` when nothing changed since the last
    /// publish.
    pub fn publish(&mut self) -> Option<Arc<Snapshot>> {
        if !self.changed {
            return None;
        }
        // 1. Place the batch's new folders.
        self.place_new();
        // 2. The pending table becomes a run, with new names in their order.
        self.work.names.settle();
        let rows: Vec<RunRow> = self
            .pending
            .iter()
            .map(|(&(parent, name), p)| RunRow {
                parent: self.work.tree.dir.get(parent).expect("a living parent").pos,
                name,
                is_dir: p.is_dir,
                size: p.size,
                modified: p.modified,
                folder: p.folder,
                extra: p.extra,
            })
            .collect();
        self.pending.clear();
        if !rows.is_empty() {
            let names = &self.work.names;
            let opt = &self.work.base.opt;
            let run = Run::build(rows, &|n| names.rank(n), opt.block_rows, opt.attrs);
            let bits = Bits::new(run.len(), self.work.base.opt.bitmap_rows);
            self.work.runs.push((Arc::new(run), bits));
        }
        // 3. Net count changes.
        let mut net: Vec<(u32, i64)> = self.net.drain().filter(|&(_, d)| d != 0).collect();
        net.sort_unstable();
        let folder_net = self.work.tree.dir.take_journal();
        let w = &mut self.work;
        let names = AllNames {
            base: &w.base.names,
            new: &w.names,
        };
        w.counts.apply(&net, &names);
        w.counts.apply_folders(&folder_net, &names);
        // 4. Merge runs by the rule.
        self.merge_runs();
        // 5. A new version.
        self.work.version += 1;
        self.changed = false;
        self.listed_moved = false;
        let snapshot = Arc::new(self.work.clone());
        #[cfg(debug_assertions)]
        if let Err(why) = crate::validate::validate_snapshot(&snapshot) {
            panic!("publish produced an invalid snapshot: {why}");
        }
        self.last = snapshot.clone();
        Some(snapshot)
    }

    /// Keep `mark` with the state from here on: the next published snapshot carries it, and
    /// it is saved and restored with that state. The index never reads it. Unchanged when the
    /// mark is the same, or when this writer has restarted (see `restart`): the mark it
    /// had stays. A mark longer than `MAX_MARK` is cut to it.
    pub fn set_mark(&mut self, mark: &[u8]) -> Outcome {
        let mark = &mark[..mark.len().min(MAX_MARK)];
        if self.marks_off || self.work.mark.as_deref() == Some(mark) {
            return Outcome::Unchanged;
        }
        self.work.mark = Some(Arc::from(mark));
        self.changed = true;
        self.log(|| Change::Mark(Box::from(mark)));
        Outcome::Changed
    }

    /// How many merges and dictionary rewrites this writer has done.
    pub fn merges(&self) -> u64 {
        self.merges
    }

    /// Whether a segment merge is due: the delta holds `merge_rows` rows, or the order map
    /// holds `merge_pieces` more pieces than there are segments. Counts the published state.
    pub fn merge_due(&self) -> bool {
        let w = &self.work;
        crate::merge::delta_rows(w) >= self.opt.merge_rows as u64
            || w.tree.order.pieces() >= w.base.segments.len() + self.opt.merge_pieces
    }

    /// Whether the runs hold `times` as many rows as make a merge due. Dead rows do not count:
    /// a part of a merge leaves its own in segments it did not use up.
    pub(crate) fn is_flooded(&self, times: usize) -> bool {
        let runs = self.work.runs.iter();
        let rows: u64 = runs.map(|(r, d)| (r.len() - d.count()) as u64).sum();
        rows >= (self.opt.merge_rows as u64).saturating_mul(times as u64)
    }

    /// Whether a dictionary rewrite is due: at least `rewrite_names` new names, at least one for
    /// every sixteen names of the dictionary, and twice as many as when a rewrite last failed.
    pub fn rewrite_due(&self) -> bool {
        let new = self.work.names.len() as usize;
        new >= self.opt.rewrite_names.max(self.rewrite_failed * 2)
            && new * 16 >= self.work.base.names.dictionary().names()
    }

    /// Merge the delta into the base: every segment that changed and every folder created since
    /// the last merge are written into new segments, and the rest are kept. Changes not yet
    /// published are published first. Returns the merged snapshot, some versions later (one for
    /// each part, see `merge_part`), or `None` when there was nothing to merge. Entries, folder
    /// IDs and name IDs are unchanged.
    pub fn merge(&mut self) -> Option<Arc<Snapshot>> {
        self.merging = None;
        self.merge_part()?;
        while self.merging() {
            self.merge_part();
        }
        Some(self.last.clone())
    }

    /// The next part of a merge, the first when none is under way: about `merge_segments`
    /// segments written, the rest of the delta left as it is. Returns the snapshot after it, one
    /// version later, with the same entries; `None` when nothing is left to write, which ends
    /// the merge. A caller that hands each snapshot to its readers, and lets the one before go,
    /// holds those few segments beside the index, however many the merge writes. Changes may
    /// come between the parts: those to a segment written already wait for the next merge.
    pub fn merge_part(&mut self) -> Option<Arc<Snapshot>> {
        self.publish();
        let under_way = self.merging.take();
        let opt = &self.work.base.opt;
        let rows = opt.segment_rows.saturating_mul(self.opt.merge_segments);
        let began = under_way.unwrap_or_else(|| Began::at(&self.work));
        let part = crate::merge::merge_part(&self.work, began, rows)
            .expect("a merged segment's columns fit, as the old ones did")?;
        self.merges += u64::from(under_way.is_none());
        self.merging = part.next;
        Some(self.continue_from(part.snapshot))
    }

    /// Whether a merge is under way: `merge_part` wrote a part of it that is not the last.
    pub fn merging(&self) -> bool {
        self.merging.is_some()
    }

    /// Rewrite the dictionary: build the base afresh from the living entries, so that new names
    /// join the dictionary and names with no entry leave it. Every folder keeps its ID; name IDs
    /// change. Changes not yet published are published first. Returns the new snapshot, one
    /// version later.
    pub fn rewrite_dictionary(&mut self) -> Result<Arc<Snapshot>, crate::BuildError> {
        self.publish();
        let rewritten = crate::merge::rewrite_names(&self.work);
        #[cfg(test)]
        let rewritten = {
            self.rewrites_tried += 1;
            rewritten.and_then(|s| match self.fail_rewrites {
                true => Err(crate::BuildError::TooLarge),
                false => Ok(s),
            })
        };
        self.rewrite_failed = match rewritten {
            Ok(_) => 0,
            Err(_) => self.work.names.len() as usize,
        };
        let next = rewritten?;
        // The rewritten snapshot has a new dictionary, whose lazy tables (the three-byte and
        // type-class counts) start unbuilt. Build them here, before it is published, when the
        // snapshot it replaces had them: queries read that one meanwhile, and never meet a
        // snapshot that counts the type tabs by a pass over every name.
        if self.work.counts.classes.built() {
            next.warm();
        }
        self.merges += 1;
        self.merging = None;
        Ok(self.continue_from(next))
    }

    /// Go on with `base` in place of the base of the last snapshot published: the same
    /// entries, laid out otherwise (segments the store moved to disk after saving them). The
    /// snapshot returned is the last one on the new base, with the same version, for the
    /// caller to publish so that readers let the old base go. `None` when changes were made
    /// since the last publish or the working base is not the published one: nothing changes.
    pub(crate) fn swap_base(&mut self, base: Arc<crate::base::Base>) -> Option<Arc<Snapshot>> {
        if self.changed || !Arc::ptr_eq(&self.work.base, &self.last.base) {
            return None;
        }
        debug_assert_eq!(base.segments.len(), self.work.base.segments.len());
        self.work.base = base.clone();
        let mut last = (*self.last).clone();
        last.base = base;
        self.last = Arc::new(last);
        Some(self.last.clone())
    }

    /// Carry on from a snapshot a merge made of the last one published: every folder keeps its
    /// ID and its path.
    fn continue_from(&mut self, mut next: Snapshot) -> Arc<Snapshot> {
        #[cfg(debug_assertions)]
        if let Err(why) = crate::validate::validate_snapshot(&next) {
            panic!("a merge produced an invalid snapshot: {why}");
        }
        debug_assert!(next.tree.dir.ids() >= self.next_id);
        debug_assert!(!self.changed && self.pending.is_empty() && self.unplaced.is_empty());
        // The directory keeps its length, so that a writer rebuilt from this snapshot (after a
        // restart, or replaying the log at start-up) gives new folders the IDs this one does.
        if next.tree.dir.ids() < self.next_id {
            next.tree
                .dir
                .set(self.next_id - 1, crate::tree::DirEntry::FREE);
        }
        // Of the folders that went since the last merge nothing is kept but that their IDs were
        // given (their records: `Directory::drop_free`).
        next.listed.drop_empty();
        if let Some(sizes) = &mut next.sizes {
            sizes.drop_empty();
        }
        self.last = Arc::new(next.clone());
        self.work = next;
        if let Some(j) = &mut self.journal {
            j.clear();
        }
        self.last.clone()
    }

    /// Give every folder created since the last placing a position and a piece. A folder whose
    /// parent is placed is a top; beneath a top are only folders created since. Each top and
    /// its subtree, depth first with children in name order, take consecutive positions in the
    /// new-folder table, and the tops are pasted at their destinations from the last to the
    /// first, so that an earlier destination does not move. At one destination, the tops whose
    /// parent lies deeper come first: their parent's stretch ends there inside the other's.
    fn place_new(&mut self) {
        if self.unplaced.is_empty() {
            return;
        }
        let dir = &self.work.tree.dir;
        let fresh: Vec<FolderId> = std::mem::take(&mut self.unplaced)
            .into_iter()
            .filter(|&id| dir.get(id).is_some_and(|e| e.pos == UNPLACED))
            .collect();
        let name_of = |id: FolderId| self.work.name(dir.get(id).expect("living").name);
        let mut kids: HashMap<FolderId, Vec<FolderId>> = HashMap::new();
        let mut tops: Vec<(u64, u32, FolderId)> = Vec::new();
        // Each placed parent's destinations, found once for all its new folders.
        let mut tables: HashMap<FolderId, (Destinations, u32)> = HashMap::new();
        for &id in &fresh {
            let parent = dir.get(id).expect("living").parent;
            if dir.get(parent).expect("a living parent").pos == UNPLACED {
                kids.entry(parent).or_default().push(id);
            } else {
                let (table, depth) = tables
                    .entry(parent)
                    .or_insert_with(|| (self.destinations(parent), self.depth(parent)));
                let dest = self.dest_in(table, &name_of(id));
                debug_assert_eq!(dest, self.destination(parent, &name_of(id)));
                tops.push((dest, *depth, id));
            }
        }
        for v in kids.values_mut() {
            v.sort_by(|&a, &b| cmp_folded(&name_of(a), &name_of(b)));
        }
        tops.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then(b.1.cmp(&a.1))
                .then_with(|| cmp_folded(&name_of(a.2), &name_of(b.2)))
        });
        // Positions, depth first from each top.
        let mut groups: Vec<(u64, u32, u32)> = Vec::new();
        for &(dest, _, top) in &tops {
            let start = self.work.tree.new_folders.len() as u32;
            let mut stack = vec![top];
            while let Some(f) = stack.pop() {
                let n = self.work.tree.new_folders.len() as u32;
                self.work.tree.new_folders.push(f);
                let mut e = self.work.tree.dir.get(f).expect("living");
                e.pos = pos(NEW, n);
                self.work.tree.dir.set(f, e);
                if let Some(v) = kids.get(&f) {
                    stack.extend(v.iter().rev());
                }
            }
            let len = self.work.tree.new_folders.len() as u32 - start;
            match groups.last_mut() {
                Some(g) if g.0 == dest && g.1 + g.2 == start => g.2 += len,
                _ => groups.push((dest, start, len)),
            }
        }
        let rows = self.rows_fn();
        for &(dest, start, len) in groups.iter().rev() {
            let piece = Piece {
                pos: pos(NEW, start),
                len,
                rows: 0,
            };
            self.work.tree.order.paste(dest, vec![piece], &rows);
        }
    }

    /// Runs below the floor are merged together; above it, a run is merged into the one
    /// beneath while it holds at least `1 / ratio` of that one's living rows. Deletions shrink
    /// older runs too, so every neighbouring pair is looked at, newest first, until none
    /// qualifies. A run with no living row is dropped.
    fn merge_runs(&mut self) {
        let living = |r: &(Arc<Run>, Bits)| (r.0.len() - r.1.count()) as usize;
        self.work.runs.retain(|r| living(r) > 0);
        'again: loop {
            for i in (1..self.work.runs.len()).rev() {
                let (a, b) = (living(&self.work.runs[i - 1]), living(&self.work.runs[i]));
                let small = a < self.opt.run_floor && b < self.opt.run_floor;
                if !small && b.saturating_mul(self.opt.run_ratio) < a {
                    continue;
                }
                let top = self.work.runs.remove(i);
                let below = &self.work.runs[i - 1];
                let names = &self.work.names;
                let merged = Run::merge(
                    &[(&below.0, &below.1), (&top.0, &top.1)],
                    &|n| names.rank(n),
                    self.work.base.opt.block_rows,
                    self.work.base.opt.attrs,
                );
                let bits = Bits::new(merged.len(), self.work.base.opt.bitmap_rows);
                self.work.runs[i - 1] = (Arc::new(merged), bits);
                continue 'again;
            }
            break;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::attr::AttrSet;
    use crate::base::tests::{cut, sample};
    use crate::base::{Base, BuildOptions};
    use crate::validate::validate_snapshot;

    /// An entry as `dump` gives it: path, folder flag, size, modified time.
    pub(crate) type Dumped = (String, bool, u64, i64);

    /// Every entry of the working state, depth first, as path and attributes. Folder IDs are
    /// left out, so that two states with the same entries compare equal.
    pub(crate) fn dump(w: &Writer) -> Vec<Dumped> {
        let mut out = Vec::new();
        let mut stack: Vec<(FolderId, String)> = vec![(ROOT, String::new())];
        while let Some((f, prefix)) = stack.pop() {
            let mut kids = w.children(f).expect("a living folder");
            kids.reverse();
            for (name, found) in kids {
                let path = format!("{prefix}{}", String::from_utf8_lossy(&name));
                out.push((path.clone(), found.is_dir, found.size, found.modified));
                if let Some(c) = found.folder {
                    stack.push((c, format!("{path}/")));
                }
            }
        }
        out.sort();
        out
    }

    /// The kept attributes of the entry at `path`, read from a snapshot and from the writer.
    fn attrs_at(w: &Writer, s: &Snapshot, path: &[&str]) -> Attrs {
        let (name, parents) = path.split_last().unwrap();
        let parents: Vec<&[u8]> = parents.iter().map(|p| p.as_bytes()).collect();
        let folder = s.folder_by_path(&parents).expect("a folder");
        let hit = s.lookup(folder, name.as_bytes()).expect("an entry");
        let extra = s.entry(hit).unwrap().extra;
        let found = w
            .find(folder, name.as_bytes())
            .expect("the writer has it too");
        assert_eq!(found.extra, extra, "{path:?}");
        extra
    }

    #[test]
    fn attributes_survive_renames_run_merges_segment_merges_and_rewrites() {
        let all = crate::base::tests::ALL_ATTRS;
        let mut opt = cut(4, 2);
        opt.attrs = all;
        let base = Base::build_attrs(&sample(), &vec![Attrs::default(); 12], &opt).unwrap();
        let mut w = Writer::new(&Snapshot::new(Arc::new(base)), WriterOptions::default());
        let docs = w.resolve(&[b"docs"]).unwrap();
        let src = w.resolve(&[b"src"]).unwrap();
        let file = Attrs {
            created: -7,
            accessed: 70,
            owner: 1000,
            flags: Attrs::HIDDEN | Attrs::READONLY,
        };
        let folder = Attrs {
            created: 3,
            accessed: i64::MAX,
            owner: 0,
            flags: Attrs::SYSTEM,
        };
        assert_eq!(
            w.put_file_with(docs, b"h.txt", 1, 1, &file),
            Ok(Outcome::Changed)
        );
        assert_eq!(
            w.put_file_with(docs, b"h.txt", 1, 1, &file),
            Ok(Outcome::Unchanged)
        );
        // Only the accessed time differs: a change, recorded.
        let read = Attrs {
            accessed: 71,
            ..file
        };
        assert_eq!(
            w.put_file_with(docs, b"h.txt", 1, 1, &read),
            Ok(Outcome::Changed)
        );
        assert_eq!(w.find(docs, b"h.txt").unwrap().extra, read);
        // An existing folder: the same, for a folder.
        let sub = w.put_folder_with(docs, b"sub", 70, &folder).unwrap();
        assert!(w.has_unpublished());
        let s = w.publish().unwrap();
        assert_eq!(validate_snapshot(&s), Ok(()));
        assert_eq!(w.put_folder_with(docs, b"sub", 70, &folder), Ok(sub));
        assert!(!w.has_unpublished(), "the same values change nothing");
        let folder_read = Attrs {
            accessed: 5,
            ..folder
        };
        assert_eq!(w.put_folder_with(docs, b"sub", 70, &folder_read), Ok(sub));
        assert!(w.has_unpublished(), "a new accessed time is a change");
        // A second publish: the two runs are merged into one (the floor is far above them).
        let s = w.publish().unwrap();
        assert_eq!(validate_snapshot(&s), Ok(()));
        assert_eq!(s.stats().runs, 1);
        assert_eq!(attrs_at(&w, &s, &["docs", "h.txt"]), read);
        assert_eq!(attrs_at(&w, &s, &["docs", "sub"]), folder_read);
        // Renames: the file to another folder, the folder to the root.
        assert_eq!(
            w.rename(docs, b"h.txt", src, b"g.txt"),
            Ok(Outcome::Changed)
        );
        assert_eq!(w.rename(docs, b"sub", ROOT, b"sub2"), Ok(Outcome::Changed));
        let s = w.publish().unwrap();
        assert_eq!(validate_snapshot(&s), Ok(()));
        assert_eq!(attrs_at(&w, &s, &["src", "g.txt"]), read);
        assert_eq!(attrs_at(&w, &s, &["sub2"]), folder_read);
        assert_eq!(attrs_at(&w, &s, &["docs", "a.txt"]), Attrs::default());
        // A segment merge, then a dictionary rewrite.
        let merged = w.merge().expect("the delta is merged");
        assert_eq!(validate_snapshot(&merged), Ok(()));
        assert_eq!(merged.stats().runs, 0);
        assert_eq!(attrs_at(&w, &merged, &["src", "g.txt"]), read);
        assert_eq!(attrs_at(&w, &merged, &["sub2"]), folder_read);
        let rewritten = w.rewrite_dictionary().unwrap();
        assert_eq!(validate_snapshot(&rewritten), Ok(()));
        assert_eq!(attrs_at(&w, &rewritten, &["src", "g.txt"]), read);
        assert_eq!(attrs_at(&w, &rewritten, &["sub2"]), folder_read);
        assert_eq!(
            attrs_at(&w, &rewritten, &["sub2", "deep.rs"]),
            Attrs::default()
        );
        // A query on them finds them.
        let hidden = crate::rows::RowQuery {
            flags: Some((Attrs::HIDDEN, Attrs::HIDDEN)),
            limit: 10,
            ..Default::default()
        };
        for s in [&merged, &rewritten] {
            let hits = s
                .query(&hidden, &crate::rows::RowOptions::default())
                .unwrap();
            assert_eq!(hits.rows.len(), 1);
            assert_eq!(s.entry(hits.rows[0]).unwrap().name, b"g.txt");
        }
    }

    #[test]
    fn attributes_an_index_does_not_keep_are_neither_kept_nor_a_change() {
        let mut opt = cut(4, 2);
        opt.attrs = AttrSet::ACCESSED;
        let base = Base::build_attrs(&sample(), &vec![Attrs::default(); 12], &opt).unwrap();
        let mut w = Writer::new(&Snapshot::new(Arc::new(base)), WriterOptions::default());
        let docs = w.resolve(&[b"docs"]).unwrap();
        let a = Attrs {
            created: 1,
            accessed: 2,
            owner: 3,
            flags: Attrs::FLAG_BITS | Attrs::ONLINE,
        };
        assert_eq!(
            w.put_file_with(docs, b"a.txt", 10, 100, &a),
            Ok(Outcome::Changed)
        );
        let kept = Attrs {
            accessed: 2,
            ..Attrs::default()
        };
        assert_eq!(w.find(docs, b"a.txt").unwrap().extra, kept);
        let other = Attrs {
            created: 9,
            owner: 9,
            flags: 0,
            ..a
        };
        assert_eq!(
            w.put_file_with(docs, b"a.txt", 10, 100, &other),
            Ok(Outcome::Unchanged)
        );
        let s = w.publish().unwrap();
        assert_eq!(validate_snapshot(&s), Ok(()));
        assert_eq!(attrs_at(&w, &s, &["docs", "a.txt"]), kept);
        // Without attributes, a put with them is the plain put.
        let mut w = writer(4, WriterOptions::default());
        let docs = w.resolve(&[b"docs"]).unwrap();
        assert_eq!(
            w.put_file_with(docs, b"a.txt", 10, 100, &a),
            Ok(Outcome::Unchanged)
        );
    }

    pub(crate) fn writer(segment_rows: usize, opt: WriterOptions) -> Writer {
        let base = Base::build(&sample(), &cut(segment_rows, 2)).unwrap();
        Writer::new(&Snapshot::new(Arc::new(base)), opt)
    }

    /// Sibling folders whose byte order differs from dictionary order, created in one batch,
    /// one per batch and by a rename: tree order must follow dictionary order every time.
    #[test]
    fn new_and_renamed_folders_follow_dictionary_order_not_bytes() {
        // Dictionary order: A, a2, b, B1, C, docs, ..., zz. Byte order puts B1 and C before a2.
        let names: [&[u8]; 6] = [b"b", b"A", b"C", b"a2", b"B1", b"zz"];
        for one_batch in [true, false] {
            let mut w = writer(4, WriterOptions::default());
            for n in names {
                w.put_folder(ROOT, n, 1).unwrap();
                // Each new folder holds a file and a folder of its own.
                let f = w.resolve(&[n]).unwrap();
                w.put_file(f, b"in.txt", 1, 1).unwrap();
                w.put_folder(f, b"sub", 1).unwrap();
                if !one_batch {
                    let s = w.publish().unwrap();
                    assert_eq!(validate_snapshot(&s), Ok(()), "{n:?}");
                }
            }
            let s = w.publish();
            if let Some(s) = s {
                assert_eq!(validate_snapshot(&s), Ok(()));
            }
            // A rename that moves a folder between two whose byte order differs.
            let zz = w.resolve(&[b"zz"]).unwrap();
            let docs = w.resolve(&[b"docs"]).unwrap();
            w.rename(ROOT, b"zz", ROOT, b"Bb").unwrap();
            w.rename(ROOT, b"docs", ROOT, b"a1").unwrap();
            // A rename past every sibling folder: its destination is the end of the parent's
            // stretch, after the last sibling's whole subtree.
            w.rename(ROOT, b"A", ROOT, b"zzz").unwrap();
            let s = w.publish().unwrap();
            assert_eq!(validate_snapshot(&s), Ok(()));
            assert_eq!(w.resolve(&[b"Bb"]), Some(zz));
            assert_eq!(w.resolve(&[b"a1"]), Some(docs));
        }
    }

    /// A mark publishes like a change, and merges and dictionary rewrites keep it.
    #[test]
    fn a_mark_is_kept_through_publish_merge_and_rewrite() {
        let mut w = writer(4, WriterOptions::default());
        assert_eq!(w.set_mark(b"one"), Outcome::Changed);
        assert!(w.has_unpublished());
        let s = w.publish().unwrap();
        assert_eq!(s.mark(), Some(&b"one"[..]));
        assert_eq!(w.set_mark(b"one"), Outcome::Unchanged);
        assert!(w.publish().is_none());
        w.put_file(ROOT, b"new.txt", 1, 1).unwrap();
        let s = w.merge().unwrap();
        assert_eq!(s.mark(), Some(&b"one"[..]));
        w.set_mark(b"two");
        let s = w.rewrite_dictionary().unwrap();
        assert_eq!(s.mark(), Some(&b"two"[..]));
        assert_eq!(
            w.restart().last().mark(),
            Some(&b"two"[..]),
            "a restart keeps the mark published"
        );
    }

    /// A dictionary rewrite of a snapshot whose lazy tables are built returns one with them
    /// built, so the type tabs never fall back to a pass over every name after it; one whose
    /// tables are not built stays lazy.
    #[test]
    fn a_rewrite_keeps_the_lazy_tables_built() {
        for warm in [false, true] {
            let base = Base::build(&sample(), &cut(4, 2)).unwrap();
            let first = Snapshot::new(Arc::new(base));
            if warm {
                first.warm();
            }
            let mut w = Writer::new(&first, WriterOptions::default());
            w.put_folder(ROOT, b"fresh.rs", 1).unwrap();
            w.put_file(ROOT, b"new.txt", 1, 1).unwrap();
            let s = w.rewrite_dictionary().unwrap();
            assert_eq!(s.counts.classes.built(), warm);
        }
    }

    /// After a restart the changes it dropped are not in the state, so no later mark may
    /// claim them: marks are refused for the rest of the writer's life, merges included, and
    /// the mark published before stays.
    #[test]
    fn a_restarted_writer_refuses_marks_and_keeps_the_last() {
        let mut w = writer(4, WriterOptions::default());
        w.set_mark(b"one");
        w.publish().unwrap();
        w.put_file(ROOT, b"dropped.txt", 1, 1).unwrap();
        let mut w = w.restart();
        assert!(w.find(ROOT, b"dropped.txt").is_none());
        assert_eq!(w.set_mark(b"two"), Outcome::Unchanged);
        assert!(!w.has_unpublished());
        w.put_file(ROOT, b"new.txt", 1, 1).unwrap();
        let s = w.publish().unwrap();
        assert_eq!(s.mark(), Some(&b"one"[..]));
        let s = w.merge().unwrap();
        assert_eq!(s.mark(), Some(&b"one"[..]));
        assert_eq!(w.set_mark(b"three"), Outcome::Unchanged);
        assert_eq!(w.restart().set_mark(b"three"), Outcome::Unchanged);
        // A writer started afresh from the saved state takes marks again.
        assert_eq!(
            Writer::new(&s, WriterOptions::default()).set_mark(b"three"),
            Outcome::Changed
        );
    }

    #[test]
    fn every_entry_of_the_base_is_found() {
        let w = writer(4, WriterOptions::default());
        let d = dump(&w);
        assert_eq!(d.len(), 12);
        assert!(d.contains(&("docs/sub/deep.rs".to_string(), false, 5, 50)));
        let docs = w.resolve(&[b"docs"]).unwrap();
        assert_eq!(w.resolve(&[b"docs", b"sub"]), Some(2));
        assert_eq!(w.find(docs, b"B.txt").map(|f| f.size), Some(20));
        assert_eq!(w.find(docs, b"b.txt"), None, "names are exact bytes");
        assert_eq!(w.find(ROOT, b"nothing"), None);
        assert_eq!(w.children(99), None);
    }

    #[test]
    fn file_changes_apply_at_once_and_refusals_change_nothing() {
        let mut w = writer(4, WriterOptions::default());
        let docs = w.resolve(&[b"docs"]).unwrap();
        let before = dump(&w);
        assert_eq!(w.put_file(77, b"x", 1, 1), Err(ChangeError::NoParent));
        assert_eq!(w.put_file(docs, b"", 1, 1), Err(ChangeError::EmptyName));
        assert_eq!(
            w.put_file(docs, b"a\0b", 1, 1),
            Err(ChangeError::SeparatorInName)
        );
        assert_eq!(
            w.rename(docs, b"none", ROOT, b"x"),
            Err(ChangeError::NoEntry)
        );
        assert_eq!(
            w.rename(docs, b"a.txt", 77, b"x"),
            Err(ChangeError::NoParent)
        );
        assert_eq!(
            w.rename(docs, b"a.txt", ROOT, b""),
            Err(ChangeError::EmptyName)
        );
        assert_eq!(dump(&w), before);
        assert_eq!(w.publish().map(|s| s.version()), None, "nothing changed");

        // Saying the same thing twice changes nothing.
        assert_eq!(w.put_file(docs, b"a.txt", 10, 100), Ok(Outcome::Unchanged));
        assert_eq!(w.remove(docs, b"absent"), Outcome::Unchanged);
        assert_eq!(w.remove(77, b"a.txt"), Outcome::Unchanged);
        assert_eq!(w.publish().map(|s| s.version()), None);

        assert_eq!(w.put_file(docs, b"a.txt", 11, 101), Ok(Outcome::Changed));
        assert_eq!(w.put_file(docs, b"new.md", 3, 3), Ok(Outcome::Changed));
        assert_eq!(w.put_file(ROOT, b"README", 2, 2), Ok(Outcome::Changed));
        assert_eq!(w.remove(docs, b"B.txt"), Outcome::Changed);
        assert_eq!(
            w.rename(ROOT, b"main.rs", docs, b"moved.rs"),
            Ok(Outcome::Changed)
        );
        let mut want = before.clone();
        want.retain(|e| e.0 != "docs/a.txt" && e.0 != "README" && e.0 != "docs/B.txt");
        want.retain(|e| e.0 != "main.rs");
        want.push(("docs/a.txt".to_string(), false, 11, 101));
        want.push(("docs/new.md".to_string(), false, 3, 3));
        want.push(("README".to_string(), false, 2, 2));
        want.push(("docs/moved.rs".to_string(), false, 7, 400));
        want.sort();
        assert_eq!(dump(&w), want);
        let s = w.publish().expect("changes were made");
        assert_eq!(s.version(), 1);
        assert_eq!(validate_snapshot(&s), Ok(()));
        // The working state after a publish is the snapshot.
        assert_eq!(dump(&Writer::new(&s, WriterOptions::default())), want);
        assert_eq!(dump(&w), want);
    }

    #[test]
    fn a_rename_onto_an_entry_replaces_it() {
        let mut w = writer(100, WriterOptions::default());
        let src = w.resolve(&[b"src"]).unwrap();
        assert_eq!(
            w.rename(src, b"lib.rs", src, b"main.rs"),
            Ok(Outcome::Changed)
        );
        let kids: Vec<(Vec<u8>, u64)> = w
            .children(src)
            .unwrap()
            .into_iter()
            .map(|(n, f)| (n, f.size))
            .collect();
        assert_eq!(kids, vec![(b"main.rs".to_vec(), 8)]);
        assert_eq!(
            w.rename(src, b"main.rs", src, b"main.rs"),
            Ok(Outcome::Unchanged)
        );
        // A file renamed onto the folder it lies beneath is refused.
        let docs = w.resolve(&[b"docs"]).unwrap();
        let sub = w.resolve(&[b"docs", b"sub"]).unwrap();
        assert_eq!(
            w.rename(sub, b"deep.rs", ROOT, b"docs"),
            Err(ChangeError::OntoAncestor)
        );
        assert_eq!(
            w.rename(sub, b"deep.rs", docs, b"sub"),
            Err(ChangeError::OntoAncestor)
        );
        let s = w.publish().unwrap();
        assert_eq!(validate_snapshot(&s), Ok(()));
    }

    #[test]
    fn many_puts_of_one_file_are_one_pending_row() {
        let mut w = writer(100, WriterOptions::default());
        let docs = w.resolve(&[b"docs"]).unwrap();
        for i in 0..10_000u64 {
            w.put_file(docs, b"hot.log", i, i as i64).unwrap();
        }
        assert_eq!(w.pending.len(), 1);
        assert_eq!(w.net.values().sum::<i64>(), 1);
        let s = w.publish().unwrap();
        assert_eq!(s.runs.len(), 1);
        assert_eq!(s.runs[0].0.len(), 1);
        assert_eq!(validate_snapshot(&s), Ok(()));
        // Overwriting a file of the base and then removing it leaves a dead row and no run row.
        w.put_file(docs, b"a.txt", 1, 1).unwrap();
        w.put_file(docs, b"a.txt", 2, 2).unwrap();
        w.remove(docs, b"a.txt");
        assert!(w.pending.is_empty());
        let s = w.publish().unwrap();
        assert_eq!(validate_snapshot(&s), Ok(()));
        assert_eq!(w.find(docs, b"a.txt"), None);
    }

    #[test]
    fn runs_merge_by_the_floor_and_the_ratio() {
        let opt = WriterOptions {
            run_floor: 2,
            run_ratio: 2,
            ..WriterOptions::default()
        };
        let mut w = writer(100, opt);
        let docs = w.resolve(&[b"docs"]).unwrap();
        let mut sizes: Vec<Vec<u32>> = Vec::new();
        for i in 0..40u32 {
            // One new file per batch, or a burst of five.
            let n = if i % 10 == 9 { 5 } else { 1 };
            for j in 0..n {
                w.put_file(docs, format!("f{i}-{j}").as_bytes(), 1, 1)
                    .unwrap();
            }
            let s = w.publish().unwrap();
            assert_eq!(validate_snapshot(&s), Ok(()));
            let living: Vec<u32> = s.runs.iter().map(|r| r.0.len() - r.1.count()).collect();
            // The rule holds between every two neighbours after a publish.
            for pair in living.windows(2) {
                let small = pair[0] < 2 && pair[1] < 2;
                assert!(!small && pair[1] * 2 < pair[0], "{living:?}");
            }
            sizes.push(living);
        }
        let last = sizes.last().unwrap();
        assert_eq!(last.iter().sum::<u32>(), 36 + 4 * 5);
        assert!(last.len() <= 6, "{last:?}");
    }

    #[test]
    fn an_old_snapshot_never_changes() {
        let mut w = writer(4, WriterOptions::default());
        let docs = w.resolve(&[b"docs"]).unwrap();
        let mut kept: Vec<(Arc<Snapshot>, Vec<Dumped>)> = Vec::new();
        for i in 0..30u64 {
            match i % 3 {
                0 => w
                    .put_file(docs, format!("n{i}").as_bytes(), i, 0)
                    .map(|_| ())
                    .unwrap(),
                1 => w
                    .put_file(ROOT, b"main.rs", i, i as i64)
                    .map(|_| ())
                    .unwrap(),
                _ => {
                    w.remove(docs, format!("n{}", i - 2).as_bytes());
                }
            }
            let s = w.publish().unwrap();
            kept.push((s.clone(), dump(&Writer::new(&s, WriterOptions::default()))));
        }
        for (s, d) in &kept {
            assert_eq!(&dump(&Writer::new(s, WriterOptions::default())), d);
            assert_eq!(validate_snapshot(s), Ok(()));
        }
    }

    #[test]
    fn a_rebuilt_writer_continues_identically() {
        let ops = |w: &mut Writer, i: u64| {
            let docs = w.resolve(&[b"docs"]).unwrap();
            let name = format!("{}.zz{}", i % 7, i % 3);
            match i % 4 {
                0 | 1 => {
                    w.put_file(docs, name.as_bytes(), i, i as i64).unwrap();
                }
                2 => {
                    w.remove(docs, name.as_bytes());
                }
                _ => {
                    let _ = w.rename(docs, name.as_bytes(), ROOT, format!("r{i}").as_bytes());
                }
            }
        };
        let mut plain = writer(4, WriterOptions::default());
        let mut rebuilt = writer(4, WriterOptions::default());
        for i in 0..200u64 {
            ops(&mut plain, i);
            ops(&mut rebuilt, i);
            if i % 5 == 4 {
                plain.publish();
                if let Some(s) = rebuilt.publish() {
                    if i % 15 == 14 {
                        rebuilt = Writer::new(&s, WriterOptions::default());
                    }
                }
            }
        }
        assert_eq!(dump(&plain), dump(&rebuilt));
        let (a, b) = (plain.publish(), rebuilt.publish());
        assert_eq!(a.is_some(), b.is_some());
    }

    #[test]
    fn a_built_base_with_nothing_changed_validates() {
        for segment_rows in [1, 4, 100] {
            let base = Base::build(&sample(), &cut(segment_rows, 3)).unwrap();
            assert_eq!(validate_snapshot(&Snapshot::new(Arc::new(base))), Ok(()));
        }
        let empty = Base::build(&[], &BuildOptions::default()).unwrap();
        assert_eq!(validate_snapshot(&Snapshot::new(Arc::new(empty))), Ok(()));
    }

    /// A snapshot after a few changes, for the corrupted-snapshot tests.
    fn changed() -> Snapshot {
        let mut w = writer(4, WriterOptions::default());
        let docs = w.resolve(&[b"docs"]).unwrap();
        w.put_file(docs, b"a.txt", 1, 1).unwrap();
        w.put_file(docs, b"zz.new", 2, 2).unwrap();
        w.remove(ROOT, b"README");
        (*w.publish().unwrap()).clone()
    }

    fn rejected(s: &Snapshot, what: &str) {
        let err = validate_snapshot(s).expect_err("the damage should be reported");
        assert!(err.contains(what), "expected {what:?} in {err:?}");
    }

    /// Folder IDs in tree order, as the order map lists them.
    fn tree_order(s: &Snapshot) -> Vec<FolderId> {
        let layout = Layout {
            segs: &s.base.segments,
            tree: &s.tree,
        };
        (0..s.tree.order.folders())
            .map(|p| layout.id_at(s.tree.order.at(p)))
            .collect()
    }

    #[test]
    fn a_new_tree_in_one_batch_is_one_piece_and_moves_cost_pieces_not_rows() {
        // The sample cut into one segment: root 0, docs 1, docs/sub 2, empty 3, src 4.
        let mut w = writer(100, WriterOptions::default());
        let s = w.publish();
        assert!(s.is_none());
        let docs = w.resolve(&[b"docs"]).unwrap();
        // A new tree under docs, built top down in one batch, and a file in it.
        let a = w.put_folder(docs, b"new", 1).unwrap();
        let b = w.put_folder(a, b"b", 1).unwrap();
        let c = w.put_folder(a, b"A", 1).unwrap();
        let d = w.put_folder(c, b"deep", 1).unwrap();
        w.put_file(d, b"f.txt", 3, 3).unwrap();
        let s = w.publish().unwrap();
        assert_eq!(validate_snapshot(&s), Ok(()));
        // docs: a.txt, B.txt, new/, sub/ in name order; under new: A/deep, b.
        assert_eq!(tree_order(&s), vec![0, 1, a, c, d, b, 2, 3, 4]);
        // One segment piece cut in two, with the new tree between: three pieces.
        assert_eq!(s.tree.order.pieces(), 3);
        // Move src into the new folder A, and back: the map returns to where it was.
        w.rename(0, b"src", c, b"src").unwrap();
        let s = w.publish().unwrap();
        assert_eq!(tree_order(&s), vec![0, 1, a, c, d, 4, b, 2, 3]);
        assert_eq!(validate_snapshot(&s), Ok(()));
        w.rename(c, b"src", 0, b"src").unwrap();
        let s = w.publish().unwrap();
        assert_eq!(tree_order(&s), vec![0, 1, a, c, d, b, 2, 3, 4]);
        assert_eq!(s.tree.order.pieces(), 3);
        // A rename that changes only case keeps the order here, and the ID.
        w.rename(docs, b"new", docs, b"NEW").unwrap();
        let s = w.publish().unwrap();
        assert_eq!(tree_order(&s), vec![0, 1, a, c, d, b, 2, 3, 4]);
        assert_eq!(s.folder_by_path(&[b"docs", b"NEW"]), Some(a));
        // A rename that moves a folder past its siblings: sub becomes 0sub, before NEW.
        w.rename(docs, b"sub", docs, b"0sub").unwrap();
        let s = w.publish().unwrap();
        assert_eq!(tree_order(&s), vec![0, 1, 2, a, c, d, b, 3, 4]);
        // Removing docs removes everything beneath it and leaves no piece behind.
        let rows_before = s.rows();
        w.remove(0, b"docs");
        let s = w.publish().unwrap();
        assert_eq!(validate_snapshot(&s), Ok(()));
        assert_eq!(tree_order(&s), vec![0, 3, 4]);
        assert_eq!(s.rows(), rows_before - 10);
        assert_eq!(s.folder_by_path(&[b"docs"]), None);
        // A file turned into a folder and back.
        w.put_folder(0, b"README", 7).unwrap();
        w.put_file(0, b"README", 1, -5).unwrap();
        let s = w.publish().unwrap();
        assert_eq!(validate_snapshot(&s), Ok(()));
        assert_eq!(tree_order(&s), vec![0, 3, 4]);
        // A move into itself is refused.
        assert_eq!(w.rename(0, b"src", 4, b"x"), Err(ChangeError::IntoItself));
    }

    #[test]
    fn a_first_index_with_no_base() {
        let base = Base::build(&[], &BuildOptions::default()).unwrap();
        let mut w = Writer::new(&Snapshot::new(Arc::new(base)), WriterOptions::default());
        // Folders arrive in an order a walker might give: parents first, siblings unsorted.
        let z = w.put_folder(ROOT, b"z", 0).unwrap();
        let a = w.put_folder(ROOT, b"a", 0).unwrap();
        let za = w.put_folder(z, b"a", 0).unwrap();
        let m = w.put_folder(ROOT, b"m", 0).unwrap();
        w.put_file(za, b"x", 1, 1).unwrap();
        let s = w.publish().unwrap();
        assert_eq!(validate_snapshot(&s), Ok(()));
        assert_eq!(tree_order(&s), vec![0, a, m, z, za]);
        assert_eq!(
            s.tree.order.pieces(),
            2,
            "the root's segment piece and one new piece"
        );
        // A second batch adds a folder between existing ones.
        let b = w.put_folder(ROOT, b"b", 0).unwrap();
        let s = w.publish().unwrap();
        assert_eq!(tree_order(&s), vec![0, a, b, m, z, za]);
        assert_eq!(validate_snapshot(&s), Ok(()));
    }

    #[test]
    fn a_damaged_snapshot_is_reported() {
        assert_eq!(validate_snapshot(&changed()), Ok(()));
        // Two living rows with one parent and name: the replaced base row is alive again.
        let mut s = changed();
        let dead: Vec<(usize, u32)> = (0..s.dead.len())
            .flat_map(|i| (0..s.dead[i].len()).map(move |r| (i, r)))
            .filter(|&(i, r)| s.dead[i].get(r))
            .collect();
        let (i, r) = dead[0];
        s.dead[i].clear(r);
        assert!(validate_snapshot(&s).is_err());
        // A count that is not a recount.
        let mut s = changed();
        let names = AllNames {
            base: &s.base.names,
            new: &s.names,
        };
        s.counts.apply(&[(0, 1)], &names);
        rejected(&s, "count");
        // A run out of order.
        let mut s = changed();
        let mut run = (*s.runs[0].0).clone();
        run.name.reverse();
        s.runs[0].0 = Arc::new(run);
        rejected(&s, "run 0");
        // A dead bit past a run's rows.
        let mut s = changed();
        s.runs[0].1 = Bits::new(s.runs[0].0.len() + 1, 64);
        rejected(&s, "wrong length");
        // A run row in a folder that does not exist.
        let mut s = changed();
        let mut run = (*s.runs[0].0).clone();
        let last = run.parent.len() - 1;
        run.parent[last] = crate::tree::pos(9, 0);
        s.runs[0].0 = Arc::new(run);
        rejected(&s, "does not exist");
    }

    /// A folder ID kept under one folder epoch names the folder at the same path: the epoch
    /// moves on a folder rename and on a restart, and stays through everything else.
    #[test]
    fn folder_epoch_moves_only_when_folder_ids_or_paths_may_change() {
        let mut w = writer(4, WriterOptions::default());
        let e = w.folder_epoch();
        let docs = w.resolve(&[b"docs"]).unwrap();
        w.put_file(ROOT, b"new.txt", 1, 1).unwrap();
        let f = w.put_folder(ROOT, b"newdir", 1).unwrap();
        w.put_folder(f, b"inner", 1).unwrap();
        w.remove(ROOT, b"README");
        w.rename(ROOT, b"new.txt", ROOT, b"renamed.txt").unwrap();
        w.publish().unwrap();
        w.put_file(docs, b"x", 1, 1).unwrap();
        w.publish().unwrap();
        w.merge();
        w.rewrite_dictionary().unwrap();
        w.remove(ROOT, b"newdir");
        assert_eq!(w.folder_epoch(), e, "no folder moved");
        assert!(!w.is_folder_at(f, ROOT, b"newdir"));
        w.rename(ROOT, b"docs", ROOT, b"docs2").unwrap();
        let moved = w.folder_epoch();
        assert_ne!(moved, e, "a folder moved");
        let r = w.restart();
        assert_ne!(
            r.folder_epoch(),
            moved,
            "a restarted writer gives IDs again"
        );
        assert_ne!(
            Writer::new(&w.last, WriterOptions::default()).folder_epoch(),
            moved
        );
    }

    /// Listed times alone are published when asked, and only when one changed; starting a full
    /// listing over forgets them all and is published too.
    #[test]
    fn listed_times_are_published_when_asked_and_a_restart_forgets_them() {
        let mut w = writer(4, WriterOptions::default());
        let docs = w.resolve(&[b"docs"]).unwrap();
        let src = w.resolve(&[b"src"]).unwrap();
        w.set_listed(docs, None);
        w.publish_listed();
        assert!(w.publish().is_none(), "there was none to forget");
        w.set_listed(docs, Some(10));
        w.publish_listed();
        assert_eq!(w.publish().unwrap().listed(docs), Some(10));
        w.set_listed(docs, Some(10));
        w.publish_listed();
        assert!(w.publish().is_none(), "the same time");
        let full = crate::FullListing {
            began: 20,
            settings: 3,
        };
        w.restart_full_listing(full);
        w.set_listed(src, Some(21));
        let s = w.publish().unwrap();
        assert_eq!((s.listed(docs), s.listed(src)), (None, Some(21)));
        assert_eq!(s.full_listing(), Some(full));
        w.set_listed(src, None);
        w.publish_listed();
        assert_eq!(w.publish().unwrap().listed(src), None);
    }

    #[test]
    fn the_listed_times_under_a_folder_are_forgotten_and_no_other() {
        let mut w = writer(4, WriterOptions::default());
        let docs = w.resolve(&[b"docs"]).unwrap();
        let sub = w.resolve(&[b"docs", b"sub"]).unwrap();
        let src = w.resolve(&[b"src"]).unwrap();
        let set = |w: &mut Writer| {
            for (f, t) in [(docs, 10), (sub, 11), (src, 12)] {
                w.set_listed(f, Some(t));
            }
        };
        let now = |w: &Writer| [docs, sub, src].map(|f| w.listed(f));
        set(&mut w);
        w.forget_listed_under(docs);
        assert_eq!(now(&w), [None, None, Some(12)]);
        set(&mut w);
        w.forget_listed_under(sub);
        assert_eq!(now(&w), [Some(10), None, Some(12)]);
        w.forget_listed_under(crate::ROOT);
        assert_eq!(now(&w), [None; 3]);
    }

    /// A folder's listed time stays with its ID: through publishes, renames, merges and
    /// dictionary rewrites, and into a writer started from a published snapshot. It goes when
    /// the folder leaves the index (with everything beneath it), when the folder is gone or
    /// was never there, and with the changes a restart drops.
    #[test]
    fn a_listed_time_lives_and_dies_with_its_folder() {
        let mut w = writer(4, WriterOptions::default());
        let docs = w.resolve(&[b"docs"]).unwrap();
        let sub = w.resolve(&[b"docs", b"sub"]).unwrap();
        let src = w.resolve(&[b"src"]).unwrap();
        w.set_listed(docs, Some(10));
        w.set_listed(sub, Some(11));
        w.set_listed(src, Some(12));
        w.set_listed(9999, Some(13));
        assert_eq!(w.listed(9999), None, "no such folder");
        assert!(w.publish().is_none(), "not a change to the index");
        w.put_file(ROOT, b"x", 1, 1).unwrap();
        let s = w.publish().unwrap();
        assert_eq!((s.listed(docs), s.listed(sub)), (Some(10), Some(11)));
        assert_eq!(
            Writer::new(&s, WriterOptions::default()).listed(sub),
            Some(11)
        );
        w.rename(ROOT, b"src", docs, b"src").unwrap();
        w.publish().unwrap();
        w.merge().unwrap();
        w.rewrite_dictionary().unwrap();
        assert_eq!(w.listed(src), Some(12), "renamed, merged, rewritten");
        assert_eq!(w.listed(sub), Some(11));
        w.set_listed(sub, None);
        assert_eq!(w.listed(sub), None);
        w.set_listed(sub, Some(14));
        w.remove(ROOT, b"docs");
        assert_eq!(
            (w.listed(docs), w.listed(sub), w.listed(src)),
            (None, None, None)
        );
        // Back with the same name: a new folder, nothing kept.
        let again = w.put_folder(ROOT, b"docs", 1).unwrap();
        assert_ne!(again, docs);
        assert_eq!(w.listed(again), None);
        w.publish().unwrap();
        w.set_listed(again, Some(15));
        assert_eq!(
            w.restart().listed(again),
            None,
            "dropped with the unpublished changes"
        );
        let mut s = (*w.last).clone();
        s.set_listed(again, Some(16));
        s.set_listed(docs, Some(16));
        assert_eq!((s.listed(again), s.listed(docs)), (Some(16), None));
        assert_eq!(validate_snapshot(&s), Ok(()));
    }

    /// Folders made and deleted over and over, as a build does all day, take new IDs every
    /// time. A merge lets go of the records, times and totals of the ones that went, and the
    /// IDs still go on from the last one given, here and in a writer started from the result.
    #[test]
    fn folders_that_went_leave_nothing_behind_but_their_ids() {
        const MADE: u32 = 2_100;
        let opt = crate::BuildOptions {
            dir_chunk: 1024,
            ..cut(4, 2)
        };
        let base = Base::build(&sample(), &opt).unwrap();
        let mut w = Writer::new(&Snapshot::new(Arc::new(base)), WriterOptions::default());
        let mut held = Vec::new();
        for _ in 0..3 {
            for k in 0..MADE {
                let name = format!("d{k}");
                let id = w.put_folder(ROOT, name.as_bytes(), 1).unwrap();
                w.put_file(id, b"f", 1, 1).unwrap();
                w.set_listed(id, Some(5));
            }
            w.publish().unwrap();
            for k in 0..MADE {
                w.remove(ROOT, format!("d{k}").as_bytes());
            }
            w.publish().unwrap();
            let s = w.merge().unwrap();
            assert_eq!(validate_snapshot(&s), Ok(()));
            let sizes = s.sizes.as_ref().unwrap().bytes();
            held.push([s.tree.dir.bytes(), sizes, s.listed.bytes()]);
        }
        // Two rounds more are 4,200 folders: 67 KB of records if they were kept, and 17 KB each
        // of times and totals.
        let grew = |k: usize| held[2][k].saturating_sub(held[0][k]);
        assert!((0..3).all(|k| grew(k) < 5_000), "{held:?}");
        let next = w.put_folder(ROOT, b"after", 1).unwrap();
        assert!(next >= 3 * MADE, "{next} was given before");
        let mut again = Writer::new(&w.last, WriterOptions::default());
        assert_eq!(again.put_folder(ROOT, b"after", 1).unwrap(), next);
    }

    mod sync {
        use super::*;
        use proptest::collection::vec;
        use proptest::prelude::*;

        /// Names that collide in case, sort around the sample's, or are refused.
        const NAMES: [&[u8]; 12] = [
            b"a",
            b"A",
            b"b",
            b"B.txt",
            b"main.rs",
            b"lib.rs",
            b"sub",
            b"docs",
            b"Docs.zip",
            b"zz",
            b"",
            b"x\0y",
        ];

        /// Optional attribute values a child is put with, by number: unknown, and values
        /// that differ in one attribute or in one the index may not keep.
        fn extras(k: usize) -> Attrs {
            let known = Attrs {
                created: 5,
                accessed: 6,
                owner: 7,
                flags: Attrs::HIDDEN,
            };
            match k % 4 {
                0 => Attrs::default(),
                1 => known,
                2 => Attrs {
                    created: 9,
                    ..known
                },
                _ => Attrs {
                    accessed: 9,
                    flags: Attrs::HIDDEN | Attrs::SYSTEM,
                    ..known
                },
            }
        }

        /// One child of a listing: a copy of a child the folder holds now (by position,
        /// optionally with new attributes, or turned from file to folder or back with the
        /// same ones, and optionally with new optional attribute values), or a name from
        /// `NAMES`.
        #[derive(Clone, Debug)]
        enum Item {
            Held {
                at: usize,
                retouch: Option<(bool, u64, i64)>,
                flip: bool,
                reattr: Option<usize>,
            },
            Named {
                name: usize,
                is_dir: bool,
                size: u64,
                modified: i64,
                extra: usize,
            },
        }

        #[derive(Clone, Debug)]
        enum Op {
            Put {
                folder: usize,
                name: usize,
                is_dir: bool,
                size: u64,
                modified: i64,
                extra: usize,
            },
            Remove {
                folder: usize,
                name: usize,
            },
            Publish,
            Sync {
                folder: usize,
                listing: Vec<Item>,
            },
        }

        fn attrs() -> impl Strategy<Value = (bool, u64, i64)> {
            (any::<bool>(), 0..3u64, 0..3i64)
        }

        fn item() -> impl Strategy<Value = Item> {
            prop_oneof![
                3 => (
                    0..16usize,
                    proptest::option::weighted(0.3, attrs()),
                    any::<bool>(),
                    proptest::option::weighted(0.3, 0..4usize),
                )
                    .prop_map(|(at, retouch, flip, reattr)| Item::Held {
                        at,
                        retouch,
                        flip,
                        reattr,
                    }),
                1 => (0..NAMES.len(), attrs(), 0..4usize).prop_map(
                    |(name, (is_dir, size, modified), extra)| Item::Named {
                        name,
                        is_dir,
                        size,
                        modified,
                        extra,
                    }
                ),
            ]
        }

        fn op() -> impl Strategy<Value = Op> {
            prop_oneof![
                3 => (0..8usize, 0..NAMES.len(), attrs(), 0..4usize).prop_map(
                    |(folder, name, (is_dir, size, modified), extra)| Op::Put {
                        folder, name, is_dir, size, modified, extra,
                    }
                ),
                1 => (0..8usize, 0..NAMES.len())
                    .prop_map(|(folder, name)| Op::Remove { folder, name }),
                1 => Just(Op::Publish),
                3 => (0..8usize, vec(item(), 0..10))
                    .prop_map(|(folder, listing)| Op::Sync { folder, listing }),
            ]
        }

        /// Every living folder, root first, in a fixed order.
        fn folders(w: &Writer) -> Vec<FolderId> {
            let mut out = vec![ROOT];
            let mut i = 0;
            while i < out.len() {
                for (_, found) in w.children(out[i]).expect("a living folder") {
                    out.extend(found.folder);
                }
                i += 1;
            }
            out
        }

        /// The sample writer, its index keeping `attrs`.
        fn writer_keeping(segment_rows: usize, attrs: AttrSet) -> Writer {
            let mut opt = cut(segment_rows, 2);
            opt.attrs = attrs;
            let rows = sample();
            let base = Base::build_attrs(&rows, &vec![Attrs::default(); rows.len()], &opt).unwrap();
            Writer::new(&Snapshot::new(Arc::new(base)), WriterOptions::default())
        }

        /// The attribute sets the sync is checked with: none, all, and some.
        fn attr_sets() -> [AttrSet; 3] {
            [
                AttrSet::EMPTY,
                crate::base::tests::ALL_ATTRS,
                AttrSet::CREATED.union(AttrSet::FLAGS),
            ]
        }

        /// Run `ops` on two writers on the same snapshot, syncing with `sync_children` on one
        /// and `sync_each` on the other: every answer, change and state must be the same.
        fn same(segment_rows: usize, attrs: AttrSet, ops: &[Op]) -> Result<(), TestCaseError> {
            let mut fast = writer_keeping(segment_rows, attrs);
            let mut each = writer_keeping(segment_rows, attrs);
            fast.keep_journal(true);
            each.keep_journal(true);
            let mut seen = std::collections::BTreeSet::new();
            for (n, op) in ops.iter().enumerate() {
                let fs = folders(&fast);
                prop_assert_eq!(&fs, &folders(&each));
                match op {
                    &Op::Put {
                        folder,
                        name,
                        is_dir,
                        size,
                        modified,
                        extra,
                    } => {
                        let f = fs[folder % fs.len()];
                        let child = ListedChild {
                            name: NAMES[name],
                            is_dir,
                            size,
                            modified,
                            extra: extras(extra),
                        };
                        let a = fast.put_child(f, &child);
                        let b = each.put_child(f, &child);
                        prop_assert_eq!(a, b);
                    }
                    &Op::Remove { folder, name } => {
                        let f = fs[folder % fs.len()];
                        prop_assert_eq!(fast.remove(f, NAMES[name]), each.remove(f, NAMES[name]));
                    }
                    Op::Publish => {
                        let (a, b) = (fast.publish(), each.publish());
                        prop_assert_eq!(a.is_some(), b.is_some());
                        if let Some(s) = a {
                            prop_assert_eq!(validate_snapshot(&s), Ok(()));
                        }
                    }
                    Op::Sync { folder, listing } => {
                        let f = fs[folder % fs.len()];
                        let held = fast.children(f).expect("a living folder");
                        let owned: Vec<(Vec<u8>, bool, u64, i64, Attrs)> = listing
                            .iter()
                            .map(|it| match *it {
                                Item::Held {
                                    at,
                                    retouch,
                                    flip,
                                    reattr,
                                } if !held.is_empty() => {
                                    let (name, found) = &held[at % held.len()];
                                    let (d, s, m) = retouch.unwrap_or((
                                        found.is_dir,
                                        found.size,
                                        found.modified,
                                    ));
                                    let x = reattr.map_or(found.extra, extras);
                                    (name.clone(), d != flip, s, m, x)
                                }
                                Item::Held { .. } => {
                                    (b"held".to_vec(), false, 0, 0, Attrs::default())
                                }
                                Item::Named {
                                    name,
                                    is_dir,
                                    size,
                                    modified,
                                    extra,
                                } => (NAMES[name].to_vec(), is_dir, size, modified, extras(extra)),
                            })
                            .collect();
                        let listing: Vec<ListedChild<'_>> = owned
                            .iter()
                            .map(|&(ref name, is_dir, size, modified, extra)| ListedChild {
                                name,
                                is_dir,
                                size,
                                modified,
                                extra,
                            })
                            .collect();
                        let a = fast.sync_children(f, &listing);
                        let b = each.sync_each(f, &listing);
                        prop_assert_eq!(a, b, "op {}", n);
                    }
                }
                prop_assert_eq!(fast.take_journal(), each.take_journal(), "op {}", n);
                prop_assert_eq!(dump(&fast), dump(&each), "op {}", n);
                // `dump` leaves the optional attribute values out.
                for &f in &folders(&fast) {
                    prop_assert_eq!(fast.children(f), each.children(f), "op {}", n);
                }
                // Every folder seen so far is at its old place exactly when looking it up by
                // name there still finds it.
                for &f in &folders(&fast) {
                    for (name, found) in fast.children(f).expect("a living folder") {
                        if let Some(c) = found.folder {
                            seen.insert((c, f, name));
                        }
                    }
                }
                for (c, f, name) in &seen {
                    let there = fast.find(*f, name).and_then(|x| x.folder) == Some(*c);
                    prop_assert_eq!(fast.is_folder_at(*c, *f, name), there, "op {}", n);
                }
            }
            let (a, b) = (fast.publish(), each.publish());
            prop_assert_eq!(a.is_some(), b.is_some());
            if let (Some(a), Some(b)) = (a, b) {
                prop_assert_eq!(validate_snapshot(&a), Ok(()));
                prop_assert_eq!(validate_snapshot(&b), Ok(()));
            }
            prop_assert_eq!(dump(&fast), dump(&each));
            Ok(())
        }

        proptest! {
            #![proptest_config(testkit::config(256))]

            /// The one-pass sync is its definition: puts in listing order, then removals.
            #[test]
            fn sync_children_is_put_each_then_remove_the_rest(
                segment_rows in 1..6usize,
                ops in vec(op(), 1..24),
                attrs in 0..3usize,
            ) {
                same(segment_rows, attr_sets()[attrs], &ops)?;
            }
        }

        /// The cases the property must reach, fixed: an unchanged listing, an empty one, a
        /// name listed twice, a file that became a folder, and one renamed only in case.
        #[test]
        fn sync_children_fixed_cases() {
            let held = |at| Item::Held {
                at,
                retouch: None,
                flip: false,
                reattr: None,
            };
            let ops = vec![
                Op::Sync {
                    folder: 0,
                    listing: (0..5).map(held).collect(),
                },
                Op::Sync {
                    folder: 2,
                    listing: vec![],
                },
                Op::Sync {
                    folder: 0,
                    listing: vec![held(0), held(0), held(1)],
                },
                Op::Sync {
                    folder: 1,
                    listing: vec![
                        Item::Held {
                            at: 0,
                            retouch: Some((true, 0, 1)),
                            flip: false,
                            reattr: None,
                        },
                        Item::Held {
                            at: 1,
                            retouch: None,
                            flip: true,
                            reattr: None,
                        },
                        Item::Named {
                            name: 1,
                            is_dir: false,
                            size: 1,
                            modified: 1,
                            extra: 0,
                        },
                        Item::Named {
                            name: 0,
                            is_dir: true,
                            size: 0,
                            modified: 1,
                            extra: 0,
                        },
                    ],
                },
                Op::Publish,
                // The same listing again with only new attribute values, then as it now is.
                Op::Sync {
                    folder: 0,
                    listing: (0..5)
                        .map(|at| Item::Held {
                            at,
                            retouch: None,
                            flip: false,
                            reattr: Some(at),
                        })
                        .collect(),
                },
                Op::Sync {
                    folder: 0,
                    listing: (0..5).map(held).collect(),
                },
                Op::Sync {
                    folder: 0,
                    listing: vec![
                        Item::Named {
                            name: 7,
                            is_dir: true,
                            size: 0,
                            modified: 90,
                            extra: 0,
                        },
                        Item::Named {
                            name: 10,
                            is_dir: false,
                            size: 0,
                            modified: 0,
                            extra: 0,
                        },
                    ],
                },
            ];
            for rows in 1..6 {
                for attrs in attr_sets() {
                    same(rows, attrs, &ops).unwrap();
                }
            }
        }
    }
}
