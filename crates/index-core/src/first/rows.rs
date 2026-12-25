//! The rows of the entries, in memory and in the spill file: how a chunk is written, how its
//! entries are read back, and the order a build takes them in.

use super::pages::{Extras, Pages, PAGE};
use super::{Added, Chunk, FirstIndex, Held, BUCKETS};
use crate::attr::Attrs;
use crate::base::{BuildRows, Order, RowValues};
use crate::error::BuildError;
use crate::spill::{Reader, Spill, Stream, Writer};

/// Write the chunks in memory, which come last in `chunks`, with the rows of their entries:
/// entries `spilled..len`, kept in `added` (and `extra`) from `spilled` on. Returns where each
/// is kept now.
pub(super) fn write_chunks(
    file: &mut Spill,
    chunks: &[Chunk],
    added: &Pages<Added>,
    extra: &Extras,
    spilled: usize,
    len: usize,
) -> std::io::Result<Vec<Held>> {
    let from = chunks
        .iter()
        .position(|c| matches!(c.held, Held::Ram { .. }))
        .unwrap_or(chunks.len());
    let mut out = Vec::new();
    let mut rec = Vec::new();
    for (c, chunk) in chunks.iter().enumerate().skip(from) {
        let Held::Ram {
            bytes,
            starts,
            weights,
        } = &chunk.held
        else {
            unreachable!("chunks in memory come last");
        };
        let mut names = Writer::compressed();
        for (i, &w) in weights.iter().enumerate() {
            let name = &bytes[starts[i] as usize..starts[i + 1] as usize];
            rec.clear();
            rec.extend_from_slice(&w.to_le_bytes());
            rec.extend_from_slice(&(name.len() as u32).to_le_bytes());
            rec.extend_from_slice(name);
            names.record(file, &rec)?;
        }
        let end = chunks.get(c + 1).map_or(len, |next| next.first as usize);
        let with_extra = !extra.is_empty();
        let (mut ranks, mut shapes, mut values) =
            (Writer::default(), Writer::default(), Writer::default());
        for i in chunk.first as usize - spilled..end - spilled {
            let a = added.get(i);
            ranks.record(file, &a.name().to_le_bytes())?;
            rec.clear();
            rec.extend_from_slice(&a.parent.to_le_bytes());
            rec.push(a.is_dir() as u8);
            shapes.record(file, &rec)?;
            rec.clear();
            put_values(&mut rec, a.size, a.modified);
            if with_extra {
                put_attrs(&mut rec, &extra.get(i));
            }
            values.record(file, &rec)?;
        }
        out.push(Held::Disk {
            names: names.finish(file)?,
            ranks: ranks.finish(file)?,
            shapes: shapes.finish(file)?,
            values: values.finish(file)?,
            extra: with_extra,
        });
    }
    Ok(out)
}

pub(super) const VALUES: usize = 16;
pub(super) const ATTRS: usize = 21;

pub(super) fn put_values(rec: &mut Vec<u8>, size: u64, modified: i64) {
    rec.extend_from_slice(&size.to_le_bytes());
    rec.extend_from_slice(&modified.to_le_bytes());
}

pub(super) fn put_attrs(rec: &mut Vec<u8>, a: &Attrs) {
    rec.extend_from_slice(&a.created.to_le_bytes());
    rec.extend_from_slice(&a.accessed.to_le_bytes());
    rec.extend_from_slice(&a.owner.to_le_bytes());
    rec.push(a.flags);
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().expect("8 bytes"))
}

/// Size and time from `b`, as `put_values` wrote them.
pub(super) fn get_values(b: &[u8]) -> (u64, i64) {
    (u64_at(b, 0), u64_at(b, 8) as i64)
}

/// Attributes from `b`, as `put_attrs` wrote them.
pub(super) fn get_attrs(b: &[u8]) -> Attrs {
    Attrs {
        created: u64_at(b, 0) as i64,
        accessed: u64_at(b, 8) as i64,
        owner: u32::from_le_bytes(b[16..20].try_into().expect("4 bytes")),
        flags: b[20],
    }
}

/// The next name record of a spilled chunk: how many of its entries carry the name, and the
/// name.
pub(super) fn read_name<'r>(r: &'r mut Reader<'_>) -> Result<(u32, &'r [u8]), BuildError> {
    let head = r.take(8)?;
    let weight = u32::from_le_bytes(head[..4].try_into().expect("4 bytes"));
    let len = u32::from_le_bytes(head[4..].try_into().expect("4 bytes"));
    Ok((weight, r.more(len as usize)?))
}

/// The rank of a spilled chunk's next entry.
#[inline]
pub(super) fn read_rank(r: &mut Reader<'_>) -> Result<u32, BuildError> {
    let b = r.take(4)?;
    Ok(u32::from_le_bytes(b.try_into().expect("4 bytes")))
}

/// The parent of a spilled chunk's next entry, and whether the entry is a folder.
#[inline]
fn read_shape(r: &mut Reader<'_>) -> Result<(u32, bool), BuildError> {
    let b = r.take(5)?;
    let parent = u32::from_le_bytes(b[..4].try_into().expect("4 bytes"));
    Ok((parent, b[4] != 0))
}

/// The size, time and attributes of a spilled chunk's next entry; `extra`: whether the chunk
/// holds attributes.
#[inline]
fn read_values(r: &mut Reader<'_>, extra: bool) -> Result<(u64, i64, Attrs), BuildError> {
    let (size, modified) = get_values(r.take(VALUES)?);
    let extra = if extra {
        get_attrs(r.more(ATTRS)?)
    } else {
        Attrs::default()
    };
    Ok((size, modified, extra))
}

/// The dictionary ID of the name `rank` of a chunk, whose map is `ids`.
#[inline]
pub(super) fn id_of(ids: &[u32], rank: u32) -> Result<u32, BuildError> {
    ids.get(rank as usize)
        .copied()
        .ok_or_else(|| BuildError::Damaged("spill file: a rank out of range".into()))
}

/// One entry of a sealed chunk (`FirstIndex::each_of`).
#[derive(Default)]
pub(super) struct Entry {
    /// Its place among all entries added.
    pub(super) index: usize,
    /// The index of its parent's entry, or `NO_PARENT` for the root.
    pub(super) parent: u32,
    pub(super) is_dir: bool,
    /// Its name's dictionary ID, and the name's rank in its chunk.
    pub(super) name: u32,
    pub(super) rank: u32,
    pub(super) size: u64,
    pub(super) modified: i64,
    pub(super) extra: Attrs,
}

impl FirstIndex {
    /// Each entry of chunk `c` in order, wherever they are kept, its name as its ID, which
    /// `ids` gives by rank; with its size, time and attributes when `values`.
    pub(super) fn each_of<E: From<BuildError>>(
        &self,
        c: usize,
        ids: &[u32],
        values: bool,
        mut f: impl FnMut(&Entry) -> Result<(), E>,
    ) -> Result<(), E> {
        let chunk = &self.chunks[c];
        let mut entry = Entry::default();
        match &chunk.held {
            Held::Ram { .. } => {
                for index in chunk.first as usize..self.end_of(c) {
                    let at = index - self.spilled;
                    let a = self.added.get(at);
                    entry.index = index;
                    (entry.parent, entry.is_dir) = (a.parent, a.is_dir());
                    entry.rank = a.name();
                    entry.name = id_of(ids, entry.rank)?;
                    if values {
                        (entry.size, entry.modified) = (a.size, a.modified);
                        entry.extra = self.extra.get(at);
                    }
                    f(&entry)?;
                }
            }
            Held::Disk {
                ranks,
                shapes,
                values: sizes,
                extra,
                ..
            } => {
                let file = self.spill_file().expect("a spill file");
                let (mut ranks, mut shapes) = (Reader::new(file, ranks), Reader::new(file, shapes));
                let mut sizes = values.then(|| Reader::new(file, sizes));
                for index in chunk.first as usize..self.end_of(c) {
                    entry.index = index;
                    entry.rank = read_rank(&mut ranks)?;
                    entry.name = id_of(ids, entry.rank)?;
                    (entry.parent, entry.is_dir) = read_shape(&mut shapes)?;
                    if let Some(r) = &mut sizes {
                        (entry.size, entry.modified, entry.extra) = read_values(r, *extra)?;
                    }
                    f(&entry)?;
                }
            }
        }
        Ok(())
    }
}

/// The rows of a first index, as a build reads them. While nothing is spilled, they are read
/// where they are kept. Once something is, the parent and kind of every entry are read into
/// memory first, and the values through buckets (see `values`).
pub(super) struct Rows<'a> {
    first: &'a FirstIndex,
    /// The parent of every entry, and a bit per entry set for folders.
    shapes: Option<(Vec<u32>, Vec<u64>)>,
}

impl<'a> Rows<'a> {
    pub(super) fn new(first: &'a FirstIndex) -> Result<Rows<'a>, BuildError> {
        if first.spilled == 0 {
            return Ok(Rows {
                first,
                shapes: None,
            });
        }
        let n = first.len();
        let mut parents = Vec::with_capacity(n);
        let mut dirs = vec![0u64; n.div_ceil(64)];
        let file = first.spill_file().expect("a spill file");
        for (c, chunk) in first.chunks.iter().enumerate() {
            let Held::Disk { shapes, .. } = &chunk.held else {
                break;
            };
            let mut r = Reader::new(file, shapes);
            for i in chunk.first as usize..first.end_of(c) {
                let (parent, is_dir) = read_shape(&mut r)?;
                parents.push(parent);
                if is_dir {
                    dirs[i / 64] |= 1 << (i % 64);
                }
            }
        }
        if parents.len() != first.spilled {
            return Err(BuildError::Damaged("spill file: rows are missing".into()));
        }
        for i in 0..first.added.len() {
            let a = first.added.get(i);
            parents.push(a.parent);
            if a.is_dir() {
                let i = i + first.spilled;
                dirs[i / 64] |= 1 << (i % 64);
            }
        }
        Ok(Rows {
            first,
            shapes: Some((parents, dirs)),
        })
    }
}

impl Rows<'_> {
    /// Write the values of every spilled entry to the bucket of its place `dest` in the
    /// output, `width` places to a bucket, in a spill file of their own. Fails on the inside
    /// when that file cannot be made or written.
    #[allow(clippy::type_complexity)]
    fn buckets(
        &self,
        dest: &[u32],
        width: usize,
        with_extra: bool,
    ) -> Result<std::io::Result<(Spill, Vec<Stream>)>, BuildError> {
        let first = self.first;
        let sp = first.spill.as_ref().expect("spilling");
        let file = sp.file.as_ref().expect("a spill file");
        let mut buckets = match Spill::create(&sp.dir, sp.block) {
            Ok(b) => b,
            Err(e) => return Ok(Err(e)),
        };
        #[cfg(test)]
        {
            buckets.fail_after = sp.fail_after;
        }
        let mut writers: Vec<Writer> = (0..dest.len().div_ceil(width))
            .map(|_| Writer::default())
            .collect();
        let mut rec = Vec::with_capacity(4 + VALUES + ATTRS);
        for (c, chunk) in first.chunks.iter().enumerate() {
            let Held::Disk { values, extra, .. } = &chunk.held else {
                break;
            };
            let mut r = Reader::new(file, values);
            for &d in &dest[chunk.first as usize..first.end_of(c)] {
                let d = d as usize;
                rec.clear();
                rec.extend_from_slice(&((d % width) as u32).to_le_bytes());
                rec.extend_from_slice(r.take(VALUES)?);
                if *extra {
                    rec.extend_from_slice(r.more(ATTRS)?);
                } else if with_extra {
                    put_attrs(&mut rec, &Attrs::default());
                }
                if let Err(e) = writers[d / width].record(&mut buckets, &rec) {
                    return Ok(Err(e));
                }
            }
        }
        let mut streams = Vec::with_capacity(writers.len());
        for w in writers {
            match w.finish(&mut buckets) {
                Ok(s) => streams.push(s),
                Err(e) => return Ok(Err(e)),
            }
        }
        Ok(Ok((buckets, streams)))
    }

    /// The sizes, times and (when `with_extra`) attributes of every spilled entry, in entry
    /// order.
    #[allow(clippy::type_complexity)]
    fn all_values(&self, with_extra: bool) -> Result<(Vec<u64>, Vec<i64>, Vec<Attrs>), BuildError> {
        let first = self.first;
        let file = first.spill_file().expect("a spill file");
        let mut all = (
            Vec::with_capacity(first.spilled),
            Vec::with_capacity(first.spilled),
            Vec::new(),
        );
        for (c, chunk) in first.chunks.iter().enumerate() {
            let Held::Disk { values, extra, .. } = &chunk.held else {
                break;
            };
            let mut r = Reader::new(file, values);
            for _ in chunk.first as usize..first.end_of(c) {
                let (size, time, attrs) = read_values(&mut r, *extra)?;
                all.0.push(size);
                all.1.push(time);
                if with_extra {
                    all.2.push(attrs);
                }
            }
        }
        Ok(all)
    }
}

impl BuildRows for Rows<'_> {
    fn len(&self) -> usize {
        self.first.len()
    }

    #[inline]
    fn parent(&self, i: usize) -> u32 {
        match &self.shapes {
            Some((parents, _)) => parents[i],
            None => self.first.added.get(i).parent,
        }
    }

    #[inline]
    fn is_dir(&self, i: usize) -> bool {
        match &self.shapes {
            Some((_, dirs)) => dirs[i / 64] >> (i % 64) & 1 != 0,
            None => self.first.added.get(i).is_dir(),
        }
    }

    fn parents_done(&mut self) {
        if let Some((parents, _)) = &mut self.shapes {
            *parents = Vec::new();
        }
    }

    /// Entries in memory are read where they are. The values of spilled entries are read
    /// once, chunk by chunk, and each written to the bucket of its place in the output, in a
    /// spill file of their own; then each bucket is read back into memory when the output
    /// reaches it. So the build holds a bucket's values, not every entry's.
    fn values<'s>(&'s self, order: &mut Order<'_>) -> Result<RowValues<'s>, BuildError> {
        let first = self.first;
        let in_memory = move |i: usize| {
            let at = i - first.spilled;
            let a = first.added.get(at);
            let x = first.extra.get(at);
            Ok((a.size, a.modified, x))
        };
        if first.spilled == 0 {
            return Ok(Box::new(in_memory));
        }
        let spilled = first.spilled;
        let sp = first.spill.as_ref().expect("spilling");

        // The place of each spilled entry among the spilled entries, in output order.
        let mut dest = vec![u32::MAX; spilled];
        let mut k = 0u32;
        order(&mut |e| {
            if let Some(d) = dest.get_mut(e as usize) {
                *d = k;
                k += 1;
            }
        });
        let width = spilled
            .div_ceil(BUCKETS)
            .max(PAGE)
            .min(sp.bucket_rows)
            .max(1);
        let with_extra = first
            .chunks
            .iter()
            .any(|c| matches!(c.held, Held::Disk { extra: true, .. }));
        let (buckets, streams) = match self.buckets(&dest, width, with_extra)? {
            Ok(b) => b,
            Err(_) => {
                // No room for the buckets: read the spilled values into memory instead, as
                // they would be without a spill file.
                drop(dest);
                let all = self.all_values(with_extra)?;
                return Ok(Box::new(move |i: usize| {
                    if i >= spilled {
                        return in_memory(i);
                    }
                    let x = all.2.get(i).copied().unwrap_or_default();
                    Ok((all.0[i], all.1[i], x))
                }));
            }
        };
        drop(dest);

        // The bucket in memory: its values by place. The output is at spilled row `next`.
        let mut sizes: Vec<u64> = Vec::new();
        let mut times: Vec<i64> = Vec::new();
        let mut attrs: Vec<Attrs> = Vec::new();
        let mut next = 0usize;
        Ok(Box::new(move |i: usize| {
            if i >= spilled {
                return in_memory(i);
            }
            let at = next % width;
            if at == 0 {
                let b = next / width;
                let rows = width.min(spilled - b * width);
                sizes.clear();
                sizes.resize(rows, 0);
                times.clear();
                times.resize(rows, 0);
                attrs.clear();
                if with_extra {
                    attrs.resize(rows, Attrs::default());
                }
                let mut r = Reader::new(&buckets, &streams[b]);
                let len = 4 + VALUES + if with_extra { ATTRS } else { 0 };
                for _ in 0..rows {
                    let rec = r.take(len)?;
                    let place = u32::from_le_bytes(rec[..4].try_into().expect("4 bytes")) as usize;
                    if place >= rows {
                        return Err(BuildError::Damaged(
                            "spill file: a bucket place out of range".into(),
                        ));
                    }
                    (sizes[place], times[place]) = get_values(&rec[4..]);
                    if with_extra {
                        attrs[place] = get_attrs(&rec[4 + VALUES..]);
                    }
                }
            }
            next += 1;
            let x = attrs.get(at).copied().unwrap_or_default();
            Ok((sizes[at], times[at], x))
        }))
    }
}
