//! The volume: where the table is on it, and which of its records are in use.

use crate::record::{
    attribute_list, attributes, head, number, restore, runs, sequence, u16_at, u64_at, State,
    Value, ATTRIBUTE_LIST, BITMAP, DATA,
};
use crate::scan::Error;
use std::io;
use std::time::Duration;

/// A volume's bytes. Several threads read at once.
pub trait ReadAt: Sync {
    /// Fill `buf` from byte `at` of the volume.
    fn read_at(&self, at: u64, buf: &mut [u8]) -> io::Result<()>;
}

/// Reads are aligned to this in memory and on the disk, where the volume's own layout lets
/// them be: a volume opened past the system's cache takes no others.
pub const PAGE: usize = 4096;

/// `len` bytes that start at a multiple of `PAGE`.
#[derive(Debug)]
pub struct Buffer {
    bytes: Vec<u8>,
    from: usize,
    len: usize,
}

impl Buffer {
    pub fn new(len: usize) -> Buffer {
        let bytes = vec![0; len + PAGE];
        let from = bytes.as_ptr().align_offset(PAGE).min(PAGE);
        Buffer { bytes, from, len }
    }
    /// The first `len` of them.
    pub fn get(&mut self, len: usize) -> &mut [u8] {
        &mut self.bytes[self.from..self.from + len.min(self.len)]
    }
}

/// How a volume is laid out, from its first sector.
#[derive(Clone, Copy, Debug)]
struct Geometry {
    cluster: u64,
    record: usize,
    table: u64,
}

fn geometry(boot: &[u8]) -> Result<Geometry, Error> {
    if boot.get(3..11) != Some(b"NTFS    ") {
        return Err(Error::NotNtfs);
    }
    let sector = u64::from(u16_at(boot, 0x0b).unwrap_or(0));
    // Past 128 sectors, the exponent.
    let cluster = match boot[0x0d] {
        n if n > 0x80 => 1u64.checked_shl(256 - u32::from(n)),
        n => Some(u64::from(n)),
    }
    .and_then(|n| n.checked_mul(sector))
    .filter(|&c| c.is_power_of_two() && (512..=1 << 21).contains(&c))
    .ok_or(Error::Damaged("the first sector"))?;
    // In clusters, or when negative the exponent of its size in bytes.
    let record = match boot[0x40] as i8 {
        n if n > 0 => cluster.checked_mul(n as u64),
        n => 1u64.checked_shl(u32::from(n.unsigned_abs())),
    }
    .filter(|&r| r.is_power_of_two() && (1024..=4096).contains(&r))
    .ok_or(Error::Damaged("the first sector"))?;
    let table = u64_at(boot, 0x30)
        .and_then(|n| n.checked_mul(cluster))
        .ok_or(Error::Damaged("the first sector"))?;
    Ok(Geometry {
        cluster,
        record: record as usize,
        table,
    })
}

/// A value kept in runs of clusters on the disk.
#[derive(Clone, Debug, Default)]
struct Stream {
    /// Where each part starts in the value, where on the disk, and its length, in bytes; one
    /// after the other.
    parts: Vec<(u64, u64, u64)>,
    end: u64,
}

impl Stream {
    /// Add the runs that continue it at cluster `first`.
    fn add(&mut self, cluster: u64, first: u64, b: &[u8]) -> Option<()> {
        if first.checked_mul(cluster)? != self.end {
            return None;
        }
        for (len, place) in runs(b)? {
            let len = len.checked_mul(cluster)?;
            // The table and its bitmap are always whole on the disk.
            let place = place?.checked_mul(cluster)?;
            place.checked_add(len)?;
            self.parts.push((self.end, place, len));
            self.end = self.end.checked_add(len)?;
        }
        Some(())
    }

    fn read(&self, disk: &dyn ReadAt, mut at: u64, mut buf: &mut [u8]) -> io::Result<()> {
        let mut i = self.parts.partition_point(|p| p.0 + p.2 <= at);
        while !buf.is_empty() {
            let Some(&(from, place, len)) = self.parts.get(i) else {
                return Err(io::ErrorKind::UnexpectedEof.into());
            };
            let n = (from + len - at).min(buf.len() as u64) as usize;
            let (now, rest) = buf.split_at_mut(n);
            disk.read_at(place + (at - from), now)?;
            (buf, at, i) = (rest, at + n as u64, i + 1);
        }
        Ok(())
    }
}

/// The master file table of a volume.
pub(crate) struct Disk<'a> {
    disk: &'a dyn ReadAt,
    geometry: Geometry,
    table: Stream,
    /// How many records it has.
    pub records: u64,
    /// A bit for each record, set for those in use.
    bitmap: Vec<u8>,
}

/// How often a record that was being written is read again, and the wait before each time.
const AGAIN: [Duration; 6] = [
    Duration::ZERO,
    Duration::from_millis(1),
    Duration::from_millis(5),
    Duration::from_millis(20),
    Duration::from_millis(100),
    Duration::from_millis(400),
];

/// The records of a table read at once, a multiple of 8 for the bitmap.
const BLOCK: u64 = 64;

impl<'a> Disk<'a> {
    pub fn open(disk: &'a dyn ReadAt) -> Result<Disk<'a>, Error> {
        let mut page = Buffer::new(PAGE);
        disk.read_at(0, page.get(PAGE))?;
        let geometry = geometry(page.get(PAGE))?;
        let mut d = Disk {
            disk,
            geometry,
            // Its first record, which says where the others are.
            table: Stream {
                parts: vec![(0, geometry.table, geometry.record as u64)],
                end: geometry.record as u64,
            },
            records: 1,
            bitmap: Vec::new(),
        };
        let bad = Error::Damaged("the file table's own record");
        let rec = d.record(0)?.ok_or(bad)?;
        let bad = || Error::Damaged("the file table's own record");
        let mut table = Stream::default();
        let mut bits = Stream::default();
        let mut size = None;
        let mut bitmap = None;
        let mut list = None;
        let take = |rec: &[u8],
                    table: &mut Stream,
                    bits: &mut Stream,
                    size: &mut Option<u64>,
                    bitmap: &mut Option<Result<Vec<u8>, u64>>|
         -> Option<()> {
            for a in attributes(rec).filter(|a| !a.named) {
                match (a.kind, a.value) {
                    (
                        DATA,
                        Value::Away {
                            first,
                            written,
                            runs,
                            ..
                        },
                    ) => {
                        if first == 0 {
                            *size = Some(written);
                        }
                        table.add(geometry.cluster, first, runs)?;
                    }
                    (BITMAP, Value::Here(b)) => *bitmap = Some(Ok(b.to_vec())),
                    (
                        BITMAP,
                        Value::Away {
                            first,
                            written,
                            runs,
                            ..
                        },
                    ) => {
                        if first == 0 {
                            *bitmap = Some(Err(written));
                        }
                        bits.add(geometry.cluster, first, runs)?;
                    }
                    _ => {}
                }
            }
            Some(())
        };
        take(&rec, &mut table, &mut bits, &mut size, &mut bitmap).ok_or_else(bad)?;
        for a in attributes(&rec).filter(|a| a.kind == ATTRIBUTE_LIST) {
            list = Some(d.value(a.value)?);
        }
        d.records = size.ok_or_else(bad)? / geometry.record as u64;
        d.table = table;
        // A table in many pieces: further records say where the later ones are, each in the
        // part of the table that is known by then.
        let mut more: Vec<(u32, u64, u64)> = attribute_list(&list.unwrap_or_default())
            .iter()
            .filter(|l| !l.named && matches!(l.kind, DATA | BITMAP) && number(l.record) != 0)
            .map(|l| (l.kind, l.first, l.record))
            .collect();
        more.sort_unstable();
        let mut read = Vec::new();
        for (_, _, r) in more {
            if read.contains(&r) {
                continue;
            }
            read.push(r);
            let rec = d.record_of(r)?.ok_or_else(bad)?;
            let mut table = std::mem::take(&mut d.table);
            take(&rec, &mut table, &mut bits, &mut size, &mut bitmap).ok_or_else(bad)?;
            d.table = table;
        }
        if d.table.end < d.records * geometry.record as u64 || d.records > u64::from(u32::MAX) {
            return Err(bad());
        }
        d.bitmap = match bitmap.ok_or_else(bad)? {
            Ok(b) => b,
            Err(len) => d.stream(&bits, len)?,
        };
        Ok(d)
    }

    pub fn record_len(&self) -> usize {
        self.geometry.record
    }

    /// The first `len` bytes of a value on the disk.
    fn stream(&self, s: &Stream, len: u64) -> Result<Vec<u8>, Error> {
        // The bitmap of the largest table there can be is half this.
        if len > s.end || len > 1 << 30 {
            return Err(Error::Damaged("a value of the file table"));
        }
        let whole = (len as usize).next_multiple_of(PAGE).min(s.end as usize);
        let mut b = Buffer::new(whole);
        s.read(self.disk, 0, b.get(whole))?;
        Ok(b.get(len as usize).to_vec())
    }

    /// The bytes of an attribute that is in one piece.
    fn value(&self, v: Value<'_>) -> Result<Vec<u8>, Error> {
        match v {
            Value::Here(b) => Ok(b.to_vec()),
            Value::Away {
                first, size, runs, ..
            } => {
                let mut s = Stream::default();
                s.add(self.geometry.cluster, first, runs)
                    .ok_or(Error::Damaged("a value of the file table"))?;
                self.stream(&s, size)
            }
        }
    }

    /// Record `n`, read by itself and again while it is being written; `None` if it is no
    /// record.
    pub fn record(&self, n: u64) -> Result<Option<Vec<u8>>, Error> {
        let len = self.geometry.record;
        let mut b = Buffer::new(len);
        for wait in AGAIN {
            // A test's record is as whole at once as it will be.
            if !cfg!(test) {
                std::thread::sleep(wait);
            }
            self.table.read(self.disk, n * len as u64, b.get(len))?;
            match restore(b.get(len)) {
                State::Whole => return Ok(Some(b.get(len).to_vec())),
                State::Unused => return Ok(None),
                State::Torn => {}
            }
        }
        Err(Error::Damaged("a record of the file table"))
    }

    /// The record `reference` names, unless another file has it by now.
    fn record_of(&self, reference: u64) -> Result<Option<Vec<u8>>, Error> {
        if number(reference) >= self.records {
            return Ok(None);
        }
        let rec = self.record(number(reference))?;
        Ok(rec.filter(|r| head(r).is_some_and(|h| h.in_use && h.sequence == sequence(reference))))
    }

    /// Record `n` and the ones that continue it, read again now.
    pub fn whole(&self, n: u64) -> Result<Vec<Vec<u8>>, Error> {
        let Some(rec) = self.record(n)? else {
            return Ok(Vec::new());
        };
        let list = attributes(&rec).find(|a| a.kind == ATTRIBUTE_LIST);
        let list = match list {
            Some(a) => attribute_list(&self.value(a.value)?),
            None => Vec::new(),
        };
        let mut more: Vec<u64> = list.iter().map(|l| l.record).collect();
        more.retain(|&r| number(r) != n);
        more.sort_unstable();
        more.dedup();
        let mut out = vec![rec];
        for r in more {
            out.extend(self.record_of(r)?);
        }
        Ok(out)
    }

    /// Whether the bitmap has record `n` in use.
    pub fn used(&self, n: u64) -> bool {
        self.bitmap
            .get((n / 8) as usize)
            .is_some_and(|b| b >> (n % 8) & 1 != 0)
    }

    /// The records to read, in ranges of at most `most`: all in use, and as many others as
    /// cost less to read than to skip.
    pub fn ranges(&self, most: u64) -> Vec<(u64, u64)> {
        // A quarter of a megabyte: about what a disk reads in the time one more request takes.
        const GAP: u64 = 4 * BLOCK;
        let mut out: Vec<(u64, u64)> = Vec::new();
        for (i, b) in self.bitmap.chunks((BLOCK / 8) as usize).enumerate() {
            let (from, to) = (i as u64 * BLOCK, ((i as u64 + 1) * BLOCK).min(self.records));
            if from >= to || b.iter().all(|&x| x == 0) {
                continue;
            }
            match out.last_mut() {
                Some(l) if from - l.1 <= GAP && to - l.0 <= most => l.1 = to,
                _ => out.push((from, to)),
            }
        }
        out
    }

    /// Read records `from` up to `to`.
    pub fn read(&self, from: u64, to: u64, buf: &mut Buffer) -> io::Result<()> {
        let len = self.geometry.record as u64;
        let n = ((to - from) * len) as usize;
        // To the end of the page, where the table goes on so far.
        let whole = n
            .next_multiple_of(PAGE)
            .min((self.table.end - from * len) as usize);
        self.table.read(self.disk, from * len, buf.get(whole))
    }
}
