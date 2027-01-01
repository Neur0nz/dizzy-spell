//! One computer's listing of a share, kept on the share for the others.
//!
//! Reading a share takes a round trip or more for each folder. Where several computers index the
//! same one, the first to have read it writes what it found into a folder on the share
//! (`FOLDER`), and the others take their listings from there (`table::Tables`): the walk, its
//! rules and what it sends to the index stay as they are. Each computer keeps an index of its
//! own, since that also covers its drives and is what its searches read.
//!
//! In the folder, for each set of rules that a share is walked by (`key`), are
//! - `<key>.now`: which listing is the last, whose it is, when the share was read, and which
//!   questions it answers (`Now`). Small, replaced whole.
//! - `<key>-<id>.listing`: the listing. Never changed once it has its name.
//! - `<key>-<number>.ask`: a question, which is an empty file: is this listing as the share is
//!   now? Whoever wrote the last listing and still follows the share hears of the file as of any
//!   other, takes it away at once to say so, writes the listing again if anything changed, and
//!   puts the number in `now`. Nobody else answers. With no answer the one who asked reads the
//!   share itself, and its listing becomes the last.
//!
//! So nothing is written while nobody asks (a beat now and then would keep a NAS's disks from
//! spinning down), no clock is compared with another to tell whether a listing is fresh, and a
//! computer that sleeps, or went without a word, is simply one that does not answer.
//!
//! Whoever may write on the share may write anything here. What is read is bounded and checked,
//! and a name that is more than a name fails its folder (`table`): at worst the index lists files
//! that are not there.

use crate::settings::{IndexSettings, SHARE_COPY_NAMES, SYSTEM_NAMES};
use crate::table::Tables;
use index_core::{AttrSet, Attrs, FolderId, Snapshot};
use mft::{Entry, Name, Table, Want};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// The folder on the share, in the folder that is indexed there. Never indexed itself.
pub const FOLDER: &str = ".dizzy-spell-shared";

/// Of the files' form and of what they mean. Part of the key: another version keeps its own.
const VERSION: u32 = 1;

/// The longest `now` there is, and the questions it keeps.
const NOW_BYTES: u64 = 16 << 10;
const ANSWERS: usize = 64;

/// A piece of a listing holds about this many entries, and at most this many bytes.
const PIECE: usize = 16 << 10;
const PIECE_BYTES: u32 = 1 << 30;

/// Listings that nobody wrote again for this long are of computers, or settings, that are gone.
const OLD: Duration = Duration::from_secs(90 * 24 * 3600);

/// And questions and half-written listings this old, of a computer that stopped meanwhile.
const LEFT_BEHIND: Duration = Duration::from_secs(24 * 3600);

/// How long whoever asks waits for the question to be taken away, and then for the answer. The
/// first is longer than the system's clients take what they last heard of a folder for true: 10 s
/// on Windows; on Linux, where the questions are looked for in a listing, 20 s with sshfs and up
/// to 60 s with NFS. Only a walk behind an index that answers searches ever waits.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Patience {
    pub heard: Duration,
    pub answered: Duration,
    pub look: Duration,
}

impl Default for Patience {
    fn default() -> Patience {
        Patience {
            heard: Duration::from_secs(75),
            answered: Duration::from_secs(5 * 60),
            look: Duration::from_millis(500),
        }
    }
}

/// What the watcher needs to share its listings (`WatchOptions::sharing`).
#[derive(Clone)]
pub struct Sharing {
    /// Who this is: the same at each start on the same index, and no other computer's.
    pub me: u64,
    /// What the index holds now, with all that was sent to it. `None` when it has no snapshot to
    /// give (the tiny profile) or is going away.
    pub index: Arc<dyn Fn() -> Option<Arc<Snapshot>> + Send + Sync>,
    /// Where to note on which shares this computer wrote, so that a later run can take it away
    /// again: a file beside the index.
    pub notes: PathBuf,
    /// The most bytes that a listing may take in memory.
    pub room: Arc<dyn Fn() -> u64 + Send + Sync>,
}

impl std::fmt::Debug for Sharing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Sharing")
            .field("me", &self.me)
            .finish_non_exhaustive()
    }
}

/// The name of the rules that a listing was made by: what is left out by name or by kind, and the
/// attributes kept. `None` for settings whose listings are not for others: with the folders that
/// one person may not open left out, another would miss them, and owners are not in a listing.
/// Places are not in it: a folder one computer leaves out is one that the others ask the disk for.
pub(crate) fn key(s: &IndexSettings) -> Option<u64> {
    let attrs = s.attributes.set();
    if !s.show_unreadable || attrs.contains(AttrSet::OWNER) {
        return None;
    }
    let mut names = s.skip_names.clone();
    names.sort();
    names.dedup();
    let all = (
        VERSION,
        std::env::consts::OS,
        names,
        (s.skip_system, s.skip_hidden, attrs.bits()),
        (SYSTEM_NAMES, SHARE_COPY_NAMES),
    );
    Some(oskit::fnv1a(format!("{all:?}").into_bytes()))
}

/// A number no one else has now: of a listing or a question.
fn fresh_number(me: u64) -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let parts = [
        me,
        u64::from(std::process::id()),
        since.map_or(0, |d| d.as_nanos() as u64),
        LAST.fetch_add(1, Relaxed),
    ];
    oskit::fnv1a(parts.into_iter().flat_map(u64::to_le_bytes))
}

/// The last listing of a share, as `<key>.now` tells of it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Now {
    pub listing: u64,
    /// Whose it is (`Sharing::me`).
    pub by: u64,
    /// When the share was last walked, and when the last walk that listed every folder began: in
    /// Unix seconds, by the clock of whose it is.
    pub walked: i64,
    pub full: i64,
    /// The questions answered, the last ones.
    pub answers: Vec<u64>,
}

impl Now {
    fn to_text(&self) -> String {
        let mut s =
            String::from("# Dizzy Spell's listing of this folder, for your other computers.\n");
        s.push_str(&format!(
            "listing = {:016x}\nby = {:016x}\n",
            self.listing, self.by
        ));
        s.push_str(&format!("walked = {}\nfull = {}\n", self.walked, self.full));
        for a in &self.answers {
            s.push_str(&format!("answer = {a:016x}\n"));
        }
        s
    }

    fn from_text(text: &str) -> Option<Now> {
        let hex = |v: &str| u64::from_str_radix(v, 16).map_err(|e| e.to_string());
        let secs = |v: &str| v.parse::<i64>().map_err(|e| e.to_string());
        let (mut listing, mut by, mut walked, mut full) = (None, None, None, None);
        let mut answers = Vec::new();
        oskit::conf::read(text, |k, v| {
            match k {
                "listing" => listing = Some(hex(v)?),
                "by" => by = Some(hex(v)?),
                "walked" => walked = Some(secs(v)?),
                "full" => full = Some(secs(v)?),
                "answer" => answers.push(hex(v)?),
                _ => {}
            }
            Ok(())
        })
        .ok()?;
        Some(Now {
            listing: listing?,
            by: by?,
            walked: walked?,
            full: full?,
            answers,
        })
    }
}

/// Where the listings of the folder `top`, made by one set of rules, are.
#[derive(Clone, Debug)]
pub(crate) struct Spot {
    top: PathBuf,
    key: u64,
}

impl Spot {
    pub fn new(top: &Path, key: u64) -> Spot {
        Spot {
            top: top.to_path_buf(),
            key,
        }
    }

    fn folder(&self) -> PathBuf {
        self.top.join(FOLDER)
    }

    /// Whether the folder is there, and not a link that leads elsewhere, where nothing is to be
    /// taken away or written.
    fn is_there(&self) -> bool {
        fs::symlink_metadata(self.folder()).is_ok_and(|m| m.is_dir())
    }

    fn file(&self, rest: &str) -> PathBuf {
        self.folder().join(format!("{:016x}{rest}", self.key))
    }

    fn listing(&self, id: u64) -> PathBuf {
        self.file(&format!("-{id:016x}.listing"))
    }

    fn question(&self, number: u64) -> PathBuf {
        self.file(&format!("-{number:016x}.ask"))
    }

    /// The number of the question at `p`, when it is one about this listing.
    pub fn asked_by(&self, p: &Path) -> Option<u64> {
        let name = p.file_name()?.to_str()?;
        let number = name
            .strip_prefix(&format!("{:016x}-", self.key))?
            .strip_suffix(".ask")?;
        (number.len() == 16 && p.parent() == Some(&self.folder()))
            .then(|| u64::from_str_radix(number, 16).ok())?
    }

    /// The questions there are now.
    pub fn questions(&self) -> Vec<u64> {
        let all = fs::read_dir(self.folder()).into_iter().flatten().flatten();
        all.filter_map(|e| self.asked_by(&e.path())).collect()
    }

    pub fn now(&self) -> Option<Now> {
        if !self.is_there() {
            return None;
        }
        let mut text = String::new();
        let f = open(&self.file(".now")).ok()?;
        f.take(NOW_BYTES).read_to_string(&mut text).ok()?;
        Now::from_text(&text)
    }

    /// Say that the questions were heard.
    pub fn hear(&self, questions: &[u64]) {
        for &q in questions.iter().filter(|_| self.is_there()) {
            let _ = fs::remove_file(self.question(q));
        }
    }

    /// Ask whose the last listing is for one as the share is now, and wait for it. `None` when
    /// there is no listing, nobody answers, or `cancel` is set.
    pub fn ask(&self, me: u64, patience: Patience, cancel: &AtomicBool) -> Option<Now> {
        self.now().filter(|n| n.by != me)?;
        let number = fresh_number(me);
        let file = self.question(number);
        File::create_new(&file).ok()?;
        let answer = self.wait_for(number, &file, patience, cancel);
        // Taken away already where it was heard.
        let _ = fs::remove_file(&file);
        answer
    }

    fn wait_for(
        &self,
        number: u64,
        file: &Path,
        patience: Patience,
        cancel: &AtomicBool,
    ) -> Option<Now> {
        let (began, mut heard) = (Instant::now(), None::<Instant>);
        loop {
            std::thread::sleep(patience.look);
            if cancel.load(Relaxed) {
                return None;
            }
            if let Some(n) = self.now().filter(|n| n.answers.contains(&number)) {
                return Some(n);
            }
            match heard {
                Some(at) if at.elapsed() >= patience.answered => return None,
                Some(_) => {}
                // Opened, which asks the server, where a look at its metadata need not.
                None => match open(file) {
                    Err(e) if e.kind() == io::ErrorKind::NotFound => heard = Some(Instant::now()),
                    _ if began.elapsed() >= patience.heard => return None,
                    _ => {}
                },
            }
        }
    }

    /// The listing that `now` tells of, for a walk of `root`, which is `top` or a folder in it.
    /// At most `room` bytes of it.
    pub fn read(&self, now: &Now, root: &Path, room: u64) -> io::Result<Tables> {
        let mut f = BufReader::new(open(&self.listing(now.listing))?);
        let (mut table, mut all, mut sum) = (Table::default(), 0u64, 0u64);
        loop {
            let mut head = [0; 8];
            f.read_exact(&mut head)?;
            let [a, b, c, d, e, g, h, i] = head;
            let (long, size) = (
                u32::from_le_bytes([a, b, c, d]),
                u32::from_le_bytes([e, g, h, i]),
            );
            if (long, size) == (0, 0) {
                break;
            }
            all += u64::from(long);
            if long > PIECE_BYTES || all > room {
                return Err(malformed("longer than there is room for"));
            }
            let mut packed = Vec::new();
            (&mut f).take(u64::from(size)).read_to_end(&mut packed)?;
            // LZ4 packs 255 bytes into one at best: memory is only given to what may be there.
            if packed.len() != size as usize || u64::from(long) > 256 * u64::from(size) {
                return Err(malformed("damaged"));
            }
            let mut piece = vec![0; long as usize];
            let got = lz4_flex::block::decompress_into(&packed, &mut piece);
            if got.ok() != Some(piece.len()) {
                return Err(malformed("damaged"));
            }
            sum = summed(sum, &piece);
            table.add(piece)?;
        }
        if sum != now.listing {
            return Err(malformed("damaged"));
        }
        let below = root
            .strip_prefix(&self.top)
            .map_err(|_| malformed("of another folder"))?;
        Tables::shared(table, root, below).ok_or_else(|| malformed("without this folder"))
    }

    /// Write what `of` holds as the last listing, `now` saying the rest of it. Nothing but `now`
    /// is written when the last listing is the same. Listings of those who are gone go.
    pub fn write(&self, of: &Listing<'_>, mut now: Now) -> io::Result<()> {
        let dir = self.folder();
        if !self.is_there() {
            fs::create_dir(&dir)?;
            hide(&dir);
        }
        let mut sum = 0u64;
        of.pieces(&mut |piece| {
            sum = summed(sum, &piece);
            Ok(())
        })?;
        now.listing = sum;
        let drop_from = now.answers.len().saturating_sub(ANSWERS);
        now.answers.drain(..drop_from);
        let file = self.listing(now.listing);
        if !file.exists() {
            if let Err(e) = self.replace(&file, now.by, |f| of.write_to(f)) {
                // Another computer with the same listing was quicker.
                if !file.exists() {
                    return Err(e);
                }
            }
        }
        self.replace(&self.file(".now"), now.by, |f| {
            f.write_all(now.to_text().as_bytes())
        })?;
        self.tidy(Some(now.listing), now.by);
        Ok(())
    }

    /// Write `file` whole, through one beside it that was not there: a link that someone put in
    /// its place is not followed.
    fn replace(
        &self,
        file: &Path,
        me: u64,
        fill: impl FnOnce(&mut File) -> io::Result<()>,
    ) -> io::Result<()> {
        let aside = self.file(&format!("-{me:016x}-{:016x}.tmp", fresh_number(me)));
        let done = File::create_new(&aside)
            .and_then(|mut f| fill(&mut f))
            .and_then(|()| fs::rename(&aside, file));
        if done.is_err() {
            let _ = fs::remove_file(&aside);
        }
        done
    }

    /// Take away the listings of this key but `keep`, what `of` was writing when it was cut off
    /// (nobody is writing as `of` now), and what nobody wrote again for `OLD`. Whether nothing
    /// of the first two is left.
    fn tidy(&self, keep: Option<u64>, of: u64) -> bool {
        let listings = format!("{:016x}-", self.key);
        let cut_off = format!("{listings}{of:016x}-");
        let keep = keep.map(|id| self.listing(id));
        let mut clean = true;
        if !self.is_there() {
            return clean;
        }
        let Ok(all) = fs::read_dir(self.folder()) else {
            return false;
        };
        for e in all.flatten() {
            let (p, name) = (e.path(), e.file_name());
            let name = name.to_string_lossy();
            if !is_ours(&name) {
                continue;
            }
            let passing = name.ends_with(".ask") || name.ends_with(".tmp");
            let most = if passing { LEFT_BEHIND } else { OLD };
            let old = || {
                let at = e.metadata().and_then(|m| m.modified()).ok();
                at.and_then(|t| t.elapsed().ok()).is_some_and(|d| d > most)
            };
            let over = (name.starts_with(&listings) && name.ends_with(".listing"))
                || (name.starts_with(&cut_off) && name.ends_with(".tmp"));
            if keep.as_ref() != Some(&p) && (over || old()) {
                clean &= gone(fs::remove_file(p)) || !over;
            }
        }
        clean
    }

    /// Take `me`'s listing off the share, with what it was writing when it was cut off, and the
    /// folder when nothing else is in it. False when some of it may be left: the share is out of
    /// reach, or not to be written on now.
    fn withdraw(&self, me: u64) -> bool {
        if !crate::net::remote_now(&self.top) || fs::read_dir(&self.top).is_err() {
            return false;
        }
        match fs::symlink_metadata(self.folder()) {
            Ok(m) if m.is_dir() => {}
            // Something else of that name, in which nothing was written.
            Ok(_) => return true,
            Err(e) => return e.kind() == io::ErrorKind::NotFound,
        }
        let now = self.now();
        let others = now.as_ref().filter(|n| n.by != me).map(|n| n.listing);
        let now_gone = match now {
            Some(_) if others.is_some() => true,
            Some(_) => gone(fs::remove_file(self.file(".now"))),
            None => fs::symlink_metadata(self.file(".now"))
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound),
        };
        // While it may be there, and not read, what it tells of is another's for all that is known.
        if !now_gone || !self.tidy(others, me) {
            return false;
        }
        let _ = fs::remove_dir(self.folder());
        true
    }
}

/// Whether the file is not there after it was `removed`.
fn gone(removed: io::Result<()>) -> bool {
    removed.map_or_else(|e| e.kind() == io::ErrorKind::NotFound, |()| true)
}

/// Open a file on the share to read it. Anyone may have put another kind in its place: a link
/// elsewhere is not followed, and a pipe, which would be waited on for ever, is refused.
fn open(p: &Path) -> io::Result<File> {
    let mut how = File::options();
    how.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        how.custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW);
    }
    let f = how.open(p)?;
    if !f.metadata()?.is_file() {
        return Err(malformed("no file"));
    }
    Ok(f)
}

/// A path as `Listing::listed_at` has it.
pub(crate) fn hash_of(p: &Path) -> u64 {
    oskit::fnv1a(p.as_os_str().as_encoded_bytes().iter().copied())
}

/// That this computer wrote, or was about to write, a listing: a line of `Sharing::notes`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Wrote {
    pub me: u64,
    pub key: u64,
    pub top: PathBuf,
}

impl Wrote {
    /// An error for a folder whose path cannot be noted.
    pub fn of(me: u64, spot: &Spot) -> io::Result<Wrote> {
        let text = spot.top.to_str().filter(|t| !t.contains(['\n', '\r']));
        text.ok_or_else(|| io::Error::other("its path is not plain text"))?;
        Ok(Wrote {
            me,
            key: spot.key,
            top: spot.top.clone(),
        })
    }

    /// An error where there may be notes that cannot be read now.
    fn all(notes: &Path) -> io::Result<Vec<Wrote>> {
        let text = match fs::read_to_string(notes) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            text => text?,
        };
        let one = |line: &str| {
            let mut parts = line.splitn(3, ' ');
            let mut number = || u64::from_str_radix(parts.next()?, 16).ok();
            let (me, key) = (number()?, number()?);
            let top = PathBuf::from(parts.next()?);
            Some(Wrote { me, key, top })
        };
        Ok(text.lines().filter_map(one).collect())
    }

    fn save(notes: &Path, all: &[Wrote]) -> io::Result<()> {
        if all.is_empty() {
            return match fs::remove_file(notes) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        let line = |w: &Wrote| format!("{:016x} {:016x} {}\n", w.me, w.key, w.top.display());
        oskit::file::replace(notes, all.iter().map(line).collect::<String>().as_bytes())
    }

    /// Hold this while writing a listing and its note, or taking them away: a watcher that was
    /// replaced may still be at it.
    pub fn one_at_a_time() -> MutexGuard<'static, ()> {
        static ONE: Mutex<()> = Mutex::new(());
        ONE.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Add this to `notes`, if it is not there.
    pub fn note(self, notes: &Path) -> io::Result<()> {
        let mut all = Wrote::all(notes)?;
        if all.contains(&self) {
            return Ok(());
        }
        all.push(self);
        Wrote::save(notes, &all)
    }

    /// Take away what was written but where `keep` holds. What is out of reach now stays noted.
    pub fn withdraw_but(notes: &Path, keep: impl Fn(&Wrote) -> bool) {
        let Ok(all) = Wrote::all(notes) else {
            return;
        };
        let stays = |w: &&Wrote| keep(w) || !Spot::new(&w.top, w.key).withdraw(w.me);
        let left: Vec<Wrote> = all.iter().filter(stays).cloned().collect();
        if left.len() < all.len() {
            let _ = Wrote::save(notes, &left);
        }
    }
}

/// A listing's number, of its pieces up to this one: what it holds decides it.
fn summed(before: u64, piece: &[u8]) -> u64 {
    oskit::fnv1a(
        before
            .to_le_bytes()
            .into_iter()
            .chain(piece.iter().copied()),
    )
}

/// Whether a file in the folder is one of those this writes: what anyone else put there stays.
fn is_ours(name: &str) -> bool {
    let hex = |s: &str| s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit());
    match name.split_once('.') {
        Some((key, "now")) => hex(key),
        Some((both, "listing" | "ask")) => {
            both.split_once('-').is_some_and(|(k, n)| hex(k) && hex(n))
        }
        Some((all, "tmp")) => all.split('-').count() == 3 && all.split('-').all(hex),
        _ => false,
    }
}

fn malformed(what: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("the listing on the share is {what}"),
    )
}

/// Windows shows a name that starts with a dot as any other.
fn hide(dir: &Path) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN};
        let wide = oskit::wide(dir);
        // SAFETY: `wide` ends with a zero and outlives the call.
        unsafe { SetFileAttributesW(wide.as_ptr(), FILE_ATTRIBUTE_HIDDEN) };
    }
    #[cfg(not(windows))]
    let _ = dir;
}

/// What an index holds of a folder on a share, to be written for others.
pub(crate) struct Listing<'a> {
    pub index: &'a Snapshot,
    pub top: &'a Path,
    /// Folders whose listing in the index is not what they hold: ones that changed or could not be
    /// read, and ones that only lead to a place indexed in them. Whoever reads the listing lists
    /// these from the disk.
    pub unsure: &'a HashSet<PathBuf>,
    /// What the index leaves out by a place, which another computer may not.
    pub left_out: &'a [PathBuf],
    /// The times folders had when they were last listed, by `hash_of` their paths, where the
    /// watcher polls them: one that holds folders is sure only if that is the time its own entry
    /// has, which may have been read later.
    pub listed_at: Option<&'a HashMap<u64, i64>>,
}

impl Listing<'_> {
    /// The folders' listings in pieces, the same ones each time.
    ///
    /// A folder is left for the reader to list wherever the index cannot vouch for it: one that
    /// holds no folders must have been listed since it last changed, by the time the index keeps
    /// (`walk::Seen`), which tells an empty folder from one that could not be opened.
    fn pieces(&self, emit: &mut dyn FnMut(Vec<u8>) -> io::Result<()>) -> io::Result<()> {
        let comps = crate::path::components(self.top);
        let refs: Vec<&[u8]> = comps.iter().map(Vec::as_slice).collect();
        let gone = || io::Error::new(io::ErrorKind::NotFound, "the index has no such folder");
        let top = self.index.folder_by_path(&refs).ok_or_else(gone)?;
        let mut left_out: HashMap<&Path, Vec<&Path>> = HashMap::new();
        for p in self.left_out.iter().filter(|p| p.starts_with(self.top)) {
            if let Some(d) = p.parent() {
                left_out.entry(d).or_default().push(p);
            }
        }
        // The folder, its path, its number, and its time as its own entry has it.
        let mut todo: Vec<(FolderId, PathBuf, u32, Option<i64>)> =
            vec![(top, self.top.to_path_buf(), 0, None)];
        let mut next = 1u32;
        let (mut piece, mut held) = (Vec::new(), 0);
        while let Some((f, path, number, modified)) = todo.pop() {
            if self.unsure.contains(&path) {
                continue;
            }
            let rows = self.index.children(f).unwrap_or_default();
            let mut rows: Vec<_> = rows.iter().filter_map(|&h| self.index.entry(h)).collect();
            rows.sort_by(|a, b| a.name.cmp(&b.name));
            let holds_folders = rows.iter().any(|e| e.is_dir);
            let sure = match self.index.listed(f) {
                Some(t) => !holds_folders && Some(t) == modified,
                None => holds_folders && self.polled_since(&path, modified),
            };
            // Nor is a name that is no text written.
            let text = rows.iter().all(|e| std::str::from_utf8(&e.name).is_ok());
            if !text || !(sure || number == 0) {
                continue;
            }
            let mut entries = Vec::with_capacity(rows.len());
            for e in rows {
                let name = std::str::from_utf8(&e.name).unwrap_or_default();
                let folder = e.folder.map(|id| {
                    todo.push((id, path.join(name), next, Some(e.modified)));
                    next += 1;
                    next - 1
                });
                entries.push(entry(name, &e, folder));
            }
            for p in left_out.get(path.as_path()).into_iter().flatten() {
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    entries.push(Entry {
                        ask: true,
                        ..plain(name)
                    });
                }
            }
            held += entries.len() + 1;
            piece.push((number, entries));
            if held >= PIECE {
                emit(mft::chunk_of(Want::Times, &piece))?;
                piece.clear();
                held = 0;
            }
        }
        if piece.is_empty() {
            return Ok(());
        }
        emit(mft::chunk_of(Want::Times, &piece))
    }

    fn polled_since(&self, folder: &Path, modified: Option<i64>) -> bool {
        self.listed_at
            .is_none_or(|at| at.get(&hash_of(folder)).copied() == modified)
    }

    fn write_to(&self, file: &mut File) -> io::Result<()> {
        let mut f = BufWriter::with_capacity(1 << 20, file);
        self.pieces(&mut |piece| {
            let packed = lz4_flex::block::compress(&piece);
            f.write_all(&(piece.len() as u32).to_le_bytes())?;
            f.write_all(&(packed.len() as u32).to_le_bytes())?;
            f.write_all(&packed)
        })?;
        // The end, by which a file cut short is known.
        f.write_all(&[0; 8])?;
        f.into_inner().map_err(|e| e.into_error())?.sync_all()
    }
}

fn plain(name: &str) -> Entry {
    Entry {
        name: Name::Text(name.into()),
        attributes: 0,
        link: false,
        ask: false,
        size: 0,
        modified: 0,
        created: 0,
        accessed: 0,
        folder: None,
        file: None,
        closed: None,
    }
}

fn entry(name: &str, e: &index_core::Entry<'_>, folder: Option<u32>) -> Entry {
    let time = |t: i64| match t {
        Attrs::UNKNOWN_TIME => crate::table::NO_TIME,
        t => crate::path::intervals_of(t),
    };
    Entry {
        attributes: crate::table::attributes_of(e.is_dir, e.extra.flags),
        size: if e.is_dir { 0 } else { e.size },
        modified: time(e.modified),
        created: time(e.extra.created),
        accessed: time(e.extra.accessed),
        folder,
        ..plain(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::list::EntryMeta;
    use crate::settings::Attributes;
    use crate::walk::{walk, WalkOptions, Walked};
    use index_core::BuildOptions;
    use std::collections::BTreeMap;

    const ROOM: u64 = 1 << 30;

    /// A folder with something in it, and what an index holds of it.
    fn walked() -> (testkit::TempDir, PathBuf, Walked) {
        let d = testkit::TempDir::new();
        let top = crate::path::normalise(d.path()).unwrap();
        fs::create_dir_all(top.join("a/in")).unwrap();
        fs::create_dir(top.join("nothing")).unwrap();
        for f in ["top", "a/one", "a/in/two", "a/in/שלום"] {
            fs::write(top.join(f), f).unwrap();
        }
        let w = walk(std::slice::from_ref(&top), &WalkOptions::default()).unwrap();
        (d, top, w)
    }

    fn write(top: &Path, w: &Walked, unsure: &[&str], left_out: &[PathBuf]) -> (Spot, Now) {
        let index = w.snapshot(&BuildOptions::default()).unwrap();
        // No time is kept of folders on a local drive: these leaves are in doubt.
        let unsure = unsure.iter().map(|u| top.join(u)).collect();
        let of = Listing {
            index: &index,
            top,
            unsure: &unsure,
            left_out,
            listed_at: None,
        };
        let spot = Spot::new(top, 7);
        let now = Now {
            by: 1,
            walked: 5,
            full: 4,
            answers: vec![9],
            ..Now::default()
        };
        spot.write(&of, now).unwrap();
        let now = spot.now().unwrap();
        (spot, now)
    }

    /// The names a reader has of `root` from the table, and those it is to look at itself.
    fn listed(t: &Tables, root: &Path) -> BTreeMap<String, bool> {
        let at = t.at(root).table.unwrap();
        let all = at.read_dir(root).unwrap();
        all.into_iter()
            .map(|e| (e.name.into_string().unwrap(), e.ask))
            .collect()
    }

    #[test]
    fn a_listing_is_read_as_it_was_written() {
        let (_d, top, w) = walked();
        let (spot, now) = write(&top, &w, &[], &[top.join("private")]);
        assert_eq!((now.by, now.walked, now.full), (1, 5, 4));
        assert_eq!(now.answers, [9]);
        let t = spot.read(&now, &top, ROOM).unwrap();
        let want = [
            ("a", false),
            // No time was kept of it: empty, or not to be opened.
            ("nothing", true),
            ("private", true),
            ("top", false),
        ];
        let want = want.map(|(n, ask)| (n.to_string(), ask));
        assert_eq!(listed(&t, &top), BTreeMap::from(want));
        // For a computer that indexes only a folder of it.
        let t = spot.read(&now, &top.join("a"), ROOM).unwrap();
        let all = t.at(&top.join("a")).table.unwrap();
        let all = all.read_dir(&top.join("a")).unwrap();
        let one = all.iter().find(|e| e.name == "one").unwrap();
        let real = fs::metadata(top.join("a/one")).unwrap();
        assert_eq!(one.meta.len(), real.len());
        let secs = |t: io::Result<std::time::SystemTime>| {
            let since = t.unwrap().duration_since(std::time::UNIX_EPOCH);
            since.unwrap().as_secs()
        };
        assert_eq!(secs(one.meta.modified()), secs(real.modified()));
        assert!(spot.read(&now, &top.join("gone"), ROOM).is_err());

        // A folder that is not to be taken from here is left out, with what is below it.
        let (spot, now) = write(&top, &w, &["a"], &[]);
        let t = spot.read(&now, &top, ROOM).unwrap();
        assert!(listed(&t, &top)["a"]);
        assert!(spot.read(&now, &top.join("a"), ROOM).is_err());
    }

    /// The same listing is not written again, and another takes the place of the last.
    #[test]
    fn only_a_changed_listing_is_written() {
        let (_d, top, w) = walked();
        let listings = || {
            let all = fs::read_dir(top.join(FOLDER)).unwrap().flatten();
            let all = all.map(|e| e.file_name().into_string().unwrap());
            all.filter(|n| n.ends_with(".listing")).collect::<Vec<_>>()
        };
        let (_, one) = write(&top, &w, &[], &[]);
        let was = listings();
        let (_, two) = write(&top, &w, &[], &[]);
        assert_eq!(one.listing, two.listing);
        assert_eq!(listings(), was);
        let (spot, three) = write(&top, &w, &["a"], &[]);
        assert_ne!(one.listing, three.listing);
        assert_eq!(listings().len(), 1);
        assert_ne!(listings(), was);
        // Another's is left alone; one's own goes, with the folder, once the share is there.
        let notes = top.with_extension("notes");
        for me in [1, 1, 2] {
            Wrote::of(me, &spot).unwrap().note(&notes).unwrap();
        }
        assert_eq!(Wrote::all(&notes).unwrap().len(), 2);
        Wrote::withdraw_but(&notes, |_| false);
        assert_eq!(Wrote::all(&notes).unwrap().len(), 2, "out of reach");
        crate::net::MOUNTED.lock().unwrap().push(top.clone());
        Wrote::withdraw_but(&notes, |w| w.me == 1);
        assert_eq!(Wrote::all(&notes).unwrap(), [Wrote::of(1, &spot).unwrap()]);
        assert_eq!(spot.now(), Some(three));
        // So does what it wrote before it was cut off, without a word of it in `now`.
        fs::remove_file(spot.file(".now")).unwrap();
        let cut_off = spot.file(&format!("-{:016x}-{:016x}.tmp", 1, 5));
        let of_another = spot.file(&format!("-{:016x}-{:016x}.tmp", 2, 5));
        for p in [&cut_off, &of_another] {
            fs::write(p, b"names").unwrap();
        }
        assert!(spot.withdraw(1));
        assert!(!cut_off.exists() && of_another.exists());
        assert_eq!(fs::read_dir(spot.folder()).unwrap().count(), 1);
        fs::remove_file(of_another).unwrap();
        Wrote::withdraw_but(&notes, |_| false);
        crate::net::MOUNTED.lock().unwrap().retain(|p| *p != top);
        assert!(!notes.exists());
        assert!(!top.join(FOLDER).exists());
    }

    /// Old files go, but only this program's, and none through a link.
    #[test]
    fn only_old_files_of_this_program_go() {
        let (_d, top, w) = walked();
        let (spot, now) = write(&top, &w, &[], &[]);
        let old = std::time::SystemTime::now() - OLD - Duration::from_secs(60);
        let make = |dir: &Path| {
            let names = [
                "0000000000000001.now",
                "0000000000000001-0000000000000002.listing",
                "notes.txt",
                "notes-1.listing",
            ];
            names.map(|n| {
                let p = dir.join(n);
                fs::write(&p, n).unwrap();
                let f = File::options().write(true).open(&p).unwrap();
                f.set_modified(old).unwrap();
                p
            })
        };
        let made = make(&spot.folder());
        spot.tidy(Some(now.listing), 1);
        assert_eq!(made.map(|p| p.exists()), [false, false, true, true]);
        assert!(spot.now().is_some() && spot.listing(now.listing).exists());

        #[cfg(unix)]
        {
            let other = testkit::TempDir::new();
            let made = make(other.path());
            fs::remove_dir_all(spot.folder()).unwrap();
            std::os::unix::fs::symlink(other.path(), spot.folder()).unwrap();
            spot.tidy(None, 1);
            assert!(made.iter().all(|p| p.exists()));
            let index = w.snapshot(&BuildOptions::default()).unwrap();
            let of = Listing {
                index: &index,
                top: &top,
                unsure: &HashSet::new(),
                left_out: &[],
                listed_at: None,
            };
            assert!(spot.write(&of, Now::default()).is_err());
        }
    }

    /// Another kind of file in the place of one is not waited for, nor is a link followed.
    #[cfg(unix)]
    #[test]
    fn only_plain_files_are_read() {
        use std::os::unix::{ffi::OsStrExt, fs::symlink};
        let (_d, top, w) = walked();
        let (spot, now) = write(&top, &w, &[], &[]);
        let (at, kept) = (spot.file(".now"), top.join("kept"));
        fs::rename(&at, &kept).unwrap();
        symlink(&kept, &at).unwrap();
        assert!(spot.now().is_none());
        fs::remove_file(&at).unwrap();
        let name = std::ffi::CString::new(at.as_os_str().as_bytes()).unwrap();
        // SAFETY: `name` ends with a zero and outlives the call.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(spot.now().is_none());
        let file = spot.listing(now.listing);
        fs::remove_file(&file).unwrap();
        fs::create_dir(&file).unwrap();
        assert!(spot.read(&now, &top, ROOM).is_err());
    }

    /// A folder that holds folders, and was not listed since it got the time it has, is not
    /// vouched for.
    #[test]
    fn a_folder_changed_since_it_was_listed_is_left_out() {
        let (_d, top, w) = walked();
        let index = w.snapshot(&BuildOptions::default()).unwrap();
        let a = top.join("a");
        let time = crate::path::seconds(fs::metadata(&a).unwrap().modified());
        for (time, ask) in [(time, false), (time - 1, true)] {
            let of = Listing {
                index: &index,
                top: &top,
                unsure: &HashSet::new(),
                left_out: &[],
                listed_at: Some(&HashMap::from([(hash_of(&a), time)])),
            };
            let spot = Spot::new(&top, 7);
            spot.write(&of, Now::default()).unwrap();
            let t = spot.read(&spot.now().unwrap(), &top, ROOM).unwrap();
            assert_eq!(listed(&t, &top)["a"], ask);
        }
    }

    /// Whatever became of the file, or was made of it, it is an error and nothing else.
    #[test]
    fn a_damaged_listing_is_refused() {
        let (_d, top, w) = walked();
        let (spot, now) = write(&top, &w, &[], &[]);
        let file = spot.listing(now.listing);
        let good = fs::read(&file).unwrap();
        assert!(spot.read(&now, &top, 10).is_err(), "no room");
        let mut bad: Vec<Vec<u8>> = (0..good.len()).map(|n| good[..n].to_vec()).collect();
        for i in 0..good.len() {
            let mut b = good.clone();
            b[i] ^= 0x41;
            bad.push(b);
        }
        for b in &bad {
            fs::write(&file, b).unwrap();
            assert!(spot.read(&now, &top, ROOM).is_err());
        }
        // A piece that says it is small and is not, and the other way round.
        for (is, says) in [(1usize << 20, 100u32), (100, PIECE_BYTES)] {
            let packed = lz4_flex::block::compress(&vec![0; is]);
            let mut bomb = says.to_le_bytes().to_vec();
            bomb.extend((packed.len() as u32).to_le_bytes());
            bomb.extend(packed);
            fs::write(&file, bomb).unwrap();
            assert!(spot.read(&now, &top, ROOM).is_err());
        }
    }

    /// Names that lead out of their folder are no names.
    #[test]
    fn a_listing_names_nothing_outside_its_folder() {
        let (_d, top, w) = walked();
        let (spot, now) = write(&top, &w, &[], &[]);
        for name in ["..", ".", "", "a/b", "/etc", "x/", "nul\0l"] {
            let good = Entry {
                attributes: crate::table::attributes_of(false, 0),
                ..plain("good")
            };
            let chunk = mft::chunk_of(Want::Times, &[(0, vec![good, plain(name)])]);
            let packed = lz4_flex::block::compress(&chunk);
            let mut all = (chunk.len() as u32).to_le_bytes().to_vec();
            all.extend((packed.len() as u32).to_le_bytes());
            all.extend(packed);
            all.extend([0; 8]);
            let now = Now {
                listing: summed(0, &chunk),
                ..now.clone()
            };
            fs::write(spot.listing(now.listing), all).unwrap();
            let t = spot.read(&now, &top, ROOM).unwrap();
            let at = t.at(&top).table.unwrap();
            assert!(at.read_dir(&top).is_none(), "{name:?}");
        }
    }

    #[test]
    fn a_question_is_heard_answered_or_left() {
        let (_d, top, w) = walked();
        let (spot, now) = write(&top, &w, &[], &[]);
        let quick = Patience {
            heard: Duration::from_millis(50),
            answered: Duration::from_millis(50),
            look: Duration::from_millis(1),
        };
        let go = AtomicBool::new(false);
        assert_eq!(spot.ask(1, quick, &go), None, "one's own");
        assert_eq!(spot.ask(2, quick, &go), None, "nobody there");
        assert!(spot.questions().is_empty());

        let patient = Patience {
            heard: Duration::from_secs(30),
            answered: Duration::from_secs(30),
            ..quick
        };
        let (asks, stop) = (spot.clone(), Arc::new(AtomicBool::new(false)));
        let stops = stop.clone();
        let asked = std::thread::spawn(move || asks.ask(2, patient, &stops));
        let q = loop {
            if let [q] = spot.questions()[..] {
                break q;
            }
        };
        spot.hear(&[q]);
        let answer = Now {
            answers: vec![q],
            ..now.clone()
        };
        fs::write(spot.file(".now"), answer.to_text()).unwrap();
        assert_eq!(asked.join().unwrap(), Some(answer));

        stop.store(true, Relaxed);
        assert_eq!(spot.ask(2, patient, &stop), None, "told to stop");
    }

    /// Settings that find other entries keep other listings, and the rest share one.
    #[test]
    fn each_set_of_rules_has_listings_of_its_own() {
        let s = IndexSettings::default();
        let with = |f: &dyn Fn(&mut IndexSettings)| {
            let mut t = s.clone();
            f(&mut t);
            key(&t)
        };
        let mine = key(&s).unwrap();
        for f in [
            &|t: &mut IndexSettings| t.skip_hidden = true,
            &|t: &mut IndexSettings| t.skip_system = false,
            &|t: &mut IndexSettings| t.skip_names.push("x".into()),
            &|t: &mut IndexSettings| t.attributes.accessed = true,
        ] as [&dyn Fn(&mut IndexSettings); 4]
        {
            assert!(with(f).is_some_and(|k| k != mine));
        }
        for f in [
            &|t: &mut IndexSettings| t.skip_names.reverse(),
            &|t: &mut IndexSettings| t.places.push(crate::Place::index("/x")),
            &|t: &mut IndexSettings| t.share_rescan_hours = 1,
        ] as [&dyn Fn(&mut IndexSettings); 3]
        {
            assert_eq!(with(f), Some(mine));
        }
        assert_eq!(with(&|t| t.show_unreadable = false), None);
        let owner = Attributes {
            owner: true,
            ..Attributes::default()
        };
        let kept = with(&|t| t.attributes = owner);
        assert_eq!(kept.is_none(), Attributes::OWNER_INDEXED);
    }
}
