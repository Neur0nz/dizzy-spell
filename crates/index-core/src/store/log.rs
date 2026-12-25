//! The log: one record per published batch, appended before the snapshot is published.
//!
//! ```text
//! file header  magic 8 bytes, kind u32 = Log, format u32, number u64, checksum u64 of the 24
//!              bytes before it
//! record       length u32 of the payload, checksum u64 of the payload, payload
//! payload      version u64, count u32, then each change: a tag byte and its fields
//!              (1 file, 2 folder, 3 remove, 4 rename, 5 mark: length u32 and bytes,
//!              6 file and 7 folder with optional attributes)
//! ```
//!
//! A record with no changes is a part of a merge: a version with the entries of the one before.
//! Replaying it does not merge again, which changes nothing a reader sees; the checkpoint after
//! a merge's last part is what saves the merged segments.
//!
//! A file or folder is tag 1 or 2 in an index that keeps no optional attribute, so its log is
//! as it was before they existed, and tag 6 or 7 in one that keeps any: the same fields, then
//! the entry's created and accessed times (i64), owner (u32) and flags (u8), as `Attrs` holds
//! them. Reading takes the index's `AttrSet` and refuses the tags of the other kind of index.
//!
//! Reading stops at the first record that is cut short or whose checksum fails: that is how a
//! torn final write is found. Records are not flushed to disk one by one; the state on disk is
//! always a prefix of the batches, which is all start-up needs.

use super::file::{Kind, FORMAT, MAGIC};
use crate::attr::{AttrSet, Attrs};
use crate::hash::xxh64;
use crate::writer::Change;

pub(crate) const HEADER: usize = 32;
/// The largest record read back. A batch is bounded by the writer thread's cap, so a record
/// claiming more is damage.
const MAX_RECORD: usize = 1 << 30;

pub(crate) fn header(number: u64) -> Vec<u8> {
    let mut h = Vec::with_capacity(HEADER);
    h.extend_from_slice(MAGIC);
    h.extend_from_slice(&(Kind::Log as u32).to_le_bytes());
    h.extend_from_slice(&FORMAT.to_le_bytes());
    h.extend_from_slice(&number.to_le_bytes());
    let sum = xxh64(&h);
    h.extend_from_slice(&sum.to_le_bytes());
    h
}

fn put_name(out: &mut Vec<u8>, name: &[u8]) {
    out.extend_from_slice(&(name.len() as u32).to_le_bytes());
    out.extend_from_slice(name);
}

fn put_attrs(out: &mut Vec<u8>, a: &Attrs) {
    out.extend_from_slice(&a.created.to_le_bytes());
    out.extend_from_slice(&a.accessed.to_le_bytes());
    out.extend_from_slice(&a.owner.to_le_bytes());
    out.push(a.flags);
}

/// The framed record of one batch, for an index keeping `attrs`.
pub(crate) fn record(version: u64, changes: &[Change], attrs: AttrSet) -> Vec<u8> {
    let with = !attrs.is_empty();
    let mut p = Vec::new();
    p.extend_from_slice(&version.to_le_bytes());
    p.extend_from_slice(&(changes.len() as u32).to_le_bytes());
    for c in changes {
        match c {
            // An index that keeps no optional attribute has only unknown values here.
            Change::File {
                parent,
                name,
                size,
                modified,
                extra,
            } => {
                p.push(if with { 6 } else { 1 });
                p.extend_from_slice(&parent.to_le_bytes());
                put_name(&mut p, name);
                p.extend_from_slice(&size.to_le_bytes());
                p.extend_from_slice(&modified.to_le_bytes());
                if with {
                    put_attrs(&mut p, extra);
                }
            }
            Change::Folder {
                parent,
                name,
                modified,
                id,
                extra,
            } => {
                p.push(if with { 7 } else { 2 });
                p.extend_from_slice(&parent.to_le_bytes());
                put_name(&mut p, name);
                p.extend_from_slice(&modified.to_le_bytes());
                p.extend_from_slice(&id.to_le_bytes());
                if with {
                    put_attrs(&mut p, extra);
                }
            }
            Change::Remove { parent, name } => {
                p.push(3);
                p.extend_from_slice(&parent.to_le_bytes());
                put_name(&mut p, name);
            }
            Change::Rename {
                parent,
                name,
                to,
                to_name,
            } => {
                p.push(4);
                p.extend_from_slice(&parent.to_le_bytes());
                put_name(&mut p, name);
                p.extend_from_slice(&to.to_le_bytes());
                put_name(&mut p, to_name);
            }
            Change::Mark(m) => {
                p.push(5);
                put_name(&mut p, m);
            }
        }
    }
    let mut out = Vec::with_capacity(p.len() + 12);
    out.extend_from_slice(&(p.len() as u32).to_le_bytes());
    out.extend_from_slice(&xxh64(&p).to_le_bytes());
    out.extend_from_slice(&p);
    out
}

/// A cursor over a payload that fails instead of reading past the end.
struct Cur<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.i..self.i.checked_add(n)?)?;
        self.i += n;
        Some(s)
    }
    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
    fn name(&mut self) -> Option<Box<[u8]>> {
        let n = self.u32()? as usize;
        Some(self.take(n)?.into())
    }
    fn attrs(&mut self) -> Option<Attrs> {
        Some(Attrs {
            created: self.u64()? as i64,
            accessed: self.u64()? as i64,
            owner: self.u32()?,
            flags: self.u8()?,
        })
    }
}

fn decode(p: &[u8], attrs: AttrSet) -> Option<(u64, Vec<Change>)> {
    let with = !attrs.is_empty();
    let mut c = Cur { b: p, i: 0 };
    let version = c.u64()?;
    let n = c.u32()? as usize;
    // Every change takes at least 9 bytes, which bounds an honest count by the payload.
    if n > p.len() / 9 {
        return None;
    }
    let mut changes = Vec::with_capacity(n);
    for _ in 0..n {
        let change = match c.u8()? {
            // Each kind of index has one encoding of a file and of a folder.
            1 | 2 if with => return None,
            6 | 7 if !with => return None,
            1 => Change::File {
                parent: c.u32()?,
                name: c.name()?,
                size: c.u64()?,
                modified: c.u64()? as i64,
                extra: Attrs::default(),
            },
            2 => Change::Folder {
                parent: c.u32()?,
                name: c.name()?,
                modified: c.u64()? as i64,
                id: c.u32()?,
                extra: Attrs::default(),
            },
            3 => Change::Remove {
                parent: c.u32()?,
                name: c.name()?,
            },
            4 => Change::Rename {
                parent: c.u32()?,
                name: c.name()?,
                to: c.u32()?,
                to_name: c.name()?,
            },
            5 => {
                let m = c.name()?;
                if m.len() > crate::writer::MAX_MARK {
                    return None;
                }
                Change::Mark(m)
            }
            6 => Change::File {
                parent: c.u32()?,
                name: c.name()?,
                size: c.u64()?,
                modified: c.u64()? as i64,
                extra: c.attrs()?,
            },
            7 => Change::Folder {
                parent: c.u32()?,
                name: c.name()?,
                modified: c.u64()? as i64,
                id: c.u32()?,
                extra: c.attrs()?,
            },
            _ => return None,
        };
        changes.push(change);
    }
    (c.i == p.len()).then_some((version, changes))
}

/// A log file read back: its number, and its records up to the first bad one.
pub(crate) struct Read {
    pub(crate) number: u64,
    pub(crate) batches: Vec<(u64, Vec<Change>)>,
    /// Whether the file ends in something that is not a whole, good record.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) torn: bool,
}

/// Read the log file of an index keeping `attrs`. `None` when its header is not a log header.
pub(crate) fn read(file: &[u8], attrs: AttrSet) -> Option<Read> {
    let h = file.get(..HEADER)?;
    if &h[..8] != MAGIC
        || u32::from_le_bytes(h[8..12].try_into().ok()?) != Kind::Log as u32
        || u32::from_le_bytes(h[12..16].try_into().ok()?) != FORMAT
        || xxh64(&h[..24]) != u64::from_le_bytes(h[24..32].try_into().ok()?)
    {
        return None;
    }
    let number = u64::from_le_bytes(h[16..24].try_into().ok()?);
    let mut batches = Vec::new();
    let mut c = Cur { b: file, i: HEADER };
    let torn = loop {
        if c.i == file.len() {
            break false;
        }
        let Some(len) = c.u32() else { break true };
        let Some(sum) = c.u64() else { break true };
        if len as usize > MAX_RECORD {
            break true;
        }
        let Some(p) = c.take(len as usize) else {
            break true;
        };
        if xxh64(p) != sum {
            break true;
        }
        match decode(p, attrs) {
            Some(b) => batches.push(b),
            None => break true,
        }
    };
    Some(Read {
        number,
        batches,
        torn,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: AttrSet = AttrSet::CREATED
        .union(AttrSet::ACCESSED)
        .union(AttrSet::OWNER)
        .union(AttrSet::FLAGS)
        .union(AttrSet::ONLINE);

    /// Changes of every kind; with `values`, files and folders carry known attributes, the
    /// extremes among them.
    fn changes(values: bool) -> Vec<Change> {
        let (a, b) = if values {
            (
                Attrs {
                    created: i64::MIN + 1,
                    accessed: i64::MAX,
                    owner: u32::MAX - 1,
                    flags: Attrs::HIDDEN | Attrs::SYSTEM,
                },
                Attrs {
                    created: -7,
                    accessed: 0,
                    owner: 0,
                    flags: Attrs::READONLY,
                },
            )
        } else {
            (Attrs::default(), Attrs::default())
        };
        vec![
            Change::File {
                parent: 0,
                name: (*b"a.txt").into(),
                size: 7,
                modified: -3,
                extra: a,
            },
            Change::Folder {
                parent: 0,
                name: (*b"dir").into(),
                modified: 9,
                id: 4,
                extra: b,
            },
            Change::Remove {
                parent: 4,
                name: (*b"x").into(),
            },
            Change::Rename {
                parent: 0,
                name: (*b"a.txt").into(),
                to: 4,
                to_name: (*b"b").into(),
            },
        ]
    }

    #[test]
    fn records_round_trip_and_every_cut_keeps_a_prefix() {
        for (attrs, values) in [
            (AttrSet::EMPTY, false),
            (ALL, true),
            (AttrSet::OWNER, false),
        ] {
            let changes = || changes(values);
            let record = |v, c: &[Change]| record(v, c, attrs);
            let read = |f: &[u8]| read(f, attrs);
            let mut f = header(3);
            f.extend(record(1, &changes()));
            f.extend(record(2, &[]));
            f.extend(record(3, &changes()[1..2]));
            let r = read(&f).unwrap();
            assert_eq!(r.number, 3);
            assert!(!r.torn);
            assert_eq!(
                r.batches,
                vec![(1, changes()), (2, vec![]), (3, changes()[1..2].to_vec())]
            );
            for n in 0..f.len() {
                match read(&f[..n]) {
                    None => assert!(n < HEADER),
                    Some(r) => {
                        assert!(r.batches.len() <= 3);
                        let r1 = HEADER + record(1, &changes()).len();
                        let whole = [HEADER, r1, r1 + record(2, &[]).len(), f.len()];
                        assert_eq!(r.torn, !whole.contains(&n), "{attrs:?} cut at {n}");
                    }
                }
            }
            // A flipped bit in a record ends the log before that record.
            for i in HEADER..f.len() {
                let mut g = f.clone();
                g[i] ^= 0x10;
                let r = read(&g).unwrap();
                assert!(r.torn);
                assert!(r.batches.len() < 3);
                assert_eq!(r.batches[..], read(&f).unwrap().batches[..r.batches.len()]);
            }
        }
    }

    #[test]
    fn an_index_without_attributes_logs_as_before_them() {
        // The bytes of tags 1 and 2, as they were before the optional attributes existed.
        let r = record(9, &changes(false)[..2], AttrSet::EMPTY);
        let mut want = Vec::new();
        want.extend_from_slice(&9u64.to_le_bytes());
        want.extend_from_slice(&2u32.to_le_bytes());
        want.push(1);
        want.extend_from_slice(&0u32.to_le_bytes());
        want.extend_from_slice(&5u32.to_le_bytes());
        want.extend_from_slice(b"a.txt");
        want.extend_from_slice(&7u64.to_le_bytes());
        want.extend_from_slice(&(-3i64).to_le_bytes());
        want.push(2);
        want.extend_from_slice(&0u32.to_le_bytes());
        want.extend_from_slice(&3u32.to_le_bytes());
        want.extend_from_slice(b"dir");
        want.extend_from_slice(&9i64.to_le_bytes());
        want.extend_from_slice(&4u32.to_le_bytes());
        assert_eq!(r[12..], want[..]);
        // With attributes the same fields come first, then 21 bytes of values.
        let x = record(9, &changes(true)[..2], ALL);
        assert_eq!(x.len(), r.len() + 2 * 21);
        assert_eq!((x[12 + 12], x[12 + 12 + 1 + 4 + 4 + 5 + 16 + 21]), (6, 7));
    }

    /// A mark is tag 5 in every kind of index, and reads back beside files and folders of
    /// either encoding.
    #[test]
    fn a_mark_reads_back_in_every_kind_of_index() {
        for attrs in [AttrSet::EMPTY, ALL] {
            let mut batch = changes(!attrs.is_empty())[..2].to_vec();
            batch.insert(1, Change::Mark(Box::from(&b"journal at 42"[..])));
            let rec = record(3, &batch, attrs);
            assert_eq!(
                rec[12 + 12 + 1 + 4 + 4 + 5 + 16 + if attrs.is_empty() { 0 } else { 21 }],
                5
            );
            let mut f = header(1);
            f.extend(rec);
            let r = read(&f, attrs).unwrap();
            assert!(!r.torn, "{attrs:?}");
            assert_eq!(r.batches, vec![(3, batch)]);
        }
    }

    #[test]
    fn each_kind_of_index_reads_only_its_own_tags() {
        for (wrote, reads) in [(AttrSet::EMPTY, ALL), (ALL, AttrSet::EMPTY)] {
            // A file or folder record of the other kind ends the log there, as damage does.
            for one in [&changes(true)[0..1], &changes(true)[1..2]] {
                let mut f = header(1);
                f.extend(record(1, &changes(false)[2..], reads));
                f.extend(record(2, one, wrote));
                let r = read(&f, reads).unwrap();
                assert!(r.torn, "{wrote:?} read as {reads:?}");
                assert_eq!(r.batches, vec![(1, changes(false)[2..].to_vec())]);
            }
        }
    }
}
