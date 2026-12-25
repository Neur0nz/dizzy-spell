//! One file of the index: the words of some thousands of files, and which of them hold each.
//!
//! The words, in order, are in blocks of about [`BLOCK`] bytes, each word between two line
//! ends, so that one pass of `memmem` finds a part of a word, the start of one or its end. A
//! block's words are followed by their lists: for each word, the files that hold it, as the
//! differences between their numbers. A search reads every block's words and the lists of the
//! blocks that hold a match, and keeps nothing: the system keeps the file's bytes in memory
//! while there is room.
//!
//! After the blocks come the files ([`Files`]), then where every block is, then `TAIL` bytes
//! that say where that is. All but those are sealed ([`Seal`]). A segment is written whole
//! under another name and never changed.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, Weak};
use std::time::Instant;

use memchr::memmem::Finder;

use super::words::{Set, Wanted, END};
use super::{Id, Kind};
use crate::seal::{invalid, write_at, Number, Seal};

const BLOCK: usize = 128 << 10;
const LEVEL: i32 = 3;
/// The last bytes of a segment of this format. Another when words are folded or cut in another
/// way, too.
const MAGIC: [u8; 8] = *b"DZWORDS1";
/// The number of the file, where the directory is, its length there and its size: then `MAGIC`.
const TAIL: usize = 8 + 8 + 4 + 4 + MAGIC.len();
/// The numbers of the sealed blocks that are not words or lists.
const FILES: u32 = u32::MAX;
const DIRECTORY: u32 = u32::MAX - 1;

/// The files of a segment, in the order of their ids: a file's number is its place here.
#[derive(Default)]
pub(super) struct Files {
    pub ids: Vec<Id>,
    pub kinds: Vec<Kind>,
}

impl Files {
    pub fn find(&self, id: Id) -> Option<usize> {
        self.ids.binary_search(&id).ok()
    }

    fn to_bytes(&self) -> Vec<u8> {
        let ids = self.ids.iter().flat_map(|id| id.0.to_le_bytes());
        ids.chain(self.kinds.iter().map(|&k| k as u8)).collect()
    }

    fn from_bytes(b: &[u8]) -> Option<Files> {
        let n = b.len() / 9;
        let (ids, kinds) = b.split_at(8 * n);
        Some(Files {
            ids: ids
                .as_chunks()
                .0
                .iter()
                .map(|b| Id(u64::from_le_bytes(*b)))
                .collect(),
            kinds: kinds
                .iter()
                .map(|&k| Kind::from_byte(k))
                .collect::<Option<_>>()?,
        })
    }
}

/// A sealed block: where it is in the file, its length there, and its size once open.
#[derive(Clone, Copy, Debug, Default)]
struct Place {
    at: u64,
    len: u32,
    size: u32,
}

impl Place {
    const BYTES: usize = 16;

    fn to_bytes(self) -> [u8; Place::BYTES] {
        let mut b = [0; Place::BYTES];
        b[..8].copy_from_slice(&self.at.to_le_bytes());
        b[8..12].copy_from_slice(&self.len.to_le_bytes());
        b[12..].copy_from_slice(&self.size.to_le_bytes());
        b
    }

    fn from_bytes(b: &[u8; Place::BYTES]) -> Place {
        let n = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().expect("four bytes"));
        Place {
            at: u64::from(n(0)) | u64::from(n(4)) << 32,
            len: n(8),
            size: n(12),
        }
    }
}

pub(super) struct Segment {
    path: PathBuf,
    file: File,
    number: u64,
    /// Each block's words, then its lists.
    blocks: Vec<[Place; 2]>,
    files: Place,
    /// How many files it has, and the bytes it takes on disk.
    pub count: usize,
    pub bytes: u64,
    /// Its files, while anyone looks at them.
    read: Mutex<Weak<Files>>,
}

impl Segment {
    pub fn open(path: &Path, seal: &Seal) -> io::Result<Segment> {
        let file = File::open(path)?;
        let bytes = file.metadata()?.len();
        let mut tail = [0; TAIL];
        let at = bytes.checked_sub(TAIL as u64);
        let at = at.ok_or_else(|| invalid("too short"))?;
        if crate::file::read_at(&file, &mut tail, at)? < TAIL || !tail.ends_with(&MAGIC) {
            return Err(invalid("not an index of this format"));
        }
        let (number, place) = tail[..TAIL - MAGIC.len()].split_at(8);
        let number = u64::from_le_bytes(number.try_into().expect("eight bytes"));
        let place = Place::from_bytes(place.try_into().expect("a place"));
        // What says so is not sealed: it is just before, and takes no more memory than a real
        // one.
        let ends = place.at.checked_add(place.len.into());
        if ends != Some(at) || place.size > 64 << 20 {
            return Err(invalid("no directory there"));
        }
        let mut directory = Vec::new();
        open_block(seal, &file, number, DIRECTORY, place, &mut directory)?;
        let mut places = directory.as_chunks().0.iter().map(Place::from_bytes);
        let files = places.next().ok_or_else(|| invalid("no files"))?;
        let places: Vec<Place> = places.collect();
        Ok(Segment {
            path: path.to_path_buf(),
            file,
            number,
            blocks: places.as_chunks().0.to_vec(),
            files,
            count: files.size as usize / 9,
            bytes,
            read: Mutex::default(),
        })
    }

    pub fn files(&self, seal: &Seal) -> io::Result<Arc<Files>> {
        let mut read = self.read.lock().unwrap();
        if let Some(files) = read.upgrade() {
            return Ok(files);
        }
        let mut b = Vec::new();
        open_block(seal, &self.file, self.number, FILES, self.files, &mut b)?;
        let files = Files::from_bytes(&b).ok_or_else(|| invalid("unknown kind of file"))?;
        let files = Arc::new(files);
        *read = Arc::downgrade(&files);
        Ok(files)
    }

    fn block(&self, seal: &Seal, i: usize, lists: bool, to: &mut Vec<u8>) -> io::Result<()> {
        let number = 2 * i as u32 + u32::from(lists);
        let place = self.blocks[i][usize::from(lists)];
        open_block(seal, &self.file, self.number, number, place, to)
    }

    /// Which of the files hold every part wanted: a bit for each. What it says means nothing
    /// once `stop` says that nobody wants to know.
    pub fn holding(
        &self,
        seal: &Seal,
        wanted: &Wanted,
        threads: usize,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> io::Result<Vec<u64>> {
        let room = || -> Vec<AtomicU64> {
            let words = 0..self.count.div_ceil(64);
            words.map(|_| AtomicU64::new(0)).collect()
        };
        let holding: Vec<_> = wanted
            .parts
            .iter()
            .map(|p| (Finder::new(p), room()))
            .collect();
        let next = AtomicUsize::new(0);
        let search = || -> io::Result<()> {
            let (mut words, mut lists) = (Vec::new(), Vec::new());
            loop {
                let i = next.fetch_add(1, Relaxed);
                if i >= self.blocks.len() || stop() {
                    return Ok(());
                }
                self.block(seal, i, false, &mut words)?;
                lists.clear();
                for (part, holds) in &holding {
                    let mut at = matches(&words, part).peekable();
                    if at.peek().is_some() && lists.is_empty() {
                        self.block(seal, i, true, &mut lists)?;
                    }
                    let mut rest = Lists::of(&lists);
                    let mut passed = 0;
                    for word in at {
                        let list = rest.nth(word - passed);
                        passed = word + 1;
                        for n in list.ok_or_else(|| invalid("no list"))? {
                            let bits = holds.get(n as usize / 64);
                            let bits = bits.ok_or_else(|| invalid("no such file"))?;
                            bits.fetch_or(1 << (n % 64), Relaxed);
                        }
                    }
                }
            }
        };
        let threads = threads.min(self.blocks.len().div_ceil(8));
        std::thread::scope(|s| {
            let more: Vec<_> = (1..threads).map(|_| s.spawn(search)).collect();
            let mut done = search();
            for t in more {
                done = done.and(t.join().expect("a search of blocks does not panic"));
            }
            done
        })?;
        let mut all = vec![u64::MAX; self.count.div_ceil(64)];
        for (_, holds) in holding {
            for (a, h) in all.iter_mut().zip(holds) {
                *a &= h.into_inner();
            }
        }
        Ok(all)
    }

    /// Remove its file. Searches that read it now still can.
    pub fn remove(&self) {
        super::remove(&self.path);
    }
}

fn open_block(
    seal: &Seal,
    file: &File,
    segment: u64,
    block: u32,
    place: Place,
    to: &mut Vec<u8>,
) -> io::Result<()> {
    let number = Number {
        file: segment,
        block,
    };
    seal.open(number, file, place.at, place.len, place.size, to)
}

/// The words of a block that hold `part`, by their place in it, each once.
fn matches<'a>(words: &'a [u8], part: &'a Finder<'a>) -> impl Iterator<Item = usize> + 'a {
    let starts = usize::from(part.needle().first() == Some(&END));
    // Up to where line ends are counted, and how many there are: a word's place is the number
    // of those before it, less the one that begins the block.
    let (mut at, mut ends) = (0, 0);
    std::iter::from_fn(move || {
        let from = at.max(1) - 1;
        let found = from + part.find(&words[from..])? + starts;
        ends += memchr::memchr_iter(END, &words[at..found]).count();
        // On to the next word.
        at = found + memchr::memchr(END, &words[found..])? + 1;
        ends += 1;
        Some(ends - 2)
    })
}

/// The lists of a block, in turn: each is its length in bytes, and then the differences.
struct Lists<'a> {
    rest: &'a [u8],
}

impl<'a> Lists<'a> {
    fn of(lists: &'a [u8]) -> Lists<'a> {
        Lists { rest: lists }
    }
}

impl<'a> Iterator for Lists<'a> {
    type Item = List<'a>;

    fn next(&mut self) -> Option<List<'a>> {
        let len = number(&mut self.rest)? as usize;
        let (list, rest) = self.rest.split_at_checked(len)?;
        self.rest = rest;
        Some(List {
            rest: list,
            last: 0,
        })
    }
}

/// The numbers of the files that hold a word, going up.
struct List<'a> {
    rest: &'a [u8],
    last: u32,
}

impl Iterator for List<'_> {
    type Item = u32;

    #[inline]
    fn next(&mut self) -> Option<u32> {
        self.last = self.last.wrapping_add(number(&mut self.rest)?);
        Some(self.last)
    }
}

#[inline]
fn number(from: &mut &[u8]) -> Option<u32> {
    let mut n = 0;
    for shift in (0..32).step_by(7) {
        let (&b, rest) = from.split_first()?;
        *from = rest;
        n |= u32::from(b & 0x7F) << shift;
        if b < 0x80 {
            return Some(n);
        }
    }
    None
}

fn put_number(to: &mut Vec<u8>, mut n: u32) {
    while n >= 0x80 {
        to.push(n as u8 | 0x80);
        n >>= 7;
    }
    to.push(n as u8);
}

/// Writes a segment, its words in order. One that is not finished leaves no file: the disk may be
/// full.
struct Writer<'a> {
    seal: &'a Seal,
    path: PathBuf,
    file: File,
    number: u64,
    at: u64,
    blocks: Vec<[Place; 2]>,
    words: Vec<u8>,
    lists: Vec<u8>,
    list: Vec<u8>,
}

impl<'a> Writer<'a> {
    fn new(dir: &Path, seal: &'a Seal) -> io::Result<Writer<'a>> {
        let mut number = [0; 8];
        getrandom::fill(&mut number).map_err(io::Error::other)?;
        let number = u64::from_le_bytes(number);
        let path = dir.join(format!("{number:016x}.{WRITING}"));
        Ok(Writer {
            seal,
            file: File::options()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)?,
            path,
            number,
            at: 0,
            blocks: Vec::new(),
            words: Vec::new(),
            lists: Vec::new(),
            list: Vec::new(),
        })
    }

    /// The next word, and the numbers of the files that hold it, going up.
    fn word(&mut self, word: &[u8], files: impl IntoIterator<Item = u32>) -> io::Result<()> {
        self.list.clear();
        let mut last = 0;
        for n in files {
            put_number(&mut self.list, n - last);
            last = n;
        }
        if self.words.is_empty() {
            self.words.push(END);
        }
        self.words.extend_from_slice(word);
        self.words.push(END);
        put_number(&mut self.lists, self.list.len() as u32);
        self.lists.extend_from_slice(&self.list);
        if self.words.len() >= BLOCK || self.lists.len() >= 4 * BLOCK {
            self.end_block()?;
        }
        Ok(())
    }

    fn end_block(&mut self) -> io::Result<()> {
        if self.words.is_empty() {
            return Ok(());
        }
        let n = 2 * self.blocks.len() as u32;
        let words = std::mem::take(&mut self.words);
        let lists = std::mem::take(&mut self.lists);
        let places = [self.put(n, &words)?, self.put(n + 1, &lists)?];
        self.blocks.push(places);
        (self.words, self.lists) = (words, lists);
        self.words.clear();
        self.lists.clear();
        Ok(())
    }

    fn put(&mut self, block: u32, plain: &[u8]) -> io::Result<Place> {
        let number = Number {
            file: self.number,
            block,
        };
        let at = self.at;
        let len = self.seal.seal(number, plain, LEVEL, |packed| {
            write_at(&self.file, packed, at)?;
            Ok(packed.len() as u32)
        })?;
        self.at += u64::from(len);
        Ok(Place {
            at,
            len,
            size: plain.len() as u32,
        })
    }

    fn finish(mut self, files: &Files) -> io::Result<Segment> {
        self.end_block()?;
        let files = self.put(FILES, &files.to_bytes())?;
        let places = std::iter::once(&files).chain(self.blocks.iter().flatten());
        let directory: Vec<u8> = places.flat_map(|p| p.to_bytes()).collect();
        let directory = self.put(DIRECTORY, &directory)?;
        let mut tail = self.number.to_le_bytes().to_vec();
        tail.extend(directory.to_bytes());
        tail.extend(MAGIC);
        write_at(&self.file, &tail, self.at)?;
        // Else a crash of the machine may leave the name and not the bytes.
        self.file.sync_data()?;
        let path = self.path.with_extension(WRITTEN);
        std::fs::rename(&self.path, &path)?;
        Segment::open(&path, self.seal)
    }
}

impl Drop for Writer<'_> {
    fn drop(&mut self) {
        // Finished, it has another name.
        super::remove(&self.path);
    }
}

/// The endings of a segment's name, while it is written and then.
pub(super) const WRITING: &str = "writing";
pub(super) const WRITTEN: &str = "words";

/// Files whose words are not written yet.
#[derive(Default)]
pub(super) struct Batch {
    /// When the first of them was added.
    pub since: Option<Instant>,
    words: Set,
    /// Each file, and where its words end in `held`: the numbers of the words it holds.
    files: Vec<(Id, Kind, u32)>,
    held: Vec<u32>,
}

impl Batch {
    pub fn add(&mut self, id: Id, kind: Kind, words: &Set) {
        for i in 0..words.len() {
            self.held.push(self.words.insert(words.get(i)));
        }
        self.files.push((id, kind, self.held.len() as u32));
        self.since.get_or_insert_with(Instant::now);
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// The memory it holds, about.
    pub fn bytes(&self) -> usize {
        self.words.bytes() + 4 * self.held.len() + 24 * self.files.len()
    }

    pub fn write(self, dir: &Path, seal: &Seal) -> io::Result<Segment> {
        let mut order: Vec<usize> = (0..self.files.len()).collect();
        order.sort_unstable_by_key(|&i| self.files[i].0);
        let mut files = Files::default();
        // For each word, where its files start in `lists`; they are added in their order.
        let mut ends = vec![0u32; self.words.len() + 1];
        self.held.iter().for_each(|&w| ends[w as usize + 1] += 1);
        for i in 1..ends.len() {
            ends[i] += ends[i - 1];
        }
        let starts = ends.clone();
        let mut lists = vec![0u32; self.held.len()];
        for i in order {
            let (id, kind, end) = self.files[i];
            // Given twice, it was read twice, and either will do.
            if files.ids.last() == Some(&id) {
                continue;
            }
            let start = i.checked_sub(1).map_or(0, |i| self.files[i].2);
            for &w in &self.held[start as usize..end as usize] {
                let to = &mut ends[w as usize];
                lists[*to as usize] = files.ids.len() as u32;
                *to += 1;
            }
            files.ids.push(id);
            files.kinds.push(kind);
        }
        let mut order: Vec<u32> = (0..self.words.len() as u32).collect();
        order.sort_unstable_by_key(|&w| self.words.get(w as usize));
        let mut to = Writer::new(dir, seal)?;
        for w in order {
            let w = w as usize;
            let list = &lists[starts[w] as usize..ends[w] as usize];
            if !list.is_empty() {
                to.word(self.words.get(w), list.iter().copied())?;
            }
        }
        to.finish(&files)
    }
}

/// Reads a segment's words in order, with their files.
struct Cursor<'a> {
    segment: &'a Segment,
    seal: &'a Seal,
    block: usize,
    words: Vec<u8>,
    lists: Vec<u8>,
    /// Where the current word and its list are, and where the next ones start.
    word: std::ops::Range<usize>,
    list: std::ops::Range<usize>,
}

impl<'a> Cursor<'a> {
    fn new(segment: &'a Segment, seal: &'a Seal) -> Cursor<'a> {
        Cursor {
            segment,
            seal,
            block: 0,
            words: Vec::new(),
            lists: Vec::new(),
            word: 0..0,
            list: 0..0,
        }
    }

    /// Go to the next word; false after the last.
    fn next(&mut self) -> io::Result<bool> {
        let mut start = self.word.end + 1;
        let mut lists = self.list.end;
        if start >= self.words.len() {
            if self.block == self.segment.blocks.len() {
                return Ok(false);
            }
            self.segment
                .block(self.seal, self.block, false, &mut self.words)?;
            self.segment
                .block(self.seal, self.block, true, &mut self.lists)?;
            self.block += 1;
            (start, lists) = (1, 0);
        }
        let end = self.words.get(start..).and_then(|w| memchr::memchr(END, w));
        let mut rest = self.lists.get(lists..).unwrap_or_default();
        let len = number(&mut rest).filter(|&n| n as usize <= rest.len());
        let (Some(end), Some(len)) = (end, len) else {
            return Err(invalid("damaged block"));
        };
        self.word = start..start + end;
        let at = self.lists.len() - rest.len();
        self.list = at..at + len as usize;
        Ok(true)
    }

    fn word(&self) -> &[u8] {
        &self.words[self.word.clone()]
    }

    fn files(&self) -> List<'_> {
        List {
            rest: &self.lists[self.list.clone()],
            last: 0,
        }
    }
}

/// One segment with what `segments` have of the files that `keep` keeps; `None`, and nothing
/// written, when that is none of them. Holds a block of each at a time, and the files' ids.
/// `Interrupted` once `stop` says so.
pub(super) fn merge(
    dir: &Path,
    seal: &Seal,
    segments: &[Arc<Segment>],
    keep: &dyn Fn(Id) -> bool,
    stop: &dyn Fn() -> bool,
) -> io::Result<Option<Segment>> {
    const GONE: u32 = u32::MAX;
    let old: Vec<Arc<Files>> = segments
        .iter()
        .map(|s| s.files(seal))
        .collect::<Result<_, _>>()?;
    let each = old
        .iter()
        .flat_map(|f| f.ids.iter().copied().zip(f.kinds.iter().copied()));
    let mut kept: Vec<(Id, Kind)> = each.filter(|&(id, _)| keep(id)).collect();
    kept.sort_unstable_by_key(|k| k.0);
    kept.dedup_by_key(|k| k.0);
    if kept.is_empty() {
        return Ok(None);
    }
    let (ids, kinds) = kept.into_iter().unzip();
    let files = Files { ids, kinds };
    // Each segment's files' numbers in the new one. Both are in the order of the ids, so a
    // word's list stays in order.
    let numbers = |f: &Arc<Files>| -> Vec<u32> {
        let number = |&id| files.find(id).map_or(GONE, |n| n as u32);
        f.ids.iter().map(number).collect()
    };
    let numbers: Vec<Vec<u32>> = old.iter().map(numbers).collect();
    drop(old);
    let mut left = Vec::new();
    for (s, numbers) in segments.iter().zip(&numbers) {
        let mut c = Cursor::new(s, seal);
        if c.next()? {
            left.push((c, numbers));
        }
    }
    let mut to = Writer::new(dir, seal)?;
    let (mut word, mut list) = (Vec::new(), Vec::new());
    while let Some(first) = left.iter().map(|(c, _)| c.word()).min() {
        if stop() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        word.clear();
        word.extend_from_slice(first);
        list.clear();
        let mut i = 0;
        while let Some((c, numbers)) = left.get_mut(i) {
            i += 1;
            if c.word() != word {
                continue;
            }
            for n in c.files() {
                let n = numbers
                    .get(n as usize)
                    .ok_or_else(|| invalid("no such file"))?;
                if *n != GONE {
                    list.push(*n);
                }
            }
            if !c.next()? {
                i -= 1;
                left.swap_remove(i);
            }
        }
        list.sort_unstable();
        list.dedup();
        if !list.is_empty() {
            to.word(&word, list.iter().copied())?;
        }
    }
    to.finish(&files).map(Some)
}
