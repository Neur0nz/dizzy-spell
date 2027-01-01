//! What goes between the process that reads the volume and the one that asked for it.
//!
//! Both are the same program, so there is one version of all of this at a time; a number at the
//! start says so all the same, since an update can come between the two starting. Every message
//! is its length, its kind and its bytes, all numbers little-endian. What comes in is checked as
//! if it could be anything: neither side takes the other's word for a length.

use crate::record::{u16_at, u32_at, u64_at};
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

/// Of the messages and of what is in them.
pub const VERSION: u32 = 2;

/// No folder, where a folder's number is expected.
pub(crate) const NO_FOLDER: u32 = u32::MAX;

/// The longest message there is: a chunk ends with the folder that fills it, and the largest
/// folder NTFS holds takes less than this.
const MOST: u32 = 1 << 30;

/// What is wanted of the entries, beside their names and attributes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Want {
    /// How long each file is, and when each was modified.
    Listing = 0,
    /// The same, and when each was created and last read.
    Times = 1,
    /// What each file takes on the disk, with all its streams, and what the folders hold that
    /// the caller may not list (`Entry::closed`). No times.
    Space = 2,
}

impl Want {
    fn of(b: u8) -> Option<Want> {
        [Want::Listing, Want::Times, Want::Space]
            .into_iter()
            .find(|&w| w as u8 == b)
    }
}

/// What lies in a folder and all those in it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Within {
    /// What its files take on the disk.
    pub bytes: u64,
    pub files: u64,
}

impl Within {
    /// One file more, which takes `bytes`.
    pub(crate) fn add(&mut self, bytes: u64) {
        self.bytes = self.bytes.saturating_add(bytes);
        self.files += 1;
    }
}

/// One entry on its way into a chunk.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Row<'a> {
    pub name: &'a [u8],
    pub wide: bool,
    pub link: bool,
    pub ask: bool,
    pub attributes: u16,
    pub size: u64,
    pub modified: u64,
    pub times: [u64; 2],
    /// The number its own listing is sent under, for a folder that has one.
    pub folder: u32,
    /// As in `Entry`; 0 for none.
    pub file: u64,
    pub closed: Option<Within>,
}

const WIDE: u8 = 1;
const LINK: u8 = 2;
const ASK: u8 = 4;
const FOLDER: u8 = 8;
const SIZE: u8 = 16;
const FILE: u8 = 32;
const CLOSED: u8 = 64;

/// Folders' listings, one after the other: each its number, how many entries, the bytes they
/// take, and the entries.
pub(crate) struct Chunk {
    bytes: Vec<u8>,
    want: Want,
}

/// The bytes before a folder's entries.
const HEAD: usize = 12;

impl Chunk {
    pub fn new(want: Want) -> Chunk {
        Chunk {
            bytes: vec![want as u8],
            want,
        }
    }

    pub fn len(&self) -> usize {
        self.bytes.len() - 1
    }

    pub fn take(&mut self) -> Vec<u8> {
        std::mem::replace(self, Chunk::new(self.want)).bytes
    }

    pub fn folder(&mut self, number: u32, rows: &[Row<'_>]) {
        let b = &mut self.bytes;
        b.extend_from_slice(&number.to_le_bytes());
        b.extend_from_slice(&(rows.len() as u32).to_le_bytes());
        let at = b.len();
        b.extend_from_slice(&[0; 4]);
        for r in rows {
            let bit = |on: bool, bit: u8| if on { bit } else { 0 };
            b.push(
                bit(r.wide, WIDE)
                    | bit(r.link, LINK)
                    | bit(r.ask, ASK)
                    | bit(r.folder != NO_FOLDER, FOLDER)
                    | bit(r.size != 0, SIZE)
                    | bit(r.file != 0, FILE)
                    | bit(r.closed.is_some(), CLOSED),
            );
            b.extend_from_slice(&r.attributes.to_le_bytes());
            b.extend_from_slice(&(r.name.len() as u16).to_le_bytes());
            b.extend_from_slice(r.name);
            if self.want != Want::Space {
                b.extend_from_slice(&r.modified.to_le_bytes());
            }
            if self.want == Want::Times {
                b.extend_from_slice(&r.times[0].to_le_bytes());
                b.extend_from_slice(&r.times[1].to_le_bytes());
            }
            if r.size != 0 {
                b.extend_from_slice(&r.size.to_le_bytes());
            }
            if r.file != 0 {
                b.extend_from_slice(&r.file.to_le_bytes());
            }
            if let Some(c) = r.closed {
                b.extend_from_slice(&c.bytes.to_le_bytes());
                b.extend_from_slice(&c.files.to_le_bytes());
            }
            if r.folder != NO_FOLDER {
                b.extend_from_slice(&r.folder.to_le_bytes());
            }
        }
        let len = (b.len() - at - 4) as u32;
        b[at..at + 4].copy_from_slice(&len.to_le_bytes());
    }
}

/// An entry's name: text nearly always.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Name {
    Text(String),
    /// UTF-16 that is no text.
    Wide(Vec<u16>),
}

/// One entry of a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: Name,
    /// The Windows attributes, up to 0x8000.
    pub attributes: u32,
    /// A symbolic link, a junction or a mounted volume.
    pub link: bool,
    /// A listing may say something else of it than this: ask the entry itself.
    pub ask: bool,
    /// A file's: how long it is, or what it takes on the disk (`Want::Space`).
    pub size: u64,
    /// Times in 100 ns since 1601; 0 for those that were not asked for.
    pub modified: u64,
    pub created: u64,
    pub accessed: u64,
    /// The number to take its own listing by (`Table::take`), for a folder that has one.
    pub folder: Option<u32>,
    /// With `Want::Space`: which file it is, for one that has other names too.
    pub file: Option<u64>,
    /// With `Want::Space`: what lies in it, for a folder that the caller may not list. A file
    /// that also has a name in a folder they may list is only there.
    pub closed: Option<Within>,
}

/// A chunk for `Table::add` of `folders`, each with its number: for listings that come from
/// elsewhere than a volume's table. Numbers are given one after the other, as entries name them.
pub fn chunk_of(want: Want, folders: &[(u32, Vec<Entry>)]) -> Vec<u8> {
    let mut c = Chunk::new(want);
    for (n, entries) in folders {
        let names: Vec<(Vec<u8>, bool)> = entries
            .iter()
            .map(|e| match &e.name {
                Name::Text(s) => (s.as_bytes().to_vec(), false),
                Name::Wide(w) => (w.iter().flat_map(|u| u.to_le_bytes()).collect(), true),
            })
            .collect();
        let rows: Vec<Row<'_>> = entries
            .iter()
            .zip(&names)
            .map(|(e, (name, wide))| Row {
                name,
                wide: *wide,
                link: e.link,
                ask: e.ask,
                attributes: e.attributes as u16,
                size: e.size,
                modified: e.modified,
                times: [e.created, e.accessed],
                folder: e.folder.unwrap_or(NO_FOLDER),
                file: e.file.unwrap_or(0),
                closed: e.closed,
            })
            .collect();
        c.folder(*n, &rows);
    }
    c.take()
}

/// The listings of a volume's folders, by number, each to be taken once. Their memory is given
/// back as they are.
#[derive(Debug, Default)]
pub struct Table {
    chunks: Vec<Held>,
    /// Where each folder is: the chunk above, the byte in it below. `GONE` for one that was
    /// not sent, or is taken.
    folders: Vec<AtomicU64>,
    /// Added, in all.
    bytes: usize,
}

#[derive(Debug)]
struct Held {
    bytes: Mutex<Option<Arc<[u8]>>>,
    /// Folders not taken yet.
    left: AtomicUsize,
}

const GONE: u64 = u64::MAX;

/// The fewest bytes an entry that has a folder's number takes, and more roots than anyone asks
/// for at once.
const LEAST: usize = 9;
const ROOTS: usize = 1 << 16;

fn malformed(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("a malformed file table message: {what}"),
    )
}

impl Table {
    /// Add a chunk as it came.
    pub fn add(&mut self, bytes: Vec<u8>) -> io::Result<()> {
        if bytes.first().is_none_or(|&b| Want::of(b).is_none()) {
            return Err(malformed("a chunk of no known kind"));
        }
        let chunk = self.chunks.len() as u64;
        let mut at = 1;
        let mut left = 0;
        while at < bytes.len() {
            let (Some(n), Some(len)) = (u32_at(&bytes, at), u32_at(&bytes, at + 8)) else {
                return Err(malformed("a folder cut short"));
            };
            let end = at + HEAD + len as usize;
            if end > bytes.len() || at > u32::MAX as usize {
                return Err(malformed("a folder cut short"));
            }
            let n = n as usize;
            // Numbers are given out one after the other, to the roots and to entries sent, each
            // of `LEAST` bytes or more: none is past what came.
            if n > ROOTS + (self.bytes + bytes.len()) / LEAST {
                return Err(malformed("a folder's number"));
            }
            if self.folders.len() <= n {
                self.folders.resize_with(n + 1, || AtomicU64::new(GONE));
            }
            let slot = self.folders[n].get_mut();
            if *slot != GONE {
                return Err(malformed("a folder sent twice"));
            }
            *slot = chunk << 32 | at as u64;
            left += 1;
            at = end;
        }
        self.bytes += bytes.len();
        self.chunks.push(Held {
            bytes: Mutex::new(Some(bytes.into())),
            left: AtomicUsize::new(left),
        });
        Ok(())
    }

    /// Whether the listing of folder `n` is there to be taken.
    pub fn has(&self, n: u32) -> bool {
        let f = self.folders.get(n as usize);
        f.is_some_and(|f| f.load(Relaxed) != GONE)
    }

    /// The listing of folder `n`: `None` if it was not sent, or was taken before.
    pub fn take(&self, n: u32) -> Option<Folder> {
        let at = self.folders.get(n as usize)?.swap(GONE, Relaxed);
        if at == GONE {
            return None;
        }
        let held = &self.chunks[(at >> 32) as usize];
        let bytes = {
            let mut g = held.bytes.lock().unwrap_or_else(|e| e.into_inner());
            let b = g.clone()?;
            if held.left.fetch_sub(1, Relaxed) == 1 {
                *g = None;
            }
            b
        };
        let at = at as u32 as usize;
        let (left, len) = (u32_at(&bytes, at + 4)?, u32_at(&bytes, at + 8)? as usize);
        Some(Folder {
            want: Want::of(bytes[0])?,
            at: at + HEAD,
            end: at + HEAD + len,
            left,
            bytes,
        })
    }
}

/// One folder's listing.
#[derive(Debug)]
pub struct Folder {
    bytes: Arc<[u8]>,
    want: Want,
    at: usize,
    end: usize,
    left: u32,
}

impl Folder {
    fn entry(&mut self) -> Option<Entry> {
        let b = &self.bytes[..self.end];
        let mut at = self.at;
        let bits = *b.get(at)?;
        let attributes = u16_at(b, at + 1)?;
        let len = usize::from(u16_at(b, at + 3)?);
        let name = b.get(at + 5..at + 5 + len)?;
        at += 5 + len;
        let mut long = |has: bool| {
            if !has {
                return Some(0);
            }
            at += 8;
            u64_at(b, at - 8)
        };
        let modified = long(self.want != Want::Space)?;
        let created = long(self.want == Want::Times)?;
        let accessed = long(self.want == Want::Times)?;
        let size = long(bits & SIZE != 0)?;
        let file = long(bits & FILE != 0)?;
        let closed = Within {
            bytes: long(bits & CLOSED != 0)?,
            files: long(bits & CLOSED != 0)?,
        };
        let folder = if bits & FOLDER != 0 {
            at += 4;
            Some(u32_at(b, at - 4)?)
        } else {
            None
        };
        let name = if bits & WIDE != 0 {
            let units = name.as_chunks::<2>().0.iter();
            Name::Wide(units.map(|&b| u16::from_le_bytes(b)).collect())
        } else {
            Name::Text(String::from_utf8(name.to_vec()).ok()?)
        };
        self.at = at;
        Some(Entry {
            name,
            attributes: u32::from(attributes),
            link: bits & LINK != 0,
            ask: bits & ASK != 0,
            size,
            modified,
            created,
            accessed,
            folder,
            file: (file != 0).then_some(file),
            closed: (bits & CLOSED != 0).then_some(closed),
        })
    }
}

impl Iterator for Folder {
    type Item = io::Result<Entry>;

    fn next(&mut self) -> Option<io::Result<Entry>> {
        self.left = self.left.checked_sub(1)?;
        let e = self.entry();
        if e.is_none() {
            self.left = 0;
        }
        Some(e.ok_or_else(|| malformed("an entry")))
    }
}

/// The folders to list on one volume.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ask {
    /// The volume's own number, as in `\\?\Volume{...}`.
    pub volume: [u8; 16],
    /// References to the folders' records.
    pub roots: Vec<u64>,
}

/// What is asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// The most bytes the reader may hold.
    pub limit: u64,
    pub want: Want,
    pub volumes: Vec<Ask>,
}

/// A volume whose change journal is to be larger.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lengthen {
    /// As in `Ask`.
    pub volume: [u8; 16],
    /// How large the journal may grow, in bytes.
    pub size: u64,
}

/// The one thing asked of a reader.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
    Read(Request),
    /// Answered with `Reply::Read`, its new size in bytes, or `Reply::Failed` for each in turn.
    Lengthen(Vec<Lengthen>),
}

/// What is answered: for each volume in turn any number of `Folders`, then `Read` or `Failed`.
/// `Progress` comes at any time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reply {
    /// Records read, of how many, on the volume being read.
    Progress(u64, u64),
    /// For `Table::add`.
    Folders(Vec<u8>),
    /// The volume is read: entries sent.
    Read(u64),
    /// The volume cannot be read, and what was sent of it is not to be used.
    Failed(String),
}

fn write_message(to: &mut dyn Write, kind: u8, bytes: &[u8]) -> io::Result<()> {
    let len = u32::try_from(bytes.len()).ok().filter(|&n| n <= MOST);
    let len = len.ok_or_else(|| malformed("too long"))?;
    let mut head = [0; 5];
    head[..4].copy_from_slice(&len.to_le_bytes());
    head[4] = kind;
    to.write_all(&head)?;
    to.write_all(bytes)?;
    to.flush()
}

fn read_message(from: &mut dyn Read, most: u32) -> io::Result<(u8, Vec<u8>)> {
    let mut head = [0; 5];
    from.read_exact(&mut head)?;
    let len = u32::from_le_bytes([head[0], head[1], head[2], head[3]]);
    if len > most {
        return Err(malformed("too long"));
    }
    // Not made at its full length before any of it is there.
    let mut bytes = Vec::with_capacity(len.min(2 << 20) as usize);
    from.take(u64::from(len)).read_to_end(&mut bytes)?;
    if bytes.len() != len as usize {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok((head[4], bytes))
}

const REQUEST: u8 = b'?';
const LENGTHEN: u8 = b'+';

pub fn write_lengthen(to: &mut dyn Write, all: &[Lengthen]) -> io::Result<()> {
    let mut b = VERSION.to_le_bytes().to_vec();
    for l in all {
        b.extend_from_slice(&l.volume);
        b.extend_from_slice(&l.size.to_le_bytes());
    }
    write_message(to, LENGTHEN, &b)
}

pub fn write_request(to: &mut dyn Write, r: &Request) -> io::Result<()> {
    let mut b = VERSION.to_le_bytes().to_vec();
    b.extend_from_slice(&r.limit.to_le_bytes());
    b.push(r.want as u8);
    b.extend_from_slice(&(r.volumes.len() as u32).to_le_bytes());
    for v in &r.volumes {
        b.extend_from_slice(&v.volume);
        b.extend_from_slice(&(v.roots.len() as u32).to_le_bytes());
        for r in &v.roots {
            b.extend_from_slice(&r.to_le_bytes());
        }
    }
    write_message(to, REQUEST, &b)
}

pub fn read_request(from: &mut dyn Read) -> io::Result<Asked> {
    let (kind, b) = read_message(from, 1 << 20)?;
    if u32_at(&b, 0) != Some(VERSION) {
        return Err(malformed("another version"));
    }
    if kind == LENGTHEN {
        let (all, rest) = b[4..].as_chunks::<24>();
        let of = |l: &[u8; 24]| {
            let volume = l[..16].try_into().ok()?;
            let size = u64_at(l, 16)?;
            Some(Lengthen { volume, size })
        };
        let all = all.iter().map(of).collect::<Option<_>>();
        let all = all.filter(|_| rest.is_empty());
        return Ok(Asked::Lengthen(all.ok_or_else(|| malformed("a request"))?));
    }
    if kind != REQUEST {
        return Err(malformed("of no known kind"));
    }
    let read = || -> Option<Request> {
        let mut r = Request {
            limit: u64_at(&b, 4)?,
            want: Want::of(*b.get(12)?)?,
            volumes: Vec::new(),
        };
        let mut at = 17;
        for _ in 0..u32_at(&b, 13)? {
            let volume = b.get(at..at + 16)?.try_into().ok()?;
            let n = u32_at(&b, at + 16)? as usize;
            at += 20;
            let roots = b.get(at..at.checked_add(n.checked_mul(8)?)?)?;
            at += roots.len();
            let roots = roots.as_chunks::<8>().0.iter();
            let roots = roots.map(|&r| u64::from_le_bytes(r)).collect();
            r.volumes.push(Ask { volume, roots });
        }
        (at == b.len()).then_some(r)
    };
    let r = read().ok_or_else(|| malformed("a request"))?;
    Ok(Asked::Read(r))
}

pub fn write_reply(to: &mut dyn Write, r: &Reply) -> io::Result<()> {
    match r {
        Reply::Progress(done, total) => write_message(
            to,
            b'p',
            &[done.to_le_bytes(), total.to_le_bytes()].concat(),
        ),
        Reply::Folders(b) => write_message(to, b'f', b),
        Reply::Read(n) => write_message(to, b'r', &n.to_le_bytes()),
        Reply::Failed(why) => write_message(to, b'x', why.as_bytes()),
    }
}

pub fn read_reply(from: &mut dyn Read) -> io::Result<Reply> {
    let (kind, b) = read_message(from, MOST)?;
    match (kind, u64_at(&b, 0), u64_at(&b, 8)) {
        (b'p', Some(done), Some(total)) => Ok(Reply::Progress(done, total)),
        (b'r', Some(n), _) => Ok(Reply::Read(n)),
        (b'f', ..) => Ok(Reply::Folders(b)),
        (b'x', ..) => Ok(Reply::Failed(String::from_utf8_lossy(&b).into_owned())),
        _ => Err(malformed("of no known kind")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(name: &str, folder: u32) -> Row<'_> {
        Row {
            name: name.as_bytes(),
            wide: false,
            link: false,
            ask: false,
            attributes: 0x20,
            size: 7,
            modified: 9,
            times: [1, 2],
            folder,
            file: 0,
            closed: None,
        }
    }

    #[test]
    fn a_table_gives_each_folder_once_and_lets_go_of_what_is_taken() {
        let mut c = Chunk::new(Want::Times);
        c.folder(0, &[row("a", NO_FOLDER), row("sub", 2)]);
        c.folder(2, &[]);
        let mut t = Table::default();
        t.add(c.take()).unwrap();
        let got: Vec<Entry> = t.take(0).unwrap().map(Result::unwrap).collect();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].name, Name::Text("a".into()));
        assert_eq!((got[0].size, got[0].modified), (7, 9));
        assert_eq!((got[0].created, got[0].accessed), (1, 2));
        assert_eq!((got[0].folder, got[1].folder), (None, Some(2)));
        assert!(t.take(0).is_none(), "taken");
        assert!(t.take(1).is_none(), "not sent");
        assert!(t.chunks[0].bytes.lock().unwrap().is_some());
        assert_eq!(t.take(2).unwrap().count(), 0);
        assert!(t.chunks[0].bytes.lock().unwrap().is_none());
        assert!(t.take(3).is_none(), "past the last");
    }

    #[test]
    fn messages_come_out_as_they_went_in() {
        let r = Request {
            limit: 1 << 40,
            want: Want::Space,
            volumes: vec![
                Ask {
                    volume: [7; 16],
                    roots: vec![5, 1 << 50],
                },
                Ask {
                    volume: [8; 16],
                    roots: vec![],
                },
            ],
        };
        let mut b = Vec::new();
        write_request(&mut b, &r).unwrap();
        assert_eq!(read_request(&mut &b[..]).unwrap(), Asked::Read(r));
        let all =
            [([7; 16], 1 << 40), ([8; 16], 0)].map(|(volume, size)| Lengthen { volume, size });
        let mut b = Vec::new();
        write_lengthen(&mut b, &all).unwrap();
        let got = read_request(&mut &b[..]).unwrap();
        assert_eq!(got, Asked::Lengthen(all.to_vec()));
        // A volume cut short, the message whole.
        let mut b = Vec::new();
        write_message(
            &mut b,
            LENGTHEN,
            &[&VERSION.to_le_bytes()[..], &[7; 30]].concat(),
        )
        .unwrap();
        assert!(read_request(&mut &b[..]).is_err());
        for r in [
            Reply::Progress(1, 2),
            Reply::Folders(vec![1, 2, 3]),
            Reply::Read(3),
            Reply::Failed("no".into()),
        ] {
            let mut b = Vec::new();
            write_reply(&mut b, &r).unwrap();
            assert_eq!(read_reply(&mut &b[..]).unwrap(), r);
            assert!(read_reply(&mut &b[..b.len() - 1]).is_err(), "cut short");
        }
    }

    /// Whatever arrives, it is refused or read, without a panic or a huge allocation.
    #[test]
    fn damaged_messages_never_panic() {
        assert!(read_request(&mut &[0, 0, 0, 0, LENGTHEN][..]).is_err());
        let mut rng = testkit::Rng(3);
        let mut c = Chunk::new(Want::Listing);
        c.folder(0, &[row("a name", NO_FOLDER), row("sub", 1)]);
        c.folder(1, &[row("b", NO_FOLDER)]);
        let good = c.take();
        for _ in 0..testkit::scaled(20_000) {
            let mut b = good.clone();
            for _ in 0..1 + rng.below(4) {
                let at = rng.below(b.len() as u64) as usize;
                b[at] = rng.below(256) as u8;
            }
            let mut t = Table::default();
            if t.add(b.clone()).is_ok() {
                for n in 0..3 {
                    t.take(n).into_iter().flatten().for_each(drop);
                }
            }
            let _ = read_reply(&mut &b[..]);
            let _ = read_request(&mut &b[..]);
        }
    }
}
