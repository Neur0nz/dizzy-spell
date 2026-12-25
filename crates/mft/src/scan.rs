//! Reading the whole table, and grouping what it says by folder.
//!
//! Each record says which folder its file is in, not the other way round, and a folder's own
//! record can come after those of the files in it. So the table is read once, whole, into rows
//! as small as they get (32 bytes and the name), and then grouped by folder with one pass that
//! counts and one that places. Only the folders below the roots asked for are grouped.

use crate::disk::{Buffer, Disk, ReadAt, PAGE};
use crate::record::{
    attributes, file_name, head, number, restore, sequence, standard, tag, Head, Named, Standard,
    State, Tag, Value, ATTRIBUTE_LIST, DATA, FILE_NAME, REPARSE_POINT, STANDARD_INFORMATION,
};
use crate::wire::{Chunk, Row as Out, Want, Within, NO_FOLDER};
use crate::ROOT;
use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

/// Why a volume could not be read.
#[derive(Debug)]
pub enum Error {
    NotNtfs,
    /// What of the file system does not read as NTFS writes it.
    Damaged(&'static str),
    /// More files than `ScanOptions::limit` has room for.
    TooLarge,
    Io(io::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotNtfs => f.write_str("the drive is not NTFS"),
            Error::Damaged(what) => write!(f, "{what} could not be read"),
            Error::TooLarge => f.write_str("the drive has more files than there is memory for"),
            Error::Io(e) => write!(f, "reading the drive: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Error {
        Error::Io(e)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ScanOptions {
    /// Threads that read the table side by side; one for a hard drive.
    pub readers: usize,
    /// What `Volume::send` is to send.
    pub want: Want,
    /// Bytes the rows may take. Grouping them takes up to a fifth as much again.
    pub limit: usize,
}

/// How far a scan is.
#[derive(Debug, Default)]
pub struct Progress {
    /// Records read, of those there are to read.
    pub done: AtomicU64,
    pub total: AtomicU64,
}

/// One name of a file or folder.
#[derive(Clone, Copy, Debug)]
struct Row {
    /// The folder it is in: its record, and `parent_sequence` how often that was used.
    parent: u32,
    /// Where its name starts in the segment's.
    name: u32,
    /// A file's size; for a folder, its record.
    size: u64,
    /// With `Want::Space` the reference to the file instead, for one with more names than this,
    /// and 0 for others.
    modified: u64,
    parent_sequence: u16,
    /// In bytes: up to 255 characters of up to 3.
    name_len: u16,
    /// The low half of the Windows attributes, which holds all that a listing here is asked for.
    attributes: u16,
    bits: u8,
}

impl Row {
    /// A file's size: of a folder, or a link to one, the row keeps its record there.
    fn size(&self) -> u64 {
        match u32::from(self.attributes) & DIRECTORY {
            0 => self.size,
            _ => 0,
        }
    }
}

const LINK: u8 = 1;
const ASK: u8 = 2;
/// The name is UTF-16 that is no text (half a surrogate pair), kept as it is.
const WIDE: u8 = 4;

const DIRECTORY: u32 = 0x10;
const REPARSE: u32 = 0x400;
/// The file's contents come from a cloud service. (The other such bit, 0x40000, means another
/// thing in the table than in a listing: that the file has extended attributes.)
const RECALL_ON_DATA_ACCESS: u32 = 0x40_0000;

/// A folder's own record.
#[derive(Clone, Copy, Debug)]
struct Dir {
    record: u32,
    sequence: u16,
    security: u32,
}

/// Rows in one segment: rows are found by number, a segment's in the high bits.
const SEGMENT: usize = 1 << 16;

/// Rows in pieces of a fixed size, so that they never move as they grow.
#[derive(Debug, Default)]
struct Segment {
    rows: Vec<Row>,
    names: Vec<u8>,
    /// Created and last read, with `Want::Times`.
    times: Vec<[u64; 2]>,
}

impl Segment {
    fn bytes(&self) -> usize {
        self.rows.capacity() * size_of::<Row>()
            + self.names.capacity()
            + self.times.capacity() * size_of::<[u64; 2]>()
    }
}

/// What one thread found.
#[derive(Default)]
struct Part {
    segments: Vec<Segment>,
    dirs: Vec<Dir>,
    /// Files whose attributes do not fit one record.
    split: HashMap<u32, Split>,
    /// What the records say that continue others, by the record each continues.
    more: Vec<(u64, Split)>,
    /// Counted in `Shared::bytes` so far.
    counted: usize,
}

/// What a record says of its file, or one that continues it.
#[derive(Clone, Debug, Default)]
struct Split {
    head: Option<Head>,
    standard: Standard,
    size: Option<u64>,
    taken: u64,
    tag: Option<Tag>,
    /// Folder, name and whether it is an alias.
    names: Vec<(u64, Vec<u8>, bool)>,
    /// Whether it has a list of the records that continue it.
    listed: bool,
}

impl Split {
    fn take(&mut self, other: Split) {
        self.size = self.size.or(other.size);
        self.taken = self.taken.saturating_add(other.taken);
        self.tag = self.tag.or(other.tag);
        self.names.extend(other.names);
    }

    /// Whether every name, and a file's size, is there.
    fn whole(&self) -> bool {
        self.head.is_some_and(|h| {
            self.names.len() >= usize::from(h.links) && (h.folder || self.size.is_some())
        })
    }
}

/// The parts of a record that matter here; `each` gets its names.
struct Read {
    standard: Standard,
    size: Option<u64>,
    /// What all its streams take on the disk, none for those in the record itself.
    taken: u64,
    tag: Option<Tag>,
    listed: bool,
}

fn read_record<'a>(rec: &'a [u8], mut each: impl FnMut(Named<'a>)) -> Read {
    let mut r = Read {
        standard: Standard::default(),
        size: None,
        taken: 0,
        tag: None,
        listed: false,
    };
    for a in attributes(rec) {
        match (a.kind, a.value) {
            (STANDARD_INFORMATION, Value::Here(b)) => r.standard = standard(b).unwrap_or_default(),
            (ATTRIBUTE_LIST, _) => r.listed = true,
            (FILE_NAME, Value::Here(b)) => file_name(b).into_iter().for_each(&mut each),
            (DATA, Value::Here(b)) if !a.named => r.size = Some(b.len() as u64),
            (
                DATA,
                Value::Away {
                    first: 0,
                    size,
                    taken,
                    ..
                },
            ) => {
                r.taken = r.taken.saturating_add(taken);
                if !a.named {
                    r.size = Some(size);
                }
            }
            // One too large for the record does not say here what it is.
            (REPARSE_POINT, v) => {
                r.tag = Some(match v {
                    Value::Here(b) => crate::record::u32_at(b, 0).map_or(Tag::Strange, tag),
                    Value::Away { .. } => Tag::Strange,
                })
            }
            _ => {}
        }
    }
    r
}

/// What every row of one file shares.
#[derive(Clone, Copy)]
struct Of {
    record: u32,
    folder: bool,
    standard: Standard,
    size: Option<u64>,
    taken: u64,
    tag: Option<Tag>,
    /// The reference to it, if it has several names; or 0.
    linked: u64,
}

/// `Of::linked` of record `n`, whose names are aliases or not.
fn linked(n: u32, h: &Head, aliases: impl Iterator<Item = bool>) -> u64 {
    match aliases.filter(|alias| !alias).count() {
        0 | 1 => 0,
        _ => u64::from(n) | u64::from(h.sequence) << 48,
    }
}

impl Part {
    /// The row of `of` under the name `n`.
    fn row(&mut self, of: &Of, n: &Named<'_>, want: Want) {
        let folder = number(n.parent);
        // A root folder is in itself. The other files of the system are not found by listing.
        if n.alias || of.record == ROOT as u32 || (of.record < 24 && folder == ROOT) {
            return;
        }
        let Ok(parent) = u32::try_from(folder) else {
            return;
        };
        if self.segments.last().is_none_or(|s| s.rows.len() == SEGMENT) {
            self.segments.push(Segment {
                rows: Vec::with_capacity(SEGMENT),
                ..Segment::default()
            });
        }
        let s = self.segments.last_mut().expect("just pushed");
        let mut bits = 0;
        let from = s.names.len();
        let units = || {
            n.name
                .as_chunks::<2>()
                .0
                .iter()
                .map(|&b| u16::from_le_bytes(b))
        };
        for c in char::decode_utf16(units()) {
            match c {
                Ok(c) if c.is_ascii() => s.names.push(c as u8),
                Ok(c) => s
                    .names
                    .extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
                Err(_) => {
                    s.names.truncate(from);
                    s.names.extend_from_slice(n.name);
                    bits |= WIDE;
                    break;
                }
            }
        }
        let a = of.standard.attributes;
        let mut attributes = a & 0xffff & !(DIRECTORY | REPARSE);
        if of.folder {
            attributes |= DIRECTORY;
        }
        match of.tag {
            Some(Tag::Link) => {
                attributes |= REPARSE;
                bits |= LINK;
            }
            Some(Tag::Cloud | Tag::Strange) => bits |= ASK,
            Some(Tag::Plain) | None => {}
        }
        // Not known what it is without a size either.
        if a & RECALL_ON_DATA_ACCESS != 0 || (!of.folder && of.size.is_none()) {
            bits |= ASK;
        }
        // What is taken on the disk no driver changes.
        if want == Want::Space {
            bits &= !ASK;
        }
        s.rows.push(Row {
            parent,
            name: from as u32,
            size: match want {
                _ if of.folder => u64::from(of.record),
                Want::Space => of.taken,
                Want::Listing | Want::Times => of.size.unwrap_or(0),
            },
            modified: match want {
                Want::Space => of.linked,
                Want::Listing | Want::Times => of.standard.modified,
            },
            parent_sequence: sequence(n.parent),
            name_len: (s.names.len() - from) as u16,
            attributes: attributes as u16,
            bits,
        });
        if want == Want::Times {
            s.times.push([of.standard.created, of.standard.accessed]);
        }
    }

    fn dir(&mut self, record: u32, h: &Head, standard: &Standard, tag: Option<Tag>, want: Want) {
        let listed = match tag {
            Some(Tag::Link) => false,
            // Its driver may list more. What takes room on the disk is in the table.
            Some(Tag::Strange) => want == Want::Space,
            Some(Tag::Plain | Tag::Cloud) | None => true,
        };
        if h.folder && listed {
            self.dirs.push(Dir {
                record,
                sequence: h.sequence,
                security: standard.security,
            });
        }
    }

    /// Take in a whole record, number `n`.
    fn record(&mut self, n: u32, rec: &[u8], want: Want) {
        let Some(h) = head(rec).filter(|h| h.in_use) else {
            return;
        };
        // Names wait on what comes after them: the size, and whether there is a list.
        let mut names: [Option<Named<'_>>; 4] = [None; 4];
        let mut count = 0;
        let r = read_record(rec, |n| {
            if let Some(slot) = names.get_mut(count) {
                *slot = Some(n);
            }
            count += 1;
        });
        if h.base != 0 || r.listed || count > names.len() {
            let mut all = Vec::with_capacity(count);
            read_record(rec, |n| all.push((n.parent, n.name.to_vec(), n.alias)));
            let s = Split {
                head: Some(h),
                standard: r.standard,
                size: r.size,
                taken: r.taken,
                tag: r.tag,
                names: all,
                listed: r.listed,
            };
            if h.base != 0 {
                self.more.push((h.base, s));
            } else {
                self.split.insert(n, s);
            }
            return;
        }
        self.dir(n, &h, &r.standard, r.tag, want);
        let of = Of {
            record: n,
            folder: h.folder,
            standard: r.standard,
            size: r.size,
            taken: r.taken,
            tag: r.tag,
            linked: linked(n, &h, names.iter().flatten().map(|n| n.alias)),
        };
        for n in names.iter().flatten() {
            self.row(&of, n, want);
        }
    }

    /// Take in a file of several records.
    fn split(&mut self, n: u32, s: Split, want: Want) {
        let Some(h) = s.head else {
            return;
        };
        self.dir(n, &h, &s.standard, s.tag, want);
        let of = Of {
            record: n,
            folder: h.folder,
            standard: s.standard,
            size: s.size,
            taken: s.taken,
            tag: s.tag,
            linked: linked(n, &h, s.names.iter().map(|n| n.2)),
        };
        for (parent, name, alias) in &s.names {
            let n = Named {
                parent: *parent,
                name,
                alias: *alias,
            };
            self.row(&of, &n, want);
        }
    }

    /// Count the bytes held since the last call into `all`; whether they are within `limit`.
    fn count(&mut self, all: &AtomicUsize, limit: usize) -> bool {
        let rows: usize = self.segments.iter().map(Segment::bytes).sum();
        let now = rows + self.dirs.capacity() * size_of::<Dir>();
        let grown = now.saturating_sub(self.counted);
        self.counted = self.counted.max(now);
        all.fetch_add(grown, Relaxed) + grown <= limit
    }
}

/// The most records read at once: 4 MiB of the usual size.
const AT_ONCE: u64 = 4096;

/// Read the whole table of `disk`.
pub fn scan(disk: &dyn ReadAt, opt: &ScanOptions, progress: &Progress) -> Result<Volume, Error> {
    let d = Disk::open(disk)?;
    let ranges = d.ranges(AT_ONCE);
    progress
        .total
        .store(ranges.iter().map(|r| r.1 - r.0).sum(), Relaxed);
    let (next, bytes) = (AtomicUsize::new(0), AtomicUsize::new(0));
    let len = d.record_len();
    let work = || -> Result<Part, Error> {
        let mut part = Part::default();
        let mut buf = Buffer::new(AT_ONCE as usize * len + PAGE);
        while let Some(&(from, to)) = ranges.get(next.fetch_add(1, Relaxed)) {
            d.read(from, to, &mut buf)?;
            let all = buf.get((to - from) as usize * len);
            for (n, rec) in (from..to).zip(all.chunks_exact_mut(len)) {
                match restore(rec) {
                    State::Whole => part.record(n as u32, rec, opt.want),
                    State::Unused => {}
                    // One that was not in use when the scan began is of a file made since.
                    State::Torn if !d.used(n) => {}
                    State::Torn => {
                        if let Some(rec) = d.record(n)? {
                            part.record(n as u32, &rec, opt.want);
                        }
                    }
                }
            }
            if !part.count(&bytes, opt.limit) {
                return Err(Error::TooLarge);
            }
            progress.done.fetch_add(to - from, Relaxed);
        }
        Ok(part)
    };
    let parts = std::thread::scope(|s| {
        let threads: Vec<_> = (0..opt.readers.max(1))
            .map(|_| {
                s.spawn(|| {
                    // One that fails takes the others' work away.
                    work().inspect_err(|_| next.store(ranges.len(), Relaxed))
                })
            })
            .collect();
        threads
            .into_iter()
            .map(|t| t.join().expect("a reader of the file table panicked"))
            .collect::<Result<Vec<Part>, Error>>()
    })?;
    Volume::group(&d, parts, opt.want)
}

/// Every file of a volume.
#[derive(Debug)]
pub struct Volume {
    want: Want,
    segments: Vec<Segment>,
    /// By record.
    dirs: Vec<Dir>,
    /// A bit for each record that is a folder's, and how many are set before each word.
    is_dir: Vec<u64>,
    before: Vec<u32>,
    /// The folder each folder is in, by place in `dirs`; `NO_FOLDER` for none.
    parent: Vec<u32>,
}

impl Volume {
    fn group(d: &Disk<'_>, mut parts: Vec<Part>, want: Want) -> Result<Volume, Error> {
        // Files of several records: join each with those that continue it.
        let mut split: HashMap<u32, Split> = HashMap::new();
        for p in &mut parts {
            split.extend(p.split.drain());
        }
        for (base, more) in parts.iter_mut().flat_map(|p| p.more.drain(..)) {
            let s = u32::try_from(number(base))
                .ok()
                .and_then(|n| split.get_mut(&n));
            let same = |s: &&mut Split| s.head.is_some_and(|h| h.sequence == sequence(base));
            if let Some(s) = s.filter(same) {
                s.take(more);
            }
        }
        let mut last = Part::default();
        for (n, s) in split {
            if s.whole() || !s.listed {
                last.split(n, s, want);
                continue;
            }
            // It changed as it was read: read it by itself.
            let mut again: Option<Split> = None;
            for rec in d.whole(u64::from(n))? {
                let mut names = Vec::new();
                let r = read_record(&rec, |n| {
                    names.push((n.parent, n.name.to_vec(), n.alias));
                });
                let one = Split {
                    head: head(&rec).filter(|h| h.in_use),
                    standard: r.standard,
                    size: r.size,
                    taken: r.taken,
                    tag: r.tag,
                    names,
                    listed: r.listed,
                };
                match &mut again {
                    Some(s) => s.take(one),
                    None => again = Some(one),
                }
            }
            if let Some(s) = again {
                last.split(n, s, want);
            }
        }
        parts.push(last);

        let mut dirs = Vec::new();
        let mut segments = Vec::new();
        for p in parts {
            dirs.extend(p.dirs);
            segments.extend(p.segments);
        }
        if segments.len() > u32::MAX as usize / SEGMENT {
            return Err(Error::TooLarge);
        }
        dirs.sort_unstable_by_key(|d| d.record);
        let mut is_dir = vec![0u64; d.records.div_ceil(64) as usize];
        for d in &dirs {
            is_dir[d.record as usize / 64] |= 1 << (d.record % 64);
        }
        let mut sum = 0;
        let before = is_dir
            .iter()
            .map(|w| {
                let b = sum;
                sum += w.count_ones();
                b
            })
            .collect();
        let mut v = Volume {
            want,
            parent: vec![NO_FOLDER; dirs.len()],
            segments,
            dirs,
            is_dir,
            before,
        };
        for s in 0..v.segments.len() {
            for r in 0..v.segments[s].rows.len() {
                let row = v.segments[s].rows[r];
                if let Some(at) = v.own_dir(&row) {
                    if let Some(p) = v.dir_of(row.parent, row.parent_sequence) {
                        v.parent[at as usize] = p;
                    }
                }
            }
        }
        Ok(v)
    }

    /// The place in `dirs` of the folder at `record`, if it is still the one that a reference
    /// with this `sequence` was made to (0: whichever it is).
    fn dir_of(&self, record: u32, sequence: u16) -> Option<u32> {
        let (word, bit) = (record as usize / 64, record % 64);
        let w = *self.is_dir.get(word)?;
        if w >> bit & 1 == 0 {
            return None;
        }
        let at = self.before[word] + (w & ((1 << bit) - 1)).count_ones();
        let d = &self.dirs[at as usize];
        (sequence == 0 || d.sequence == sequence).then_some(at)
    }

    /// The place in `dirs` of the folder that `row` is.
    fn own_dir(&self, row: &Row) -> Option<u32> {
        let folder = u32::from(row.attributes) & DIRECTORY != 0 && row.bits & LINK == 0;
        folder.then(|| self.dir_of(row.size as u32, 0)).flatten()
    }

    fn row(&self, id: u32) -> (&Segment, usize) {
        (&self.segments[id as usize / SEGMENT], id as usize % SEGMENT)
    }

    /// Send the listing of every folder at and below `roots` (references to their records) that
    /// `may_list` allows, in chunks: a folder before those in it. Root `i` is folder `i` of what
    /// is sent, and is missing from it if it is not there. Left out as well, with all below them,
    /// are folders that are cheaper to list than to take from here (`cheaper_listed`). Returns
    /// how many entries it sent.
    ///
    /// `may_list` is asked once for each set of access rules, with a folder that has them, and
    /// again with another when it cannot tell (the folder is gone); a folder it does not allow
    /// is left out with all below it. With `Want::Space` the entry of such a folder says how
    /// much is in it (`Entry::closed`).
    pub fn send(
        &self,
        roots: &[u64],
        may_list: &mut dyn FnMut(u64) -> Option<bool>,
        chunk: &mut dyn FnMut(Vec<u8>) -> io::Result<()>,
    ) -> io::Result<u64> {
        let roots: Vec<Option<u32>> = roots
            .iter()
            .map(|&r| self.dir_of(u32::try_from(number(r)).ok()?, sequence(r)))
            .collect();
        let below = self.below(&roots);
        // Where each folder's rows start in `order`, which has the numbers of the rows in the
        // folders below the roots, folder by folder.
        let mut from = vec![0u32; self.dirs.len() + 1];
        let each_row = |each: &mut dyn FnMut(u32, u32, &Row)| {
            for (s, seg) in self.segments.iter().enumerate() {
                for (r, row) in seg.rows.iter().enumerate() {
                    if let Some(p) = self.dir_of(row.parent, row.parent_sequence) {
                        if below[p as usize] {
                            each(p, (s * SEGMENT + r) as u32, row);
                        }
                    }
                }
            }
        };
        let mut asked = vec![0u32; self.dirs.len()];
        each_row(&mut |p, _, row| {
            from[p as usize + 1] += 1;
            asked[p as usize] += u32::from(row.bits & ASK != 0);
        });
        for i in 1..from.len() {
            from[i] += from[i - 1];
        }
        let mut order = vec![0u32; from[self.dirs.len()] as usize];
        let mut at = from.clone();
        each_row(&mut |p, id, _| {
            order[at[p as usize] as usize] = id;
            at[p as usize] += 1;
        });
        drop(at);
        let listed = self.cheaper_listed(&from, asked);

        let mut allowed: HashMap<u32, bool> = HashMap::new();
        let mut allow = |dir: u32| {
            let d = &self.dirs[dir as usize];
            let reference = u64::from(d.record) | u64::from(d.sequence) << 48;
            // 0: rules of its own, as on volumes from before they were kept in one place.
            let known = allowed.get(&d.security).copied();
            let ok = known.or_else(|| may_list(reference));
            if let (Some(ok), 1..) = (ok, d.security) {
                allowed.insert(d.security, ok);
            }
            ok
        };
        let closed = match self.want {
            Want::Space => self.closed(&roots, &from, &order, &mut allow),
            Want::Listing | Want::Times => HashMap::new(),
        };

        let mut sent = 0;
        let mut numbered = vec![false; self.dirs.len()];
        // Folders to send, each with its number.
        let mut todo: Vec<(u32, u32)> = Vec::new();
        for (i, r) in roots.iter().enumerate() {
            if let Some(r) = *r {
                if !std::mem::replace(&mut numbered[r as usize], true) {
                    todo.push((r, i as u32));
                }
            }
        }
        let mut next = roots.len() as u32;
        let mut out = Chunk::new(self.want);
        let mut names: HashMap<(bool, &[u8]), usize> = HashMap::new();
        let mut rows: Vec<Out<'_>> = Vec::new();
        while let Some((dir, n)) = todo.pop() {
            if listed[dir as usize] {
                continue;
            }
            if allow(dir) != Some(true) {
                continue;
            }
            let ids = &order[from[dir as usize] as usize..from[dir as usize + 1] as usize];
            rows.clear();
            empty(&mut names, ids.len());
            for &id in ids {
                let (s, r) = self.row(id);
                let row = &s.rows[r];
                let name = &s.names[row.name as usize..][..usize::from(row.name_len)];
                let own = self.own_dir(row);
                let closed = own.and_then(|d| closed.get(&d).copied());
                let space = self.want == Want::Space;
                let o = Out {
                    name,
                    wide: row.bits & WIDE != 0,
                    link: row.bits & LINK != 0,
                    ask: row.bits & ASK != 0,
                    attributes: row.attributes,
                    size: row.size(),
                    modified: if space { 0 } else { row.modified },
                    times: s.times.get(r).copied().unwrap_or_default(),
                    folder: own.filter(|_| closed.is_none()).unwrap_or(NO_FOLDER),
                    file: if space { row.modified } else { 0 },
                    closed,
                };
                // Two files of one name: one took the other's place while the table was read.
                // Which of them is there now, only the folder can say.
                if let Some(&other) = names.get(&(o.wide, name)) {
                    let other: &mut Out<'_> = &mut rows[other];
                    other.ask = true;
                    other.folder = NO_FOLDER;
                    (other.file, other.closed) = (0, None);
                    continue;
                }
                names.insert((o.wide, name), rows.len());
                rows.push(o);
            }
            for r in &mut rows {
                if r.folder != NO_FOLDER {
                    let dir = r.folder;
                    r.folder = NO_FOLDER;
                    if !std::mem::replace(&mut numbered[dir as usize], true) {
                        todo.push((dir, next));
                        r.folder = next;
                        next += 1;
                    }
                }
            }
            sent += rows.len() as u64;
            out.folder(n, &rows);
            if out.len() >= CHUNK {
                chunk(out.take())?;
            }
        }
        if out.len() > 0 {
            chunk(out.take())?;
        }
        Ok(sent)
    }

    /// What lies in each of the outermost folders at and below `roots` that `allow` does not:
    /// by place in `dirs`, as `from` and `order` are of `send`. A file with several names counts
    /// once, and only if none of them is in a folder that is allowed, where the caller finds it.
    fn closed(
        &self,
        roots: &[Option<u32>],
        from: &[u32],
        order: &[u32],
        allow: &mut dyn FnMut(u32) -> Option<bool>,
    ) -> HashMap<u32, Within> {
        let mut all: HashMap<u32, Within> = HashMap::new();
        // Those with several names: the closed folder each is in, if it is in no other, and what
        // it takes.
        let mut linked: HashMap<u64, (Option<u32>, u64)> = HashMap::new();
        let mut seen = vec![false; self.dirs.len()];
        // Folders to go through, each with the closed one it is or is in.
        let mut todo: Vec<(u32, Option<u32>)> = Vec::new();
        for &r in roots.iter().flatten() {
            if allow(r) == Some(true) && !std::mem::replace(&mut seen[r as usize], true) {
                todo.push((r, None));
            }
        }
        while let Some((dir, closed)) = todo.pop() {
            for &id in &order[from[dir as usize] as usize..from[dir as usize + 1] as usize] {
                let (s, r) = self.row(id);
                let row = &s.rows[r];
                if let Some(d) = self.own_dir(row) {
                    if std::mem::replace(&mut seen[d as usize], true) {
                        continue;
                    }
                    let closed = match closed {
                        Some(c) => Some(c),
                        None => match allow(d) {
                            Some(true) => None,
                            Some(false) => {
                                all.insert(d, Within::default());
                                Some(d)
                            }
                            // Gone.
                            None => continue,
                        },
                    };
                    todo.push((d, closed));
                } else if row.modified != 0 {
                    let l = linked.entry(row.modified).or_insert((closed, row.size()));
                    if closed.is_none() {
                        l.0 = None;
                    }
                } else if let Some(c) = closed {
                    all.entry(c).or_default().add(row.size());
                }
            }
        }
        for (closed, size) in linked.into_values() {
            if let Some(c) = closed {
                all.entry(c).or_default().add(size);
            }
        }
        all
    }

    /// Whether it is cheaper for the app to list each folder, and all below it, than to take it
    /// from here and look at the entries that the table is not sure of (`Entry::ask`), `asked` of
    /// them in each. `from` tells how many rows each has.
    ///
    /// Counted in looks at the disk. An entry to ask about is one: it opens the folder it is in,
    /// asks for its name and closes it, as listing a small folder does. A folder that is not
    /// taken from here is one too, or more if it is large, and so is every folder below it,
    /// since the app then finds those by listing as well. So a cloud service's folder, where
    /// every entry is asked about, is listed, while the person's own folder, which has a few such
    /// entries beside hundreds of thousands of files, is not lost for them.
    fn cheaper_listed(&self, from: &[u32], asked: Vec<u32>) -> Vec<bool> {
        // The looks at each folder and what is below it: to list it all, and to take the folder
        // itself from here, and of those below it what is cheaper.
        let rows = from.windows(2).map(|w| w[1] - w[0]);
        let mut list: Vec<u32> = rows.map(|n| 1 + n / ROWS_A_LOOK).collect();
        let mut take = asked;
        // From the innermost folders up: how many in each are still to be counted.
        let mut left = vec![0u32; self.dirs.len()];
        for &p in &self.parent {
            if let Some(l) = left.get_mut(p as usize) {
                *l += 1;
            }
        }
        let mut ready: Vec<u32> = (0..left.len() as u32)
            .filter(|&d| left[d as usize] == 0)
            .collect();
        while let Some(d) = ready.pop() {
            let (d, p) = (d as usize, self.parent[d as usize]);
            let Some(l) = left.get_mut(p as usize) else {
                continue;
            };
            *l -= 1;
            if *l == 0 {
                ready.push(p);
            }
            let best = list[d].min(take[d]);
            list[p as usize] += list[d];
            take[p as usize] += best;
        }
        list.iter().zip(&take).map(|(l, t)| t > l).collect()
    }

    /// Whether each folder is one of `roots` or below one.
    fn below(&self, roots: &[Option<u32>]) -> Vec<bool> {
        #[derive(Clone, Copy, PartialEq)]
        enum Is {
            Unknown,
            Below,
            Not,
        }
        let mut is = vec![Is::Unknown; self.dirs.len()];
        for r in roots.iter().flatten() {
            is[*r as usize] = Is::Below;
        }
        let mut way = Vec::new();
        for i in 0..is.len() as u32 {
            let mut at = i;
            // Up to one that is known. One met again is in a circle, which only a damaged
            // table has.
            let found = loop {
                match is.get(at as usize) {
                    Some(Is::Unknown) => {
                        is[at as usize] = Is::Not;
                        way.push(at);
                        at = self.parent[at as usize];
                    }
                    Some(&known) => break known,
                    None => break Is::Not,
                }
            };
            for w in way.drain(..) {
                is[w as usize] = found;
            }
        }
        is.into_iter().map(|i| i == Is::Below).collect()
    }
}

/// The entries that take about as long to list as their folder takes to open and close: the times
/// of two trees on Windows 11 fit 18 us a folder and 1 us an entry, those of a third 40 to 65 us
/// a folder.
const ROWS_A_LOOK: u32 = 50;

/// Take everything out of `names`, for a folder of `n` entries. Clearing a map takes as long as
/// all it has room for: after one folder of a million files, 58 us for each small one that
/// follows, more than listing it. So one that is far too large is made anew.
fn empty<K, V>(names: &mut HashMap<K, V>, n: usize) {
    if names.capacity() > (8 * n).max(1024) {
        *names = HashMap::with_capacity(n);
    } else {
        names.clear();
    }
}

/// The bytes of a chunk, about.
const CHUNK: usize = 1 << 20;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{image, reference, File, Image, Lies};
    use crate::wire::{Entry, Name, Table};
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    const OPT: ScanOptions = ScanOptions {
        readers: 3,
        want: Want::Times,
        limit: usize::MAX,
    };

    fn read(disk: &dyn ReadAt) -> Volume {
        scan(disk, &OPT, &Progress::default()).unwrap()
    }

    fn table(v: &Volume, roots: &[u64], may_list: &mut dyn FnMut(u64) -> Option<bool>) -> Table {
        let mut t = Table::default();
        v.send(roots, may_list, &mut |c| t.add(c)).unwrap();
        t
    }

    /// Everything below folder `n`, by path; what is in a folder that was not sent is a `?`.
    fn paths(t: &Table, n: u32) -> BTreeMap<String, Entry> {
        let mut out = BTreeMap::new();
        let mut todo = vec![(n, String::new())];
        while let Some((n, at)) = todo.pop() {
            let Some(f) = t.take(n) else {
                continue;
            };
            for e in f {
                let e = e.unwrap();
                let name = match &e.name {
                    Name::Text(t) => t.clone(),
                    Name::Wide(w) => format!("{w:x?}"),
                };
                let p = format!("{at}/{name}");
                if let Some(f) = e.folder {
                    todo.push((f, p.clone()));
                }
                assert!(out.insert(p, e).is_none());
            }
        }
        out
    }

    fn names(m: &BTreeMap<String, Entry>) -> Vec<&str> {
        m.keys().map(String::as_str).collect()
    }

    const ROOT5: u64 = reference(5, 5);

    /// Files before and after their folders, a file in two folders, an alias, and a table in
    /// one piece or in many.
    #[test]
    fn a_volume_is_read_as_its_folders() {
        let files = [
            File::new(60, 1).name(70, 2, "early.txt").data(5000),
            File::folder(70, 2).name(5, 5, "docs"),
            File::new(80, 3)
                .name(70, 2, "twice")
                .name(90, 1, "again")
                .data(3),
            File::folder(90, 1).name(70, 2, "sub"),
            File::new(100, 1)
                .name(5, 5, "a long name.txt")
                .alias(5, 5, "ALONGN~1.TXT")
                .data(0),
            File::new(300, 1).name(90, 1, "שלום.pdf").data(1),
            // Its folder is gone, and another has the record.
            File::new(301, 1).name(90, 7, "orphan").data(1),
            File::new(302, 1).name(400, 1, "orphan").data(1),
            // In the system's own folder.
            File::folder(303, 1).name(11, 11, "$Deleted"),
        ];
        for lies in [Lies::Whole, Lies::Broken] {
            let v = read(&image(&files, 600, lies));
            let got = paths(&table(&v, &[ROOT5], &mut |_| Some(true)), 0);
            assert_eq!(
                names(&got),
                [
                    "/a long name.txt",
                    "/docs",
                    "/docs/early.txt",
                    "/docs/sub",
                    "/docs/sub/again",
                    "/docs/sub/שלום.pdf",
                    "/docs/twice",
                ],
                "{lies:?}"
            );
            let e = &got["/docs/early.txt"];
            assert_eq!(
                (e.size, e.attributes, e.link, e.ask),
                (5000, 0x20, false, false)
            );
            let t = 600_000_000;
            assert_eq!((e.created, e.modified, e.accessed), (t + 1, t + 2, t + 3));
            assert_eq!(got["/docs"].attributes, 0x30);
            assert_eq!((got["/docs"].size, got["/docs/sub/again"].size), (0, 3));
        }
    }

    #[test]
    fn only_what_is_below_the_roots_is_sent_each_as_asked() {
        let files = [
            File::folder(70, 2).name(5, 5, "a"),
            File::folder(71, 1).name(5, 5, "b"),
            File::new(72, 1).name(70, 2, "in a").data(1),
            File::new(73, 1).name(71, 1, "in b").data(1),
            File::new(74, 1).name(5, 5, "in neither").data(1),
        ];
        let v = read(&image(&files, 200, Lies::Whole));
        let roots = [reference(71, 1), reference(70, 1), reference(70, 2)];
        let t = table(&v, &roots, &mut |_| Some(true));
        assert_eq!(names(&paths(&t, 0)), ["/in b"]);
        assert!(t.take(1).is_none(), "another folder has the record by now");
        assert_eq!(names(&paths(&t, 2)), ["/in a"]);
        assert!(t.take(3).is_none());
    }

    /// A folder the person may not list is not sent, nor is anything below it, and each set of
    /// rules is asked about once.
    #[test]
    fn what_may_not_be_listed_is_not_sent() {
        let files = [
            File::folder(70, 1).name(5, 5, "mine").standard(0, 0x101),
            File::folder(71, 1).name(5, 5, "theirs").standard(0, 0x102),
            File::folder(72, 1).name(71, 1, "open").standard(0, 0x101),
            File::folder(73, 1).name(5, 5, "old").standard(0, 0),
            File::new(74, 1).name(70, 1, "x").data(1),
            File::new(75, 1).name(71, 1, "secret").data(1),
            File::new(76, 1).name(72, 1, "secret too").data(1),
            File::new(77, 1).name(73, 1, "y").data(1),
        ];
        let v = read(&image(&files, 200, Lies::Whole));
        let mut asked = Vec::new();
        let mut sent = Vec::new();
        v.send(
            &[ROOT5],
            &mut |f| {
                asked.push(f);
                Some(f != reference(71, 1))
            },
            &mut |c| {
                sent.extend_from_slice(&c);
                Ok(())
            },
        )
        .unwrap();
        assert!(!sent.windows(6).any(|w| w == b"secret"));
        asked.sort_unstable();
        let old = reference(73, 1);
        assert_eq!(asked, [reference(70, 1), reference(71, 1), old, ROOT5]);
        let mut t = Table::default();
        t.add(sent).unwrap();
        assert_eq!(
            names(&paths(&t, 0)),
            ["/mine", "/mine/x", "/old", "/old/y", "/theirs"]
        );
    }

    /// What files take, with all their streams, and only a sum for what may not be listed.
    #[test]
    fn what_is_taken_is_told_and_of_a_closed_folder_how_much_is_in_it() {
        const KB: u64 = 1024;
        let base = reference(80, 1);
        let mut parts = File::new(80, 1)
            .list(&[(DATA, 0, reference(81, 1)), (DATA, 0, reference(82, 1))])
            .name(5, 5, "in parts");
        parts.links = Some(1);
        let files = [
            File::folder(70, 1).name(5, 5, "mine").standard(0, 0x101),
            File::folder(71, 1).name(5, 5, "theirs").standard(0, 0x102),
            File::folder(72, 1).name(71, 1, "open").standard(0, 0x101),
            File::folder(73, 1).name(72, 1, "deep").standard(0, 0x102),
            File::folder(74, 1).name(5, 5, "empty").standard(0, 0x102),
            File::new(75, 1).name(70, 1, "tiny").data(9),
            File::new(76, 1)
                .name(70, 1, "holes")
                .sparse(1 << 40, 8 * KB),
            File::new(77, 1)
                .name(70, 1, "streams")
                .data(5000)
                .stream(3000),
            File::new(78, 1).name(71, 1, "secret").data(5000),
            // What a driver keeps in a folder of its own is on the disk as well.
            File::folder(87, 1)
                .name(71, 1, "layers")
                .reparse(0x8000_0018),
            File::new(88, 1).name(87, 1, "layer").data(16 * KB),
            File::folder(89, 1)
                .name(5, 5, "virtual")
                .reparse(0x9000_001c),
            File::new(90, 1).name(89, 1, "fetched").data(4 * KB),
            File::new(79, 1).name(73, 1, "secret").data(1),
            parts,
            File::more(81, base).data(4096),
            File::more(82, base).stream(4096),
            // One name in each, one in a folder that may be listed, and an alias.
            File::new(83, 6)
                .name(71, 1, "twice")
                .name(73, 1, "twice")
                .data(40 * KB),
            File::new(84, 6)
                .name(71, 1, "shared")
                .name(70, 1, "shared")
                .data(100 * KB),
            File::new(85, 1)
                .name(70, 1, "a long name")
                .alias(70, 1, "ALONGN~1")
                .data(1),
            File::new(86, 1)
                .name(70, 1, "online")
                .reparse(0x9000_301a)
                .sparse(1 << 30, 0),
        ];
        let opt = ScanOptions {
            want: Want::Space,
            ..OPT
        };
        let v = scan(&image(&files, 200, Lies::Whole), &opt, &Progress::default()).unwrap();
        // One set of rules, asked about with whichever folder comes first.
        let theirs = [71, 73, 74].map(|n| reference(n, 1));
        let mut t = Table::default();
        v.send(&[ROOT5], &mut |f| Some(!theirs.contains(&f)), &mut |c| {
            let text = String::from_utf8_lossy(&c).into_owned();
            assert!(!text.contains("secret") && !text.contains("open"));
            t.add(c)
        })
        .unwrap();
        let got = paths(&t, 0);
        assert!(got.values().all(|e| !e.ask && e.modified == 0));
        let of = |n: &str| (got[n].size, got[n].file, got[n].closed);
        let shared = Some(reference(84, 6));
        for (n, size, file) in [
            ("/mine/tiny", 0, None),
            ("/mine/holes", 8 * KB, None),
            ("/mine/streams", 12 * KB, None),
            ("/in parts", 8 * KB, None),
            ("/mine/shared", 100 * KB, shared),
            ("/mine/a long name", 0, None),
            ("/mine/online", 0, None),
            ("/mine", 0, None),
            ("/virtual/fetched", 4 * KB, None),
        ] {
            assert_eq!(of(n), (size, file, None), "{n}");
        }
        let within = |bytes, files| Some(Within { bytes, files });
        assert_eq!(of("/theirs"), (0, None, within(64 * KB, 4)));
        assert_eq!(of("/empty"), (0, None, within(0, 0)));
        assert_eq!(got.len(), 12, "{:?}", names(&got));
    }

    #[test]
    fn links_are_entries_and_what_a_driver_changes_is_asked_about() {
        const CLOUD: u32 = 0x9000_301a;
        let folders = (90..99).map(|n| File::folder(n, 1).name(5, 5, &n.to_string()));
        let mut files: Vec<File> = folders.collect();
        files.extend([
            File::folder(70, 1)
                .name(5, 5, "junction")
                .reparse(0xa000_0003),
            File::new(71, 1)
                .name(5, 5, "link")
                .reparse(0xa000_000c)
                .data(0),
            File::new(72, 1)
                .name(5, 5, "compressed")
                .reparse(0x8000_0017)
                .data(99),
            File::folder(73, 1).name(5, 5, "cloud").reparse(CLOUD),
            File::new(74, 1).name(73, 1, "few").reparse(CLOUD).data(9),
            File::folder(75, 1).name(5, 5, "many").reparse(CLOUD),
            File::new(76, 1)
                .name(5, 5, "recall")
                .standard(0x40_0020, 1)
                .data(9),
            File::new(77, 1)
                .name(5, 5, "has ea")
                .standard(0x4_0020, 1)
                .data(9),
            File::folder(78, 1)
                .name(5, 5, "virtual")
                .reparse(0x9000_001c),
            File::new(79, 1).name(78, 1, "partly").data(9),
        ]);
        for i in 0..100 {
            let f = File::new(100 + i, 1).name(75, 1, &i.to_string());
            files.push(f.reparse(CLOUD).data(9));
        }
        let v = read(&image(&files, 300, Lies::Whole));
        let got = paths(&table(&v, &[ROOT5], &mut |_| Some(true)), 0);
        let of = |n: &str| (got[n].link, got[n].ask, got[n].attributes, got[n].size);
        assert_eq!(of("/junction"), (true, false, 0x430, 0));
        assert_eq!(of("/link"), (true, false, 0x420, 0));
        assert_eq!(of("/compressed"), (false, false, 0x20, 99));
        assert_eq!(of("/cloud"), (false, true, 0x30, 0));
        assert_eq!(of("/cloud/few"), (false, true, 0x20, 9));
        assert_eq!(of("/recall"), (false, true, 0x20, 9));
        assert_eq!(of("/has ea"), (false, false, 0x20, 9));
        assert_eq!(of("/virtual"), (false, true, 0x30, 0));
        assert!(!got.contains_key("/virtual/partly"), "listed instead");
        assert_eq!(of("/many"), (false, true, 0x30, 0));
        assert!(!got.contains_key("/many/1"), "listed instead");
    }

    /// A folder with entries to ask about is sent when asking takes fewer looks at the disk than
    /// listing it would, and all below it with it.
    #[test]
    fn a_folder_goes_unsent_where_listing_is_cheaper_than_asking() {
        const CLOUD: u32 = 0x9000_301a;
        // Whether a folder is sent with so many entries to ask about, other files, and folders.
        let sent = |ask: u32, plain: u32, folders: u32| {
            let mut files = vec![File::folder(70, 1).name(5, 5, "it")];
            let mut next = 100;
            let mut add = |f: &dyn Fn(u32) -> File, n: u32| {
                for _ in 0..n {
                    files.push(f(next));
                    next += 1;
                }
            };
            let named = |f: File, n: u32| f.name(70, 1, &n.to_string());
            add(&|n| named(File::new(n, 1), n).reparse(CLOUD).data(1), ask);
            add(&|n| named(File::new(n, 1), n).data(1), plain);
            add(&|n| named(File::folder(n, 1), n), folders);
            let v = read(&image(&files, 700, Lies::Whole));
            let got = paths(&table(&v, &[ROOT5], &mut |_| Some(true)), 0);
            assert!(got.contains_key("/it"));
            got.len() > 1
        };
        assert!(sent(1, 0, 0), "one look either way");
        assert!(!sent(2, 0, 0));
        assert!(sent(5, 0, 4), "the folders in it are listed too if it is");
        assert!(!sent(6, 0, 4));
        assert!(sent(4, 200, 0), "large");
        assert!(!sent(6, 200, 0));
    }

    /// A cloud service's folder inside one of the person's is listed whole, however deep it
    /// goes, and costs the one around it no more than its own entry.
    #[test]
    fn a_folder_to_be_listed_leaves_the_one_around_it() {
        const CLOUD: u32 = 0x9000_301a;
        let mut files = vec![
            File::folder(70, 1).name(5, 5, "cloud").reparse(CLOUD),
            File::folder(71, 1).name(5, 5, "docs"),
            File::new(72, 1).name(71, 1, "text").data(1),
            File::new(73, 1).name(70, 1, "f").reparse(CLOUD).data(1),
        ];
        let mut up = 70;
        for i in 0..20 {
            let (dir, name) = (100 + 10 * i, i.to_string());
            files.push(File::folder(dir, 1).name(up, 1, &name).reparse(CLOUD));
            for n in 1..5 {
                let f = File::new(dir + n, 1).name(dir, 1, &format!("f{n}"));
                files.push(f.reparse(CLOUD).data(1));
            }
            up = dir;
        }
        let v = read(&image(&files, 400, Lies::Whole));
        let got = paths(&table(&v, &[ROOT5], &mut |_| Some(true)), 0);
        assert_eq!(names(&got), ["/cloud", "/docs", "/docs/text"]);
    }

    /// Emptying a map takes as long as all it has room for.
    #[test]
    fn a_huge_folder_does_not_slow_down_those_after_it() {
        let mut names: HashMap<u32, ()> = (0..100_000).map(|n| (n, ())).collect();
        empty(&mut names, 90_000);
        assert!(names.is_empty() && names.capacity() >= 100_000, "kept");
        empty(&mut names, 10);
        assert!(names.is_empty() && names.capacity() < 1024);
    }

    #[test]
    fn two_files_of_one_name_are_one_to_ask_about() {
        let files = [
            File::new(70, 1).name(5, 5, "saved").data(1),
            File::new(71, 1).name(5, 5, "saved").data(2),
            File::folder(72, 1).name(5, 5, "made again"),
            File::folder(73, 1).name(5, 5, "made again"),
            File::new(74, 1).name(72, 1, "x").data(1),
        ];
        let v = read(&image(&files, 200, Lies::Whole));
        let got = paths(&table(&v, &[ROOT5], &mut |_| Some(true)), 0);
        assert_eq!(names(&got), ["/made again", "/saved"]);
        assert!(got.values().all(|e| e.ask && e.folder.is_none()));
    }

    #[test]
    fn a_name_that_is_no_text_is_kept_as_it_is() {
        let files = [File::new(70, 1)
            .wide_name(5, 5, &[0x61, 0xd800, 0x62])
            .data(1)];
        let v = read(&image(&files, 100, Lies::Whole));
        let t = table(&v, &[ROOT5], &mut |_| Some(true));
        let e = t.take(0).unwrap().next().unwrap().unwrap();
        assert_eq!(e.name, Name::Wide(vec![0x61, 0xd800, 0x62]));
    }

    /// A file whose attributes take several records has all its names, wherever the records are.
    #[test]
    fn a_file_of_several_records_is_put_together() {
        let base = reference(200, 4);
        let list = [
            (FILE_NAME, 0, base),
            (FILE_NAME, 0, reference(60, 1)),
            (DATA, 0, reference(250, 1)),
        ];
        let mut first = File::new(200, 4).list(&list).name(5, 5, "one");
        first.links = Some(3);
        let files = [
            first,
            File::more(60, base).name(5, 5, "two").name(5, 5, "three"),
            File::more(250, base).data(1 << 33),
            // Continues a file that is gone.
            File::more(251, reference(200, 3)).name(5, 5, "stale"),
        ];
        let v = read(&image(&files, 300, Lies::Whole));
        let got = paths(&table(&v, &[ROOT5], &mut |_| Some(true)), 0);
        assert_eq!(names(&got), ["/one", "/three", "/two"]);
        assert!(got.values().all(|e| e.size == 1 << 33 && !e.ask));
    }

    /// Gives a record torn the first times it is read.
    struct Torn {
        image: Image,
        at: usize,
        times: Mutex<u32>,
    }

    impl ReadAt for Torn {
        fn read_at(&self, at: u64, buf: &mut [u8]) -> io::Result<()> {
            self.image.read_at(at, buf)?;
            if let Some(b) = self
                .at
                .checked_sub(at as usize)
                .and_then(|i| buf.get_mut(i))
            {
                let mut left = self.times.lock().unwrap();
                if *left > 0 {
                    *left -= 1;
                    *b ^= 1;
                }
            }
            Ok(())
        }
    }

    #[test]
    fn a_record_being_written_is_read_again_and_a_damaged_one_fails_the_scan() {
        let files = [File::new(70, 1).name(5, 5, "busy").data(1)];
        let torn = |times| {
            let image = image(&files, 100, Lies::Whole);
            let name: Vec<u8> = "busy".encode_utf16().flat_map(u16::to_le_bytes).collect();
            let named = image.0.windows(8).position(|w| w == name).unwrap();
            Torn {
                at: named / 1024 * 1024 + 511,
                image,
                times: Mutex::new(times),
            }
        };
        let v = read(&torn(3));
        let got = paths(&table(&v, &[ROOT5], &mut |_| Some(true)), 0);
        assert_eq!(names(&got), ["/busy"]);
        let e = scan(&torn(u32::MAX), &OPT, &Progress::default()).unwrap_err();
        assert!(matches!(e, Error::Damaged(_)), "{e}");
    }

    #[test]
    fn a_scan_stops_at_its_limit_and_at_what_is_no_ntfs() {
        let files: Vec<File> = (0..500)
            .map(|i| File::new(100 + i, 1).name(5, 5, &format!("{i}")).data(1))
            .collect();
        let image = image(&files, 700, Lies::Whole);
        let opt = ScanOptions { limit: 1000, ..OPT };
        let e = scan(&image, &opt, &Progress::default()).unwrap_err();
        assert!(matches!(e, Error::TooLarge), "{e}");
        assert!(matches!(
            scan(&Image(vec![0; 1 << 20]), &OPT, &Progress::default()),
            Err(Error::NotNtfs)
        ));
    }

    /// The names and times count towards the limit beside the rows.
    #[test]
    fn names_and_times_count_towards_the_limit() {
        let read = |digits: usize, want: Want| {
            let name = |i: u32| format!("{i:0digits$}");
            let file = |i| File::new(100 + i, 1).name(5, 5, &name(i)).data(1);
            let files: Vec<File> = (0..500).map(file).collect();
            // Room for one segment, which is made whole, and a little more.
            let limit = SEGMENT * size_of::<Row>() + 6000;
            let opt = ScanOptions { limit, want, ..OPT };
            scan(&image(&files, 700, Lies::Whole), &opt, &Progress::default())
        };
        assert!(read(3, Want::Listing).is_ok());
        assert!(matches!(read(200, Want::Listing), Err(Error::TooLarge)));
        assert!(matches!(read(3, Want::Times), Err(Error::TooLarge)));
    }

    /// Whatever the volume holds, reading it ends without a panic.
    #[test]
    fn damaged_volumes_never_panic() {
        let base = reference(200, 1);
        let files = [
            File::folder(70, 1).name(5, 5, "a"),
            File::folder(71, 1).name(70, 1, "b"),
            File::new(72, 1).name(71, 1, "c").data(5000),
            File::new(200, 1)
                .list(&[(DATA, 0, reference(201, 1))])
                .name(70, 1, "d"),
            File::more(201, base).data(5000),
        ];
        let good = image(&files, 300, Lies::Broken).0;
        let mut rng = testkit::Rng(11);
        let opt = ScanOptions { readers: 1, ..OPT };
        for _ in 0..testkit::scaled(3000) {
            let mut b = good.clone();
            for _ in 0..1 + rng.below(20) {
                // In the parts of the volume that are not zero, nearly always.
                let mut at = rng.below(b.len() as u64) as usize;
                for _ in 0..50 {
                    if b[at] != 0 && at % 512 < 510 {
                        break;
                    }
                    at = rng.below(b.len() as u64) as usize;
                }
                b[at] = rng.below(256) as u8;
            }
            if let Ok(v) = scan(&Image(b), &opt, &Progress::default()) {
                paths(
                    &table(&v, &[ROOT5, reference(70, 1)], &mut |_| Some(true)),
                    0,
                );
            }
        }
    }
}
