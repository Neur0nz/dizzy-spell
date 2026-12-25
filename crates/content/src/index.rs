//! Which words each file holds, on disk, so that a `content:` search reads only the files it
//! shows.
//!
//! The index has no text and no order of words: for each file, its distinct words (`words`).
//! One word of letters and digits, whole or in part, is in a file's text exactly when it is in
//! one of the file's words, so for such a search the index has the answer. For a phrase, or a
//! word with punctuation in it, it says which files can match, and those are read.
//!
//! A file is known by an [`Id`] made of its path, size and modified time, and of what gave its
//! text: the version of this crate's reader, and the system's code page. So nothing need be told
//! of a change: a file that changed has another id, which the index does not have, and is read as
//! if there were no index. What the index has under the old id is dropped when it is next tidied.
//!
//! A document with pages that are pictures (`crate::pdf`) is marked. Once those are read, which takes
//! long and is asked for by the person, its words are kept as another file's, whose id is made of
//! the document's and of what read them ([`Id::scanned`]).
//!
//! It is a folder of files (`segment`), each with the words of some of the files, and the key they
//! are sealed under (`key`). New files' words gather in memory, up to [`BATCH`] bytes and for
//! [`BATCH_FOR`], and are then written as a segment of their own. Small segments are merged
//! (`Index::write`), so there are few, and each word is written again a few times at most.
//! Everything is encrypted, as words tell much of a text.

use std::fs::{File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::Duration;

use oskit::lock;

use crate::seal::{write_at, Seal};
use crate::Kind as Reader;
use segment::{Batch, Files, Segment};
use words::Wanted;
pub use words::Words;

mod key;
mod segment;
mod words;

/// The memory files' words gather in before they are written.
const BATCH: usize = 16 << 20;
/// How long they gather at most: until they are written no search finds them, and an end of the
/// program that nobody saw coming loses them.
const BATCH_FOR: Duration = Duration::from_secs(30);
/// What [`Index::try_disk`] writes: about what a full batch comes to.
const TRIAL: usize = 4 << 20;
/// Segments with more files than one in this many out of date are written anew.
const STALE: usize = 8;

/// A file as it was when it was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Id(pub u64);

impl Id {
    /// Two files have the same id once in 2^64 pairs.
    pub fn of(path: &Path, size: u64, modified: i64) -> Id {
        let version = Reader::of(path).map_or(0, Reader::version);
        // Text that is not Unicode is read in it.
        let page = filetext::legacy().name().bytes();
        let path = path.as_os_str().as_encoded_bytes().iter().copied();
        let rest = [size.to_le_bytes(), modified.to_le_bytes()];
        let rest = rest.into_iter().flatten().chain([version]);
        Id(oskit::fnv1a(path.chain(rest).chain(page)))
    }

    /// The same file with its pages that are pictures read, by what `by` stands for.
    pub fn scanned(self, by: u64) -> Id {
        let both = [self.0.to_le_bytes(), by.to_le_bytes()];
        Id(oskit::fnv1a(both.into_iter().flatten()))
    }
}

/// What the index has of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum Kind {
    /// All its words.
    Words,
    /// All but those of scripts written without spaces, which it has.
    Unspaced,
    /// Nothing: it is to be read.
    Read,
    /// It has no text that can be read.
    Unread,
    /// [`Kind::Words`], and [`Kind::Unspaced`], of a document with pages that are pictures.
    Scans,
    UnspacedScans,
}

impl Kind {
    fn from_byte(b: u8) -> Option<Kind> {
        use Kind::*;
        let all = [Words, Unspaced, Read, Unread, Scans, UnspacedScans];
        all.get(usize::from(b)).copied()
    }

    fn scans(self) -> bool {
        matches!(self, Kind::Scans | Kind::UnspacedScans)
    }
}

/// What the index says of a file and a search's words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Told {
    /// Nothing for certain: the file is to be read.
    Unknown,
    /// Some word is not in its text.
    Lacks,
    /// Every word is.
    Holds,
    /// Every word is on pages that are pictures, or on them and in its text; not whether they are a
    /// phrase, if that is what is wanted. Reading its text does not tell.
    Scanned,
    /// It has no text that can be read.
    Unread,
}

pub struct Index {
    dir: PathBuf,
    seal: Seal,
    segments: RwLock<Vec<Arc<Segment>>>,
    batch: Mutex<Batch>,
    /// Held while segments are written and merged, one at a time.
    writing: Mutex<()>,
    /// What reads pages that are pictures now ([`Id::scanned`]); 0 for nothing.
    scans: AtomicU64,
    /// How many times what a search finds has changed.
    changes: AtomicU64,
    /// Whether the program ends ([`Index::close`]).
    closing: AtomicBool,
    /// Locked as long as this is open.
    _lock: File,
}

impl Index {
    /// The index in the folder `dir`, made if it is not there. What is damaged, sealed with
    /// another key or only half written is removed, and what cannot be read now is left out:
    /// those files are read again. `WouldBlock` while another process has it open.
    pub fn open(dir: &Path) -> io::Result<Index> {
        std::fs::create_dir_all(dir)?;
        let mut options = File::options();
        let lock = options.create(true).truncate(false).write(true);
        let lock = lock.open(dir.join("lock"))?;
        // A file system that has no locks has none that is held.
        if let Err(TryLockError::WouldBlock) = lock.try_lock() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let seal = Seal::new(&key::load_or_create(&dir.join("key"))?);
        let mut segments = Vec::new();
        for e in std::fs::read_dir(dir)? {
            let path = e?.path();
            match path.extension().and_then(|e| e.to_str()) {
                Some(segment::WRITTEN) => match Segment::open(&path, &seal) {
                    Ok(s) => segments.push(Arc::new(s)),
                    Err(e) if is_damage(&e) => remove(&path),
                    Err(_) => {}
                },
                Some(segment::WRITING) => remove(&path),
                _ => {}
            }
        }
        Ok(Index {
            dir: dir.to_path_buf(),
            seal,
            segments: RwLock::new(segments),
            batch: Mutex::default(),
            writing: Mutex::default(),
            scans: AtomicU64::new(0),
            changes: AtomicU64::new(0),
            closing: AtomicBool::new(false),
            _lock: lock,
        })
    }

    /// The files it has now, but for the last ones added, which are not written yet.
    pub fn files(&self) -> Known {
        let segments = self.segments.read().unwrap().clone();
        Known(segments.iter().filter_map(|s| self.files_of(s)).collect())
    }

    /// Searches find the words on pages that are pictures as `by` read them; 0 for none.
    pub fn scans_by(&self, by: u64) {
        if self.scans.swap(by, Relaxed) != by {
            self.changes.fetch_add(1, Relaxed);
        }
    }

    /// The bytes it takes on disk.
    pub fn bytes(&self) -> u64 {
        self.segments.read().unwrap().iter().map(|s| s.bytes).sum()
    }

    /// Another number each time that files' words were written, or all were dropped: a search now
    /// finds others.
    pub fn changes(&self) -> u64 {
        self.changes.load(Relaxed)
    }

    /// Add a file's words, once the whole text went into `words`. They are found once they are
    /// written: when many are waiting or the first of them has for long, or by `flush`.
    pub fn add(&self, id: Id, words: &Words) -> io::Result<()> {
        let kind = match (words.unspaced, words.scans) {
            _ if words.too_many() => return self.add_unlisted(id),
            (true, false) => Kind::Unspaced,
            (false, false) => Kind::Words,
            (true, true) => Kind::UnspacedScans,
            (false, true) => Kind::Scans,
        };
        self.put(id, kind, &words.set)
    }

    /// Remember that a file is to be read at each search, as its words are too many to keep.
    pub fn add_unlisted(&self, id: Id) -> io::Result<()> {
        self.put(id, Kind::Read, &words::Set::default())
    }

    /// Remember that a file has no text that can be read.
    pub fn add_unread(&self, id: Id) -> io::Result<()> {
        self.put(id, Kind::Unread, &words::Set::default())
    }

    fn put(&self, id: Id, kind: Kind, words: &words::Set) -> io::Result<()> {
        let mut batch = self.batch();
        batch.add(id, kind, words);
        let waited = batch.since.is_some_and(|s| s.elapsed() >= BATCH_FOR);
        if batch.bytes() < BATCH && !waited {
            return Ok(());
        }
        let full = std::mem::take(&mut *batch);
        drop(batch);
        self.write(full)
    }

    /// The files added last. None after a panic that left them half added: the words of one would
    /// count for the next.
    fn batch(&self) -> MutexGuard<'_, Batch> {
        self.batch.lock().unwrap_or_else(|e| {
            self.batch.clear_poison();
            let mut batch = e.into_inner();
            *batch = Batch::default();
            batch
        })
    }

    /// Write the files added last.
    pub fn flush(&self) -> io::Result<()> {
        let batch = std::mem::take(&mut *self.batch());
        self.write(batch)
    }

    /// Write the files added last as the program ends, from any thread and at once: a merge that
    /// is under way is given up, and none is made any more. The next one makes up for it.
    pub fn close(&self) -> io::Result<()> {
        self.closing.store(true, Relaxed);
        self.flush()
    }

    /// Whether the disk takes a little more, after it did not: a file is written and removed.
    /// Else thousands of files are read for words that cannot be kept.
    pub fn try_disk(&self) -> io::Result<()> {
        let _writing = lock(&self.writing);
        let path = self.dir.join(format!("trial.{}", segment::WRITING));
        // Nothing that a disk that packs its files makes small.
        let mut bytes = vec![0; TRIAL];
        getrandom::fill(&mut bytes).map_err(io::Error::other)?;
        let file = File::create(&path)?;
        let written = write_at(&file, &bytes, 0).and_then(|()| file.sync_data());
        drop(file);
        remove(&path);
        written
    }

    fn write(&self, batch: Batch) -> io::Result<()> {
        if batch.is_empty() {
            return Ok(());
        }
        let _writing = lock(&self.writing);
        let new = Arc::new(batch.write(&self.dir, &self.seal)?);
        self.segments.write().unwrap().push(new);
        self.changes.fetch_add(1, Relaxed);
        // All up to the last that is no bigger than twice the smaller ones together: then each is
        // more than twice as big as all the smaller ones, so they are few.
        let mut by_size = self.segments.read().unwrap().clone();
        by_size.sort_unstable_by_key(|s| s.bytes);
        let (mut like, mut smaller) = (0, 0);
        for (i, s) in by_size.iter().enumerate() {
            if s.bytes <= 2 * smaller {
                like = i + 1;
            }
            smaller += s.bytes;
        }
        match &by_size[..like] {
            [] => Ok(()),
            like => match self.merge(like, &|_| true) {
                Err(_) if self.closing.load(Relaxed) => Ok(()),
                merged => merged,
            },
        }
    }

    /// Drop the files that `current` does not have: with `now` all of them, else once enough of
    /// them are out of date to be worth writing the rest again. `Interrupted` where the program
    /// ends before they are.
    pub fn tidy(&self, current: &dyn Fn(Id) -> bool, now: bool) -> io::Result<()> {
        let _writing = lock(&self.writing);
        let segments = self.segments.read().unwrap().clone();
        let stale = |s: &&Arc<Segment>| {
            let files = self.files_of(s).unwrap_or_default();
            let gone = files.ids.iter().filter(|&&id| !current(id)).count();
            gone > 0 && (now || gone * STALE > files.ids.len())
        };
        for s in segments.iter().filter(stale) {
            self.merge(std::slice::from_ref(s), current)?;
        }
        Ok(())
    }

    /// Put one segment in the place of `old`; `Interrupted` if the program ends first.
    fn merge(&self, old: &[Arc<Segment>], keep: &dyn Fn(Id) -> bool) -> io::Result<()> {
        let closing = || self.closing.load(Relaxed);
        let new = match segment::merge(&self.dir, &self.seal, old, keep, &closing) {
            Ok(new) => new.map(Arc::new),
            // One of them, and which does not matter: their files are read again.
            Err(e) if is_damage(&e) => None,
            Err(e) => return Err(e),
        };
        self.replace(old, new);
        Ok(())
    }

    fn replace(&self, old: &[Arc<Segment>], new: Option<Arc<Segment>>) {
        let mut segments = self.segments.write().unwrap();
        segments.retain(|s| !old.iter().any(|o| Arc::ptr_eq(s, o)));
        segments.extend(new);
        drop(segments);
        old.iter().for_each(|s| s.remove());
    }

    /// Forget everything, once nothing is being added.
    pub fn clear(&self) {
        let _writing = lock(&self.writing);
        *self.batch() = Batch::default();
        let all = self.segments.read().unwrap().clone();
        self.replace(&all, None);
        self.changes.fetch_add(1, Relaxed);
        // And what could not be read when it was opened.
        for e in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            if e.path().extension().is_some_and(|e| e == segment::WRITTEN) {
                remove(&e.path());
            }
        }
    }

    /// Look for a search's words, on `threads` threads: 7,400 documents' words take 2 ms on one.
    /// `None` once `stop` says that nobody wants to know.
    pub fn find(
        &self,
        words: &[String],
        threads: usize,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Option<Answer> {
        let wanted = Wanted::of(words);
        let segments = self.segments.read().unwrap().clone();
        let mut parts = Vec::with_capacity(segments.len());
        for s in &segments {
            let found = s
                .files(&self.seal)
                .and_then(|f| Ok((f, s.holding(&self.seal, &wanted, threads, stop)?)));
            if stop() {
                return None;
            }
            match found {
                Ok(p) => parts.push(p),
                Err(e) => self.damaged(s, &e),
            }
        }
        Some(Answer {
            parts,
            wanted,
            scans: self.scans.load(Relaxed),
        })
    }

    fn files_of(&self, s: &Arc<Segment>) -> Option<Arc<Files>> {
        let files = s.files(&self.seal);
        files.map_err(|e| self.damaged(s, &e)).ok()
    }

    /// A segment that cannot be read helps nobody: its files are read again.
    fn damaged(&self, s: &Arc<Segment>, why: &io::Error) {
        if is_damage(why) {
            self.replace(std::slice::from_ref(s), None);
        }
    }
}

/// Remove a segment's file. One left behind does no harm: its words are of files as they were.
fn remove(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// Whether a segment's bytes are not what was written, or were not sealed with this key; else the
/// disk may read them another time.
fn is_damage(e: &io::Error) -> bool {
    use io::ErrorKind::*;
    matches!(e.kind(), InvalidData | UnexpectedEof)
}

/// The files an index has.
pub struct Known(Vec<Arc<Files>>);

impl Known {
    pub fn ids(&self) -> impl Iterator<Item = Id> + '_ {
        self.0.iter().flat_map(|f| f.ids.iter().copied())
    }

    pub fn has(&self, id: Id) -> bool {
        self.0.iter().any(|f| f.find(id).is_some())
    }

    /// Whether the file is one that has no text that can be read.
    pub fn unread(&self, id: Id) -> bool {
        self.kind(id) == Some(Kind::Unread)
    }

    /// Whether the file is a document with pages that are pictures.
    pub fn scans(&self, id: Id) -> bool {
        self.kind(id).is_some_and(Kind::scans)
    }

    fn kind(&self, id: Id) -> Option<Kind> {
        self.0.iter().find_map(|f| Some(f.kinds[f.find(id)?]))
    }
}

/// What the index says of one search's words.
pub struct Answer {
    /// For each segment its files, and a bit for each that holds what is wanted.
    parts: Vec<(Arc<Files>, Vec<u64>)>,
    wanted: Wanted,
    /// `Index::scans` then.
    scans: u64,
}

impl Answer {
    pub fn of(&self, id: Id) -> Told {
        let Some((kind, holds)) = self.at(id) else {
            return Told::Unknown;
        };
        let told = match kind {
            Kind::Read => Told::Unknown,
            Kind::Unread => Told::Unread,
            _ if !holds => Told::Lacks,
            Kind::Words | Kind::Scans if self.wanted.unspaced => Told::Lacks,
            _ if self.wanted.exact => Told::Holds,
            _ => Told::Unknown,
        };
        // Of a script written without spaces nothing is known, and not that a file holds it.
        let may = kind.scans() && self.scans != 0 && !self.wanted.unspaced;
        let scanned = || self.at(id.scanned(self.scans)).is_some_and(|(_, h)| h);
        match told {
            Told::Lacks if may && scanned() => Told::Scanned,
            told => told,
        }
    }

    fn at(&self, id: Id) -> Option<(Kind, bool)> {
        self.parts.iter().find_map(|(files, holds)| {
            let i = files.find(id)?;
            Some((files.kinds[i], holds[i / 64] >> (i % 64) & 1 != 0))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use index_names::fold::{fold_char, Fold};
    use std::time::Instant;
    use testkit::TempDir;

    /// The files of its segments, half written ones too.
    fn segments(dir: &Path) -> Vec<PathBuf> {
        let all = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path());
        all.filter(|p| p.extension().is_some()).collect()
    }

    fn id(i: usize) -> Id {
        Id::of(Path::new(&format!("/docs/{i}.txt")), i as u64, 1)
    }

    fn add(index: &Index, id: Id, text: &str) {
        let mut w = Words::default();
        w.start();
        // In pieces that end within words.
        for piece in text.split_inclusive('a') {
            w.piece(piece);
        }
        w.finish();
        index.add(id, &w).unwrap();
    }

    /// What it tells of one word and one file.
    fn of(index: &Index, word: &str, i: usize) -> Told {
        let answer = index.find(&[word.into()], 1, &|| false);
        answer.unwrap().of(id(i))
    }

    /// The words on scanned pages count only while what read them is asked, and tell that a file is
    /// found, never that it is not.
    #[test]
    fn scanned_pages_words_are_found_as_they_were_read_last() {
        let dir = TempDir::new();
        let index = Index::open(&dir).unwrap();
        let mut w = Words::default();
        for (i, text) in ["cover letter", "", "日本"].into_iter().enumerate() {
            w.start();
            w.whole(text);
            w.finish();
            w.scans = true;
            index.add(id(i), &w).unwrap();
        }
        add(&index, id(3), "plain");
        add(&index, id(0).scanned(7), "cover letter invoice 2027");
        add(&index, id(3).scanned(7), "invoice");
        index.flush().unwrap();
        let known = index.files();
        assert_eq!(
            [0, 1, 2, 3].map(|i| known.scans(id(i))),
            [true, true, true, false]
        );
        assert!(known.has(id(0).scanned(7)) && !known.has(id(0).scanned(8)));

        for by in [0, 8] {
            index.scans_by(by);
            assert_eq!(of(&index, "invoice", 0), Told::Lacks);
        }
        index.scans_by(7);
        assert_eq!(of(&index, "invo", 0), Told::Scanned);
        assert_eq!(of(&index, "letter", 0), Told::Holds);
        assert_eq!(of(&index, "invoice 2027", 0), Told::Scanned);
        assert_eq!(
            of(&index, "cover letter", 0),
            Told::Unknown,
            "a phrase of its text"
        );
        assert_eq!(of(&index, "nowhere", 0), Told::Lacks);
        assert_eq!(of(&index, "日", 0), Told::Lacks);
        assert_eq!(of(&index, "invoice", 1), Told::Lacks, "not read yet");
        assert_eq!(of(&index, "日", 2), Told::Unknown);
        assert_eq!(of(&index, "invoice", 3), Told::Lacks, "no scan");
    }

    /// What a search without an index compares: folded, each run of whitespace one space.
    fn folded(text: &str) -> String {
        let mut out = String::new();
        for c in text.chars() {
            if c.is_whitespace() {
                if !out.ends_with(' ') {
                    out.push(' ');
                }
            } else {
                out.extend(fold_char(c, Fold::Bare));
            }
        }
        out
    }

    /// Texts of words that share parts, with punctuation, accents, scripts without spaces and
    /// runs too long for one word.
    fn text(r: &mut testkit::Rng) -> String {
        const PARTS: [&str; 22] = [
            "a",
            "an",
            "ana",
            "ban",
            "Café",
            "cafe\u{301}",
            "שלום",
            "ל",
            "日本",
            "語",
            "ไทย",
            "x9",
            "99",
            "_",
            "-",
            ".",
            " ",
            "  ",
            "\n",
            "Жук",
            "ß",
            "naïve",
        ];
        let mut t = String::new();
        for _ in 0..r.below(60) {
            match r.below(40) {
                0 => t.push_str(&"0123456789".repeat(r.below(20) as usize)),
                _ => t.push_str(PARTS[r.below(PARTS.len() as u64) as usize]),
            }
        }
        t
    }

    /// Every search's words, taken from the texts and changed or not, are told of rightly for
    /// every text, whatever segments the index has them in.
    #[test]
    fn what_it_tells_of_a_text_is_so() {
        let mut r = testkit::Rng(1);
        for round in 0..testkit::scaled(20) {
            let dir = TempDir::new();
            let index = Index::open(&dir).unwrap();
            let texts: Vec<String> = (0..80).map(|_| text(&mut r)).collect();
            for (i, t) in texts.iter().enumerate() {
                add(&index, id(i), t);
                if r.below(8) == 0 {
                    index.flush().unwrap();
                }
            }
            index.flush().unwrap();
            let index = match round % 2 {
                0 => index,
                _ => {
                    drop(index);
                    Index::open(&dir).unwrap()
                }
            };
            let (mut holds, mut lacks, mut unknown) = (0, 0, 0);
            for _ in 0..60 {
                let words: Vec<String> = (0..=r.below(2))
                    .map(|_| {
                        let t: Vec<char> = texts[r.below(80) as usize].chars().collect();
                        let from = r.below(t.len() as u64 + 1) as usize;
                        let to =
                            (from + 1 + r.below(12) as usize * (1 + 4 * (r.below(6) / 5) as usize))
                                .min(t.len());
                        folded(&t[from.min(to)..to].iter().collect::<String>())
                    })
                    .collect();
                let threads = 1 + r.below(3) as usize;
                let answer = index.find(&words, threads, &|| false).unwrap();
                for (i, t) in texts.iter().enumerate() {
                    let t = folded(t);
                    let truth = words.iter().all(|w| t.contains(w.as_str()));
                    match answer.of(id(i)) {
                        Told::Holds => {
                            holds += 1;
                            assert!(truth, "{words:?} in {t:?}");
                        }
                        Told::Lacks => {
                            lacks += 1;
                            assert!(!truth, "{words:?} in {t:?}");
                        }
                        Told::Unknown => unknown += 1,
                        Told::Unread | Told::Scanned => panic!("every text was read"),
                    }
                }
            }
            assert!(holds > 100 && lacks > unknown, "{holds} {lacks} {unknown}");
        }
    }

    /// Each character of Unicode's first two planes ends a word, is dropped or is a letter to the
    /// index as it is to a search that reads the text.
    #[test]
    fn every_character_is_to_the_index_what_it_is_to_a_search() {
        let dir = TempDir::new();
        let index = Index::open(&dir).unwrap();
        let texts: Vec<String> = ('\0'..'\u{20000}').map(|c| format!("x{c}y")).collect();
        for (i, t) in texts.iter().enumerate() {
            add(&index, id(i), t);
        }
        index.flush().unwrap();
        for word in ["xy", "x y", "y", "xey", "x\u{e01}y"] {
            let answer = index.find(&[word.to_string()], 4, &|| false).unwrap();
            for (i, t) in texts.iter().enumerate() {
                let truth = folded(t).contains(word);
                let told = answer.of(id(i));
                let wrong = if truth { Told::Lacks } else { Told::Holds };
                assert!(told != wrong, "{word:?} in {t:?}: {told:?}");
            }
        }
    }

    #[test]
    fn a_word_is_found_wherever_it_is_without_reading() {
        let dir = TempDir::new();
        let index = Index::open(&dir).unwrap();
        add(&index, id(0), "The annual Report of 2027");
        add(&index, id(1), "reporting 日本語");
        index.add_unread(id(2)).unwrap();
        index.add_unlisted(id(3)).unwrap();
        let of = |i: &Index, words: &[&str]| {
            let words: Vec<String> = words.iter().map(|w| w.to_string()).collect();
            let answer = i.find(&words, 1, &|| false).unwrap();
            [0, 1, 2, 3, 4].map(|n| answer.of(id(n)))
        };
        use Told::*;
        assert_eq!(
            of(&index, &["report"]),
            [Unknown; 5],
            "not before it is written"
        );
        index.flush().unwrap();
        assert_eq!(
            of(&index, &["port"]),
            [Holds, Holds, Unread, Unknown, Unknown]
        );
        assert_eq!(
            of(&index, &["port", "nnua"]),
            [Holds, Lacks, Unread, Unknown, Unknown]
        );
        assert_eq!(
            of(&index, &["annual rep"]),
            [Unknown, Lacks, Unread, Unknown, Unknown]
        );
        assert_eq!(
            of(&index, &["nual"]),
            [Holds, Lacks, Unread, Unknown, Unknown]
        );
        assert_eq!(
            of(&index, &["ann rep"]),
            [Lacks, Lacks, Unread, Unknown, Unknown]
        );
        assert_eq!(
            of(&index, &["本"]),
            [Lacks, Unknown, Unread, Unknown, Unknown]
        );
        // The same once it is opened again; nothing with another key.
        drop(index);
        let index = Index::open(&dir).unwrap();
        assert_eq!(of(&index, &["port"])[..2], [Holds, Holds]);
        let known = index.files();
        assert!(known.has(id(0)) && !known.has(id(4)));
        assert!(known.unread(id(2)) && known.has(id(3)) && !known.unread(id(3)));
        drop(index);
        std::fs::remove_file(dir.join("key")).unwrap();
        let index = Index::open(&dir).unwrap();
        assert_eq!((index.bytes(), of(&index, &["port"])), (0, [Unknown; 5]));
        assert_eq!(segments(&dir).len(), 0);
        let two = Index::open(&dir).map(drop).unwrap_err();
        assert_eq!(two.kind(), io::ErrorKind::WouldBlock);
    }

    #[test]
    fn segments_stay_few_and_drop_what_is_out_of_date() {
        let dir = TempDir::new();
        let index = Index::open(&dir).unwrap();
        for i in 0..300 {
            add(&index, id(i), &format!("common n{i} m{}", i % 7));
            index.flush().unwrap();
        }
        let files = || segments(&dir).len();
        assert!(files() <= 8, "{}", files());
        // And with a small one among big ones.
        add(&index, id(300), "x");
        index.flush().unwrap();
        for i in 301..350 {
            let words: Vec<String> = (0..100).map(|n| format!("w{i}n{n}")).collect();
            add(&index, id(i), &words.join(" "));
            index.flush().unwrap();
        }
        assert!(files() <= 8, "{}", files());
        let find = |w: &str| {
            let a = index.find(&[w.to_string()], 2, &|| false).unwrap();
            (0..300).filter(|&i| a.of(id(i)) == Told::Holds).count()
        };
        assert_eq!((find("common"), find("n29"), find("m3")), (300, 11, 43));
        let before = index.bytes();
        // Too few to be worth it.
        index.tidy(&|i| i != id(5), false).unwrap();
        assert_eq!(find("common"), 300);
        index.tidy(&|i| i != id(5), true).unwrap();
        assert_eq!(find("common"), 299);
        let current: Vec<Id> = (0..100).map(id).collect();
        index.tidy(&|i| current.contains(&i), false).unwrap();
        assert_eq!((find("common"), find("n29"), find("n5")), (99, 1, 10));
        assert!(index.bytes() < before * 2 / 3);
        index.tidy(&|_| false, false).unwrap();
        assert_eq!((files(), index.bytes()), (0, 0));
        add(&index, id(1), "again");
        index.flush().unwrap();
        index.clear();
        assert_eq!(files(), 0);
    }

    /// A merge that fails leaves nothing half written.
    #[test]
    fn a_segment_damaged_later_is_dropped_when_it_is_merged() {
        let dir = TempDir::new();
        let index = Index::open(&dir).unwrap();
        let files = || segments(&dir);
        // More than a block, so that one is written before the damaged one is read.
        let words: Vec<String> = (0..60_000).map(|n| n.to_string()).collect();
        add(&index, id(1), &words.join(" "));
        index.flush().unwrap();
        let mut b = std::fs::read(&files()[0]).unwrap();
        let at = b.len() * 3 / 4;
        b[at] ^= 1;
        std::fs::write(&files()[0], b).unwrap();
        add(&index, id(2), &words.join("x "));
        index.flush().unwrap();
        assert_eq!(files().len(), 0);
        add(&index, id(2), "again");
        index.flush().unwrap();
        assert_eq!(of(&index, "again", 2), Told::Holds);
    }

    /// Its files are read again, and it is written again.
    #[test]
    fn a_damaged_segment_is_as_if_it_were_not_there() {
        let dir = TempDir::new();
        let path = || segments(&dir).remove(0);
        for at in ["words", "files", "size", "len", "far", "cut"] {
            let index = Index::open(&dir).unwrap();
            add(&index, id(1), "again");
            index.flush().unwrap();
            assert_eq!(of(&index, "again", 1), Told::Holds);
            drop(index);
            let mut b = std::fs::read(path()).unwrap();
            let n = b.len();
            match at {
                "words" => b[3] ^= 1,
                "files" => b[n - 90] ^= 1,
                // Where the directory is is not sealed: 8 bytes, then its length and its size.
                "size" => b[n - 12] -= 1,
                "len" => b[n - 16] ^= 1,
                "far" => b[n - 17] ^= 0x80,
                _ => b.truncate(n - 10),
            }
            std::fs::write(path(), b).unwrap();
            let index = Index::open(&dir).unwrap();
            assert_eq!(of(&index, "again", 1), Told::Unknown, "{at}");
            assert_eq!(segments(&dir).len(), 0, "{at}");
        }
    }

    /// An end of the program loses little: words wait half a minute at most, and are written at
    /// once as it ends.
    #[test]
    fn words_do_not_wait_long_to_be_written() {
        let dir = TempDir::new();
        let index = Index::open(&dir).unwrap();
        add(&index, id(1), "first");
        add(&index, id(2), "second");
        let before = index.changes();
        assert_eq!(of(&index, "first", 1), Told::Unknown);
        index.batch().since = Instant::now().checked_sub(BATCH_FOR);
        add(&index, id(3), "third");
        assert_eq!(of(&index, "first", 1), Told::Holds);
        assert_eq!(of(&index, "third", 3), Told::Holds);
        assert_ne!(index.changes(), before);
        // Like the one there is, so they would be merged now.
        add(&index, id(4), "fourth");
        index.close().unwrap();
        assert_eq!(segments(&dir).len(), 2);
        drop(index);
        let index = Index::open(&dir).unwrap();
        assert_eq!(of(&index, "fourth", 4), Told::Holds);
        add(&index, id(5), "fifth");
        index.flush().unwrap();
        assert_eq!(segments(&dir).len(), 1);
    }

    /// Whoever drops the words of a folder that was turned off is to know that they are still
    /// there.
    #[test]
    fn a_tidy_cut_short_by_the_end_says_so() {
        let dir = TempDir::new();
        let index = Index::open(&dir).unwrap();
        add(&index, id(1), "first");
        add(&index, id(2), "second");
        index.close().unwrap();
        let cut = index.tidy(&|i| i != id(1), true).unwrap_err();
        assert_eq!(cut.kind(), io::ErrorKind::Interrupted);
        assert_eq!(of(&index, "first", 1), Told::Holds);
    }

    /// The words of the file it was at are not left for the next.
    #[test]
    fn a_panic_leaves_no_words_of_half_a_file() {
        let dir = TempDir::new();
        let index = Index::open(&dir).unwrap();
        add(&index, id(1), "first");
        let half = std::panic::AssertUnwindSafe(|| {
            let _batch = index.batch();
            panic!("a panic to survive");
        });
        assert!(std::panic::catch_unwind(half).is_err());
        add(&index, id(2), "second");
        index.flush().unwrap();
        assert_eq!(of(&index, "second", 2), Told::Holds);
        assert_eq!(of(&index, "first", 1), Told::Unknown);
        add(&index, id(3), "third");
        index.flush().unwrap();
        assert_eq!(of(&index, "third", 3), Told::Holds);
    }

    #[test]
    fn trying_the_disk_leaves_nothing_there() {
        let dir = TempDir::new();
        let index = Index::open(&dir).unwrap();
        index.try_disk().unwrap();
        assert_eq!(segments(&dir).len(), 0);
        // An open file goes only elsewhere than on Windows.
        #[cfg(unix)]
        {
            drop(index);
            let index = Index::open(&dir).unwrap();
            std::fs::remove_dir_all(&dir).unwrap();
            assert!(index.try_disk().is_err());
        }
    }

    #[test]
    fn a_search_typed_past_gets_no_answer() {
        let dir = TempDir::new();
        let index = Index::open(&dir).unwrap();
        add(&index, id(1), "first");
        index.flush().unwrap();
        assert!(index.find(&["first".into()], 1, &|| true).is_none());
    }
}
