//! Keeps the index of words (`content::index`) up to date with the folders the person chose
//! (`appcore::inside`), on a thread of its own in the background.
//!
//! It works in passes. A pass lists the chosen folders' files from the index of names, which
//! follows the disk, reads those whose words are not kept, a [`BATCH`] at a time, and has the
//! words of files that are gone or changed dropped. It starts when the choice changes, and when
//! the index of names does, but then only after a rest that goes by how long the last pass took
//! ([`Mind::rest`]): a disk where something always changes costs little. A file that always
//! changes is read less and less often ([`Busy`]).
//!
//! It makes way: at a low priority, with half as many readers as a search has (but on a share,
//! whose own limit on what is asked of it at once holds for both, and on a hard drive, which one
//! reader keeps busy), not while a search reads files, and not while battery saver is on.
//!
//! Scanned pages, which take a second or so each, are read once every other file is, by one helper
//! at a time, the newest documents first ([`Scanning`]).
//!
//! What it read is written after half a minute (`Index::add`) and as the program ends
//! ([`Keeper::finish`]), and the windows are told, as their searches find it then.

use std::collections::HashMap;
use std::io;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use appcore::inside::{Chosen, Doing, Folder, Found, Group, Language, Model, Report, UNREAD_NAMED};
use content::index::{Id, Index, Words};
use content::pool::{Config, Pool};
use content::session::{Learned, Scanner};
use content::skip::SkipList;
use engine::{Engine, Status, WeakEngine};

use super::models::Models;
use super::Reader;

/// Files read between two looks at the index of names.
const BATCH: usize = if cfg!(test) { 10 } else { 10_000 };
/// How many of them are of a folder whose server did not answer, to see whether it does again.
const PROBES: usize = BATCH.isqrt() / 2;
/// How many times as long as a pass took it rests, and the least.
const REST: u32 = 50;
const REST_LEAST: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 10 });
/// The most it rests for the time that files took to read, which the next pass does not repeat as
/// it does the listing.
const REST_READ_MOST: Duration = Duration::from_secs(60);
/// The least of it while there are no names yet: they may be read any moment.
const REST_NAMELESS: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 1 });
/// Until a share that does not answer is tried again, or a disk that is full, and files that
/// could not be read: those each time after twice as long, up to the most.
const TRY_AGAIN: Duration = Duration::from_secs(300);
const TRY_AGAIN_MOST: Duration = Duration::from_secs(4 * 3600);
/// The longest until a file that always changes is read again; or, where it takes long to read,
/// this many times as long as that.
const BUSY_MOST: Duration = Duration::from_secs(300);
const BUSY_REST: u32 = 1000;
/// Only a file changed fewer seconds ago when it is read may be one.
const BUSY_WITHIN: i64 = 3600;
/// A file changed fewer seconds ago may still be being written.
const SETTLES: i64 = 3;
/// The file beside the index for `Mind::dropped_for`.
const DROPPED_FOR: &str = "chosen";
/// How long scanned pages are read before the folders are looked at again, for files that are
/// quicker to read.
const SCAN_FOR: Duration = Duration::from_secs(60);
/// So many documents in a row whose scanned pages could not be read now: it is not their fault.
const SCANS_FAIL: usize = 5;
/// Until battery saver is looked at again.
const SAVER: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub(super) struct Keeper(Arc<Shared>);

struct Shared {
    reader: Arc<Reader>,
    engine: WeakEngine,
    /// The index's folder.
    dir: PathBuf,
    asked: Mutex<Asked>,
    /// Counts the changes of `asked` that a pass is to stop for.
    changed: AtomicU64,
    wake: Condvar,
    now: Mutex<Now>,
    /// Whether battery saver is on.
    saver: fn() -> bool,
    /// The program ends: nothing more is read.
    closing: AtomicBool,
    /// What the windows were last told of (`Index::changes`).
    told: AtomicU64,
    scans: Scanning,
}

/// What reads scanned pages.
pub(super) struct Scanning {
    models: Arc<Models>,
    /// The documents it hung or crashed on.
    skips: PathBuf,
    /// The helpers, for the models there are.
    scanner: Mutex<Option<Arc<Scanner>>>,
}

impl Scanning {
    pub fn new(models: Models, skips: PathBuf) -> Scanning {
        Scanning {
            models: Arc::new(models),
            skips,
            scanner: Mutex::default(),
        }
    }

    /// The helpers that read with those of `models` that are here, if any is.
    fn scanner(&self, models: &[&'static Language]) -> Option<Arc<Scanner>> {
        let here = models.iter().filter(|l| self.models.here(l));
        let here: Vec<&Language> = here.copied().collect();
        let mut scanner = self.scanner.lock().unwrap();
        if here.is_empty() {
            *scanner = None;
            return None;
        }
        let names: Vec<&str> = here.iter().map(|l| l.model).collect();
        let names = names.join("+");
        // Another file under the same name, put there by hand, reads otherwise.
        let size = |l: &&Language| std::fs::metadata(self.models.path(l)).map_or(0, |m| m.len());
        let sizes = here.iter().map(size).flat_map(u64::to_le_bytes);
        let by = names.bytes().chain(sizes).chain([dizzy_ocr::VERSION]);
        let by = oskit::fnv1a(by).max(1);
        if scanner.as_ref().is_none_or(|s| s.by != by) {
            let mut config = Config::new(std::env::current_exe().ok()?);
            config.prefix = dizzy_ocr::prefix(&self.models.dir, &names);
            config.helpers = 1;
            config.alone = true;
            config.setup.background = true;
            *scanner = Some(Arc::new(Scanner {
                pool: Pool::new(config),
                skips: Mutex::new(SkipList::open(&self.skips)),
                by,
            }));
        }
        scanner.clone()
    }
}

/// What is asked of the thread.
#[derive(Clone, Default)]
struct Asked {
    chosen: Chosen,
    /// Folders that are not on, whose files are to be counted.
    counted: Vec<PathBuf>,
    /// Drop everything.
    clear: bool,
    /// The index of names changed.
    names: bool,
}

#[derive(Default)]
struct Now {
    report: Report,
    /// The change (`Shared::changed`) that this is about.
    answers: u64,
    /// Since when files are being read, and how many were.
    reading: Option<(Instant, u64)>,
    /// They are read for their scanned pages.
    scanning: bool,
}

/// What the thread goes by from one pass to the next.
struct Mind {
    /// Drop everything.
    clear: bool,
    /// The choice for which what is not chosen was last dropped, kept beside the index: when it
    /// is another now, words of files no longer chosen may be there still.
    dropped_for: Option<String>,
    put_off: PutOff,
    busy: Busy,
    /// When the first of those is to be read again.
    busy_until: Option<Instant>,
    /// The files whose words stay though the index of names has not got them: while a folder
    /// that is chosen is not there, they may be of it.
    held: Option<Vec<Id>>,
    /// How long was waited after words last could not be kept, until they are again.
    failed: Option<Duration>,
    /// How long the last listing took, and reading files since the last rest.
    listed: Duration,
    read: Duration,
}

/// Files read shortly after they changed. One that changes again at once, such as a log that is
/// written all the time, waits: twice as long each time.
#[derive(Default)]
struct Busy {
    /// By the hash of its path, when it was read and how long it waits from then.
    files: HashMap<u64, (Instant, Duration)>,
    /// Those read since the last rest, and how long each took.
    read: Vec<(u64, Duration)>,
}

/// How far the index of names can be gone by.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Names {
    /// They are being read for the first time, or no more.
    Missing,
    /// As they were saved: they lack what is new.
    Saved,
    /// They may lack some for good: following the disk failed, or a new choice of folders.
    Partly,
    /// As up to date with the disk as they will be.
    Whole,
}

/// What a pass leaves to do.
enum Next {
    /// Another pass, at once.
    Again,
    /// Another once this one is rested from.
    Soon,
    /// Nothing until something changes.
    Rest,
    /// Nothing until there are names.
    Names,
    /// Another try after this long.
    After(Duration),
    /// Nothing while battery saver is on.
    Saver,
}

struct ToRead {
    /// Its folder's place in the report.
    folder: usize,
    /// That folder is on a share, whose server did not answer when last asked.
    share: bool,
    away: bool,
    path: PathBuf,
    size: u64,
    modified: i64,
    id: Id,
}

impl ToRead {
    fn new(
        folder: usize,
        share: bool,
        away: bool,
        path: &Path,
        size: u64,
        modified: i64,
        id: Id,
    ) -> ToRead {
        ToRead {
            folder,
            share,
            away,
            path: path.to_path_buf(),
            size,
            modified,
            id,
        }
    }
}

/// Files that could not be read lately, and why.
struct PutOff {
    since: Instant,
    /// Until they are tried again.
    wait: Duration,
    files: HashMap<Id, Learned>,
}

impl Keeper {
    pub fn start(
        engine: WeakEngine,
        reader: Arc<Reader>,
        dir: PathBuf,
        chosen: Chosen,
        saver: fn() -> bool,
        scans: Scanning,
    ) -> Keeper {
        let keeper = Keeper(Arc::new(Shared {
            reader,
            engine,
            dir,
            asked: Mutex::new(Asked {
                chosen,
                ..Asked::default()
            }),
            changed: AtomicU64::new(1),
            wake: Condvar::new(),
            now: Mutex::default(),
            saver,
            closing: AtomicBool::new(false),
            // Told once it is open, too: a window may have searched before.
            told: AtomicU64::new(u64::MAX),
            scans,
        }));
        let shared = keeper.0.clone();
        oskit::spawn("inside", move || shared.run());
        keeper
    }

    pub fn chosen(&self) -> Chosen {
        self.0.asked.lock().unwrap().chosen.clone()
    }

    /// Keep these folders' files, and forget the others'.
    pub fn choose(&self, chosen: Chosen) {
        if !chosen.any_on() {
            return self.clear(chosen);
        }
        self.0.scans.models.try_again();
        self.0.ask(|a| a.chosen = chosen);
    }

    /// Fetch the models that could not be fetched.
    pub fn fetch_again(&self) {
        self.0.scans.models.try_again();
        self.0.ask(|_| ());
    }

    /// Forget every file, with no folder chosen.
    pub fn clear(&self, chosen: Chosen) {
        self.0.ask(|a| {
            a.chosen = chosen;
            a.clear = true;
        });
        // At once, too: the thread may be held up by a file or a share. It clears again what was
        // being added.
        let reader = self.0.reader.clone();
        oskit::spawn("inside-clear", move || {
            reader.index.get().inspect(|i| i.clear());
        });
    }

    /// The program ends: stop reading, and write the words of what was read.
    pub fn finish(&self) {
        self.0.closing.store(true, Relaxed);
        self.0.ask(|_| ());
        // From here, as a reader may be held up by a file or a share.
        if let Some(index) = self.0.reader.index.get() {
            // Else those files are read again.
            let _ = index.close();
        }
    }

    /// Count these folders' files too, though they are not chosen.
    pub fn count(&self, folders: Vec<PathBuf>) {
        let mut asked = self.0.asked.lock().unwrap();
        let more = folders.iter().any(|f| !asked.counted.contains(f));
        asked.counted = folders;
        drop(asked);
        if more {
            self.0.ask(|_| ());
        }
    }

    /// The index of names changed.
    pub fn names_changed(&self) {
        self.0.asked.lock().unwrap().names = true;
        self.0.wake.notify_all();
    }

    pub fn report(&self) -> Report {
        let now = self.0.now.lock().unwrap();
        let (mut report, reading) = (now.report.clone(), now.reading);
        if now.answers != self.0.changed.load(Relaxed) {
            report.doing = Doing::Counting;
        }
        drop(now);
        let chosen = self.chosen();
        let (scans, scanned) = report.scans(&chosen);
        let left = match &mut report.doing {
            Doing::Reading(left) => {
                let on = |f: &&Found| chosen.folders.iter().any(|c| c.on && c.path == f.path);
                let to_read = report.folders.iter().filter(on);
                let to_read = to_read.map(|f| f.files.saturating_sub(f.ready + f.online));
                Some((left, to_read.sum(), 20))
            }
            Doing::Scanning(left) => Some((left, scans.saturating_sub(scanned), 5)),
            _ => None,
        };
        if let (Some((left, to_read, least)), Some((since, read))) = (left, reading) {
            let took = since.elapsed();
            // Before that, a guess is worth little.
            if read >= least && took >= Duration::from_secs(5) {
                *left = Some(took.mul_f64(to_read as f64 / read as f64));
            }
        }
        if chosen.scans.on && chosen.any_on() {
            let models = chosen.scans.models().into_iter();
            let of = |l| (l, self.0.scans.models.of(l));
            report.models = models.map(of).collect::<Vec<(_, Model)>>();
        }
        report
    }
}

impl Shared {
    fn ask(&self, change: impl FnOnce(&mut Asked)) {
        let mut asked = self.asked.lock().unwrap();
        change(&mut asked);
        self.changed.fetch_add(1, Relaxed);
        self.wake.notify_all();
    }

    fn tell(&self, change: impl FnOnce(&mut Now)) {
        change(&mut self.now.lock().unwrap());
    }

    /// Have the windows look again, if a search finds others in `index` than when they were last
    /// told.
    fn tell_windows(&self, index: &Index) {
        let now = index.changes();
        if self.told.swap(now, Relaxed) != now {
            super::WRITTEN.send(());
        }
    }

    /// Whether what a pass set out to do for the change `changed` is asked for no more.
    fn stopped(&self, changed: u64) -> bool {
        self.changed.load(Relaxed) != changed || self.closing.load(Relaxed)
    }

    fn run(self: Arc<Self>) {
        engine::lower_this_thread(false);
        let mut answered = 0;
        let mut mind = Mind::new(std::fs::read_to_string(self.dir.join(DROPPED_FOR)).ok());
        let (mut rested, mut again, mut paused) = (Instant::now(), None, false);
        loop {
            let (asked, changed) = self.wait(answered, rested, again);
            let Some(engine) = self.engine.upgrade() else {
                return;
            };
            if self.closing.load(Relaxed) {
                return;
            }
            if paused && changed == answered && (self.saver)() {
                again = Some(Instant::now() + SAVER);
                continue;
            }
            mind.clear |= asked.clear;
            let put_off = &mut mind.put_off;
            if changed != answered {
                put_off.wait = TRY_AGAIN;
            } else if !put_off.files.is_empty() && put_off.since.elapsed() >= put_off.wait {
                put_off.files.clear();
                put_off.wait = (put_off.wait * 2).min(TRY_AGAIN_MOST);
            }
            if put_off.files.is_empty() {
                put_off.since = Instant::now();
            }
            // One that panics, which the crash log has, is tried again as one that fails.
            let pass = || self.pass(engine, &asked, changed, &mut mind);
            let next = catch_unwind(AssertUnwindSafe(pass));
            // One cut short by the end of the program did not fail.
            if self.closing.load(Relaxed) {
                return;
            }
            let next = next.unwrap_or_else(|_| Err(io::Error::other("reading them failed")));
            answered = changed;
            if let Some(index) = self.reader.index.get() {
                self.tell_windows(index);
            }
            let least = match next {
                Ok(Next::Names) => REST_NAMELESS,
                _ => REST_LEAST,
            };
            let rest = mind.rest(least);
            rested = Instant::now() + rest;
            let next = next.unwrap_or_else(|e| {
                // They are to be read again as soon as that is worth anything.
                mind.busy.read.clear();
                let why = match e.kind() {
                    io::ErrorKind::WouldBlock => "Another copy of Dizzy Spell keeps them.".into(),
                    _ => format!("They cannot be kept: {e}."),
                };
                self.tell(|n| {
                    n.answers = changed;
                    n.report.problem = Some(why);
                    n.report.doing = Doing::Nothing;
                });
                match e.kind() {
                    // It may be about to end.
                    io::ErrorKind::WouldBlock => Next::After(REST_LEAST),
                    _ => {
                        let wait = mind.fail();
                        // Nor does a change on disk bring it back sooner.
                        rested += wait;
                        Next::After(wait)
                    }
                }
            });
            paused = matches!(next, Next::Saver);
            let put_off = &mind.put_off;
            again = match next {
                Next::Again => Some(Instant::now()),
                Next::Soon => Some(rested),
                Next::Saver => Some(Instant::now() + SAVER),
                Next::After(d) => Some(Instant::now() + d),
                Next::Rest | Next::Names => {
                    let put_off = (!put_off.files.is_empty()).then(|| put_off.since + put_off.wait);
                    put_off.into_iter().chain(mind.busy_until).min()
                }
            };
            if !matches!(next, Next::Again) {
                self.tell(|n| n.reading = None);
                mind.read = Duration::ZERO;
                mind.busy.rest(rest);
            }
        }
    }

    /// Wait for something to do: what is asked now, and the number of its last change.
    fn wait(&self, answered: u64, rested: Instant, again: Option<Instant>) -> (Asked, u64) {
        let mut asked = self.asked.lock().unwrap();
        loop {
            let now = Instant::now();
            // With nothing chosen there may still be words to drop, or files to count.
            let kept = asked.chosen.any_on() || self.reader.index.get().is_some();
            let until = match asked.names && (kept || !asked.counted.is_empty()) {
                true => Some(again.map_or(rested, |a| a.min(rested))),
                false => again,
            };
            let changed = self.changed.load(Relaxed);
            if changed != answered || until.is_some_and(|u| u <= now) {
                let all = asked.clone();
                (asked.names, asked.clear) = (false, false);
                return (all, changed);
            }
            asked = match until {
                Some(u) => self.wake.wait_timeout(asked, u - now).unwrap().0,
                None => self.wake.wait(asked).unwrap(),
            };
        }
    }

    fn pass(
        self: &Arc<Self>,
        engine: Engine,
        asked: &Asked,
        changed: u64,
        mind: &mut Mind,
    ) -> io::Result<Next> {
        // Not made for someone who chose nothing.
        let index = match asked.chosen.any_on() || self.dir.join("key").exists() {
            true => Some(self.reader.index(&self.dir)?),
            false => None,
        };
        if let Some(index) = index.filter(|_| mind.clear) {
            index.clear();
        }
        mind.clear = false;
        let began = Instant::now();
        let put_off = &mut mind.put_off;
        let stopped = || self.stopped(changed);
        let scanner = asked.chosen.scans.on.then(|| {
            let models = asked.chosen.scans.models();
            // Weak: the program may end before it has come.
            let shared = Arc::downgrade(self);
            let again = move || {
                if let Some(shared) = shared.upgrade() {
                    shared.ask(|_| ());
                }
            };
            if asked.chosen.any_on() {
                self.scans.models.get(&models, again);
            }
            self.scans.scanner(&models)
        });
        let scanner = scanner.flatten();
        if let Some(index) = index {
            index.scans_by(scanner.as_ref().map_or(0, |s| s.by));
        }
        let known = index.map(|i| i.files());
        let names = names(&engine);
        let mut found = Vec::new();
        let (mut to_read, mut current) = (Vec::new(), Vec::new());
        let mut scans: Vec<ToRead> = Vec::new();
        let now = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs()) as i64;
        let mut fresh = false;
        mind.busy_until = None;
        // A chosen folder that is not there.
        let mut gone = false;
        let chosen = &asked.chosen.folders;
        let counted = asked.counted.iter();
        let counted = counted.filter(|p| !chosen.iter().any(|f| f.path == **p));
        let counted: Vec<Folder> = counted.cloned().map(Folder::new).collect();
        for folder in chosen.iter().chain(&counted) {
            if !folder.on && !asked.counted.contains(&folder.path) {
                continue;
            }
            let mut f = Found {
                path: folder.path.clone(),
                away: self.reader.is_down(&folder.path),
                ..Found::default()
            };
            let away = f.away;
            let share = self.reader.server_of(&folder.path).is_some();
            // With one that is away, the folders after it are still to have their turn.
            let most = match away {
                true => (to_read.len() + PROBES).min(BATCH),
                false => BATCH,
            };
            each_file(
                &engine,
                folder,
                &asked.chosen,
                &mut |path, size, modified| {
                    // The person was not asked about reading that share.
                    if !share && self.reader.server_of(path).is_some() {
                        f.on_shares += 1;
                        return !stopped();
                    }
                    f.files += 1;
                    f.bytes += size;
                    if !folder.on {
                        return !stopped();
                    }
                    let id = Id::of(path, size, modified);
                    current.push(id);
                    if known.as_ref().is_some_and(|k| k.scans(id)) {
                        f.scans += 1;
                        let read = scanner.as_ref().map(|s| id.scanned(s.by));
                        current.extend(read);
                        let has = |id| known.as_ref().is_some_and(|k| k.has(id));
                        if let Some(id) = read {
                            if has(id) {
                                f.scanned += 1;
                            } else if !away && !put_off.files.contains_key(&id) {
                                let folder = found.len();
                                scans.push(ToRead::new(
                                    folder, share, away, path, size, modified, id,
                                ));
                            }
                        }
                    }
                    if known.as_ref().is_some_and(|k| k.has(id)) {
                        f.ready += 1;
                        if known.as_ref().is_some_and(|k| k.unread(id)) {
                            f.unread += 1;
                            if f.unread_first.len() < UNREAD_NAMED {
                                f.unread_first.push(path.to_path_buf());
                            }
                        }
                    } else if let Some(why) = put_off.files.get(&id) {
                        f.online += u64::from(*why == Learned::Online);
                    } else if let Some(until) = mind.busy.until(path) {
                        mind.busy_until = mind.busy_until.into_iter().chain([until]).min();
                    } else if (0..SETTLES).contains(&(now - modified)) {
                        fresh = true;
                    } else if to_read.len() < most {
                        let folder = found.len();
                        to_read.push(ToRead::new(folder, share, away, path, size, modified, id));
                    }
                    !stopped()
                },
            );
            if stopped() {
                return Ok(Next::Again);
            }
            let none = f.files + f.on_shares == 0;
            // Its drive may be unplugged. Nothing asks a share, which may never answer.
            f.gone = none && !share && std::fs::symlink_metadata(&folder.path).is_err();
            f.not_searched = none && !f.gone && !super::searched(&engine, &folder.path);
            gone |= f.gone && folder.on;
            found.push(f);
        }
        drop(known);
        mind.listed = began.elapsed();
        // As they were before the files were listed or after, whichever says less.
        let names = names.min(self::names(&engine));
        let ready = names >= Names::Partly;
        let saver = (self.saver)();
        self.tell(|n| {
            n.answers = changed;
            n.report.folders = found;
            n.report.bytes = index.map_or(0, |i| i.bytes());
            n.report.problem = None;
            n.report.doing = match () {
                _ if to_read.is_empty() && scans.is_empty() && names != Names::Missing => {
                    Doing::Nothing
                }
                _ if !ready => Doing::WaitingForNames,
                _ if saver => Doing::Paused,
                _ if to_read.is_empty() => Doing::Scanning(None),
                _ => Doing::Reading(None),
            };
        });
        let rest = match names {
            Names::Missing => Next::Names,
            _ if fresh => Next::Soon,
            _ => Next::Rest,
        };
        let Some(index) = index else {
            return Ok(rest);
        };
        let choice = asked.chosen.to_text();
        let changed = mind.dropped_for.as_ref() != Some(&choice);
        // Names as they were saved may lack files that are there and chosen. Those are read again:
        // better than to keep words of a folder that was turned off.
        if names == Names::Whole || changed && names != Names::Missing {
            current.sort_unstable();
            let has = |ids: &[Id], id: Id| ids.binary_search(&id).is_ok();
            // On Linux the files of a drive that is unplugged leave the index of names, and what
            // is kept does not say which are whose: all there was stays until it is back. Not
            // past another choice, which may have turned the folder off.
            if !gone || changed {
                mind.held = None;
            } else if mind.held.is_none() {
                let mut held: Vec<Id> = index.files().ids().collect();
                held.retain(|id| !has(&current, *id));
                held.sort_unstable();
                mind.held = Some(held);
            }
            let held = mind.held.as_deref().unwrap_or_default();
            index.tidy(&|id| has(&current, id) || has(held, id), changed)?;
            if changed {
                std::fs::write(self.dir.join(DROPPED_FOR), &choice)?;
                mind.dropped_for = Some(choice);
            }
        }
        drop(current);
        self.tell(|n| n.report.bytes = index.bytes());
        if to_read.is_empty() && scans.is_empty() || !ready {
            return Ok(rest);
        }
        if saver {
            return Ok(Next::Saver);
        }
        if mind.failed.is_some() {
            index.try_disk()?;
        }
        // Each kind takes its own time.
        let scanning = to_read.is_empty();
        self.tell(|n| {
            let of_this = n.reading.filter(|_| n.scanning == scanning);
            n.scanning = scanning;
            n.reading = of_this.or(Some((Instant::now(), 0)));
        });
        // Reading takes long, and holds up neither closing nor what the engine does then.
        drop(engine);
        if let Some(scanner) = scanner.filter(|_| scanning) {
            // The newest are the likeliest to be looked for.
            scans.sort_by_key(|f| std::cmp::Reverse(f.modified));
            let read = self.read_scans(index, &scanner, &scans, put_off, &stopped);
            index.flush()?;
            mind.failed = None;
            return read.map(|()| Next::Again);
        }
        let began = Instant::now();
        let read = self.read(index, &to_read, put_off, &mut mind.busy, &stopped);
        let written = index.flush();
        mind.read += began.elapsed();
        written?;
        mind.failed = None;
        self.reader.session.rest();
        let Read { on, down } = read?;
        if on || !down {
            return Ok(Next::Again);
        }
        self.tell(|n| {
            n.report.doing = Doing::Nothing;
            let folders = n.report.folders.iter_mut();
            folders.for_each(|f| f.away = self.reader.is_down(&f.path));
        });
        Ok(Next::After(TRY_AGAIN))
    }

    /// Read documents' scanned pages and have the index keep their words, for a while. Each that is
    /// not read then is put off, or is there the next time.
    fn read_scans(
        &self,
        index: &Index,
        scanner: &Scanner,
        files: &[ToRead],
        put_off: &mut PutOff,
        stopped: &dyn Fn() -> bool,
    ) -> io::Result<()> {
        let began = Instant::now();
        let mut words = Words::default();
        let mut failed = 0;
        for (i, f) in files.iter().enumerate() {
            while self.reader.searching() && !stopped() {
                std::thread::sleep(Duration::from_millis(50));
            }
            if stopped() || (self.saver)() || began.elapsed() >= SCAN_FOR {
                return Ok(());
            }
            let got = self.reader.asked(&f.path, f.size, f.modified, |file| {
                let session = &self.reader.session;
                session.learn_scans(index, scanner, file, &mut words, stopped)
            })?;
            self.tell_windows(index);
            if stopped() {
                return Ok(());
            }
            if got == Learned::Kept {
                failed = 0;
                self.tell(|n| {
                    n.report.folders[f.folder].scanned += 1;
                    if let Some((_, read)) = &mut n.reading {
                        *read += 1;
                    }
                });
                continue;
            }
            put_off.files.insert(f.id, got);
            failed += 1;
            if failed == SCANS_FAIL {
                let rest = files[i + 1..].iter().map(|f| (f.id, got));
                put_off.files.extend(rest);
                return Ok(());
            }
        }
        Ok(())
    }

    /// Read files and have the index keep their words, until all are read, `stopped`, or battery
    /// saver goes on.
    fn read(
        &self,
        index: &Index,
        files: &[ToRead],
        put_off: &mut PutOff,
        busy: &mut Busy,
        stopped: &(dyn Fn() -> bool + Sync),
    ) -> io::Result<Read> {
        let few = self.reader.session.learners();
        let sets = sets(files, few, &|p| self.reader.server_of(p).is_some(), &|p| {
            engine::on_spinning_disk(p) == Some(true)
        });
        let (put_off, busy) = (Mutex::new(put_off), Mutex::new(busy));
        let failed = Mutex::new(None);
        let (on, down) = (AtomicBool::new(false), AtomicBool::new(false));
        for Set {
            files,
            readers,
            spinning,
        } in sets
        {
            let next = AtomicUsize::new(0);
            let stop = || stopped() || failed.lock().unwrap().is_some();
            let read = || {
                engine::lower_this_thread(spinning);
                let mut words = Words::default();
                while let Some(f) = files.get(next.fetch_add(1, Relaxed)) {
                    while self.reader.searching() && !stop() {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    if stop() || (self.saver)() {
                        return;
                    }
                    // It was mounted there since, and the person was not asked about it.
                    if !f.share && self.reader.server_of(&f.path).is_some() {
                        put_off.lock().unwrap().files.insert(f.id, Learned::Later);
                        continue;
                    }
                    let began = Instant::now();
                    let learn = || {
                        let (reader, words) = (&self.reader, &mut words);
                        reader.learn(index, &f.path, f.size, f.modified, words, &stop)
                    };
                    // One whose text makes the reader panic does not end the reading of the
                    // others: it is put off.
                    let got = catch_unwind(AssertUnwindSafe(learn)).unwrap_or_else(|_| {
                        words = Words::default();
                        Ok(Learned::Later)
                    });
                    busy.lock().unwrap().was_read(f, began.elapsed());
                    self.tell_windows(index);
                    match got {
                        _ if stopped() => return,
                        Ok(Learned::Kept) => on.store(true, Relaxed),
                        // They are read once it answers.
                        Ok(_) if self.reader.is_down(&f.path) => {
                            down.store(true, Relaxed);
                            on.fetch_or(!f.away, Relaxed);
                        }
                        Ok(why) => drop(put_off.lock().unwrap().files.insert(f.id, why)),
                        Err(e) => {
                            failed.lock().unwrap().get_or_insert(e);
                            return;
                        }
                    }
                    self.tell(|n| {
                        let of = &mut n.report.folders[f.folder];
                        match got {
                            Ok(Learned::Kept) => of.ready += 1,
                            Ok(Learned::Online) => of.online += 1,
                            _ => {}
                        }
                        if let Some((_, read)) = &mut n.reading {
                            *read += 1;
                        }
                    });
                }
            };
            std::thread::scope(|s| {
                for _ in 0..readers.min(files.len()) {
                    s.spawn(read);
                }
            });
        }
        let failed = failed.into_inner().unwrap();
        let read = Read {
            on: on.into_inner(),
            down: down.into_inner(),
        };
        failed.map_or(Ok(read), Err)
    }
}

/// Files to read in one go, and how.
struct Set<'a> {
    files: Vec<&'a ToRead>,
    /// How many at once.
    readers: usize,
    /// They are on a hard drive.
    spinning: bool,
}

/// `files` by where they are: one at a time on a hard drive, where several readers would only
/// have its head go back and forth, and in the background, as names are read there.
fn sets<'a>(
    files: &'a [ToRead],
    few: usize,
    shared: &dyn Fn(&Path) -> bool,
    spinning: &dyn Fn(&Path) -> bool,
) -> [Set<'a>; 3] {
    let set = |readers, spinning| Set {
        files: Vec::new(),
        readers,
        spinning,
    };
    let [mut here, mut there, mut away] = [
        set(few, false),
        set(1, true),
        set(content::pool::SHARE_AT_ONCE, false),
    ];
    // Asked once a folder: the files of one are next to each other, on one disk nearly always.
    let mut last = None;
    for f in files {
        if shared(&f.path) {
            away.files.push(f);
            continue;
        }
        let turns = match last {
            Some((folder, turns)) if folder == f.folder => turns,
            _ => spinning(&f.path),
        };
        last = Some((f.folder, turns));
        let set = if turns { &mut there } else { &mut here };
        set.files.push(f);
    }
    [here, there, away]
}

impl Mind {
    fn new(dropped_for: Option<String>) -> Mind {
        Mind {
            clear: false,
            dropped_for,
            put_off: PutOff {
                since: Instant::now(),
                wait: TRY_AGAIN,
                files: HashMap::new(),
            },
            busy: Busy::default(),
            busy_until: None,
            held: None,
            failed: None,
            listed: Duration::ZERO,
            read: Duration::ZERO,
        }
    }

    /// The words could not be kept: how long to wait before the next try.
    fn fail(&mut self) -> Duration {
        let last = self.failed.map(|w| (w * 2).min(TRY_AGAIN_MOST));
        *self.failed.insert(last.unwrap_or(TRY_AGAIN))
    }

    /// How long to rest from the last pass, and at `least`.
    fn rest(&self, least: Duration) -> Duration {
        let all = REST * (self.listed + self.read);
        let listed = REST * self.listed;
        listed.max(all.min(REST_READ_MOST)).max(least)
    }
}

impl Busy {
    fn of(path: &Path) -> u64 {
        oskit::fnv1a(path.as_os_str().as_encoded_bytes().iter().copied())
    }

    /// Until when a file that changed waits; `None` for one to be read now.
    fn until(&self, path: &Path) -> Option<Instant> {
        // Hardly ever are there any.
        if self.files.is_empty() {
            return None;
        }
        let (read, wait) = self.files.get(&Busy::of(path))?;
        Some(*read + *wait).filter(|until| *until > Instant::now())
    }

    fn was_read(&mut self, f: &ToRead, took: Duration) {
        let now = std::time::UNIX_EPOCH.elapsed().map_or(0, |d| d.as_secs()) as i64;
        if now - f.modified < BUSY_WITHIN && self.read.len() < BATCH {
            self.read.push((Busy::of(&f.path), took));
        }
    }

    /// The keeper rests, for so long: what was read since the last time waits from now, longer
    /// where it had to before.
    fn rest(&mut self, rest: Duration) {
        let now = Instant::now();
        // One that did not change in as long again is left in peace.
        self.files.retain(|_, (read, wait)| now < *read + 2 * *wait);
        for (path, took) in self.read.drain(..) {
            let least = rest.max(REST * took);
            let most = BUSY_MOST.max(BUSY_REST * took);
            let again = self.files.get(&path).map_or(least, |(_, wait)| 2 * *wait);
            self.files.insert(path, (now, again.max(least).min(most)));
        }
    }
}

/// What reading came to.
struct Read {
    /// The next pass has others to read, or goes about them otherwise.
    on: bool,
    /// A server did not answer.
    down: bool,
}

fn names(engine: &Engine) -> Names {
    if engine.is_shut_down() || !engine.searchable() {
        return Names::Missing;
    }
    match engine.status() {
        Status::Ready { .. } | Status::ReadOnly(_) => Names::Whole,
        Status::Failed(_) => Names::Partly,
        Status::CatchingUp(_) => Names::Saved,
        _ => Names::Missing,
    }
}

/// Every file that `folder` is to have, by the index of names, folder by folder: its path, size
/// and modified time, until `take` says false. Those another of the `chosen` folders decides for
/// are not its.
fn each_file(
    engine: &Engine,
    folder: &Folder,
    chosen: &Chosen,
    take: &mut dyn FnMut(&Path, u64, i64) -> bool,
) {
    let wants = |ext: &&[u8]| {
        let ext = std::str::from_utf8(ext).unwrap_or_default();
        group(ext).is_some_and(|g| folder.wants(ext, g))
    };
    let exts = content::extensions().iter().copied().filter(wants);
    let exts: Vec<&[u8]> = exts.collect();
    let its = |path: &Path| match chosen.decides(path) {
        Some(f) => f.path == folder.path,
        // Not one of them, it is only counted; else it leaves the file out.
        None => !chosen.folders.iter().any(|f| f.path == folder.path),
    };
    engine.files_beneath(&folder.path, &exts, &mut |path, size, modified| {
        !its(path) || take(path, size, modified)
    });
}

/// The group of files with an extension; `None` for those that cannot be read.
pub(super) fn group(ext: &str) -> Option<Group> {
    use content::Kind;
    Some(match Kind::of_ext(ext)? {
        Kind::Text | Kind::Markup => Group::of_text(ext),
        _ => Group::Documents,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use content::pool::{Config, Pool};
    use content::session::Session;
    use content::skip::SkipList;
    use engine::{Query, Recalled, Sort, TextSource};

    /// A folder with files, an engine that searches it, and a keeper with its own folder.
    struct Kept {
        dir: testkit::TempDir,
        engine: Engine,
        reader: Arc<Reader>,
        keeper: Keeper,
    }

    impl Kept {
        fn new(files: &[(&str, &str)], saver: fn() -> bool) -> Kept {
            let dir = testkit::TempDir::new();
            for (name, text) in files {
                write(&dir.join("files").join(name), text, 100);
            }
            let kept = Kept::unlisted(dir, Chosen::default(), saver);
            kept.engine.index_once();
            kept
        }

        /// Without the files' names indexed.
        fn unlisted(dir: testkit::TempDir, chosen: Chosen, saver: fn() -> bool) -> Kept {
            let engine = Engine::new(vec![dir.join("files")]);
            // Text files need no helper.
            let pool = Pool::new(Config::new("no helper".into()));
            let reader = Arc::new(Reader::new(Session::new(pool, SkipList::in_memory(), None)));
            let words = dir.join("words");
            let fetch = |_: &Language, _: &Path| Err("no network in tests".into());
            let scans = Scanning::new(Models::new(dir.join("models"), fetch), dir.join("skips"));
            let (weak, reader_) = (engine.downgrade(), reader.clone());
            let keeper = Keeper::start(weak, reader_, words, chosen, saver, scans);
            Kept {
                dir,
                engine,
                reader,
                keeper,
            }
        }

        fn folder(&self, name: &str) -> Folder {
            Folder {
                on: true,
                ..Folder::new(self.dir.join("files").join(name))
            }
        }

        /// Have a folder be one of a server called `nas`.
        #[cfg(target_os = "linux")]
        fn mount(&self, name: &str) {
            let at = self.folder(name).path;
            let mounts = format!("36 35 0:98 / {} rw - cifs //nas/docs rw\n", at.display());
            // Not looked up again for an hour.
            let at = Instant::now() + Duration::from_secs(3600);
            let mounts = (at, engine::Shares::parse(&mounts));
            *self.reader.shares.lock().unwrap() = Some(mounts);
        }

        /// The report once it is as `done` says.
        fn once(&self, done: impl Fn(&Report) -> bool) -> Report {
            let began = Instant::now();
            loop {
                let report = self.keeper.report();
                if done(&report) {
                    return report;
                }
                assert!(began.elapsed() < Duration::from_secs(60), "{report:?}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn choose(&self, folders: &[Folder]) -> Report {
            self.keeper.choose(Chosen {
                folders: folders.to_vec(),
                ..Chosen::default()
            });
            self.once(|r| r.doing == Doing::Nothing)
        }

        /// What is known of whether a file holds a word.
        fn told(&self, name: &str, word: &str) -> Recalled {
            let path = self.dir.join("files").join(name);
            let meta = std::fs::metadata(&path).unwrap();
            let rows = self.engine.search_query(Query::default(), Sort::default());
            let row = rows.rows(0, 100).into_iter().find(|r| r.path == path);
            let known = self.reader.recall(&[word.into()], &|| false);
            let id = |modified| self.reader.recall_id(&path, meta.len(), modified);
            known.map_or(Recalled::Unknown, |k| k.of(id(row.unwrap().modified)))
        }
    }

    /// A model that is there has them read, by helpers that these tests have not: put off, all they
    /// had stays findable. With the switch off nothing of them is.
    #[test]
    fn scanned_pages_are_counted_and_found_as_the_models_there_read_them() {
        use appcore::inside::Scans;
        let k = Kept::new(
            &[("a.pdf", "%PDF"), ("b.pdf", "%PDF"), ("c.txt", "plain")],
            || false,
        );
        let models = k.dir.join("models");
        std::fs::create_dir(&models).unwrap();
        let mut chosen = Chosen {
            folders: vec![k.folder("")],
            ..Chosen::default()
        };
        chosen.scans = Scans {
            on: true,
            languages: Scans::start_with(&[]),
        };
        std::fs::write(models.join("eng.traineddata"), "a model").unwrap();
        let ids = ["a.pdf", "b.pdf"].map(|name| {
            let path = k.folder(name).path;
            let row = k.engine.search_query(Query::default(), Sort::default());
            let row = row
                .rows(0, 100)
                .into_iter()
                .find(|r| r.path == path)
                .unwrap();
            Id::of(&path, row.size, row.modified)
        });
        let by = k.keeper.0.scans.scanner(&chosen.scans.models()).unwrap().by;
        {
            // As they were read before: both have scanned pages, and those of one were read.
            let index = Index::open(&k.dir.join("words")).unwrap();
            let mut words = Words::default();
            words.start();
            words.scans = true;
            ids.iter().for_each(|id| index.add(*id, &words).unwrap());
            words.start();
            words.whole("invoice");
            words.finish();
            index.add(ids[0].scanned(by), &words).unwrap();
            index.flush().unwrap();
        }
        let choose = |chosen: &Chosen| {
            k.keeper.choose(chosen.clone());
            let report = k.once(|r| r.doing == Doing::Nothing);
            report.scans(chosen)
        };
        assert_eq!(choose(&chosen), (2, 1));
        assert_eq!(k.told("a.pdf", "invoice"), Recalled::Scanned);
        assert_eq!(k.told("b.pdf", "invoice"), Recalled::Lacks);
        chosen.scans.on = false;
        assert_eq!(choose(&chosen), (2, 0));
        assert_eq!(k.told("a.pdf", "invoice"), Recalled::Lacks);
        chosen.scans.on = true;
        assert_eq!(choose(&chosen), (2, 0), "forgotten");
    }

    /// Make a file that was last changed so many seconds ago.
    fn write(path: &Path, text: &str, ago: u64) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
        let file = std::fs::File::options().write(true).open(path).unwrap();
        let then = std::time::SystemTime::now() - Duration::from_secs(ago);
        file.set_modified(then).unwrap();
    }

    /// Make files that hold "apples", and an index that has them.
    fn already_kept(dir: &testkit::TempDir, names: &[&str]) {
        let index = Index::open(&dir.join("words")).unwrap();
        let mut words = Words::default();
        words.start();
        words.piece("apples");
        words.finish();
        for name in names {
            let path = dir.join("files").join(name);
            write(&path, "apples", 100);
            let meta = std::fs::metadata(&path).unwrap();
            let modified = meta.modified().unwrap();
            let modified = modified.duration_since(std::time::UNIX_EPOCH).unwrap();
            let id = Id::of(&path, meta.len(), modified.as_secs() as i64);
            index.add(id, &words).unwrap();
        }
        index.flush().unwrap();
    }

    fn ready(report: &Report) -> Vec<(u64, u64)> {
        report.folders.iter().map(|f| (f.files, f.ready)).collect()
    }

    #[test]
    fn it_keeps_the_words_of_what_is_chosen_and_forgets_the_rest() {
        let files = [
            ("docs/a.txt", "apples"),
            ("docs/B.MD", "pears"),
            ("docs/c.rs", "// apples"),
            ("docs/d.bin", "apples"),
            ("docs/old/e.txt", "apples"),
            ("more/f.txt", "apples"),
        ];
        let k = Kept::new(&files, || false);
        let mut docs = k.folder("docs");
        docs.except = vec![docs.path.join("old")];
        let report = k.choose(&[docs.clone()]);
        assert_eq!(ready(&report), [(2, 2)]);
        assert!(report.bytes > 0 && report.problem.is_none());
        assert_eq!(k.told("docs/a.txt", "apple"), Recalled::Holds);
        assert_eq!(k.told("docs/B.MD", "apple"), Recalled::Lacks);
        for other in ["docs/c.rs", "docs/old/e.txt", "more/f.txt"] {
            assert_eq!(k.told(other, "apple"), Recalled::Unknown, "{other}");
        }

        // Another choice reads what is new in it, and forgets what is no longer in it.
        docs.groups = vec![Group::Code];
        let more = k.folder("more");
        let report = k.choose(&[docs.clone(), more.clone()]);
        assert_eq!(ready(&report), [(1, 1), (1, 1)]);
        assert_eq!(k.told("docs/a.txt", "apple"), Recalled::Unknown);
        assert_eq!(k.told("docs/c.rs", "apple"), Recalled::Holds);
        assert_eq!(k.told("more/f.txt", "apple"), Recalled::Holds);

        docs.on = false;
        k.keeper.clear(Chosen {
            folders: vec![docs],
            ..Chosen::default()
        });
        let report = k.once(|r| r.doing == Doing::Nothing && r.folders.is_empty());
        assert_eq!(report.bytes, 0);
        assert_eq!(k.told("more/f.txt", "apple"), Recalled::Unknown);
    }

    #[test]
    fn it_follows_files_that_come_and_change() {
        let k = Kept::new(&[("a.txt", "apples")], || false);
        let all = k.folder("");
        assert_eq!(ready(&k.choose(std::slice::from_ref(&all))), [(1, 1)]);
        write(&all.path.join("a.txt"), "only pears now", 50);
        // One that may still be being written waits.
        write(&all.path.join("b.txt"), "apples", 0);
        k.engine.index_once();
        k.keeper.names_changed();
        k.once(|r| ready(r) == [(2, 2)] && r.doing == Doing::Nothing);
        assert_eq!(k.told("a.txt", "apples"), Recalled::Lacks);
        assert_eq!(k.told("b.txt", "apples"), Recalled::Holds);
    }

    fn to_read(folder: usize, name: &str, ago: i64) -> ToRead {
        let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs() as i64;
        let path = PathBuf::from(name);
        ToRead {
            folder,
            share: false,
            away: false,
            id: Id::of(&path, 1, now - ago),
            path,
            size: 1,
            modified: now - ago,
        }
    }

    #[test]
    fn a_file_that_always_changes_is_read_less_and_less() {
        let (log, old) = (to_read(0, "/log.txt", 5), to_read(0, "/old.txt", 7200));
        let (rest, took) = (Duration::from_secs(10), Duration::from_millis(1));
        let mut busy = Busy::default();
        let mut waits = Vec::new();
        for _ in 0..7 {
            busy.was_read(&log, took);
            busy.was_read(&old, took);
            busy.rest(rest);
            assert!(busy.until(&log.path).is_some() && busy.until(&old.path).is_none());
            waits.push(busy.files[&Busy::of(&log.path)].1.as_secs());
        }
        assert_eq!(waits, [10, 20, 40, 80, 160, 300, 300]);
        let since = |busy: &mut Busy, wait: Duration| {
            let (read, _) = busy.files.get_mut(&Busy::of(&log.path)).unwrap();
            *read = read.checked_sub(wait).unwrap();
        };
        // It is read once that is over, and starts anew after as long again.
        since(&mut busy, Duration::from_secs(300));
        assert!(busy.until(&log.path).is_none());
        since(&mut busy, Duration::from_secs(300));
        busy.was_read(&log, Duration::from_secs(4));
        busy.rest(rest);
        let wait = busy.files[&Busy::of(&log.path)].1;
        assert_eq!(wait, Duration::from_secs(200), "long, as it takes long");
    }

    #[test]
    fn it_rests_for_as_long_as_the_work_is_worth() {
        let mut mind = Mind::new(None);
        let (rest, second) = (|m: &Mind| m.rest(Duration::ZERO), Duration::from_secs(1));
        (mind.listed, mind.read) = (second / 50, second / 100);
        assert_eq!(rest(&mind), second * 3 / 2);
        // The next pass lists the files again, and does not read them again.
        mind.read = 1000 * second;
        assert_eq!(rest(&mind), REST_READ_MOST);
        mind.listed = 2 * second;
        assert_eq!(rest(&mind), 100 * second);
        assert_eq!(mind.rest(200 * second), 200 * second);
        // A disk that stays full is tried less and less.
        let waits: Vec<u64> = (0..8).map(|_| mind.fail().as_secs() / 60).collect();
        assert_eq!(waits, [5, 10, 20, 40, 80, 160, 240, 240]);
    }

    #[test]
    fn one_reader_reads_a_hard_drive() {
        let names = ["/a/1", "/a/2", "/a/nas/3", "/b/1", "/b/2"];
        let files = names.map(|n| to_read(usize::from(n.starts_with("/b")), n, 100));
        let asked = Mutex::new(Vec::new());
        let spinning = |p: &Path| {
            asked.lock().unwrap().push(p.to_path_buf());
            p.starts_with("/b")
        };
        let sets = sets(&files, 4, &|p| p.starts_with("/a/nas"), &spinning);
        let got = sets.map(|s| {
            let names = s.files.iter().map(|f| f.path.to_str().unwrap());
            (names.collect::<Vec<_>>(), s.readers, s.spinning)
        });
        let at_once = content::pool::SHARE_AT_ONCE;
        assert_eq!(got[0], (vec!["/a/1", "/a/2"], 4, false));
        assert_eq!(got[1], (vec!["/b/1", "/b/2"], 1, true));
        assert_eq!(got[2], (vec!["/a/nas/3"], at_once, false));
        assert_eq!(asked.into_inner().unwrap().len(), 2, "once a folder");
    }

    /// Of what was read since the last write nothing is searchable yet, and nothing is lost.
    #[test]
    fn what_was_just_read_is_kept_as_the_program_ends() {
        let k = Kept::new(&[("a.txt", "apples"), ("b.txt", "apples")], || false);
        // While a search reads, the keeper does not, so that this is one of its readers.
        let searching = super::super::Reading::start(&k.reader);
        k.keeper.choose(Chosen {
            folders: vec![k.folder("")],
            ..Chosen::default()
        });
        k.once(|r| matches!(r.doing, Doing::Reading(_)));
        let index = k.reader.index.get().unwrap();
        let path = k.folder("a.txt").path;
        let rows = k.engine.search_query(Query::default(), Sort::default());
        let row = rows.rows(0, 100).into_iter().find(|r| r.path == path);
        let row = row.unwrap();
        let mut words = Words::default();
        let learned = k
            .reader
            .learn(index, &path, row.size, row.modified, &mut words, &|| false);
        assert_eq!(learned.unwrap(), Learned::Kept);
        assert_eq!(k.told("a.txt", "apples"), Recalled::Unknown);
        k.keeper.finish();
        assert_eq!(k.told("a.txt", "apples"), Recalled::Holds);
        drop(searching);
        // Nothing is read any more.
        while Arc::strong_count(&k.keeper.0) > 1 {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(k.told("b.txt", "apples"), Recalled::Unknown);
    }

    /// Nor does one in a pass.
    #[test]
    fn a_file_that_makes_the_reader_panic_does_not_end_the_reading() {
        static PANICS: AtomicBool = AtomicBool::new(false);
        let saver = || match PANICS.swap(false, Relaxed) {
            true => panic!("in a test"),
            false => false,
        };
        let files = [("a.txt", "apples"), ("panics.txt", ""), ("b.txt", "apples")];
        let k = Kept::new(&files, saver);
        let all = k.folder("");
        assert_eq!(ready(&k.choose(std::slice::from_ref(&all))), [(3, 2)]);
        PANICS.store(true, Relaxed);
        k.keeper.choose(Chosen {
            folders: vec![all.clone()],
            ..Chosen::default()
        });
        k.once(|r| r.problem.is_some());
        let report = k.choose(&[all]);
        assert!(ready(&report) == [(3, 2)] && report.problem.is_none());
    }

    /// Reading a batch again and again would keep the computer busy for nothing.
    #[cfg(unix)]
    #[test]
    fn a_disk_that_takes_no_words_is_tried_before_files_are_read() {
        let k = Kept::new(&[("a.txt", "apples")], || false);
        let all = k.folder("");
        k.choose(std::slice::from_ref(&all));
        let (words, aside) = (k.dir.join("words"), k.dir.join("aside"));
        std::fs::rename(&words, &aside).unwrap();
        write(&all.path.join("b.txt"), "apples", 50);
        k.engine.index_once();
        k.keeper.names_changed();
        k.once(|r| r.problem.is_some());
        // They were read by then, and are not again for the asking.
        let reads = || k.reader.learned.load(Relaxed);
        let before = reads();
        let again = Chosen {
            folders: vec![all.clone()],
            ..Chosen::default()
        };
        k.keeper.choose(again.clone());
        k.once(|r| r.doing == Doing::Nothing && r.problem.is_some());
        assert_eq!(reads(), before);
        std::fs::rename(&aside, &words).unwrap();
        k.keeper.choose(again);
        k.once(|r| ready(r) == [(2, 2)] && r.doing == Doing::Nothing);
        assert_eq!(k.told("b.txt", "apples"), Recalled::Holds);
    }

    /// Its files leave the index of names on Linux, where its folder goes with it.
    #[test]
    fn the_words_of_an_unplugged_drive_stay_until_it_is_back() {
        let files = [("usb/a.txt", "apples"), ("docs/b.txt", "apples")];
        let k = Kept::new(&files, || false);
        let (usb, docs) = (k.folder("usb"), k.folder("docs"));
        let both = [usb.clone(), docs.clone()];
        assert_eq!(ready(&k.choose(&both)), [(1, 1), (1, 1)]);
        let index = k.reader.index.get().unwrap();
        let meta = std::fs::metadata(usb.path.join("a.txt")).unwrap();
        let modified = meta.modified().unwrap();
        let modified = modified.duration_since(std::time::UNIX_EPOCH).unwrap();
        let id = Id::of(&usb.path.join("a.txt"), 6, modified.as_secs() as i64);
        assert!(index.files().has(id));

        let away = k.dir.join("away");
        std::fs::rename(&usb.path, &away).unwrap();
        // One gone from a folder that is there is dropped.
        std::fs::rename(docs.path.join("b.txt"), docs.path.join("c.txt")).unwrap();
        k.engine.index_once();
        k.keeper.names_changed();
        let report = k.once(|r| r.folders[0].gone && r.doing == Doing::Nothing);
        assert!(!report.folders[0].not_searched && !report.folders[1].gone);
        k.once(|r| ready(r) == [(0, 0), (1, 1)] && r.doing == Doing::Nothing);
        assert!(index.files().has(id));
        let reads = k.reader.learned.load(Relaxed);
        std::fs::rename(&away, &usb.path).unwrap();
        k.engine.index_once();
        k.keeper.names_changed();
        k.once(|r| ready(r) == [(1, 1), (1, 1)] && r.doing == Doing::Nothing);
        assert_eq!(k.told("usb/a.txt", "apples"), Recalled::Holds);
        assert_eq!(k.reader.learned.load(Relaxed), reads, "not read again");

        // Turned off while it is away, it is forgotten.
        std::fs::rename(&usb.path, &away).unwrap();
        k.engine.index_once();
        k.keeper.names_changed();
        k.once(|r| r.folders[0].gone && r.doing == Doing::Nothing);
        k.choose(&[docs]);
        k.once(|_| !index.files().has(id));
    }

    /// The index has the files under their real names; the places stay as the person wrote them.
    #[cfg(unix)]
    #[test]
    fn places_written_through_a_link_are_searched_by_name() {
        let dir = testkit::TempDir::new();
        for name in ["files/a.txt", "files/out/b.txt", "other/c.txt"] {
            write(&dir.join(name), "apples", 100);
        }
        let link = dir.join("link");
        std::os::unix::fs::symlink(dir.join("files"), &link).unwrap();
        let places = vec![
            engine::Place::index(&link),
            engine::Place::leave_out(link.join("out")),
        ];
        let engine = Engine::new(vec![link]);
        let settings = engine::IndexSettings {
            places,
            ..engine.settings()
        };
        engine.set_settings(settings).unwrap();
        let searched = |name: &str| super::super::searched(&engine, &dir.join(name));
        assert!(searched("files"));
        assert!(!searched("files/out") && !searched("other"));
    }

    /// Nobody who chose nothing gets an index, and looking costs no reading.
    #[test]
    fn a_folder_that_is_only_looked_at_is_counted() {
        let k = Kept::new(&[("a.txt", "apples"), ("b.rs", "")], || false);
        let path = k.folder("").path;
        k.keeper.count(vec![path.clone()]);
        let report = k.once(|r| r.of(&path).is_some_and(|f| f.files > 0));
        let found = report.of(&path).unwrap();
        assert_eq!((found.files, found.bytes, found.ready), (1, 6, 0));
        assert!(!found.not_searched && !k.dir.join("words").exists());
    }

    /// An index of names that is still being made lacks files whose words are kept.
    #[test]
    fn nothing_is_dropped_before_the_names_are_ready() {
        let dir = testkit::TempDir::new();
        already_kept(&dir, &["a.txt"]);
        let k = Kept::unlisted(dir, Chosen::default(), || false);
        let folders = vec![k.folder("")];
        k.keeper.choose(Chosen {
            folders,
            ..Chosen::default()
        });
        let report = k.once(|r| r.doing == Doing::WaitingForNames);
        assert_eq!(ready(&report), [(0, 0)]);
        assert!(report.bytes > 0);
        k.engine.index_once();
        k.keeper.names_changed();
        k.once(|r| ready(r) == [(1, 1)] && r.doing == Doing::Nothing);
        assert_eq!(k.told("a.txt", "apples"), Recalled::Holds);
    }

    /// Its words are too few for them to be dropped as those of files that went are.
    #[test]
    fn a_folder_turned_off_just_before_the_end_is_forgotten_at_the_next_start() {
        let dir = testkit::TempDir::new();
        let names: Vec<String> = (0..20).map(|i| format!("docs/{i}.txt")).collect();
        let mut names: Vec<&str> = names.iter().map(String::as_str).collect();
        names.push("off/a.txt");
        already_kept(&dir, &names);
        let mut docs = Folder::new(dir.join("files/docs"));
        docs.on = true;
        let chosen = Chosen {
            folders: vec![docs],
            ..Chosen::default()
        };
        let k = Kept::unlisted(dir, chosen, || false);
        k.engine.index_once();
        k.keeper.names_changed();
        k.once(|r| ready(r) == [(20, 20)] && r.doing == Doing::Nothing);
        k.once(|_| k.told("off/a.txt", "apples") == Recalled::Unknown);
        assert_eq!(k.told("docs/3.txt", "apples"), Recalled::Holds);
    }

    /// Else its words would stay: the next start would take them for dropped.
    #[test]
    fn a_folder_is_not_forgotten_until_its_words_are_dropped() {
        let k = Kept::new(&[("docs/a.txt", "apples"), ("off/a.txt", "apples")], || {
            false
        });
        k.choose(&[k.folder("docs"), k.folder("off")]);
        let dropped_for = || std::fs::read_to_string(k.dir.join("words").join(DROPPED_FOR));
        let before = dropped_for().unwrap();
        // The program ends while they are being dropped.
        k.reader.index.get().unwrap().close().unwrap();
        k.keeper.choose(Chosen {
            folders: vec![k.folder("docs")],
            ..Chosen::default()
        });
        k.once(|r| r.problem.is_some());
        assert_eq!(k.told("off/a.txt", "apples"), Recalled::Holds);
        assert_eq!(dropped_for().unwrap(), before);
    }

    /// It is asked about by itself.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_share_in_a_folder_is_not_read_with_it() {
        let k = Kept::new(&[("a.txt", "apples"), ("nas/b.txt", "apples")], || false);
        k.mount("nas");
        let report = k.choose(&[k.folder("")]);
        assert_eq!(ready(&report), [(1, 1)]);
        assert_eq!(report.folders[0].on_shares, 1);
        assert_eq!(k.told("nas/b.txt", "apples"), Recalled::Unknown);
    }

    /// It has more files than a pass reads.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_share_that_is_away_does_not_hold_up_the_folders_after_it() {
        let names = |of: &str| (0..3 * BATCH).map(|i| format!("{of}/{i}.txt")).collect();
        let (nas, docs): (Vec<String>, Vec<String>) = (names("nas"), names("docs"));
        let files = nas.iter().chain(&docs).map(|n| (n.as_str(), "apples"));
        let k = Kept::new(&files.collect::<Vec<_>>(), || false);
        k.mount("nas");
        let server = k.reader.server_of(&k.folder("nas").path).unwrap();
        k.reader.session.take_down(&server);
        let all = [k.folder("nas"), k.folder("docs")];
        let report = k.choose(&all);
        let n = 3 * BATCH as u64;
        assert_eq!(ready(&report), [(n, 0), (n, n)]);
        assert_eq!(
            report.folders.iter().map(|f| f.away).collect::<Vec<_>>(),
            [true, false]
        );
    }

    /// The folder of the index of names is not there, say: none of the files are known to be
    /// gone.
    #[test]
    fn without_any_names_nothing_is_gone_by() {
        let dir = testkit::TempDir::new();
        let home = dir.join("home");
        let conf = engine::index_folder_path(&home);
        std::fs::write(conf, "folder = not/whole\n").unwrap();
        write(&dir.join("files/a.txt"), "apples", 100);
        let engine = Engine::saved(vec![dir.join("files")], home);
        engine.index_now();
        assert!(matches!(engine.status(), Status::Failed(_)));
        assert!(names(&engine) == Names::Missing);
    }

    #[test]
    fn nothing_is_read_on_battery_saver() {
        let k = Kept::new(&[("a.txt", "apples")], || true);
        let all = k.folder("");
        k.keeper.choose(Chosen {
            folders: vec![all],
            ..Chosen::default()
        });
        let report = k.once(|r| r.doing == Doing::Paused);
        assert_eq!(ready(&report), [(1, 0)]);
        assert_eq!(k.told("a.txt", "apples"), Recalled::Unknown);
    }

    #[test]
    fn a_second_copy_says_that_the_first_keeps_them() {
        let k = Kept::new(&[("a.txt", "apples")], || false);
        let _first = Index::open(&k.dir.join("words")).unwrap();
        let all = k.folder("");
        k.keeper.choose(Chosen {
            folders: vec![all],
            ..Chosen::default()
        });
        let report = k.once(|r| r.problem.is_some());
        assert!(report.problem.unwrap().contains("Another copy"));
    }
}
