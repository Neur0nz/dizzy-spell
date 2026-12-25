//! A small NTFS volume made in memory, as far as the reader reads one.

use crate::disk::ReadAt;
use crate::record::{ATTRIBUTE_LIST, BITMAP, DATA, FILE_NAME, REPARSE_POINT, STANDARD_INFORMATION};
use std::io;

const RECORD: usize = 1024;
pub(crate) const CLUSTER: usize = 4096;

/// A file's record as it is written.
#[derive(Clone, Debug)]
pub(crate) struct File {
    pub number: u32,
    pub sequence: u16,
    pub folder: bool,
    /// The record it continues.
    pub base: u64,
    pub links: Option<u16>,
    pub attributes: Vec<u8>,
    names: u16,
}

fn attribute(kind: u32, value: &[u8]) -> Vec<u8> {
    let len = (0x18 + value.len()).next_multiple_of(8);
    let mut b = vec![0; len];
    b[..4].copy_from_slice(&kind.to_le_bytes());
    b[4..8].copy_from_slice(&(len as u32).to_le_bytes());
    b[0x10..0x14].copy_from_slice(&(value.len() as u32).to_le_bytes());
    b[0x14] = 0x18;
    b[0x18..0x18 + value.len()].copy_from_slice(value);
    b
}

/// Of a value of `size` bytes from cluster `first` on, at `runs` of (length, place).
fn away(kind: u32, first: u64, size: u64, runs: &[(u64, u64)]) -> Vec<u8> {
    let mut r = Vec::new();
    let mut last = 0i64;
    for &(len, place) in runs {
        r.push(0x44);
        r.extend_from_slice(&(len as u32).to_le_bytes());
        r.extend_from_slice(&((place as i64 - last) as i32).to_le_bytes());
        last = place as i64;
    }
    r.push(0);
    let len = (0x40 + r.len()).next_multiple_of(8);
    let mut b = vec![0; len];
    b[..4].copy_from_slice(&kind.to_le_bytes());
    b[4..8].copy_from_slice(&(len as u32).to_le_bytes());
    b[8] = 1;
    b[0x10..0x18].copy_from_slice(&first.to_le_bytes());
    b[0x20] = 0x40;
    let taken = runs.iter().map(|r| r.0).sum::<u64>() * CLUSTER as u64;
    b[0x28..0x30].copy_from_slice(&taken.to_le_bytes());
    b[0x30..0x38].copy_from_slice(&size.to_le_bytes());
    b[0x38..0x40].copy_from_slice(&size.to_le_bytes());
    b[0x40..0x40 + r.len()].copy_from_slice(&r);
    b
}

pub(crate) const fn reference(number: u32, sequence: u16) -> u64 {
    number as u64 | (sequence as u64) << 48
}

impl File {
    pub fn new(number: u32, sequence: u16) -> File {
        File {
            number,
            sequence,
            folder: false,
            base: 0,
            links: None,
            attributes: Vec::new(),
            names: 0,
        }
        .standard(0x20, 0x100)
    }

    /// A record that continues `base`.
    pub fn more(number: u32, base: u64) -> File {
        let mut f = File::new(number, 1);
        f.attributes.clear();
        f.base = base;
        f
    }

    pub fn folder(number: u32, sequence: u16) -> File {
        let mut f = File::new(number, sequence);
        f.folder = true;
        f
    }

    fn with(mut self, a: Vec<u8>) -> File {
        self.attributes.extend(a);
        self
    }

    /// Its Windows attributes and access rules, in place of those before.
    pub fn standard(mut self, attributes: u32, security: u32) -> File {
        let mut b = [0; 0x48];
        for (at, t) in [(0, 1u64), (8, 2), (0x18, 3)] {
            let t = u64::from(self.number) * 10_000_000 + t;
            b[at..at + 8].copy_from_slice(&t.to_le_bytes());
        }
        b[0x20..0x24].copy_from_slice(&attributes.to_le_bytes());
        b[0x34..0x38].copy_from_slice(&security.to_le_bytes());
        let a = attribute(STANDARD_INFORMATION, &b);
        let rest = self
            .attributes
            .split_off(self.attributes.len().min(a.len()));
        self.attributes = a;
        self.with(rest)
    }

    fn named(mut self, parent: u64, name: &[u16], space: u8) -> File {
        let mut b = vec![0; 0x42];
        b[..8].copy_from_slice(&parent.to_le_bytes());
        b[0x40] = name.len() as u8;
        b[0x41] = space;
        b.extend(name.iter().flat_map(|u| u.to_le_bytes()));
        self.names += 1;
        self.with(attribute(FILE_NAME, &b))
    }

    pub fn name(self, parent: u32, sequence: u16, name: &str) -> File {
        let units: Vec<u16> = name.encode_utf16().collect();
        self.named(reference(parent, sequence), &units, 1)
    }

    pub fn wide_name(self, parent: u32, sequence: u16, name: &[u16]) -> File {
        self.named(reference(parent, sequence), name, 0)
    }

    pub fn alias(self, parent: u32, sequence: u16, name: &str) -> File {
        let units: Vec<u16> = name.encode_utf16().collect();
        self.named(reference(parent, sequence), &units, 2)
    }

    pub fn data(self, size: u64) -> File {
        if size < 16 {
            let a = attribute(DATA, &vec![b'x'; size as usize]);
            return self.with(a);
        }
        let clusters = size.div_ceil(CLUSTER as u64);
        self.with(away(DATA, 0, size, &[(clusters, 1 << 20)]))
    }

    /// A further stream.
    pub fn stream(self, size: u64) -> File {
        let clusters = size.div_ceil(CLUSTER as u64);
        let mut a = away(DATA, 0, size, &[(clusters, 1 << 21)]);
        a[9] = 1;
        self.with(a)
    }

    /// As `data`, for a file of holes that takes only `taken` bytes on the disk.
    pub fn sparse(self, size: u64, taken: u64) -> File {
        let clusters = size.div_ceil(CLUSTER as u64);
        let mut a = away(DATA, 0, size, &[(clusters, 1 << 20)]);
        a[0xc..0xe].copy_from_slice(&0x8000u16.to_le_bytes());
        a[0x20] = 0x48;
        a.splice(0x40..0x40, taken.to_le_bytes());
        let len = a.len() as u32;
        a[4..8].copy_from_slice(&len.to_le_bytes());
        self.with(a)
    }

    pub fn reparse(self, tag: u32) -> File {
        self.with(attribute(REPARSE_POINT, &tag.to_le_bytes()))
    }

    /// The list of the records that continue it: (kind, first cluster, record).
    pub fn list(self, of: &[(u32, u64, u64)]) -> File {
        let mut b = Vec::new();
        for (kind, first, record) in of {
            let mut e = [0; 0x20];
            e[..4].copy_from_slice(&kind.to_le_bytes());
            e[4] = 0x20;
            e[8..0x10].copy_from_slice(&first.to_le_bytes());
            e[0x10..0x18].copy_from_slice(&record.to_le_bytes());
            b.extend(e);
        }
        self.with(attribute(ATTRIBUTE_LIST, &b))
    }

    /// The record's bytes, written for the `stamp`th time.
    pub fn bytes(&self, stamp: u16) -> Vec<u8> {
        let mut b = vec![0; RECORD];
        b[..4].copy_from_slice(b"FILE");
        b[4] = 0x30;
        b[6] = 3;
        b[0x10..0x12].copy_from_slice(&self.sequence.to_le_bytes());
        let links = self.links.unwrap_or(self.names);
        b[0x12..0x14].copy_from_slice(&links.to_le_bytes());
        b[0x14] = 0x38;
        b[0x16] = 1 | u8::from(self.folder) << 1;
        let used = 0x38 + self.attributes.len() + 8;
        assert!(used <= RECORD, "a test's record too full");
        b[0x18..0x1c].copy_from_slice(&(used as u32).to_le_bytes());
        b[0x20..0x28].copy_from_slice(&self.base.to_le_bytes());
        b[0x38..used - 8].copy_from_slice(&self.attributes);
        b[used - 8..used - 4].copy_from_slice(&[0xff; 4]);
        b[0x30..0x32].copy_from_slice(&stamp.to_le_bytes());
        for i in 1..3 {
            let end = i * 512 - 2;
            b.copy_within(end..end + 2, 0x30 + 2 * i);
            b[end..end + 2].copy_from_slice(&stamp.to_le_bytes());
        }
        b
    }
}

/// A volume's bytes.
pub(crate) struct Image(pub Vec<u8>);

impl ReadAt for Image {
    fn read_at(&self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        let from = self.0.get(at as usize..at as usize + buf.len());
        buf.copy_from_slice(from.ok_or(io::ErrorKind::UnexpectedEof)?);
        Ok(())
    }
}

/// How the table lies on a test's volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Lies {
    /// In one piece.
    Whole,
    /// In pieces of two clusters, last first, the later half of them named by further records.
    Broken,
}

/// A volume that holds `files`, whose table has `records` records and lies as said. Records
/// 0, 5 (the root folder) and 40 and 41 (for the table's own) are the volume's.
pub(crate) fn image(files: &[File], records: usize, lies: Lies) -> Image {
    let per = CLUSTER / RECORD;
    let clusters = records.div_ceil(2 * per) * 2;
    let records = clusters * per;
    const TABLE: usize = 8;
    let bitmap_at = TABLE + 2 * clusters + 1;
    let bitmap_len = records.div_ceil(8);
    let mut b = vec![0; (bitmap_at + bitmap_len.div_ceil(CLUSTER) + 1) * CLUSTER];
    b[3..11].copy_from_slice(b"NTFS    ");
    b[0x0b..0x0d].copy_from_slice(&512u16.to_le_bytes());
    b[0x0d] = (CLUSTER / 512) as u8;
    b[0x30] = TABLE as u8;
    b[0x40] = -10i8 as u8;
    // Pieces of (length, place).
    let runs: Vec<(u64, u64)> = match lies {
        Lies::Whole => vec![(clusters as u64, TABLE as u64)],
        Lies::Broken => (0..clusters as u64 / 2)
            .map(|i| {
                let at = if i == 0 {
                    0
                } else {
                    clusters as u64 - i * 2 + 1
                };
                (2, TABLE as u64 + at)
            })
            .collect(),
    };
    let size = (records * RECORD) as u64;
    let bits = away(
        BITMAP,
        0,
        bitmap_len as u64,
        &[(bitmap_len.div_ceil(CLUSTER) as u64, bitmap_at as u64)],
    );
    let mut own = File::new(0, 1).name(5, 5, "$MFT");
    let mut all = Vec::new();
    match lies {
        Lies::Whole => own = own.with(away(DATA, 0, size, &runs)).with(bits),
        Lies::Broken => {
            // Records 40 and 41 are in the 6th piece at the latest, which the first record names.
            let (now, later) = runs.split_at(runs.len().min(6));
            let (a, z) = later.split_at(later.len() / 2);
            let first = |n: usize| 2 * n as u64;
            let list = [
                (DATA, 0, reference(0, 1)),
                (DATA, first(now.len()), reference(40, 1)),
                (DATA, first(now.len() + a.len()), reference(41, 1)),
                (BITMAP, 0, reference(41, 1)),
            ];
            own = own.list(&list).with(away(DATA, 0, size, now));
            all.push(File::more(40, reference(0, 1)).with(away(DATA, first(now.len()), 0, a)));
            let z = away(DATA, first(now.len() + a.len()), 0, z);
            all.push(File::more(41, reference(0, 1)).with(z).with(bits));
        }
    }
    all.push(own);
    all.push(File::folder(5, 5).name(5, 5, "."));
    all.push(File::folder(11, 11).name(5, 5, "$Extend"));
    all.extend(files.iter().cloned());
    for f in &all {
        let n = f.number as usize;
        let (piece, within) = (n / per, n % per);
        let mut left = piece as u64;
        let place = runs
            .iter()
            .find_map(|&(len, place)| {
                if left < len {
                    return Some(place + left);
                }
                left -= len;
                None
            })
            .expect("within the table");
        let at = place as usize * CLUSTER + within * RECORD;
        b[at..at + RECORD].copy_from_slice(&f.bytes(9));
        b[bitmap_at * CLUSTER + n / 8] |= 1 << (n % 8);
    }
    Image(b)
}
