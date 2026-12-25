//! The delta: what has changed since the base was built, apart from the tree.
//!
//! A run is a small immutable table of new rows, keyed by the parent's position and sorted by
//! it and the name's rank. New names are names the dictionary does not have. Counts are the
//! entries per name and the count tables, kept exact on every publish.

use crate::attr::bias;
use crate::attr::{Attr, AttrSet, Attrs, Optional};
use crate::chunks::{Bits, Chunked};
use crate::classes::ClassCounts;
use crate::counts::CountTables;
use crate::dict::{Dictionary, Name};
use crate::ext::{extension_of, Extensions, NO_EXT};
use crate::fold::{cmp_folded, fold_byte};
use crate::needle::{Needle, Reach};
use crate::scan::scan;
use crate::search::{kernel_of, KernelChoice, NameIndex, Options};
use crate::tree::FolderId;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

/// The rank of a dictionary name: after every new name that sorts before it.
#[inline]
pub(crate) fn dict_rank(id: u32) -> u64 {
    (id as u64) << 32 | 0xFFFF_FFFF
}

/// One row of a run, as handed to `Run::build`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RunRow {
    pub(crate) parent: u64,
    pub(crate) name: u32,
    pub(crate) is_dir: bool,
    pub(crate) size: u64,
    pub(crate) modified: i64,
    /// The folder a folder row stands for; `NONE` for a file.
    pub(crate) folder: FolderId,
    /// The optional attributes, flags included; only those the index keeps are kept.
    pub(crate) extra: Attrs,
}

/// A small immutable table of rows, sorted by parent position and then by name rank.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Run {
    pub(crate) parent: Vec<u64>,
    pub(crate) name: Vec<u32>,
    pub(crate) flags: Vec<u8>,
    pub(crate) size: Vec<u64>,
    /// Biased as in the base, so that times compare as unsigned numbers.
    pub(crate) modified: Vec<u64>,
    pub(crate) folder: Vec<FolderId>,
    /// The rows sorted by name ID, then row.
    pub(crate) by_name: Vec<u32>,
    /// Rows per block: the base's block size, so a run's blocks are as fine as the base's.
    pub(crate) block_rows: u32,
    /// For each block of `block_rows` rows, the least and greatest size and stored time.
    pub(crate) blocks: Vec<RunBlock>,
    /// The columns of the optional attributes, at `Attr::optional`: present exactly for the
    /// attributes the index keeps, so a run of an index that keeps none costs nothing more.
    pub(crate) extra: Optional<RunColumn>,
}

/// An optional attribute's values in a run, in the stored form, with the least and greatest
/// of each block: what `RunBlock` holds for size and modified time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RunColumn {
    pub(crate) values: Vec<u64>,
    pub(crate) blocks: Vec<(u64, u64)>,
}

/// The least and greatest of some values; `(u64::MAX, 0)` for none.
fn min_max(v: &[u64]) -> (u64, u64) {
    v.iter()
        .fold((u64::MAX, 0), |(lo, hi), &x| (lo.min(x), hi.max(x)))
}

impl RunColumn {
    fn headers(values: &[u64], block_rows: usize) -> Vec<(u64, u64)> {
        values.chunks(block_rows).map(min_max).collect()
    }
}

/// The header of a block of run rows: the least and greatest of its sizes and of its stored
/// times. A query passes over the block when its range or its window cannot hold any of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RunBlock {
    pub(crate) size: (u64, u64),
    pub(crate) modified: (u64, u64),
}

impl RunBlock {
    /// The least and greatest value of size or modified time in the block. The optional
    /// attributes keep theirs in their `RunColumn`: see `Run::block_range`.
    #[inline]
    pub(crate) fn range(&self, attr: Attr) -> (u64, u64) {
        match attr {
            Attr::Size => self.size,
            Attr::Modified => self.modified,
            Attr::Created | Attr::Accessed | Attr::Owner => {
                unreachable!("{attr:?} has its block headers in its own column")
            }
        }
    }

    fn of(size: &[u64], modified: &[u64]) -> RunBlock {
        RunBlock {
            size: min_max(size),
            modified: min_max(modified),
        }
    }
}

impl Run {
    /// A run of these rows, in blocks of `block_rows`, keeping the optional attributes of
    /// `attrs`. `rank` orders names; no two rows may share a parent and a name.
    pub(crate) fn build(
        mut rows: Vec<RunRow>,
        rank: &impl Fn(u32) -> u64,
        block_rows: usize,
        attrs: AttrSet,
    ) -> Run {
        assert!(block_rows > 0, "a block holds at least one row");
        rows.sort_unstable_by_key(|r| (r.parent, rank(r.name)));
        let mut run = Run {
            parent: Vec::with_capacity(rows.len()),
            name: Vec::with_capacity(rows.len()),
            flags: Vec::with_capacity(rows.len()),
            size: Vec::with_capacity(rows.len()),
            modified: Vec::with_capacity(rows.len()),
            folder: Vec::with_capacity(rows.len()),
            by_name: Vec::new(),
            block_rows: u32::try_from(block_rows).expect("a block's rows fit a row number"),
            blocks: Vec::new(),
            extra: attrs.columns(RunColumn::default),
        };
        let flag_bits = attrs.flag_bits();
        let columns = attrs.has_columns();
        for r in rows {
            run.parent.push(r.parent);
            run.name.push(r.name);
            let dir = if r.is_dir { crate::base::FLAG_DIR } else { 0 };
            run.flags.push(dir | (r.extra.flags & flag_bits));
            run.size.push(r.size);
            run.modified.push(bias(r.modified));
            run.folder.push(r.folder);
            if columns {
                for (attr, col) in Attr::OPTIONAL.into_iter().zip(&mut run.extra) {
                    if let Some(col) = col {
                        col.values.push(r.extra.stored(attr));
                    }
                }
            }
        }
        let mut by_name: Vec<u32> = (0..run.len()).collect();
        by_name.sort_unstable_by_key(|&i| (run.name[i as usize], i));
        run.by_name = by_name;
        run.blocks = run
            .size
            .chunks(block_rows)
            .zip(run.modified.chunks(block_rows))
            .map(|(s, m)| RunBlock::of(s, m))
            .collect();
        for col in run.extra.iter_mut().flatten() {
            col.blocks = RunColumn::headers(&col.values, block_rows);
        }
        run
    }

    /// The block holding row `i`.
    #[inline]
    pub(crate) fn block_of(&self, i: u32) -> usize {
        (i / self.block_rows) as usize
    }

    /// The rows of block `b`.
    pub(crate) fn block_rows_of(&self, b: usize) -> Range<u32> {
        let a = b as u32 * self.block_rows;
        a..(a + self.block_rows).min(self.len())
    }

    pub(crate) fn len(&self) -> u32 {
        self.parent.len() as u32
    }

    pub(crate) fn row(&self, i: u32) -> RunRow {
        let i = i as usize;
        RunRow {
            parent: self.parent[i],
            name: self.name[i],
            is_dir: self.flags[i] & crate::base::FLAG_DIR != 0,
            size: self.size[i],
            modified: crate::attr::unbias(self.modified[i]),
            folder: self.folder[i],
            extra: self.attrs_of(i),
        }
    }

    /// The optional attributes of row `i`; unknown where the run has no column.
    pub(crate) fn attrs_of(&self, i: usize) -> Attrs {
        Attrs::of_row(self.flags[i], |k| {
            self.extra[k].as_ref().map(|c| c.values[i])
        })
    }

    /// The least and greatest value of an attribute in block `b`.
    #[inline]
    pub(crate) fn block_range(&self, b: usize, attr: Attr) -> (u64, u64) {
        match attr.optional() {
            None => self.blocks[b].range(attr),
            Some(k) => match &self.extra[k] {
                Some(col) => col.blocks[b],
                None => crate::base::not_kept(attr),
            },
        }
    }

    /// The values of an attribute, one per row, in the stored form.
    #[inline]
    pub(crate) fn values(&self, attr: Attr) -> &[u64] {
        match attr {
            Attr::Size => &self.size,
            Attr::Modified => &self.modified,
            Attr::Created | Attr::Accessed | Attr::Owner => attr
                .optional()
                .and_then(|k| self.extra[k].as_ref())
                .map_or_else(|| crate::base::not_kept(attr), |c| &c.values),
        }
    }

    pub(crate) fn is_dir(&self, i: u32) -> bool {
        self.flags[i as usize] & crate::base::FLAG_DIR != 0
    }

    /// The rows keyed by a parent position in `a..b`.
    pub(crate) fn rows_in(&self, a: u64, b: u64) -> Range<u32> {
        let i = self.parent.partition_point(|&p| p < a) as u32;
        let j = self.parent.partition_point(|&p| p < b) as u32;
        i..j
    }

    /// The rows of the folder at position `parent`, in name order.
    pub(crate) fn rows_of(&self, parent: u64) -> Range<u32> {
        self.rows_in(parent, parent + 1)
    }

    /// The row with this parent and name, by binary search.
    pub(crate) fn find(&self, parent: u64, name: u32, rank: &impl Fn(u32) -> u64) -> Option<u32> {
        let r = self.rows_of(parent);
        let want = rank(name);
        let k = r.start as usize
            + self.name[r.start as usize..r.end as usize].partition_point(|&n| rank(n) < want);
        (k < r.end as usize && self.name[k] == name).then_some(k as u32)
    }

    /// The rows carrying name `id`, ascending.
    pub(crate) fn rows_named(&self, id: u32) -> &[u32] {
        let i = self
            .by_name
            .partition_point(|&r| self.name[r as usize] < id);
        let j = self
            .by_name
            .partition_point(|&r| self.name[r as usize] <= id);
        &self.by_name[i..j]
    }

    /// One run of the living rows of these runs, in blocks of `block_rows`, keeping the
    /// optional attributes of `attrs`. With equal keys in two runs only one can be living,
    /// which the caller guarantees.
    pub(crate) fn merge(
        runs: &[(&Run, &Bits)],
        rank: &impl Fn(u32) -> u64,
        block_rows: usize,
        attrs: AttrSet,
    ) -> Run {
        let mut rows = Vec::new();
        for (run, dead) in runs {
            rows.extend((0..run.len()).filter(|&i| !dead.get(i)).map(|i| run.row(i)));
        }
        Run::build(rows, rank, block_rows, attrs)
    }

    pub(crate) fn bytes(&self) -> usize {
        self.parent.len() * (8 + 4 + 1 + 8 + 8 + 4 + 4)
            + self.blocks.len() * std::mem::size_of::<RunBlock>()
            + self
                .extra
                .iter()
                .flatten()
                .map(|c| c.values.len() * 8 + c.blocks.len() * 16)
                .sum::<usize>()
    }

    /// Check both orderings, and that the run keeps exactly the optional attributes of
    /// `attrs`.
    pub(crate) fn check(&self, rank: &impl Fn(u32) -> u64, attrs: AttrSet) -> Result<(), String> {
        let n = self.parent.len();
        if [
            self.name.len(),
            self.flags.len(),
            self.size.len(),
            self.modified.len(),
            self.folder.len(),
            self.by_name.len(),
        ]
        .iter()
        .any(|&l| l != n)
        {
            return Err("a run has columns of different lengths".to_string());
        }
        for i in 1..n {
            let a = (self.parent[i - 1], rank(self.name[i - 1]));
            let b = (self.parent[i], rank(self.name[i]));
            if a >= b {
                return Err(format!("a run is not sorted by parent and name at row {i}"));
            }
        }
        let mut sorted: Vec<u32> = (0..n as u32).collect();
        sorted.sort_unstable_by_key(|&i| (self.name[i as usize], i));
        if sorted != self.by_name {
            return Err("a run's name ordering is wrong".to_string());
        }
        if self.block_rows == 0 {
            return Err("a run has blocks of no rows".to_string());
        }
        let want: Vec<RunBlock> = self
            .size
            .chunks(self.block_rows as usize)
            .zip(self.modified.chunks(self.block_rows as usize))
            .map(|(s, m)| RunBlock::of(s, m))
            .collect();
        if want != self.blocks {
            return Err("a run's block headers do not match its rows".to_string());
        }
        let allowed = crate::base::FLAG_DIR | attrs.flag_bits();
        if self.flags.iter().any(|&f| f & !allowed != 0) {
            return Err("a run row has an unknown flag bit".to_string());
        }
        for (attr, col) in Attr::OPTIONAL.into_iter().zip(&self.extra) {
            if col.is_some() != attrs.contains(attr.needs()) {
                return Err(format!(
                    "a run's {attr:?} column is there when not kept, or missing when kept"
                ));
            }
            let Some(col) = col else { continue };
            if col.values.len() != n {
                return Err("a run has columns of different lengths".to_string());
            }
            if col.blocks != RunColumn::headers(&col.values, self.block_rows as usize) {
                return Err(format!(
                    "a run's {attr:?} block headers do not match its rows"
                ));
            }
            if attr == Attr::Owner && col.values.iter().any(|&v| v > u32::MAX as u64) {
                return Err("a run's owner is past the largest user ID".to_string());
            }
        }
        Ok(())
    }
}

/// Names the dictionary does not have, in chunks laid out like the dictionary so that the scan
/// kernel reads them. A name never spans chunks. The k-th new name has ID `first + k`.
#[derive(Clone)]
pub(crate) struct NewNames {
    /// The ID of the first new name: the dictionary's name count.
    pub(crate) first: u32,
    chunks: Vec<Arc<Dictionary>>,
    /// The number of new names before each chunk.
    starts: Vec<u32>,
    /// For each new name: how many dictionary names sort before it.
    before: Chunked<u32>,
    /// For each new name: its extension ID, or `NO_EXT`.
    ext: Chunked<u32>,
    /// New names in dictionary order, as numbers `0..` among the new names; and for each, its
    /// index in that order. Both cover the names added before the last `settle`.
    order: Arc<Vec<u32>>,
    index: Arc<Vec<u32>>,
    /// The names added since the last `settle`, by their bytes. Empty in a snapshot.
    fresh: HashMap<Box<[u8]>, u32>,
    /// Extensions that the base's table does not have, folded; their IDs follow the base's.
    /// `ext_order` and `fresh_exts` are to them what `order` and `fresh` are to the names: any
    /// text after a last dot is an extension, so there can be nearly as many.
    exts: Chunked<Box<[u8]>>,
    ext_order: Arc<Vec<u32>>,
    fresh_exts: HashMap<Box<[u8]>, u32>,
    ext_first: u32,
    chunk_bytes: usize,
}

impl NewNames {
    pub(crate) fn new(dict: &Dictionary, exts: &Extensions, chunk_bytes: usize) -> NewNames {
        assert!(
            chunk_bytes > crate::needle::MAX_NEEDLE,
            "a chunk holds a long name"
        );
        NewNames {
            first: dict.names() as u32,
            chunks: Vec::new(),
            starts: Vec::new(),
            before: Chunked::new(4096),
            ext: Chunked::new(4096),
            order: Arc::new(Vec::new()),
            index: Arc::new(Vec::new()),
            fresh: HashMap::new(),
            exts: Chunked::new(256),
            ext_order: Arc::new(Vec::new()),
            fresh_exts: HashMap::new(),
            ext_first: exts.len() as u32,
            chunk_bytes,
        }
    }

    /// Number of new names.
    pub(crate) fn len(&self) -> u32 {
        self.before.len() as u32
    }

    /// Whether `id` is a new name's ID.
    #[inline]
    pub(crate) fn is_new(&self, id: u32) -> bool {
        id >= self.first
    }

    pub(crate) fn name(&self, id: u32) -> &[u8] {
        let k = id - self.first;
        let c = self.starts.partition_point(|&s| s <= k) - 1;
        self.chunks[c].raw_name(k - self.starts[c])
    }

    pub(crate) fn ext_of(&self, id: u32) -> u32 {
        *self
            .ext
            .get((id - self.first) as usize)
            .expect("a new name")
    }

    /// One past the highest extension ID.
    pub(crate) fn ext_count(&self) -> u32 {
        self.ext_first + self.exts.len() as u32
    }

    /// The ID of an extension, given without the dot, in any case: the base's or a new one.
    pub(crate) fn find_ext(&self, base: &Extensions, ext: &[u8]) -> Option<u32> {
        base.find(ext).or_else(|| self.find_new_ext(&folded(ext)))
    }

    /// The ID of a new extension, given folded.
    fn find_new_ext(&self, ext: &[u8]) -> Option<u32> {
        let name = |k: u32| &**self.exts.get(k as usize).expect("a new extension");
        let k = match self.fresh_exts.get(ext) {
            Some(&k) => k,
            None => {
                let i = self.ext_order.partition_point(|&k| name(k) < ext);
                *self.ext_order.get(i).filter(|&&k| name(k) == ext)?
            }
        };
        Some(self.ext_first + k)
    }

    /// The bytes of extension `id`, folded.
    pub(crate) fn ext_name<'a>(&'a self, base: &'a Extensions, id: u32) -> &'a [u8] {
        if id < self.ext_first {
            base.get(id)
        } else {
            self.exts
                .get((id - self.ext_first) as usize)
                .expect("a new extension")
        }
    }

    /// Add a name the dictionary does not have. `exts` finds an extension among those already
    /// known; a new one is added. Returns its ID.
    pub(crate) fn add(&mut self, name: &[u8], dict: &Dictionary, base_exts: &Extensions) -> u32 {
        let id = self.first + self.len();
        let fits = self
            .chunks
            .last()
            .is_some_and(|c| c.len_bytes() + name.len() < self.chunk_bytes);
        if !fits {
            self.starts.push(self.len());
            self.chunks.push(Arc::new(Dictionary::unsorted()));
        }
        Arc::make_mut(self.chunks.last_mut().expect("a chunk")).push(name);
        let before = dict_before(dict, name);
        self.before.push(before);
        let ext = match extension_of(name) {
            None => NO_EXT,
            Some(e) => self.find_ext(base_exts, e).unwrap_or_else(|| {
                let (id, e) = (self.ext_count(), folded(e));
                self.fresh_exts.insert(e.clone(), id - self.ext_first);
                self.exts.push(e);
                id
            }),
        };
        self.ext.push(ext);
        self.fresh.insert(name.into(), id);
        id
    }

    /// Put the names and extensions added since the last call into order among the others.
    pub(crate) fn settle(&mut self) {
        if self.fresh.is_empty() {
            return;
        }
        let name = |k: u32| self.name(self.first + k);
        let order = grown_order(&self.order, self.len(), |a, b| cmp_folded(name(a), name(b)));
        let mut index = vec![0u32; order.len()];
        for (at, &k) in order.iter().enumerate() {
            index[k as usize] = at as u32;
        }
        self.order = Arc::new(order);
        self.index = Arc::new(index);
        self.fresh = HashMap::new();
        if !self.fresh_exts.is_empty() {
            let ext = |k: u32| self.exts.get(k as usize);
            let order = grown_order(&self.ext_order, self.exts.len() as u32, |a, b| {
                ext(a).cmp(&ext(b))
            });
            self.ext_order = Arc::new(order);
            self.fresh_exts = HashMap::new();
        }
    }

    /// Whether a name has its place among the new names: a dictionary name, or a new name
    /// added before the last `settle`.
    #[inline]
    pub(crate) fn is_settled(&self, id: u32) -> bool {
        id < self.first || ((id - self.first) as usize) < self.order.len()
    }

    /// The rank of a name: a dictionary name's from its ID, a new name's from the dictionary
    /// names before it and its place among the new names. Valid after `settle`.
    #[inline]
    pub(crate) fn rank(&self, id: u32) -> u64 {
        if id < self.first {
            return dict_rank(id);
        }
        let k = (id - self.first) as usize;
        (*self.before.get(k).expect("a new name") as u64) << 32 | self.index[k] as u64
    }

    /// The ID of a new name with exactly these bytes.
    pub(crate) fn find(&self, name: &[u8]) -> Option<u32> {
        if let Some(&id) = self.fresh.get(name) {
            return Some(id);
        }
        let i = self
            .order
            .partition_point(|&k| cmp_folded(self.name(self.first + k), name).is_lt());
        let k = *self.order.get(i)?;
        (self.name(self.first + k) == name).then_some(self.first + k)
    }

    /// How many dictionary names sort before new name `id`, as recorded when it was added.
    pub(crate) fn before(&self, id: u32) -> u32 {
        *self
            .before
            .get((id - self.first) as usize)
            .expect("a new name")
    }

    /// Every new name in dictionary order. Valid after `settle`.
    pub(crate) fn in_order(&self) -> impl Iterator<Item = u32> + '_ {
        self.order.iter().map(move |&k| self.first + k)
    }

    /// Every new name matching the needle, in order of arrival: scanned chunk by chunk with the
    /// kernel, or with the naive kernel tested one by one.
    pub(crate) fn matching(&self, nd: &Needle, opt: &Options) -> Vec<u32> {
        let mut out = Vec::new();
        if opt.kernel == KernelChoice::Naive {
            for k in 0..self.len() {
                if nd.matches(self.name(self.first + k)) {
                    out.push(self.first + k);
                }
            }
            return out;
        }
        for (c, chunk) in self.chunks.iter().enumerate() {
            let base = self.first + self.starts[c];
            let mut carry = 0u64;
            scan(
                chunk,
                0,
                chunk.blocks(),
                nd,
                &mut carry,
                true,
                kernel_of(opt),
                &mut |id| {
                    out.push(base + id);
                    true
                },
            );
        }
        let extra = self.side_only(nd);
        if !extra.is_empty() {
            out.extend(extra);
            out.sort_unstable();
        }
        out
    }

    /// The new names that match by their fold but whose bytes the scan does not find, in order
    /// of arrival (see `side.rs`).
    pub(crate) fn side_only(&self, nd: &Needle) -> Vec<u32> {
        if nd.reach == Reach::Ascii {
            return Vec::new();
        }
        (self.first..self.first + self.len())
            .filter(|&id| {
                let name = self.name(id);
                !name.is_ascii() && !nd.matches_bytes(name) && nd.matches(name)
            })
            .collect()
    }

    pub(crate) fn bytes(&self) -> usize {
        self.chunks
            .iter()
            .map(|c| c.bytes().0 + c.bytes().1)
            .sum::<usize>()
            + self.len() as usize * 16
            + self.exts.bytes()
            + self.exts.iter().map(|e| e.len()).sum::<usize>()
            + self.ext_order.len() * 4
    }
}

/// A name or an extension with ASCII case folded, as the tables hold it.
fn folded(name: &[u8]) -> Box<[u8]> {
    name.iter().map(|&b| fold_byte(b)).collect()
}

/// `old`, an order of the numbers below its length, with the numbers from there to `n` put in
/// their places. Each is found by binary search, and one pass copies.
fn grown_order(old: &[u32], n: u32, cmp: impl Fn(u32, u32) -> Ordering) -> Vec<u32> {
    let mut fresh: Vec<u32> = (old.len() as u32..n).collect();
    fresh.sort_unstable_by(|&a, &b| cmp(a, b));
    let mut out = Vec::with_capacity(n as usize);
    let mut from = 0;
    for k in fresh {
        let at = from + old[from..].partition_point(|&o| cmp(o, k).is_lt());
        out.extend_from_slice(&old[from..at]);
        out.push(k);
        from = at;
    }
    out.extend_from_slice(&old[from..]);
    out
}

/// How many dictionary names sort before `name`.
pub(crate) fn dict_before(dict: &Dictionary, name: &[u8]) -> u32 {
    let (mut lo, mut hi) = (0u32, dict.names() as u32);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if cmp_folded(&dict.name(mid), name).is_lt() {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

/// The names of an index and those new to it, by ID.
pub(crate) struct AllNames<'a> {
    pub(crate) base: &'a NameIndex,
    pub(crate) new: &'a NewNames,
}

impl<'a> AllNames<'a> {
    fn name(&self, id: u32) -> Name<'a> {
        match self.new.is_new(id) {
            true => Name::raw(self.new.name(id)),
            false => self.base.dictionary().name(id),
        }
    }

    fn ext_of(&self, id: u32) -> u32 {
        match self.new.is_new(id) {
            true => self.new.ext_of(id),
            false => self.base.extensions().of_name(id),
        }
    }
}

/// The distinct sequences of one and two bytes in a folded name.
fn short_grams(f: &[u8]) -> (Vec<u8>, Vec<u16>) {
    let mut k1 = f.to_vec();
    let mut k2: Vec<u16> = f
        .windows(2)
        .map(|w| (w[0] as u16) << 8 | w[1] as u16)
        .collect();
    k1.sort_unstable();
    k1.dedup();
    k2.sort_unstable();
    k2.dedup();
    (k1, k2)
}

/// The distinct sequences of three bytes in a folded name.
fn triples(f: &[u8]) -> Vec<u32> {
    let mut k3: Vec<u32> = f
        .windows(3)
        .map(|w| (w[0] as u32) << 16 | (w[1] as u32) << 8 | w[2] as u32)
        .collect();
    k3.sort_unstable();
    k3.dedup();
    k3
}

/// The changes to the three-byte table in one bucket: `(names, entries)` by sequence.
type G3Changes = crate::counts::G3Map<(i64, i64)>;

/// The one-, two- and three-byte tables, as `validate_snapshot` compares them.
pub(crate) type Tables = (
    Vec<(u32, u64)>,
    Vec<(u32, u64)>,
    crate::counts::G3Map<(u32, u64)>,
);

/// Buckets of the three-byte table's changes.
const G3_BUCKETS: usize = 4096;

/// The smallest chunk of the one- and two-byte tables, whatever `chunk` a base was built with.
/// The pair table has 65,536 entries, and each new snapshot cuts it into chunks of its own: at
/// a chunk of 2 entries that was 32,768 allocations to make and later free, and they were 70%
/// of the instructions of the store's crash tests (2026-12-06). A change still copies only its
/// chunk: 4 KiB at this floor, 64 KiB at the default chunk of 4,096 entries.
const TABLE_CHUNK_MIN: usize = 256;

#[inline]
fn g3_bucket(k: u32) -> usize {
    (k.wrapping_mul(0x9E37_79B9) >> 20) as usize % G3_BUCKETS
}

/// Living entries per name, and the count tables over the names with a living entry.
#[derive(Clone)]
pub(crate) struct Counts {
    /// Entries per dictionary name, in chunks; an absent chunk is read from the dictionary.
    dict_weights: Vec<Option<Arc<Vec<u32>>>>,
    chunk: usize,
    /// Entries per new name.
    new_weights: Chunked<u32>,
    /// `(names, entries)` by folded byte, and by pair of folded bytes.
    g1: Chunked<(u32, u64)>,
    g2: Chunked<(u32, u64)>,
    /// Changes to the base's three-byte table, `(names, entries)`, in buckets by hash.
    g3: Vec<Option<Arc<G3Changes>>>,
    /// `(names, entries)` per extension ID, the base's and new ones.
    ext: Chunked<(u64, u64)>,
    /// Entries and folders per type class, for the empty query and queries of one or two bytes.
    pub(crate) classes: ClassCounts,
}

impl Counts {
    pub(crate) fn new(
        dict: &Dictionary,
        tables: &CountTables,
        exts: &Extensions,
        folders: &crate::tree::Directory,
        chunk: usize,
    ) -> Counts {
        Counts {
            classes: ClassCounts::new(folders.named().clone()),
            dict_weights: vec![None; dict.names().div_ceil(chunk)],
            chunk,
            new_weights: Chunked::new(chunk),
            g1: Chunked::from_vec(tables.g1.clone(), chunk.max(TABLE_CHUNK_MIN)),
            g2: Chunked::from_vec(tables.g2.clone(), chunk.max(TABLE_CHUNK_MIN)),
            g3: vec![None; G3_BUCKETS],
            ext: Chunked::from_vec(
                (0..exts.len() as u32).map(|e| exts.count(e)).collect(),
                chunk,
            ),
        }
    }

    /// Living entries carrying name `id`.
    #[inline]
    pub(crate) fn weight(&self, dict: &Dictionary, id: u32) -> u32 {
        let n = dict.names() as u32;
        if id >= n {
            return self
                .new_weights
                .get((id - n) as usize)
                .copied()
                .unwrap_or(0);
        }
        let c = id as usize / self.chunk;
        match &self.dict_weights[c] {
            None => dict.weight(id),
            Some(w) => w[id as usize % self.chunk],
        }
    }

    fn set_weight(&mut self, dict: &Dictionary, id: u32, w: u32) {
        let n = dict.names() as u32;
        if id >= n {
            let k = (id - n) as usize;
            while self.new_weights.len() <= k {
                self.new_weights.push(0);
            }
            self.new_weights.set(k, w);
            return;
        }
        let c = id as usize / self.chunk;
        let chunk = self.dict_weights[c].get_or_insert_with(|| {
            let a = c * self.chunk;
            let b = (a + self.chunk).min(dict.names());
            Arc::new((a as u32..b as u32).map(|i| dict.weight(i)).collect())
        });
        Arc::make_mut(chunk)[id as usize % self.chunk] = w;
    }

    /// Apply the net change of entries per name of one batch.
    pub(crate) fn apply(&mut self, net: &[(u32, i64)], all: &AllNames<'_>) {
        let dict = all.base.dictionary();
        for &(id, delta) in net {
            if delta == 0 {
                continue;
            }
            let old = self.weight(dict, id) as i64;
            let w = old + delta;
            assert!(
                w >= 0 && w <= u32::MAX as i64,
                "a name's entry count stays in range"
            );
            self.set_weight(dict, id, w as u32);
            let names = (w > 0) as i64 - (old > 0) as i64;
            let name = all.name(id);
            let f = folded(&name);
            let (k1, k2) = short_grams(&f);
            self.classes.change(&name, &k1, &k2, delta, 0);
            for k in k1 {
                let e = self.g1.get_mut(k as usize);
                *e = (add(e.0 as u64, names) as u32, add(e.1, delta));
            }
            for k in k2 {
                let e = self.g2.get_mut(k as usize);
                *e = (add(e.0 as u64, names) as u32, add(e.1, delta));
            }
            for k in triples(&f) {
                let bucket = self.g3[g3_bucket(k)].get_or_insert_with(Default::default);
                let e = Arc::make_mut(bucket).entry(k).or_insert((0, 0));
                e.0 += names;
                e.1 += delta;
            }
            let x = all.ext_of(id);
            if x != NO_EXT {
                while self.ext.len() <= x as usize {
                    self.ext.push((0, 0));
                }
                let e = self.ext.get_mut(x as usize);
                *e = (add(e.0, names), add(e.1, delta));
            }
        }
    }

    /// Apply the net change of living folders per name of one batch.
    pub(crate) fn apply_folders(&mut self, net: &[(u32, i64)], all: &AllNames<'_>) {
        for &(id, delta) in net {
            if delta != 0 {
                let name = all.name(id);
                let (k1, k2) = short_grams(&folded(&name));
                self.classes.change(&name, &k1, &k2, 0, delta);
            }
        }
    }

    /// `(names, entries)` for a folded query of one to three bytes; `None` for other lengths.
    pub(crate) fn lookup(&self, ix: &NameIndex, folded: &[u8]) -> Option<(u64, u64)> {
        let (names, entries) = match *folded {
            [a] => *self.g1.get(a as usize).expect("256 entries"),
            [a, b] => *self
                .g2
                .get(((a as usize) << 8) | b as usize)
                .expect("65,536 entries"),
            [a, b, c] => {
                let k = ((a as u32) << 16) | ((b as u32) << 8) | c as u32;
                let (n, e) = ix.counts.g3_if_built()?.get(&k).copied().unwrap_or((0, 0));
                let (dn, de) = self.g3[g3_bucket(k)]
                    .as_ref()
                    .and_then(|m| m.get(&k).copied())
                    .unwrap_or((0, 0));
                (add(n as u64, dn) as u32, add(e, de))
            }
            _ => return None,
        };
        Some((names as u64, entries))
    }

    /// `(names, entries)` of extension `id`.
    pub(crate) fn ext_count(&self, id: u32) -> (u64, u64) {
        self.ext.get(id as usize).copied().unwrap_or((0, 0))
    }

    /// The living-entry counts beside the base's tables, the class table among them; the
    /// changes to the three-byte table are left out (a hash map's buckets, and small).
    pub(crate) fn sections<'a>(&'a self, s: &mut crate::pages::Sections<'a>) {
        for c in self.dict_weights.iter().flatten() {
            s.push("live counts", c);
        }
        self.new_weights.sections("live counts", s);
        self.g1.sections("live counts", s);
        self.g2.sections("live counts", s);
        self.ext.sections("live counts", s);
        self.classes.sections(s);
    }

    pub(crate) fn bytes(&self) -> usize {
        self.dict_weights
            .iter()
            .flatten()
            .map(|c| c.len() * 4)
            .sum::<usize>()
            + self.new_weights.bytes()
            + self.g1.bytes()
            + self.g2.bytes()
            + self
                .g3
                .iter()
                .flatten()
                .map(|m| m.capacity() * 21)
                .sum::<usize>()
            + self.ext.bytes()
            + self.classes.bytes()
    }

    /// The tables as a recount would give them, as `(g1, g2, g3)`, for `validate_snapshot`.
    pub(crate) fn recount(names: impl Iterator<Item = (Vec<u8>, u64)>) -> Tables {
        let mut g1 = vec![(0u32, 0u64); 256];
        let mut g2 = vec![(0u32, 0u64); 65536];
        let mut g3: crate::counts::G3Map<(u32, u64)> = Default::default();
        for (name, w) in names {
            if w == 0 {
                continue;
            }
            let f = folded(&name);
            let ((k1, k2), k3) = (short_grams(&f), triples(&f));
            for k in k1 {
                g1[k as usize].0 += 1;
                g1[k as usize].1 += w;
            }
            for k in k2 {
                g2[k as usize].0 += 1;
                g2[k as usize].1 += w;
            }
            for k in k3 {
                let e = g3.entry(k).or_insert((0, 0));
                e.0 += 1;
                e.1 += w;
            }
        }
        (g1, g2, g3)
    }

    /// The tables as they stand, in the same form as `recount`.
    pub(crate) fn tables(&self, ix: &NameIndex) -> Tables {
        let g1 = self.g1.iter().copied().collect();
        let g2 = self.g2.iter().copied().collect();
        let mut g3 = ix.counts.g3(ix.dictionary()).clone();
        for bucket in self.g3.iter().flatten() {
            for (&k, &(dn, de)) in bucket.iter() {
                let e = g3.entry(k).or_insert((0, 0));
                *e = (add(e.0 as u64, dn) as u32, add(e.1, de));
            }
        }
        g3.retain(|_, e| *e != (0, 0));
        (g1, g2, g3)
    }
}

#[inline]
fn add(a: u64, d: i64) -> u64 {
    (a as i64 + d) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::NameIndex;

    fn row(parent: u64, name: u32, is_dir: bool, size: u64) -> RunRow {
        RunRow {
            parent,
            name,
            is_dir,
            size,
            modified: -(size as i64),
            folder: if is_dir {
                100 + name
            } else {
                crate::tree::NONE
            },
            extra: Attrs::default(),
        }
    }

    #[test]
    fn a_run_finds_its_rows_by_parent_by_name_and_by_both() {
        let rank = |id: u32| dict_rank(id);
        let rows = vec![
            row(5, 3, false, 1),
            row(2, 9, true, 0),
            row(5, 1, false, 2),
            row(2, 3, false, 3),
            row(7, 3, false, 4),
        ];
        let run = Run::build(rows.clone(), &rank, 2, AttrSet::EMPTY);
        assert_eq!(run.check(&rank, AttrSet::EMPTY), Ok(()));
        assert_eq!(run.parent, vec![2, 2, 5, 5, 7]);
        assert_eq!(run.name, vec![3, 9, 1, 3, 3]);
        assert_eq!(run.rows_of(5), 2..4);
        assert_eq!(run.rows_of(6), 4..4);
        assert_eq!(run.rows_in(3, 8), 2..5);
        assert_eq!(run.rows_named(3), &[0, 3, 4]);
        assert_eq!(run.rows_named(2), &[] as &[u32]);
        assert_eq!(run.find(5, 3, &rank), Some(3));
        assert_eq!(run.find(5, 9, &rank), None);
        assert_eq!(run.row(1), row(2, 9, true, 0));
        assert!(run.is_dir(1) && !run.is_dir(0));
        // Blocks of two rows: sizes 3 and 0, then 2 and 1, then 4 alone.
        assert_eq!(
            run.blocks.iter().map(|b| b.size).collect::<Vec<_>>(),
            vec![(0, 3), (1, 2), (4, 4)]
        );
        assert_eq!((run.block_of(3), run.block_rows_of(2)), (1, 4..5));
        let mut bad = run.clone();
        bad.blocks[1].size.1 += 1;
        assert!(bad.check(&rank, AttrSet::EMPTY).is_err());
    }

    #[test]
    fn a_run_keeps_its_order_when_new_names_shift_their_ranks() {
        // Names 10 and 11 are new; 11 sorts before 10. Ranks change when a name is added
        // between them, and the run built before stays sorted.
        let before = |j10: u64, j11: u64| {
            move |id: u32| match id {
                10 => 4 << 32 | j10,
                11 => 4 << 32 | j11,
                i => dict_rank(i),
            }
        };
        let run = Run::build(
            vec![
                row(1, 10, false, 1),
                row(1, 11, false, 1),
                row(1, 4, false, 1),
            ],
            &before(1, 0),
            2,
            AttrSet::EMPTY,
        );
        assert_eq!(run.name, vec![11, 10, 4]);
        assert_eq!(run.check(&before(2, 0), AttrSet::EMPTY), Ok(()));
        assert_eq!(run.find(1, 10, &before(2, 0)), Some(1));
        assert!(run.check(&before(0, 1), AttrSet::EMPTY).is_err());
    }

    #[test]
    fn merging_runs_drops_their_dead_rows() {
        let rank = |id: u32| dict_rank(id);
        let a = Run::build(
            vec![
                row(1, 1, false, 1),
                row(1, 2, false, 2),
                row(3, 1, false, 3),
            ],
            &rank,
            2,
            AttrSet::EMPTY,
        );
        let b = Run::build(
            vec![row(1, 2, false, 9), row(2, 5, false, 5)],
            &rank,
            2,
            AttrSet::EMPTY,
        );
        let mut dead_a = Bits::new(3, 2);
        dead_a.set(1);
        let dead_b = Bits::new(2, 2);
        let m = Run::merge(&[(&a, &dead_a), (&b, &dead_b)], &rank, 2, AttrSet::EMPTY);
        let want = Run::build(
            vec![
                row(1, 1, false, 1),
                row(3, 1, false, 3),
                row(1, 2, false, 9),
                row(2, 5, false, 5),
            ],
            &rank,
            2,
            AttrSet::EMPTY,
        );
        assert_eq!(m, want);
        assert_eq!(m.check(&rank, AttrSet::EMPTY), Ok(()));
    }

    #[test]
    fn a_run_keeps_the_attributes_its_index_keeps_and_no_others() {
        let rank = |id: u32| dict_rank(id);
        let all = AttrSet::CREATED
            .union(AttrSet::ACCESSED)
            .union(AttrSet::OWNER)
            .union(AttrSet::FLAGS)
            .union(AttrSet::ONLINE);
        let with = |r: RunRow, created: i64, owner: u32, flags: u8| RunRow {
            extra: Attrs {
                created,
                accessed: created / 2,
                owner,
                flags,
            },
            ..r
        };
        let rows = vec![
            with(
                row(1, 1, false, 1),
                i64::MIN,
                u32::MAX,
                Attrs::HIDDEN | 1 | 0x80,
            ),
            with(row(1, 2, true, 0), -1, 0, Attrs::SYSTEM),
            with(
                row(1, 3, false, 2),
                i64::MAX,
                7,
                Attrs::FLAG_BITS | Attrs::ONLINE,
            ),
        ];
        for attrs in (0..32).map(|b| AttrSet::from_bits(b).unwrap()) {
            let run = Run::build(rows.clone(), &rank, 2, attrs);
            assert_eq!(run.check(&rank, attrs), Ok(()), "{attrs:?}");
            for (i, r) in rows.iter().enumerate() {
                let got = run.row(i as u32);
                assert_eq!(got.extra, r.extra.kept(attrs), "{attrs:?}");
                assert_eq!(got.is_dir, r.is_dir);
            }
            let merged = Run::merge(&[(&run, &Bits::new(3, 2))], &rank, 2, attrs);
            assert_eq!(merged, run);
            if attrs.is_empty() {
                assert_eq!(
                    run.bytes(),
                    Run::build(rows.clone(), &rank, 2, attrs).bytes()
                );
                assert!(run.extra.iter().all(Option::is_none));
            }
            // A set other than the run's own is refused.
            let other = AttrSet::from_bits(attrs.bits() ^ 1).unwrap();
            assert!(run.check(&rank, other).is_err(), "{attrs:?}");
        }
        // Block headers in the stored order: biased times, so the unknown time is the least.
        let run = Run::build(rows.clone(), &rank, 2, all);
        let created = Attr::Created;
        assert_eq!(run.block_range(0, created), (0, bias(-1)));
        assert_eq!(
            run.block_range(1, created),
            (bias(i64::MAX), bias(i64::MAX))
        );
        assert_eq!(run.block_range(0, Attr::Owner), (0, u32::MAX as u64));
        assert_eq!(run.values(Attr::Owner), &[u32::MAX as u64, 0, 7]);
        let mut bad = run.clone();
        bad.extra[2].as_mut().unwrap().values[0] = u32::MAX as u64 + 1;
        bad.extra[2].as_mut().unwrap().blocks[0].1 = u32::MAX as u64 + 1;
        assert!(bad.check(&rank, all).is_err());
        let mut bad = run.clone();
        bad.extra[0].as_mut().unwrap().blocks[1].0 -= 1;
        assert!(bad.check(&rank, all).is_err());
        let mut bad = run.clone();
        bad.extra[1].as_mut().unwrap().values.pop();
        assert!(bad.check(&rank, all).is_err());
        let mut bad = run;
        bad.flags[0] |= 0x20;
        assert!(bad.check(&rank, all).is_err());
    }

    fn base_names() -> NameIndex {
        NameIndex::build(
            ["alpha.txt", "Beta", "delta.RS", "gamma", "omega.txt"]
                .iter()
                .map(|n| (n.as_bytes().to_vec(), 1)),
        )
        .unwrap()
    }

    #[test]
    fn new_names_scan_and_rank_like_dictionary_names() {
        let ix = base_names();
        let dict = ix.dictionary();
        for chunk_bytes in [65, 66, 80, 200, 65_536] {
            let mut nn = NewNames::new(dict, ix.extensions(), chunk_bytes);
            let mut added: Vec<(u32, Vec<u8>)> = Vec::new();
            for i in 0..60 {
                let stem = ["zeta", "Alpha", "epsilon", "a"][i % 4];
                let ext = ["rs", "md", "TXT"][i % 3];
                let name = format!("{stem}{i}.{ext}");
                let id = nn.add(name.as_bytes(), dict, ix.extensions());
                assert_eq!(id, 5 + i as u32);
                added.push((id, name.into_bytes()));
            }
            // A name long enough to need a chunk of its own.
            let long = vec![b'q'; 64];
            let id = nn.add(&long, dict, ix.extensions());
            added.push((id, long));
            // Names and extensions are found before they are put in order and after, and so
            // are those added next.
            let found = |nn: &NewNames, added: &[(u32, Vec<u8>)]| {
                for (id, name) in added {
                    assert_eq!(nn.name(*id), name.as_slice());
                    assert_eq!(nn.find(name), Some(*id));
                    let ext = extension_of(name).map(|e| nn.find_ext(ix.extensions(), e).unwrap());
                    assert_eq!(nn.ext_of(*id), ext.unwrap_or(NO_EXT));
                }
            };
            found(&nn, &added);
            nn.settle();
            let exts = nn.ext_count();
            for name in ["b.zip", "c.a7", "d.MD", "e.ZIP"] {
                let id = nn.add(name.as_bytes(), dict, ix.extensions());
                added.push((id, name.into()));
            }
            assert_eq!(nn.ext_count(), exts + 2);
            found(&nn, &added);
            nn.settle();
            found(&nn, &added);
            assert_eq!(nn.find(b"alpha.txt"), None, "a dictionary name is not new");
            // Every name, dictionary and new, sorted by rank is sorted by `cmp_folded`.
            let mut all: Vec<(u64, Vec<u8>)> = (0..dict.names() as u32)
                .map(|id| (nn.rank(id), dict.name(id).to_vec()))
                .chain(added.iter().map(|(id, n)| (nn.rank(*id), n.clone())))
                .collect();
            all.sort();
            assert!(all.windows(2).all(|w| cmp_folded(&w[0].1, &w[1].1).is_lt()));
            let in_order: Vec<&[u8]> = nn.in_order().map(|id| nn.name(id)).collect();
            assert!(in_order.windows(2).all(|w| cmp_folded(w[0], w[1]).is_lt()));
            // The kernel and the plain test find the same names.
            for q in ["a", "ALPHA", "1.", "q", "zeta5", ".md", "nothing"] {
                let nd = Needle::new(q.as_bytes(), dict).unwrap();
                let want: Vec<u32> = added
                    .iter()
                    .filter(|(_, n)| nd.matches(n))
                    .map(|(id, _)| *id)
                    .collect();
                for kernel in [
                    KernelChoice::Naive,
                    KernelChoice::Scalar,
                    KernelChoice::Auto,
                ] {
                    // Options is non-exhaustive (index-names), so it is changed, not spelled.
                    let mut opt = Options::default();
                    opt.kernel = kernel;
                    let mut got = nn.matching(&nd, &opt);
                    got.sort_unstable();
                    assert_eq!(got, want, "{q} {kernel:?} {chunk_bytes}");
                }
            }
            // Extensions: the base's keep their IDs, new ones follow.
            let rs = ix.extensions().find(b"rs").unwrap();
            assert_eq!(nn.ext_of(5), rs, "zeta0.rs");
            let md = nn.find_ext(ix.extensions(), b"MD").unwrap();
            assert!(md >= ix.extensions().len() as u32);
            assert_eq!(nn.ext_of(6), md, "Alpha1.md");
            assert_eq!(nn.ext_name(ix.extensions(), md), b"md");
            assert_eq!(nn.ext_of(id), NO_EXT);
        }
    }

    #[test]
    fn counts_follow_net_changes_and_equal_a_recount() {
        let ix = base_names();
        let dict = ix.dictionary();
        let mut nn = NewNames::new(dict, ix.extensions(), 128);
        let fresh = nn.add(b"Gamma.md", dict, ix.extensions());
        nn.settle();
        let all = AllNames {
            base: &ix,
            new: &nn,
        };
        for chunk in [1, 3, 4096] {
            let mut counts = Counts::new(
                dict,
                &ix.counts,
                ix.extensions(),
                &crate::tree::Directory::new(Vec::new(), 4),
                chunk,
            );
            let start = counts.clone();
            // Remove every alpha.txt, add three Gamma.md, add two delta.RS.
            counts.apply(&[(0, -1), (fresh, 3), (2, 2)], &all);
            let weights: Vec<u32> = (0..6).map(|id| counts.weight(dict, id)).collect();
            assert_eq!(weights, vec![0, 1, 3, 1, 1, 3]);
            let living =
                (0..6u32).map(|id| (all.name(id).to_vec(), counts.weight(dict, id) as u64));
            assert_eq!(counts.tables(&ix), Counts::recount(living));
            // Names with an a: Beta, delta.RS, gamma, omega.txt, Gamma.md; alpha.txt has none
            // living. Entries: 1 + 3 + 1 + 1 + 3.
            assert_eq!(counts.lookup(&ix, b"a"), Some((5, 9)));
            assert_eq!(counts.lookup(&ix, b"md"), Some((1, 3)));
            assert_eq!(counts.lookup(&ix, b"alp"), Some((0, 0)));
            let txt = ix.extensions().find(b"txt").unwrap();
            assert_eq!(counts.ext_count(txt), (1, 1), "omega.txt is left");
            let md = nn.find_ext(ix.extensions(), b"md").unwrap();
            assert_eq!(counts.ext_count(md), (1, 3));
            // The start shares what did not change.
            assert_eq!(start.weight(dict, 0), 1);
            assert!(counts.g2.shared_with(&start.g2) > 0);
        }
    }

    #[test]
    fn an_unsorted_dictionary_grows_one_name_at_a_time() {
        let mut d = Dictionary::unsorted();
        let names: Vec<String> = (0..300)
            .map(|i| format!("n{}", "x".repeat(i % 70)))
            .collect();
        for (i, n) in names.iter().enumerate() {
            d.push(n.as_bytes());
            assert_eq!(d.names(), i + 1);
        }
        for (i, n) in names.iter().enumerate() {
            assert_eq!(d.name(i as u32), n.as_bytes());
        }
        // The rank table equals a recount over the arena.
        let arena = d.arena();
        let mut acc = 0;
        for blk in 0..d.blocks() {
            assert_eq!(d.rank()[blk], acc);
            acc += arena[blk * crate::dict::BLOCK..(blk + 1) * crate::dict::BLOCK]
                .iter()
                .filter(|&&b| b == crate::fold::SEP)
                .count() as u32;
        }
        assert_eq!(d.rank()[d.blocks()], acc);
        assert_eq!(
            arena.len(),
            d.blocks() * crate::dict::BLOCK + crate::dict::PAD
        );
    }
}
