//! One record of the table: its attributes, and what they say of the file.

/// Little-endian fields of a byte slice; `None` past its end.
pub(crate) fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(
        b.get(at..at.checked_add(2)?)?.try_into().ok()?,
    ))
}
pub(crate) fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(
        b.get(at..at.checked_add(4)?)?.try_into().ok()?,
    ))
}
pub(crate) fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(
        b.get(at..at.checked_add(8)?)?.try_into().ok()?,
    ))
}

/// A reference to a record: its number in the low 48 bits, and above them how often the record
/// was used, so that a reference to a file since deleted does not name the one that took its
/// record.
pub(crate) const fn number(reference: u64) -> u64 {
    reference & 0xffff_ffff_ffff
}
pub(crate) const fn sequence(reference: u64) -> u16 {
    (reference >> 48) as u16
}

/// Whether a record's bytes are whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    /// Its sectors belong together, and are now as the file system sees them.
    Whole,
    /// Not a record: never used.
    Unused,
    /// Its sectors are of different writes: read while it was written, or damaged.
    Torn,
}

/// NTFS protects a record's writes: the last two bytes of each 512 hold a number that changes
/// with each write, and what belongs there is kept in the record's head. Put that back, and
/// tell whether every sector is of the same write.
pub(crate) fn restore(rec: &mut [u8]) -> State {
    match rec.get(..4) {
        Some(b"FILE") => {}
        // Written by a check of the disk over a record it could not repair.
        Some(b"BAAD") => return State::Torn,
        _ => return State::Unused,
    }
    let (Some(at), Some(count)) = (u16_at(rec, 4), u16_at(rec, 6)) else {
        return State::Torn;
    };
    let (at, count) = (at as usize, count as usize);
    if count != rec.len() / 512 + 1 || at + 2 * count > 510 {
        return State::Torn;
    }
    let stamp = [rec[at], rec[at + 1]];
    for i in 1..count {
        let end = i * 512 - 2;
        if rec[end..end + 2] != stamp {
            return State::Torn;
        }
        rec.copy_within(at + 2 * i..at + 2 * i + 2, end);
    }
    State::Whole
}

/// What a record says of itself.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Head {
    pub sequence: u16,
    /// How many names it has, 8.3 aliases included.
    pub links: u16,
    pub in_use: bool,
    pub folder: bool,
    /// The record this one continues, or 0.
    pub base: u64,
}

pub(crate) fn head(rec: &[u8]) -> Option<Head> {
    let flags = u16_at(rec, 0x16)?;
    Some(Head {
        sequence: u16_at(rec, 0x10)?,
        links: u16_at(rec, 0x12)?,
        in_use: flags & 1 != 0,
        folder: flags & 2 != 0,
        base: u64_at(rec, 0x20)?,
    })
}

pub(crate) const STANDARD_INFORMATION: u32 = 0x10;
pub(crate) const ATTRIBUTE_LIST: u32 = 0x20;
pub(crate) const FILE_NAME: u32 = 0x30;
pub(crate) const DATA: u32 = 0x80;
pub(crate) const BITMAP: u32 = 0xb0;
pub(crate) const REPARSE_POINT: u32 = 0xc0;

/// One attribute of a record.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Attribute<'a> {
    pub kind: u32,
    /// Whether it has a name, as a file's further streams do.
    pub named: bool,
    pub value: Value<'a>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum Value<'a> {
    /// In the record itself.
    Here(&'a [u8]),
    /// On the disk: from this cluster of the value on, at these runs (`runs`).
    Away {
        first: u64,
        /// The value's length, and how much of it was ever written; both only right when
        /// `first` is 0.
        size: u64,
        written: u64,
        /// What it takes on the disk; only when `first` is 0.
        taken: u64,
        runs: &'a [u8],
    },
}

/// The attributes of a whole record. Ends at the first that does not fit.
pub(crate) fn attributes(rec: &[u8]) -> impl Iterator<Item = Attribute<'_>> {
    let used = u32_at(rec, 0x18).map_or(0, |n| n as usize).min(rec.len());
    let rec = &rec[..used];
    let mut at = u16_at(rec, 0x14).map_or(usize::MAX, usize::from);
    std::iter::from_fn(move || {
        let kind = u32_at(rec, at).filter(|&k| k != u32::MAX)?;
        let len = u32_at(rec, at + 4)? as usize;
        let b = rec
            .get(at..at.checked_add(len)?)
            .filter(|b| b.len() >= 0x18)?;
        at += len;
        let value = if b[8] == 0 {
            let len = u32_at(b, 0x10)? as usize;
            let from = u16_at(b, 0x14)? as usize;
            Value::Here(b.get(from..from.checked_add(len)?)?)
        } else {
            // One that is compressed or sparse has room set aside that it does not fill, and
            // says after that how much it takes.
            const COMPRESSED_OR_SPARSE: u16 = 0x8001;
            let packed = u16_at(b, 0xc)? & COMPRESSED_OR_SPARSE != 0;
            Value::Away {
                first: u64_at(b, 0x10)?,
                size: u64_at(b, 0x30)?,
                written: u64_at(b, 0x38)?,
                taken: u64_at(b, if packed { 0x40 } else { 0x28 }).unwrap_or(0),
                runs: b.get(u16_at(b, 0x20)? as usize..)?,
            }
        };
        Some(Attribute {
            kind,
            named: b[9] != 0,
            value,
        })
    })
}

/// Where a value away from its record is: each run's length and place in clusters, `None` for
/// one that is not on the disk. `None` if the runs are damaged.
pub(crate) fn runs(mut b: &[u8]) -> Option<Vec<(u64, Option<u64>)>> {
    let mut out = Vec::new();
    let mut place = 0i64;
    loop {
        let (&sizes, rest) = b.split_first()?;
        if sizes == 0 {
            return Some(out);
        }
        let (n, o) = (usize::from(sizes & 15), usize::from(sizes >> 4));
        if n == 0 || n > 8 || o > 8 || rest.len() < n + o {
            return None;
        }
        let int = |b: &[u8], signed: bool| {
            let fill = if signed && b.last().is_some_and(|&x| x >= 0x80) {
                0xff
            } else {
                0
            };
            let mut v = [fill; 8];
            v[..b.len()].copy_from_slice(b);
            i64::from_le_bytes(v)
        };
        let len = u64::try_from(int(&rest[..n], false)).ok()?;
        let run = if o == 0 {
            None
        } else {
            place = place.checked_add(int(&rest[n..n + o], true))?;
            Some(u64::try_from(place).ok()?)
        };
        out.push((len, run));
        b = &rest[n + o..];
    }
}

/// One record that continues another, as the attribute list of that other names it: the kind
/// and name of the attribute there, its first cluster, and the record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Listed {
    pub kind: u32,
    pub named: bool,
    pub first: u64,
    pub record: u64,
}

pub(crate) fn attribute_list(b: &[u8]) -> Vec<Listed> {
    let mut out = Vec::new();
    let mut at = 0;
    while let (Some(kind), Some(len), Some(&name), Some(first), Some(record)) = (
        u32_at(b, at),
        u16_at(b, at + 4),
        b.get(at + 6),
        u64_at(b, at + 8),
        u64_at(b, at + 0x10),
    ) {
        out.push(Listed {
            kind,
            named: name != 0,
            first,
            record,
        });
        if len < 0x18 {
            break;
        }
        at += usize::from(len);
    }
    out
}

/// A name of a file, as it is in the table.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Named<'a> {
    /// The folder it is in.
    pub parent: u64,
    /// UTF-16, little-endian.
    pub name: &'a [u8],
    /// The 8.3 alias of another name.
    pub alias: bool,
}

pub(crate) fn file_name(b: &[u8]) -> Option<Named<'_>> {
    let len = usize::from(*b.get(0x40)?);
    Some(Named {
        parent: u64_at(b, 0)?,
        name: b.get(0x42..0x42 + 2 * len).filter(|n| !n.is_empty())?,
        alias: *b.get(0x41)? == 2,
    })
}

/// What `$STANDARD_INFORMATION` says: the times (100 ns since 1601), the attributes, and the
/// number of the access rules the file has (0 in volumes from before Windows 2000).
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Standard {
    pub created: u64,
    pub modified: u64,
    pub accessed: u64,
    pub attributes: u32,
    pub security: u32,
}

pub(crate) fn standard(b: &[u8]) -> Option<Standard> {
    Some(Standard {
        created: u64_at(b, 0)?,
        modified: u64_at(b, 8)?,
        accessed: u64_at(b, 0x18)?,
        attributes: u32_at(b, 0x20)?,
        security: u32_at(b, 0x34).unwrap_or(0),
    })
}

/// What a reparse tag means for a listing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tag {
    /// A link: a symbolic link, a junction, a mounted volume.
    Link,
    /// A file or folder as any other, which a driver only stores in another way.
    Plain,
    /// A cloud service's, whose driver changes what a listing says of it. A folder of one that
    /// holds all its files lists what the table has.
    Cloud,
    /// Nothing is known of it: a driver may change what a listing says of it, and what a listing
    /// of it finds.
    Strange,
}

pub(crate) fn tag(tag: u32) -> Tag {
    const NAME_SURROGATE: u32 = 0x2000_0000;
    match tag {
        t if t & NAME_SURROGATE != 0 => Tag::Link,
        // Compressed system files, deduplicated files, the aliases of Store apps, and the
        // sockets, pipes and devices of WSL.
        0x8000_0017 | 0x8000_0013 | 0x8000_001b | 0x8000_0023..=0x8000_0026 => Tag::Plain,
        t if t & !0xf000 == 0x9000_001a => Tag::Cloud,
        _ => Tag::Strange,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_add_up_and_a_sparse_one_has_no_place() {
        // 0x18 clusters at 0x5634; 0x10 more, 0x10 before that; 4 not on the disk.
        let b = [0x21, 0x18, 0x34, 0x56, 0x11, 0x10, 0xf0, 0x01, 0x04, 0];
        let want = vec![(0x18, Some(0x5634)), (0x10, Some(0x5624)), (4, None)];
        assert_eq!(runs(&b), Some(want));
        assert_eq!(runs(&[0x21, 0x18, 0x34]), None, "cut short");
        assert_eq!(runs(&[0x11, 1, 0x80, 0]), None, "before the volume");
        assert_eq!(runs(&[]), None, "no end");
    }

    #[test]
    fn a_record_of_two_writes_is_torn() {
        let mut rec = crate::testing::File::new(30, 1).bytes(7);
        let mut torn = rec.clone();
        torn[1022] ^= 1;
        assert_eq!(restore(&mut torn), State::Torn);
        assert_eq!(restore(&mut rec), State::Whole);
        assert_eq!(restore(&mut [0; 1024]), State::Unused);
        let mut bad = vec![0; 1024];
        bad[..4].copy_from_slice(b"BAAD");
        assert_eq!(restore(&mut bad), State::Torn);
    }

    /// Whatever the bytes, reading them ends and stays within them.
    #[test]
    fn damaged_records_never_panic() {
        let mut rng = testkit::Rng(5);
        let good = crate::testing::File::new(30, 1)
            .name(5, 5, "a name")
            .data(1 << 20)
            .bytes(1);
        for _ in 0..testkit::scaled(20_000) {
            let mut b = good.clone();
            for _ in 0..1 + rng.below(6) {
                let at = rng.below(b.len() as u64) as usize;
                b[at] = rng.below(256) as u8;
            }
            restore(&mut b);
            head(&b);
            for a in attributes(&b) {
                match a.value {
                    Value::Here(v) => {
                        file_name(v);
                        standard(v);
                        attribute_list(v);
                    }
                    Value::Away { runs: r, .. } => drop(runs(r)),
                }
            }
        }
    }
}
