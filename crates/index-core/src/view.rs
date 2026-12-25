//! What a query reads (`View`: a base and a tree, with or without a delta), and the handles
//! it gives back (`Hit`, `Entry`, `Found`). Below the query engine and the snapshot, so that a
//! base alone can hand out entries and hits.

use crate::attr::unbias;
use crate::attr::Attrs;
use crate::base::{Base, Layout, Tree, FLAG_DIR, ROOT};
use crate::chunks::Bits;
use crate::classes::{class_of_name, key_of, Cell, K};
use crate::delta::{dict_rank, Counts, NewNames, Run};
use crate::dict::Name;
use crate::needle::Needle;
use crate::search::Options;
use crate::tree::{FolderId, UNPLACED};
use std::sync::Arc;

/// A row of a snapshot: a base row (segment, local row) or a run row (run, row).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum RowRef {
    Base(u32, u32),
    Run(u32, u32),
}

/// A query's hit: a handle to one row, valid for the snapshot (or base) it came from. Reading
/// the entry back from it costs a constant time. An entry's lasting identity is its parent's
/// folder ID and its name (`Snapshot::lookup`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Hit(pub(crate) u64);

/// The high bit of a hit's source marks a run.
const RUN_BIT: u64 = 1 << 63;

impl Hit {
    #[inline]
    pub(crate) fn of(r: RowRef) -> Hit {
        match r {
            RowRef::Base(s, i) => Hit((s as u64) << 32 | i as u64),
            RowRef::Run(k, i) => Hit(RUN_BIT | (k as u64) << 32 | i as u64),
        }
    }

    #[inline]
    pub(crate) fn row(self) -> RowRef {
        let (src, i) = (((self.0 & !RUN_BIT) >> 32) as u32, self.0 as u32);
        if self.0 & RUN_BIT != 0 {
            RowRef::Run(src, i)
        } else {
            RowRef::Base(src, i)
        }
    }
}

/// What an entry holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Found {
    pub is_dir: bool,
    pub size: u64,
    pub modified: i64,
    /// The folder's ID, for a folder.
    pub folder: Option<FolderId>,
    /// The values of the optional attributes the index keeps (see `Snapshot::attrs`); the
    /// others are unknown.
    pub extra: Attrs,
}

/// One entry, read back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry<'a> {
    pub name: Name<'a>,
    /// The folder it is in.
    pub parent: FolderId,
    pub is_dir: bool,
    pub size: u64,
    pub modified: i64,
    /// Its own ID, for a folder.
    pub folder: Option<FolderId>,
    /// The values of the optional attributes the index keeps (see `Snapshot::attrs`); the
    /// others are unknown.
    pub extra: Attrs,
}

/// What a query reads: a base and a tree, with or without a delta.
#[derive(Clone, Copy)]
pub(crate) struct View<'a> {
    pub(crate) base: &'a Base,
    pub(crate) tree: &'a Tree,
    /// One bitmap per segment; empty when no row can be dead.
    pub(crate) dead: &'a [Bits],
    pub(crate) runs: &'a [(Arc<Run>, Bits)],
    /// The new names, absent for a base alone.
    pub(crate) names: Option<&'a NewNames>,
    /// The counts, absent for a base alone, whose dictionary holds them.
    pub(crate) counts: Option<&'a Counts>,
}

impl<'a> View<'a> {
    /// The view of a base alone.
    pub(crate) fn of_base(base: &'a Base) -> View<'a> {
        View {
            base,
            tree: &base.tree,
            dead: &[],
            runs: &[],
            names: None,
            counts: None,
        }
    }

    pub(crate) fn layout(&self) -> Layout<'a> {
        Layout {
            segs: &self.base.segments,
            tree: self.tree,
        }
    }

    /// The dead rows of segment `seg`, when any of its rows is dead.
    #[inline]
    pub(crate) fn dead(&self, seg: u32) -> Option<&'a Bits> {
        self.dead.get(seg as usize).filter(|b| b.count() > 0)
    }

    /// Whether base row `r` of segment `s` is dead.
    #[inline]
    pub(crate) fn is_dead(&self, s: u32, r: u32) -> bool {
        self.dead.get(s as usize).is_some_and(|b| b.get(r))
    }

    /// Living entries: base rows not dead, and run rows not dead.
    pub(crate) fn living(&self) -> u64 {
        let dead: u64 = self.dead.iter().map(|b| b.count() as u64).sum();
        let runs: u64 = self
            .runs
            .iter()
            .map(|(r, d)| (r.len() - d.count()) as u64)
            .sum();
        self.base.rows as u64 - dead + runs
    }

    /// How many living entries carry name `id`.
    #[inline]
    pub(crate) fn weight(&self, id: u32) -> u64 {
        let dict = self.base.names.dictionary();
        match self.counts {
            None => dict.weight(id) as u64,
            Some(c) => c.weight(dict, id) as u64,
        }
    }

    /// Number of names, the dictionary's and the new ones: one past the highest name ID.
    pub(crate) fn name_count(&self) -> u32 {
        let d = self.base.names.dictionary().names() as u32;
        d + self.names.map_or(0, |n| n.len())
    }

    /// The bytes of name `id`.
    #[inline]
    pub(crate) fn name(&self, id: u32) -> Name<'a> {
        let dict = self.base.names.dictionary();
        if (id as usize) < dict.names() {
            dict.name(id)
        } else {
            Name::raw(self.names.expect("a new name").name(id))
        }
    }

    /// The extension ID of name `id`.
    #[inline]
    pub(crate) fn ext_of(&self, id: u32) -> u32 {
        let dict = self.base.names.dictionary();
        if (id as usize) < dict.names() {
            self.base.names.extensions().of_name(id)
        } else {
            self.names.expect("a new name").ext_of(id)
        }
    }

    /// One past the highest extension ID.
    pub(crate) fn ext_count(&self) -> u32 {
        match self.names {
            Some(n) => n.ext_count(),
            None => self.base.names.extensions().len() as u32,
        }
    }

    /// The bytes of extension `id`, ASCII-folded.
    pub(crate) fn ext_name(&self, id: u32) -> &'a [u8] {
        let exts = self.base.names.extensions();
        match self.names {
            Some(n) => n.ext_name(exts, id),
            None => exts.get(id),
        }
    }

    /// The rank of name `id`: orders every pair of names as dictionary order does.
    #[inline]
    pub(crate) fn rank(&self, id: u32) -> u64 {
        match self.names {
            Some(n) => n.rank(id),
            None => dict_rank(id),
        }
    }

    /// The ID of a name, the dictionary's or a new one.
    pub(crate) fn find_name(&self, name: &[u8]) -> Option<u32> {
        self.base
            .names
            .dictionary()
            .find(name)
            .or_else(|| self.names.and_then(|n| n.find(name)))
    }

    /// The ID of an extension, the base's or a new one.
    pub(crate) fn find_ext(&self, ext: &[u8]) -> Option<u32> {
        let exts = self.base.names.extensions();
        match self.names {
            Some(n) => n.find_ext(exts, ext),
            None => exts.find(ext),
        }
    }

    /// Living entries and folders per type class (see `classes`) of the names that contain a
    /// query of at most two bytes, or of every name for none, when the class tables hold
    /// them: as `table_counts` counts, with the names only a query's fold contains added.
    pub(crate) fn class_counts(&self, nd: Option<&Needle>, opt: &Options) -> Option<Cell> {
        let counts = self.counts?;
        let key = match nd {
            None => 0,
            Some(nd) if opt.count_table => key_of(nd.folded())?,
            Some(_) => return None,
        };
        let mut cell = counts.classes.lookup(key)?;
        if let Some(nd) = nd {
            let new = self.names.map(|n| n.side_only(nd)).unwrap_or_default();
            for id in self.base.names.side_only(nd, opt).into_iter().chain(new) {
                let w = self.weight(id);
                if w > 0 {
                    let c = class_of_name(&self.name(id));
                    cell[c] += w;
                    cell[K + c] += self.tree.dir.folders_named(id) as u64;
                }
            }
        }
        Some(cell)
    }

    /// How many names with a living entry contain the query, and how many living entries they
    /// stand for, when a count table holds it.
    pub(crate) fn table_counts(&self, nd: &Needle, opt: &Options) -> Option<(u64, u64)> {
        if !opt.count_table {
            return None;
        }
        match self.counts {
            None => self.base.names.table_counts(nd, opt),
            Some(c) => {
                let (mut names, mut entries) = c.lookup(&self.base.names, nd.folded())?;
                // The table counts names whose bytes contain the query; add the names only
                // their fold contains, those with a living entry.
                let new = self.names.map(|n| n.side_only(nd)).unwrap_or_default();
                for id in self.base.names.side_only(nd, opt).into_iter().chain(new) {
                    let w = self.weight(id);
                    if w > 0 {
                        names += 1;
                        entries += w;
                    }
                }
                Some((names, entries))
            }
        }
    }

    /// Every living row of a folder, with its name ID, in name order.
    pub(crate) fn living_rows(&self, folder: FolderId) -> Vec<(u32, RowRef)> {
        let mut out = Vec::new();
        self.living_rows_into(folder, &mut out);
        out
    }

    /// `living_rows` into `out`, which is cleared first, so that a pass over every folder
    /// reuses one allocation.
    pub(crate) fn living_rows_into(&self, folder: FolderId, out: &mut Vec<(u32, RowRef)>) {
        out.clear();
        let Some(e) = self.tree.dir.get(folder) else {
            return;
        };
        if e.pos == UNPLACED {
            return;
        }
        if let Some((s, a, b)) = self.layout().run(e.pos) {
            let names = &self.base.segments[s].name_ids;
            let mut c = names.cursor();
            for r in a..b {
                if !self.is_dead(s as u32, r) {
                    out.push((c.get(r as usize), RowRef::Base(s as u32, r)));
                }
            }
        }
        let base_rows = out.len();
        for (i, (run, dead)) in self.runs.iter().enumerate() {
            for r in run.rows_of(e.pos) {
                if !dead.get(r) {
                    out.push((run.name[r as usize], RowRef::Run(i as u32, r)));
                }
            }
        }
        if out.len() > base_rows {
            out.sort_unstable_by_key(|&(n, _)| self.rank(n));
        }
    }

    /// A folder's living child folders in name order, each with the name ID its row carries:
    /// `living_rows` narrowed to the rows that stand for folders, without reading the others.
    pub(crate) fn living_child_folders(&self, folder: FolderId) -> Vec<(FolderId, u32)> {
        let Some(e) = self.tree.dir.get(folder) else {
            return Vec::new();
        };
        if e.pos == UNPLACED {
            return Vec::new();
        }
        let mut out: Vec<(u32, FolderId)> = Vec::new();
        if let Some((s, a, b)) = self.layout().run(e.pos) {
            let seg = &self.base.segments[s];
            let i = seg.dir_rows.below(a);
            let j = seg.dir_rows.below(b);
            for k in i..j {
                let r = seg.dir_rows.get(k);
                if !self.is_dead(s as u32, r) {
                    out.push((seg.name_ids.get(r as usize), seg.dir_ids.get(k)));
                }
            }
        }
        let base_rows = out.len();
        for (run, dead) in self.runs {
            for r in run.rows_of(e.pos) {
                if run.is_dir(r) && !dead.get(r) {
                    out.push((run.name[r as usize], run.folder[r as usize]));
                }
            }
        }
        if out.len() > base_rows {
            out.sort_by_key(|&(n, _)| self.rank(n));
        }
        out.into_iter().map(|(n, f)| (f, n)).collect()
    }

    /// A row's name ID and what it holds.
    pub(crate) fn row(&self, r: RowRef) -> (u32, Found) {
        match r {
            RowRef::Base(s, i) => {
                let seg = &self.base.segments[s as usize];
                let i = i as usize;
                let is_dir = seg.flags.get(i) & FLAG_DIR != 0;
                (
                    seg.name_ids.get(i),
                    Found {
                        is_dir,
                        size: seg.size.get(i),
                        modified: unbias(seg.modified.get(i)),
                        folder: if is_dir {
                            seg.dir_id_at(i as u32)
                        } else {
                            None
                        },
                        extra: seg.attrs_of(i),
                    },
                )
            }
            RowRef::Run(k, i) => {
                let row = self.runs[k as usize].0.row(i);
                (
                    row.name,
                    Found {
                        is_dir: row.is_dir,
                        size: row.size,
                        modified: row.modified,
                        folder: row.is_dir.then_some(row.folder),
                        extra: row.extra,
                    },
                )
            }
        }
    }

    /// A row's size alone. The size column stays in RAM when the row side is on disk.
    #[inline]
    pub(crate) fn size_of(&self, r: RowRef) -> u64 {
        match r {
            RowRef::Base(s, i) => self.base.segments[s as usize].size.get(i as usize),
            RowRef::Run(k, i) => self.runs[k as usize].0.size[i as usize],
        }
    }

    /// Whether a handle names a living row of this view.
    fn is_living(&self, r: RowRef) -> bool {
        match r {
            RowRef::Base(s, i) => self
                .base
                .segments
                .get(s as usize)
                .is_some_and(|seg| i < seg.rows() && !self.is_dead(s, i)),
            RowRef::Run(k, i) => self
                .runs
                .get(k as usize)
                .is_some_and(|(run, dead)| i < run.len() && !dead.get(i)),
        }
    }

    /// The folder a living row is in.
    pub(crate) fn parent_of_row(&self, r: RowRef) -> FolderId {
        match r {
            RowRef::Base(s, i) => {
                let seg = &self.base.segments[s as usize];
                seg.folder_ids.get(seg.folder_of_row(i))
            }
            RowRef::Run(k, i) => self
                .layout()
                .id_at(self.runs[k as usize].0.parent[i as usize]),
        }
    }

    pub(crate) fn entry(&self, hit: Hit) -> Option<Entry<'a>> {
        let r = hit.row();
        if !self.is_living(r) {
            return None;
        }
        let (name, found) = self.row(r);
        Some(Entry {
            name: self.name(name),
            parent: self.parent_of_row(r),
            is_dir: found.is_dir,
            size: found.size,
            modified: found.modified,
            folder: found.folder,
            extra: found.extra,
        })
    }

    pub(crate) fn write_path(
        &self,
        hit: Hit,
        out: &mut Vec<u8>,
        stack: &mut Vec<u32>,
    ) -> Option<Entry<'a>> {
        let entry = self.entry(hit)?;
        stack.clear();
        let mut folder = entry.parent;
        while folder != ROOT {
            let e = self.tree.dir.get(folder)?;
            stack.push(e.name);
            folder = e.parent;
        }
        out.clear();
        let mut first = true;
        for &id in stack.iter().rev() {
            push_component(out, &self.name(id), first);
            first = false;
        }
        push_component(out, &entry.name, first);
        Some(entry)
    }

    pub(crate) fn path(&self, hit: Hit) -> Option<Vec<Name<'a>>> {
        let entry = self.entry(hit)?;
        let mut names = vec![entry.name];
        let mut folder = entry.parent;
        while folder != ROOT {
            let e = self.tree.dir.get(folder)?;
            names.push(self.name(e.name));
            folder = e.parent;
        }
        names.reverse();
        Some(names)
    }

    pub(crate) fn lookup(&self, parent: FolderId, name: &[u8]) -> Option<Hit> {
        let id = self.find_name(name)?;
        let e = self.tree.dir.get(parent)?;
        for (k, (run, dead)) in self.runs.iter().enumerate().rev() {
            if let Some(i) = run.find(e.pos, id, &|n| self.rank(n)) {
                if !dead.get(i) {
                    return Some(Hit::of(RowRef::Run(k as u32, i)));
                }
            }
        }
        let (s, a, b) = self.layout().run(e.pos)?;
        let seg = &self.base.segments[s];
        let rank = self.rank(id);
        let i = a + seg
            .name_ids
            .range(a as usize, b as usize)
            .binary_search_by_key(&rank, |&d| self.rank(d))
            .ok()? as u32;
        (!self.is_dead(s as u32, i)).then(|| Hit::of(RowRef::Base(s as u32, i)))
    }

    pub(crate) fn children(&self, folder: FolderId) -> Option<Vec<Hit>> {
        self.tree.dir.get(folder)?;
        Some(
            self.living_rows(folder)
                .into_iter()
                .map(|(_, r)| Hit::of(r))
                .collect(),
        )
    }

    pub(crate) fn folder_by_path(&self, components: &[&[u8]]) -> Option<FolderId> {
        let mut folder = ROOT;
        for name in components {
            let hit = self.lookup(folder, name)?;
            folder = self.row(hit.row()).1.folder?;
        }
        Some(folder)
    }
}

/// Add one name to a path being written, as `PathBuf::push` adds it in the engine's `path_of`:
/// the first name after `/` (on Windows, the drive `C:` followed by `\`), each later one after
/// a separator unless the path already ends in one. A name is never absolute, so no push
/// replaces the path.
fn push_component(out: &mut Vec<u8>, name: &[u8], first: bool) {
    if cfg!(windows) {
        if first {
            out.extend_from_slice(name);
            out.push(b'\\');
            return;
        }
        if !matches!(out.last(), Some(b'\\' | b'/')) {
            out.push(b'\\');
        }
    } else if out.last() != Some(&b'/') {
        out.push(b'/');
    }
    out.extend_from_slice(name);
}
