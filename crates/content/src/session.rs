//! What a `content:` search reads through for one run of the app: the files of plain text
//! themselves, the helper pool for documents, the skip list, and a session-only store of the
//! documents' texts, so that refining a search decodes no document twice. The store's key
//! lives in memory only ([`Store`]), and its file goes with the session, or with the process
//! however it ends ([`Store::create_temporary`]): nothing it holds outlives the app.
//!
//! Plain text is read here and not in a helper: finding out its encoding is all the decoding
//! there is, in code that a damaged file cannot make hang or crash, and the text goes from the
//! read buffer to the search with no copy, process or store in between. Kept texts would
//! save nothing either, as the system keeps the files last read in memory. On a network share
//! any read may take long, so those files are all read in helpers, which can be ended, and
//! their texts kept. Files behind a link, which may lead to a share, are read in helpers too.

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{BuildHasher, RandomState};
use std::io::{self, Read};
use std::path::Path;
use std::sync::Mutex;
use std::time::SystemTime;

use ingest::{seconds, Flights};

use crate::index::{Id, Index, Words};
use crate::pool::{Pool, Share, Unread, SHARE_AT_LEAST, SHARE_AT_ONCE};
use crate::skip::{SkipList, Version, Why};
use crate::store::{Store, TextRef};
use crate::worker::Opened;
use crate::{plain, sys, Kind, Refusal, Sink};

/// Bytes of compressed text the session keeps on disk at most; past them, texts are read
/// again when asked for again.
pub const KEEP_BYTES: u64 = 256 << 20;

/// Files the session remembers reading at most; past them, others are read each time.
const KEEP_FILES: usize = 200_000;

/// Markup up to this size is read here too: its tags are found in the file's text as a whole.
/// Bigger ones are rare, and a helper reads those within its memory limit.
const MARKUP_HERE: u64 = 4 << 20;

/// Plain text over this size is not worth listing the words of: it is a log or a table of
/// data, whose numbers take much room, and reading it takes a few milliseconds a search.
const MOST_PLAIN: u64 = 20 << 20;

/// A file to read, with its size and modified time (Unix seconds) as the caller's index has
/// them.
#[derive(Clone, Copy, Debug)]
pub struct Asked<'a> {
    pub path: &'a Path,
    pub size: u64,
    pub modified: i64,
    /// The server of the network share it is on, if it is on one.
    pub server: Option<&'a str>,
}

/// What reads pages that are pictures ([`Session::learn_scans`]): helpers that do (`crates/ocr`),
/// and the documents they failed on, which are read as others are elsewhere.
pub struct Scanner {
    pub pool: Pool,
    pub skips: Mutex<SkipList>,
    /// Another for what gives other text ([`Id::scanned`]).
    pub by: u64,
}

/// What came of reading a file for an index of words (`Session::learn`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Learned {
    /// The index has the file now.
    Kept,
    /// Its bytes are not on this machine (OneDrive's files on demand), and are not fetched.
    Online,
    /// Not now. It is not as it was said to be, or may still change unseen, as times are in whole
    /// seconds; or it could not be read for a reason that may pass.
    Later,
}

pub struct Session {
    pool: Pool,
    /// What reads files for an index of words, out of the way of searches; `pool` if there is
    /// none.
    behind: Option<Pool>,
    skips: Mutex<SkipList>,
    /// How many files to read at once from each server.
    flights: Flights,
    /// `None` when the store could not be made: then nothing is kept.
    store: Option<Store>,
    /// The files read whose text or refusal is kept, by the hash of their path, each as it was
    /// when last read.
    seen: Mutex<HashMap<u64, Seen>>,
    hash: RandomState,
    keep_bytes: u64,
}

/// What reading a file gave, and its size and time then: a change of either reads it again.
struct Seen {
    size: u64,
    modified: i64,
    kept: Kept,
}

#[derive(Clone)]
enum Kept {
    /// And whether it lacks that of scanned pages ([`crate::Text::scans`]).
    Text(TextRef, bool),
    /// Refused for what the file is (encrypted, damaged, binary, too big): asking again gives
    /// the same. A file that could not be opened is not kept, as that may pass.
    Refused(Refusal),
    /// It took too long: not asked again this session, so that refining a search does not wait
    /// on it each time. One on a network share, or behind a link, is not in the skip list, as
    /// the next session's network may be faster. With the outages of its server that were known
    /// when it was asked for: one more since then may be why.
    TimedOut(u32),
}

thread_local! {
    /// Room to read a file's text into. It goes with the thread, and a search's threads end
    /// with it.
    static BUFFER: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

impl Session {
    /// A session reading through `pool`, remembering bad files in `skips`, keeping texts in a
    /// new store at `store` (replacing any file there; `None` keeps none).
    pub fn new(pool: Pool, skips: SkipList, store: Option<&Path>) -> Session {
        Session {
            pool,
            behind: None,
            skips: Mutex::new(skips),
            flights: Flights::new(ingest::START, SHARE_AT_LEAST, SHARE_AT_ONCE),
            store: store.and_then(|p| Store::create_temporary(p).ok()),
            seen: Mutex::default(),
            hash: RandomState::new(),
            keep_bytes: KEEP_BYTES,
        }
    }

    /// The same, keeping at most `bytes` of text on disk.
    pub fn keeping(mut self, bytes: u64) -> Session {
        self.keep_bytes = bytes;
        self
    }

    /// The same, with helpers of their own for [`Session::learn`]: half as many, at a low
    /// priority. A search does not wait for them, nor get slow ones.
    pub fn learning_behind(mut self) -> Session {
        let mut config = self.pool.config().clone();
        config.helpers = (config.helpers / 2).max(1);
        config.setup.background = true;
        self.behind = Some(Pool::new(config));
        self
    }

    pub fn pool(&self) -> &Pool {
        &self.pool
    }

    fn learning(&self) -> &Pool {
        self.behind.as_ref().unwrap_or(&self.pool)
    }

    /// How many threads are worth reading with at once: two for each helper. A disk then has
    /// the next files to fetch while it brings these: with nothing in the file cache, 10,000
    /// files of source code took 0.23 s with 8 threads and 0.31 s with 4, on 4 cloud cores
    /// (2026-12-23); from the cache both took the same.
    pub fn readers(&self) -> usize {
        2 * self.pool.config().helpers
    }

    /// [`Session::readers`] for [`Session::learn`].
    pub fn learners(&self) -> usize {
        2 * self.learning().config().helpers
    }

    /// Whether `server`, of a network share, was gone when it was last asked for a file.
    pub fn is_down(&self, server: &str) -> bool {
        self.flights.get(server).known_down()
    }

    /// Have `server` be gone, as files that it did not open show it. For tests.
    #[doc(hidden)]
    pub fn take_down(&self, server: &str) {
        let flight = self.flights.get(server);
        while !flight.known_down() {
            flight.timed_out();
        }
    }

    /// Give the text of `file` to `take`, in pieces, until it ends or `take` returns false.
    /// Plain text is read from the file as it is now. A document's text comes from the store
    /// when this session read it as it is now, else from a helper
    /// ([`Pool::read`]). Gives up once `stop` says nobody wants it any more. Safe to call from
    /// several threads.
    pub fn read(
        &self,
        file: Asked<'_>,
        stop: &dyn Fn() -> bool,
        take: &mut dyn FnMut(&str) -> bool,
    ) -> Result<(), Unread> {
        let (read, _) = self.read_with(&self.pool, file, true, stop, take);
        read.map(drop)
    }

    /// [`Self::read`] by the helpers of `pool`, keeping a document's text for the next time only
    /// if `keep`. Says whether it lacks that of scanned pages ([`crate::Text::scans`]), and what a
    /// helper found on opening the file, if one did.
    fn read_with(
        &self,
        pool: &Pool,
        file: Asked<'_>,
        keep: bool,
        stop: &dyn Fn() -> bool,
        take: &mut dyn FnMut(&str) -> bool,
    ) -> (Result<bool, Unread>, Option<Opened>) {
        let key = self.hash.hash_one(file.path);
        let flight = file.server.map(|s| self.flights.get(s));
        let outages = flight.as_ref().map_or(0, |f| f.outages());
        match self.kept(key, &file) {
            Some(Kept::Refused(r)) => return (Err(Unread::Refused(r)), None),
            Some(Kept::TimedOut(n)) if n == outages => {
                return (Err(Unread::Skipped(Why::TimedOut)), None);
            }
            Some(Kept::TimedOut(_)) => {}
            Some(Kept::Text(at, scans)) => {
                let read = self.store.as_ref().map(|s| s.read(at, |t| take(t)));
                if let Some(Ok(_)) = read {
                    return (Ok(scans), None);
                }
            }
            None => {}
        }
        if let Some(read) = self.read_here(&file, stop, take) {
            if let Err(Unread::Refused(r)) = &read {
                self.keep_refusal(key, &file, r);
            }
            return (read.map(|()| false), None);
        }
        let share = flight.as_ref().map(|flight| Share {
            flight,
            size: file.size,
        });
        let (out, opened) = pool.read(file.path, share, &self.skips, stop);
        // The index has a link's own size and time, which stay when the file it leads to changes.
        let link = opened.is_some_and(|o| o.link);
        match &out {
            Ok(t) => {
                take(&t.text);
                if let Some(at) = (keep && !link).then(|| self.put(&t.text)).flatten() {
                    self.keep(key, &file, Kept::Text(at, t.scans));
                }
            }
            // It did not even open: its server is to blame.
            Err(Unread::TimedOut) if share.is_some() && opened.is_none() => {}
            Err(Unread::TimedOut) => self.keep(key, &file, Kept::TimedOut(outages)),
            Err(Unread::Refused(r)) if !link => self.keep_refusal(key, &file, r),
            Err(_) => {}
        }
        (out.map(|t| t.scans), opened)
    }

    /// Read a file as a search would, and have `index` keep its words, or that it has none to
    /// read. `words` is room for them, kept from one file to the next.
    pub fn learn(
        &self,
        index: &Index,
        file: Asked<'_>,
        words: &mut Words,
        stop: &dyn Fn() -> bool,
    ) -> io::Result<Learned> {
        if seconds(Ok(SystemTime::now())) - file.modified <= 1 {
            return Ok(Learned::Later);
        }
        let as_said = |size: u64, modified: i64| (size, modified) == (file.size, file.modified);
        // A share is asked in a helper alone: from one that is gone the answer may never come.
        let here = || {
            let meta = std::fs::symlink_metadata(file.path).ok()?;
            as_said(meta.len(), seconds(meta.modified())).then_some(meta)
        };
        let id = Id::of(file.path, file.size, file.modified);
        // A link stays as it is when the file it leads to changes.
        let mut link = false;
        if file.server.is_none() {
            let Some(meta) = here() else {
                return Ok(Learned::Later);
            };
            if sys::is_elsewhere(&meta) {
                return Ok(Learned::Online);
            }
            link = meta.is_symlink();
        }
        let plain = Kind::of(file.path) == Some(Kind::Text);
        if link || plain && file.size > MOST_PLAIN {
            return index.add_unlisted(id).map(|()| Learned::Kept);
        }
        words.start();
        // A document's text is one piece, and may be a big table.
        let mut take = |piece: &str| {
            words.whole(piece);
            !words.too_many()
        };
        let (read, opened) = self.read_with(self.learning(), file, false, stop, &mut take);
        words.finish();
        if matches!(read, Err(Unread::TimedOut | Unread::Crashed(_))) {
            // Remembered now, so that the next run of the app skips it too.
            let _ = self.save_skips();
        }
        if stop() || file.server.is_none() && here().is_none() {
            return Ok(Learned::Later);
        }
        if let Some(o) = opened.filter(|_| file.server.is_some()) {
            if o.link {
                return index.add_unlisted(id).map(|()| Learned::Kept);
            }
            if o.elsewhere {
                return Ok(Learned::Online);
            }
            let modified = o.version.modified / 1_000_000_000;
            if !as_said(o.version.size, modified as i64) {
                return Ok(Learned::Later);
            }
        }
        match read {
            Ok(scans) => {
                words.scans = scans;
                index.add(id, words)?;
            }
            Err(Unread::Refused(r)) if r.may_pass() => return Ok(Learned::Later),
            Err(Unread::Stopped | Unread::Unavailable(_)) => return Ok(Learned::Later),
            Err(Unread::Refused(_)) => index.add_unread(id)?,
            // On a share, the network may be to blame.
            Err(_) if file.server.is_some() => return Ok(Learned::Later),
            Err(_) => index.add_unread(id)?,
        }
        Ok(Learned::Kept)
    }

    /// Read a document that `learn` found to have pages that are pictures once more, by `scanner`,
    /// which reads those, and have `index` keep all its words, as those that `by` stands for read.
    pub fn learn_scans(
        &self,
        index: &Index,
        scanner: &Scanner,
        file: Asked<'_>,
        words: &mut Words,
        stop: &dyn Fn() -> bool,
    ) -> io::Result<Learned> {
        let id = Id::of(file.path, file.size, file.modified).scanned(scanner.by);
        let flight = file.server.map(|s| self.flights.get(s));
        let share = flight.as_ref().map(|flight| Share {
            flight,
            size: file.size,
        });
        let (read, opened) = scanner.pool.read(file.path, share, &scanner.skips, stop);
        if matches!(read, Err(Unread::TimedOut | Unread::Crashed(_))) {
            let _ = scanner.skips.lock().unwrap().save();
        }
        let as_said = |o: Opened| {
            let modified = (o.version.modified / 1_000_000_000) as i64;
            (o.version.size, modified) == (file.size, file.modified) && !o.link && !o.elsewhere
        };
        if stop() || !opened.is_some_and(as_said) {
            return Ok(Learned::Later);
        }
        match read {
            Ok(text) => {
                words.start();
                words.whole(&text.text);
                words.finish();
                index.add(id, words)?;
            }
            Err(Unread::Refused(r)) if r.may_pass() => return Ok(Learned::Later),
            Err(Unread::Stopped | Unread::Unavailable(_)) => return Ok(Learned::Later),
            Err(Unread::TimedOut) if share.is_some() => return Ok(Learned::Later),
            // As the pages were never read: it is not tried again until the file changes.
            Err(_) => index.add_unread(id)?,
        }
        Ok(Learned::Kept)
    }

    /// Read a file of plain text or small markup in this process; `None` for one that is
    /// for a helper.
    fn read_here(
        &self,
        file: &Asked<'_>,
        stop: &dyn Fn() -> bool,
        take: &mut dyn FnMut(&str) -> bool,
    ) -> Option<Result<(), Unread>> {
        let kind = Kind::of(file.path)?;
        let here = match kind {
            Kind::Text => true,
            Kind::Markup => file.size <= MARKUP_HERE,
            _ => false,
        };
        if !here || file.server.is_some() {
            return None;
        }
        let crate::Open {
            file: mut f, meta, ..
        } = match crate::open_local(file.path)? {
            Ok(f) => f,
            Err(r) => return Some(Err(Unread::Refused(r))),
        };
        let mut stopped = false;
        let mut too_long = false;
        let read = BUFFER.with_borrow_mut(|buf| {
            if kind == Kind::Markup {
                buf.clear();
                // Not grown to twice the size as it is read; one more byte finds the end.
                buf.reserve_exact(meta.len().min(MARKUP_HERE) as usize + 1);
                // It may have grown since, and may still be growing.
                f.take(MARKUP_HERE + 1).read_to_end(buf)?;
                too_long = buf.len() as u64 > MARKUP_HERE;
                if too_long {
                    return Ok(());
                }
                let mut out = Sink::new(self.pool.config().setup.limits.max_text);
                crate::guarded(|| plain::markup(buf, &mut out))?;
                take(&out.finish().text);
                return Ok(());
            }
            plain::stream(&mut f, meta.len(), buf, &mut |piece| {
                stopped = stop();
                !stopped && take(piece)
            })
        });
        if too_long {
            return None;
        }
        Some(match read {
            Ok(()) if stopped => Err(Unread::Stopped),
            read => read.map_err(Unread::Refused),
        })
    }

    fn kept(&self, key: u64, file: &Asked<'_>) -> Option<Kept> {
        let seen = self.seen.lock().unwrap();
        let s = seen.get(&key)?;
        ((s.size, s.modified) == (file.size, file.modified)).then(|| s.kept.clone())
    }

    fn keep_refusal(&self, key: u64, file: &Asked<'_>, r: &Refusal) {
        if !r.may_pass() {
            self.keep(key, file, Kept::Refused(r.clone()));
        }
    }

    fn keep(&self, key: u64, file: &Asked<'_>, kept: Kept) {
        let mut seen = self.seen.lock().unwrap();
        if seen.len() < KEEP_FILES || seen.contains_key(&key) {
            let now = Seen {
                size: file.size,
                modified: file.modified,
                kept,
            };
            seen.insert(key, now);
        }
    }

    fn put(&self, text: &str) -> Option<TextRef> {
        let store = self.store.as_ref()?;
        if store.bytes_on_disk() >= self.keep_bytes {
            return None;
        }
        store.put(text).ok()
    }

    /// No search reads for now: let go of what only makes the next read quicker.
    pub fn rest(&self) {
        if let Some(s) = &self.store {
            s.rest();
        }
    }

    /// Whether `path`, as it is now, hung or crashed a helper.
    pub fn broke(&self, path: &Path) -> bool {
        let Some((version, _)) = self.skips.lock().unwrap().failed(path) else {
            return false;
        };
        std::fs::metadata(path).is_ok_and(|m| Version::of(&m) == version)
    }

    /// Save the skip list, if it has a file.
    pub fn save_skips(&self) -> io::Result<()> {
        self.skips.lock().unwrap().save()
    }

    /// Files whose text the session keeps.
    pub fn texts_kept(&self) -> usize {
        self.seen
            .lock()
            .unwrap()
            .values()
            .filter(|s| matches!(s.kept, Kept::Text(..)))
            .count()
    }
}
