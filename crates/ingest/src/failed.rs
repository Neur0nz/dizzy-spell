//! Folders the walks could not list, and why: for showing "N folders could not be read", and so
//! that the watcher walks again, later, those that may list by then (a share that came back).
//!
//! A walk never stops for a folder it cannot list: it keeps going, and that folder's entry
//! stays in the index while what the index held inside it is left as it was (see
//! `Walked::unreadable`). This log is what tells the person which folders those are. It
//! belongs to one index: shared by the walks that feed it (`WalkOptions::failures`), emptied
//! when a walk of every root starts, and a folder leaves it as soon as a later walk lists it.
//! It is saved with the index (`encode`), since a start that catches up from the change journal
//! walks no root and would not find them again.
//! A walk that builds another index (a rebuild for new settings) keeps a log of its own, which
//! takes this one's place only with that index.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::hash::{Hash, Hasher};
use std::io;
use std::ops::Bound;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// Why a folder could not be listed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FailureKind {
    /// Access was denied. Listed again when its permissions change (the watcher sees that),
    /// never on a timer.
    NoPermission,
    /// A root that could not be reached: a share offline, a drive not plugged in. The watcher
    /// walks it once it is there.
    Unreachable,
    /// The listing failed partway or at once for another reason: a share that dropped or
    /// timed out, a read error, a name the system cannot open. Tried again later, on a share
    /// or not (`FolderFailure::next_try`): until a walk lists it, what is inside it is missing
    /// from an index built anew, or is what an older walk found.
    ReadError,
}

/// One folder that could not be listed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FolderFailure {
    pub path: PathBuf,
    pub kind: FailureKind,
    /// The system's own words for the error, as the last attempt got it.
    pub error: String,
    /// When it last failed.
    pub at: SystemTime,
    /// Listings of it that failed since it was last listed in full, counting the retries
    /// within a walk once each walk.
    pub attempts: u32,
    /// When the watcher walks it again, if it will on its own (a `ReadError`, or a folder
    /// that has listed alone since: see `Failures::relisted`); `None` when it waits for a
    /// change or for the person.
    pub next_try: Option<Instant>,
}

/// What the log holds now, for showing it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FailedFolders {
    /// The failures kept, sorted by path: at most `Failures::KEPT`.
    pub folders: Vec<FolderFailure>,
    /// Failures recorded but not kept, past `KEPT`. `folders.len() + not_kept` is how many
    /// folders could not be listed.
    pub not_kept: u64,
}

impl FailedFolders {
    /// How many folders could not be listed, kept or not.
    pub fn total(&self) -> u64 {
        self.folders.len() as u64 + self.not_kept
    }

    /// Whether every folder was listed.
    pub fn is_empty(&self) -> bool {
        self.total() == 0
    }
}

/// The log. Cheap to ask on every listing that succeeds while it is empty, as it nearly always
/// is: no lock is taken then. Otherwise a lookup under its lock, next to a listing's I/O.
#[derive(Debug, Default)]
pub struct Failures {
    inner: Mutex<Inner>,
    /// How many folders `inner` keeps, written under its lock each time that changes: read
    /// without it, a 0 says no listing has anything to remove. (A recording of the very
    /// folder being listed at that moment, on another thread, may be missed; which of the
    /// two came last is undecided then anyway.)
    kept: AtomicUsize,
}

#[derive(Debug, Default)]
struct Inner {
    folders: BTreeMap<PathBuf, FolderFailure>,
    /// Folders past `KEPT`, by the hash of their paths: enough to count each once however
    /// often it fails.
    not_kept: HashSet<u64>,
    /// Whether `folders` may hold one without permission, which one to be tried again takes
    /// the place of when the log is full.
    may_hold_denied: bool,
    /// Folders of `folders` that failed only when listed again alone (`record_alone`): the
    /// index holds what is in their folders, so listing them alone again is enough.
    alone: BTreeSet<PathBuf>,
    /// Failures not kept that were to be tried again.
    rest: Vec<Rest>,
    /// Walks of `rest` in a row after which some still failed.
    rest_tries: u32,
    /// When the last of them began.
    rest_taken: Option<Instant>,
}

/// The folders past `KEPT` that failed in a way that may pass: too many to name, so what is
/// kept is the folder that holds them, which is walked whole.
#[derive(Debug)]
struct Rest {
    top: PathBuf,
    folders: Vec<u64>,
    next_try: Instant,
}

/// The most folders kept in `Inner::rest`, and how many parts of their paths two failures must
/// share for one folder to stand for both: `/`, `mnt` and `nas`, or a drive or share, `\` and
/// a folder. Below that it would be a whole drive, or every one.
const RESTS: usize = 16;
const REST_PARTS: usize = 3;

fn shared_parts(a: &Path, b: &Path) -> usize {
    a.components()
        .zip(b.components())
        .take_while(|(x, y)| x == y)
        .count()
}

fn hash(p: &Path) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    p.hash(&mut h);
    h.finish()
}

/// The start of a saved log (`Failures::encode`).
const MAGIC: &[u8] = b"DZF1";

/// The waits before `Rest` is walked again; the last repeats. Longer than one folder's, since
/// it may be a whole share.
const REST_WAITS: [Duration; 4] = [
    Duration::from_secs(120),
    Duration::from_secs(1800),
    Duration::from_secs(4 * 3600),
    Duration::from_secs(24 * 3600),
];

/// The waits between the watcher's tries of a folder that failed with a `ReadError`: from the
/// first failure, then from each try after it. The last repeats.
const RETRY_WAITS: [Duration; 4] = [
    Duration::from_secs(30),
    Duration::from_secs(120),
    Duration::from_secs(600),
    Duration::from_secs(3600),
];

impl Inner {
    /// Make room for a folder to be tried again: one without permission, which nobody tries,
    /// is only counted from now on. False when there is none.
    fn evict_denied(&mut self) -> bool {
        if !self.may_hold_denied {
            return false;
        }
        let mut folders = self.folders.values();
        let Some(f) = folders.find(|f| f.kind == FailureKind::NoPermission) else {
            self.may_hold_denied = false;
            return false;
        };
        let p = f.path.clone();
        self.folders.remove(&p);
        self.not_kept.insert(hash(&p));
        true
    }

    /// `p`, whose path hashes to `h`, is to be tried again but not kept.
    fn add_rest(&mut self, p: &Path, h: u64, now: Instant) {
        let full = self.rest.len() >= RESTS;
        let near = self
            .rest
            .iter_mut()
            .map(|r| (shared_parts(&r.top, p), r))
            .max_by_key(|(n, _)| *n);
        // With no more room, up to the whole of its drive or share.
        if let Some((_, r)) = near.filter(|(n, _)| *n >= REST_PARTS || (full && *n > 0)) {
            while !p.starts_with(&r.top) && r.top.pop() {}
            r.folders.push(h);
            return;
        }
        let i = (self.rest_tries as usize).min(REST_WAITS.len() - 1);
        self.rest.push(Rest {
            top: p.to_path_buf(),
            folders: vec![h],
            next_try: now + REST_WAITS[i],
        });
    }
}

impl Failures {
    /// The most failures kept with their path. A walk where tens of thousands of folders fail
    /// has one cause, and the first thousand show it.
    pub const KEPT: usize = 1000;

    pub fn new() -> Failures {
        Failures::default()
    }

    /// `p` could not be listed, for `kind`, with error `e`. `retry`: the watcher walks it
    /// again later on its own (a folder that failed with a `ReadError`).
    pub fn record(&self, p: &Path, kind: FailureKind, e: &dyn std::fmt::Display, retry: bool) {
        let mut g = self.inner.lock().unwrap();
        g.alone.remove(p);
        self.put(&mut g, p, kind, e, retry);
    }

    /// `p`, whose folders the index holds, could not be listed again (the watcher's listing of
    /// a folder that changed): it is listed again later, alone. One in the log already, for a
    /// walk that never went into it, stays to be walked.
    pub(crate) fn record_alone(&self, p: &Path, e: &dyn std::fmt::Display) {
        let mut g = self.inner.lock().unwrap();
        let new = !g.folders.contains_key(p);
        self.put(&mut g, p, FailureKind::ReadError, e, true);
        if new && g.folders.contains_key(p) {
            g.alone.insert(p.to_path_buf());
        }
    }

    /// `record_alone` for a folder whose listing was not even tried, its server being down:
    /// one in the log already keeps its next try.
    pub(crate) fn not_tried(&self, p: &Path, e: &dyn std::fmt::Display) {
        if !self.inner.lock().unwrap().folders.contains_key(p) {
            self.record_alone(p, e);
        }
    }

    /// Whether listing `p` again alone is enough (`record_alone`).
    pub(crate) fn is_alone(&self, p: &Path) -> bool {
        self.kept.load(Relaxed) != 0 && self.inner.lock().unwrap().alone.contains(p)
    }

    fn put(
        &self,
        g: &mut Inner,
        p: &Path,
        kind: FailureKind,
        e: &dyn std::fmt::Display,
        retry: bool,
    ) {
        let now = Instant::now();
        let at = SystemTime::now();
        let error = e.to_string();
        if let Some(f) = g.folders.get_mut(p) {
            f.attempts = f.attempts.saturating_add(1);
            f.kind = kind;
            f.error = error;
            f.at = at;
            f.next_try = retry.then(|| now + Self::wait(f.attempts));
            return;
        }
        if g.folders.len() >= Self::KEPT && !(retry && g.evict_denied()) {
            let h = hash(p);
            let new = g.not_kept.insert(h);
            // One that fails again is in there already.
            if retry && (new || !g.rest.iter().any(|r| p.starts_with(&r.top))) {
                g.add_rest(p, h, now);
            }
            self.count(g);
            return;
        }
        g.may_hold_denied |= !retry;
        g.folders.insert(
            p.to_path_buf(),
            FolderFailure {
                path: p.to_path_buf(),
                kind,
                error,
                at,
                attempts: 1,
                next_try: retry.then(|| now + Self::wait(1)),
            },
        );
        self.count(g);
    }

    /// `p` was listed in full by a walk, which goes on into its folders: it is no longer a
    /// failure.
    pub(crate) fn listed(&self, p: &Path) {
        if self.kept.load(Relaxed) == 0 {
            return;
        }
        let mut g = self.inner.lock().unwrap();
        g.alone.remove(p);
        if g.folders.remove(p).is_some() || g.not_kept.remove(&hash(p)) {
            self.count(&g);
        }
    }

    /// `p` was listed, with `children`: forget the failures below it that lie in none of them.
    /// Their folders were deleted, renamed or left out since, and nothing would list them again
    /// to say so.
    pub(crate) fn keep_in(&self, p: &Path, children: &[crate::list::Child]) {
        if self.kept.load(Relaxed) == 0 {
            return;
        }
        let gone: Vec<PathBuf> = {
            let g = self.inner.lock().unwrap();
            let below = g
                .folders
                .range::<Path, _>((Bound::Excluded(p), Bound::Unbounded));
            let mut tops: Vec<PathBuf> = below
                .map(|(k, _)| k)
                .take_while(|k| k.starts_with(p))
                .filter_map(|k| Some(p.join(k.strip_prefix(p).ok()?.components().next()?)))
                .collect();
            tops.dedup();
            tops
        };
        if gone.is_empty() {
            return;
        }
        let there: HashSet<&std::ffi::OsStr> = children
            .iter()
            .filter(|c| c.meta.is_dir)
            .map(|c| c.name.as_os_str())
            .collect();
        for top in gone {
            if !top.file_name().is_some_and(|n| there.contains(n)) {
                self.forget_under(&top);
            }
        }
    }

    /// `p` was listed again alone (the watcher's `relist`), which does not go into its
    /// folders: if it is in the log, what is inside them is still missing (its listing failed
    /// before they were walked). It stays, due now, so that the watcher walks it whole at its
    /// next look (`due`), and that walk's listing takes it out. One that had only failed alone
    /// is done.
    pub(crate) fn relisted(&self, p: &Path) {
        if self.kept.load(Relaxed) == 0 {
            return;
        }
        let mut g = self.inner.lock().unwrap();
        if g.alone.remove(p) {
            g.folders.remove(p);
            self.count(&g);
        } else if let Some(f) = g.folders.get_mut(p) {
            f.next_try = Some(Instant::now());
        }
    }

    /// Forget every failure: a walk of every root starts, and finds them again.
    pub(crate) fn clear(&self) {
        let mut g = self.inner.lock().unwrap();
        *g = Inner::default();
        self.kept.store(0, Relaxed);
    }

    /// Forget every failure but those at or below `roots`: the others are walked now, which
    /// finds them again, and these are not. Those past `KEPT` are known only by their hashes,
    /// so they stay with any root that does, until a walk lists them.
    pub(crate) fn keep_under(&self, roots: &[PathBuf]) {
        if roots.is_empty() {
            return self.clear();
        }
        let under = |p: &Path| roots.iter().any(|r| p.starts_with(r));
        let mut g = self.inner.lock().unwrap();
        g.folders.retain(|k, _| under(k));
        g.alone.retain(|k| under(k));
        g.rest.retain(|r| under(&r.top));
        self.count(&g);
    }

    /// The log as bytes, for `restore` in a later run on the same machine; `None` when there
    /// is nothing in it.
    pub fn encode(&self) -> Option<Vec<u8>> {
        fn put(out: &mut Vec<u8>, b: &[u8]) {
            out.extend_from_slice(&(b.len() as u32).to_le_bytes());
            out.extend_from_slice(b);
        }
        let g = self.inner.lock().unwrap();
        if g.folders.is_empty() && g.not_kept.is_empty() {
            return None;
        }
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&(g.folders.len() as u32).to_le_bytes());
        for f in g.folders.values() {
            let kind = match f.kind {
                FailureKind::NoPermission => 0,
                FailureKind::Unreachable => 1,
                FailureKind::ReadError => 2,
            };
            let retry = u8::from(f.next_try.is_some()) << 2;
            out.push(kind | retry | u8::from(g.alone.contains(&f.path)) << 3);
            let at = f.at.duration_since(SystemTime::UNIX_EPOCH);
            out.extend_from_slice(&at.map_or(0, |d| d.as_secs()).to_le_bytes());
            put(&mut out, f.path.as_os_str().as_encoded_bytes());
            put(&mut out, f.error.as_bytes());
        }
        for h in &g.not_kept {
            out.extend_from_slice(&h.to_le_bytes());
        }
        Some(out)
    }

    /// Take in what `encode` gave in an earlier run, in place of what the log holds. A folder
    /// that was to be tried again is, after the first wait. False, with the log as it was, for
    /// bytes that are not a whole log of this format.
    pub fn restore(&self, bytes: &[u8]) -> bool {
        let Some(read) = Self::decode(bytes) else {
            return false;
        };
        let mut g = self.inner.lock().unwrap();
        *g = read;
        self.count(&g);
        true
    }

    fn decode(bytes: &[u8]) -> Option<Inner> {
        let mut rest = bytes.strip_prefix(MAGIC)?;
        let mut take = |n: usize| -> Option<&[u8]> {
            let (a, b) = rest.split_at_checked(n)?;
            rest = b;
            Some(a)
        };
        let mut g = Inner::default();
        let n = u32::from_le_bytes(take(4)?.try_into().ok()?);
        for _ in 0..n {
            let what = take(1)?[0];
            let kind = match what & 3 {
                0 => FailureKind::NoPermission,
                1 => FailureKind::Unreachable,
                2 => FailureKind::ReadError,
                _ => return None,
            };
            let at = u64::from_le_bytes(take(8)?.try_into().ok()?);
            let len = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
            let path = crate::journal::path_from(take(len)?);
            let len = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
            let error = String::from_utf8(take(len)?.to_vec()).ok()?;
            // A name that is no text (Windows): left out, as the journal's marks leave it.
            let Some(path) = path else { continue };
            let retry = what & 4 != 0;
            g.may_hold_denied |= !retry;
            if what & 8 != 0 {
                g.alone.insert(path.clone());
            }
            g.folders.insert(
                path.clone(),
                FolderFailure {
                    path,
                    kind,
                    error,
                    at: SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(at))?,
                    attempts: 1,
                    next_try: retry.then(|| Instant::now() + Self::wait(1)),
                },
            );
        }
        while let Some(h) = take(8) {
            g.not_kept.insert(u64::from_le_bytes(h.try_into().ok()?));
        }
        rest.is_empty().then_some(g)
    }

    /// Forget the failures at or below `p`: it left the index (a place removed, a folder gone).
    pub(crate) fn forget_under(&self, p: &Path) {
        let mut g = self.inner.lock().unwrap();
        g.folders.retain(|k, _| !k.starts_with(p));
        g.alone.retain(|k| !k.starts_with(p));
        let gone = g.rest.extract_if(.., |r| r.top.starts_with(p));
        for h in gone.flat_map(|r| r.folders).collect::<Vec<_>>() {
            g.not_kept.remove(&h);
        }
        self.count(&g);
    }

    /// At most `most` of the folders due for another try at `now`, in path order; the others
    /// stay due, for the next call. Each taken is given its next wait already, so a try that
    /// neither fails nor succeeds (the watcher stopped) is not taken again at once; one that
    /// fails again records its next try anew.
    pub(crate) fn due(&self, now: Instant, most: usize) -> Vec<PathBuf> {
        let mut g = self.inner.lock().unwrap();
        let mut out = Vec::new();
        for f in g.folders.values_mut() {
            if out.len() >= most {
                break;
            }
            if f.next_try.is_some_and(|t| t <= now) {
                f.next_try = Some(now + Self::wait(f.attempts.saturating_add(1)));
                out.push(f.path.clone());
            }
        }
        out
    }

    /// When the next folder is due for another try, of all those `due` and `rest_due` give.
    pub(crate) fn next_due(&self) -> Option<Instant> {
        let g = self.inner.lock().unwrap();
        let named = g.folders.values().filter_map(|f| f.next_try);
        named.chain(g.rest.iter().map(|r| r.next_try)).min()
    }

    /// The folders that hold the failures past `KEPT`, when due to be walked again at `now`.
    /// Each stays due until `rest_taken` or `rest_waits`.
    pub(crate) fn rest_due(&self, now: Instant) -> Vec<PathBuf> {
        let mut g = self.inner.lock().unwrap();
        if g.rest.is_empty() {
            // The last walk of them, made since, left none.
            g.rest_tries = 0;
        }
        let due = g.rest.iter().filter(|r| r.next_try <= now);
        due.map(|r| r.top.clone()).collect()
    }

    /// `top`, one of `rest_due`, is walked now: what is kept of it is forgotten, and the walk
    /// finds the folders that still fail.
    pub(crate) fn rest_taken(&self, top: &Path, now: Instant) {
        let mut g = self.inner.lock().unwrap();
        if g.rest_taken != Some(now) {
            // Those due together count as one try.
            g.rest_taken = Some(now);
            g.rest_tries = g.rest_tries.saturating_add(1);
        }
        let taken = g.rest.extract_if(.., |r| r.top == top);
        for h in taken.flat_map(|r| r.folders).collect::<Vec<_>>() {
            g.not_kept.remove(&h);
        }
        self.count(&g);
    }

    /// `top`, one of `rest_due`, cannot be walked now: its share is still away.
    pub(crate) fn rest_waits(&self, top: &Path, now: Instant) {
        let mut g = self.inner.lock().unwrap();
        for r in g.rest.iter_mut().filter(|r| r.top == top) {
            r.next_try = now + REST_WAITS[0];
        }
    }

    fn count(&self, g: &Inner) {
        self.kept.store(g.folders.len() + g.not_kept.len(), Relaxed);
    }

    /// What the log holds now.
    pub fn snapshot(&self) -> FailedFolders {
        let g = self.inner.lock().unwrap();
        FailedFolders {
            folders: g.folders.values().cloned().collect(),
            not_kept: g.not_kept.len() as u64,
        }
    }

    /// The wait before the try after `attempts` failures.
    fn wait(attempts: u32) -> Duration {
        let i = (attempts.max(1) - 1) as usize;
        RETRY_WAITS[i.min(RETRY_WAITS.len() - 1)]
    }
}

/// Whether a listing that failed with `e` may succeed if tried again in a moment: the network
/// dropped, timed out or was busy, or the system was interrupted. A name the system cannot
/// open, a path too long, a disk error: not worth the wait.
pub(crate) fn transient(e: &io::Error) -> bool {
    use io::ErrorKind::*;
    if matches!(
        e.kind(),
        TimedOut
            | Interrupted
            | WouldBlock
            | ConnectionReset
            | ConnectionAborted
            | ConnectionRefused
            | NotConnected
            | BrokenPipe
            | UnexpectedEof
            | ResourceBusy
            | HostUnreachable
            | NetworkUnreachable
            | NetworkDown
    ) {
        return true;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::*;
        too_busy(e)
            || matches!(
                e.raw_os_error().map(|c| c as u32),
                Some(
                    ERROR_REM_NOT_LIST
                        | ERROR_BAD_NETPATH
                        | ERROR_DEV_NOT_EXIST
                        | ERROR_BAD_NET_RESP
                        | ERROR_UNEXP_NET_ERR
                        | ERROR_NETNAME_DELETED
                        // A share restarting.
                        | ERROR_BAD_NET_NAME
                        | ERROR_SEM_TIMEOUT
                        | ERROR_VC_DISCONNECTED
                        | ERROR_CONNECTION_UNAVAIL
                        | ERROR_NO_NET_OR_BAD_PATH
                        | ERROR_NO_NETWORK
                        | ERROR_CONNECTION_REFUSED
                        | ERROR_NETWORK_UNREACHABLE
                        | ERROR_CONNECTION_ABORTED
                        // A server that starts.
                        | ERROR_NO_LOGON_SERVERS
                        | ERROR_TIMEOUT
                        // A mapped drive's.
                        | ERROR_NOT_CONNECTED
                )
            )
    }
    #[cfg(unix)]
    {
        // EIO on a CIFS or NFS mount is what a dropped connection usually looks like, and
        // EHOSTDOWN what CIFS says after; ESTALE on NFS a handle the server forgot, which a
        // fresh listing gets past.
        matches!(
            e.raw_os_error(),
            Some(libc::EIO | libc::EHOSTDOWN | libc::ESTALE | libc::EAGAIN)
        )
    }
    #[cfg(not(any(windows, unix)))]
    {
        false
    }
}

/// Whether `e` is a server that says it is too busy or short of something, rather than one
/// that dropped the connection: it is up, and worth a longer wait. Our own SMB client says so
/// as `ResourceBusy`; Windows' client with codes of its own.
pub(crate) fn too_busy(e: &io::Error) -> bool {
    #[cfg(windows)]
    let says_so = {
        use windows_sys::Win32::Foundation::*;
        matches!(
            e.raw_os_error().map(|c| c as u32),
            Some(
                ERROR_NETWORK_BUSY
                    | ERROR_TOO_MANY_CMDS
                    // The server takes no more connections now.
                    | ERROR_REQ_NOT_ACCEP
                    | ERROR_NOT_ENOUGH_SERVER_MEMORY
                    | ERROR_NO_SYSTEM_RESOURCES
            )
        )
    };
    #[cfg(not(windows))]
    let says_so = false;
    says_so || e.kind() == io::ErrorKind::ResourceBusy
}

/// Whether a listing on a share that failed with `e` says that fewer should be in flight: the
/// network or the server gave way (`transient`), or this machine ran out of open files or
/// memory. Any other error is the folder's own, whatever the load: a walk past many folders it
/// cannot open must not take them for a server that is overwhelmed.
pub(crate) fn pushes_back(e: &io::Error) -> bool {
    #[cfg(windows)]
    let no_more_files =
        e.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_TOO_MANY_OPEN_FILES as i32);
    #[cfg(unix)]
    let no_more_files = matches!(e.raw_os_error(), Some(libc::EMFILE | libc::ENFILE));
    #[cfg(not(any(windows, unix)))]
    let no_more_files = false;
    transient(e) || no_more_files || e.kind() == io::ErrorKind::OutOfMemory
}

#[cfg(test)]
mod tests {
    use super::*;

    fn err() -> io::Error {
        io::Error::new(io::ErrorKind::TimedOut, "timed out")
    }

    #[test]
    fn a_listing_that_succeeds_removes_its_failure() {
        let f = Failures::new();
        f.record(Path::new("/a/b"), FailureKind::ReadError, &err(), true);
        f.record(Path::new("/a/c"), FailureKind::NoPermission, &err(), false);
        assert_eq!(f.snapshot().total(), 2);
        f.listed(Path::new("/a/b"));
        f.listed(Path::new("/a/zzz"));
        let s = f.snapshot();
        assert_eq!(s.total(), 1);
        assert_eq!(s.folders[0].path, Path::new("/a/c"));
        f.clear();
        assert!(f.snapshot().is_empty());
    }

    #[test]
    fn failing_again_counts_attempts_and_waits_longer() {
        let f = Failures::new();
        let p = Path::new("/nas/x");
        f.record(p, FailureKind::ReadError, &err(), true);
        let first = f.snapshot().folders[0].next_try.unwrap();
        assert!(f.due(Instant::now(), 99).is_empty());
        let later = Instant::now() + Duration::from_secs(31);
        assert_eq!(f.due(later, 99), vec![p.to_path_buf()]);
        // Taken: not due again at the same moment.
        assert!(f.due(later, 99).is_empty());
        f.record(p, FailureKind::ReadError, &err(), true);
        let s = f.snapshot();
        assert_eq!(s.folders[0].attempts, 2);
        assert!(s.folders[0].next_try.unwrap() > first + Duration::from_secs(60));
        // No permission waits for a change, not a timer.
        f.record(
            Path::new("/nas/y"),
            FailureKind::NoPermission,
            &err(),
            false,
        );
        assert_eq!(
            f.due(Instant::now() + Duration::from_secs(99_999), 99),
            vec![p.to_path_buf()]
        );
    }

    /// A tick takes at most so many folders; the others stay due, and the next takes them.
    #[test]
    fn due_folders_are_taken_a_few_at_a_time() {
        let f = Failures::new();
        for i in 0..5 {
            f.record(
                &PathBuf::from(format!("/nas/{i}")),
                FailureKind::ReadError,
                &err(),
                true,
            );
        }
        let later = Instant::now() + Duration::from_secs(31);
        let first = f.due(later, 2);
        assert_eq!(first.len(), 2);
        let second = f.due(later, 2);
        assert_eq!(second.len(), 2);
        let third = f.due(later, 2);
        assert_eq!(third.len(), 1);
        assert!(f.due(later, 2).is_empty());
        let mut all: Vec<PathBuf> = [first, second, third].concat();
        all.dedup();
        assert_eq!(all.len(), 5);
    }

    /// A folder listed alone stays in the log, due at once: its folders were never walked.
    /// One that never failed is not added.
    #[test]
    fn a_folder_listed_alone_is_due_at_once() {
        let f = Failures::new();
        let p = Path::new("/a/b");
        f.record(p, FailureKind::NoPermission, &err(), false);
        assert!(f
            .due(Instant::now() + Duration::from_secs(99_999), 9)
            .is_empty());
        f.relisted(p);
        f.relisted(Path::new("/a/c"));
        assert_eq!(f.snapshot().total(), 1);
        assert_eq!(f.due(Instant::now(), 9), vec![p.to_path_buf()]);
        f.listed(p);
        assert!(f.snapshot().is_empty());
        // Empty, a listing takes no lock; recording again is seen.
        f.record(p, FailureKind::ReadError, &err(), true);
        f.listed(p);
        assert!(f.snapshot().is_empty());
    }

    #[test]
    fn a_saved_log_comes_back_and_keeps_what_is_not_walked() {
        let f = Failures::new();
        assert_eq!(f.encode(), None);
        let (a, b) = (Path::new("/r/a"), Path::new("/s/b"));
        f.record(a, FailureKind::NoPermission, &err(), false);
        f.record(b, FailureKind::ReadError, &err(), true);
        f.record_alone(Path::new("/s/c"), &err());
        let saved = f.encode().unwrap();
        let g = Failures::new();
        assert!(g.restore(&saved));
        let (was, is) = (f.snapshot(), g.snapshot());
        assert_eq!(is.folders.len(), 3);
        for (x, y) in was.folders.iter().zip(&is.folders) {
            assert_eq!((&x.path, x.kind, &x.error), (&y.path, y.kind, &y.error));
            assert_eq!(x.next_try.is_some(), y.next_try.is_some());
        }
        assert!(g.is_alone(Path::new("/s/c")) && !g.is_alone(b));
        // Not a whole log: refused, and nothing changes.
        assert!(!g.restore(&saved[..saved.len() - 1]) && !g.restore(b"DZF9"));
        assert_eq!(g.snapshot(), is);

        g.keep_under(&[PathBuf::from("/r")]);
        let kept = g.snapshot().folders;
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].path, a);
        g.keep_under(&[]);
        assert!(g.snapshot().is_empty());

        // Those past the kept count come back too, and leave as they are listed.
        for i in 0..Failures::KEPT + 2 {
            let p = PathBuf::from(format!("/r/{i:05}"));
            f.record(&p, FailureKind::NoPermission, &err(), false);
        }
        let total = f.snapshot().total();
        assert!(g.restore(&f.encode().unwrap()));
        assert_eq!(g.snapshot().total(), total);
        g.listed(&PathBuf::from(format!("/r/{:05}", Failures::KEPT + 1)));
        assert_eq!(g.snapshot().total(), total - 1);
    }

    #[test]
    fn past_the_kept_count_failures_are_only_counted() {
        let f = Failures::new();
        for i in 0..Failures::KEPT + 5 {
            f.record(
                &PathBuf::from(format!("/d/{i}")),
                FailureKind::ReadError,
                &err(),
                false,
            );
        }
        let s = f.snapshot();
        assert_eq!(s.folders.len(), Failures::KEPT);
        assert_eq!(s.not_kept, 5);
        assert_eq!(s.total(), Failures::KEPT as u64 + 5);
        f.forget_under(Path::new("/d"));
        assert_eq!(f.snapshot().folders.len(), 0);
    }

    /// The folders past the kept count that may pass are walked again too, through the folder
    /// that holds them all, less and less often; ones without permission are not.
    #[test]
    fn failures_past_the_kept_count_are_tried_again_together() {
        let f = Failures::new();
        let fail = |p: String, retry| {
            f.record(Path::new(&p), FailureKind::ReadError, &err(), retry);
        };
        for i in 0..Failures::KEPT {
            fail(format!("/d/{i}"), true);
        }
        let later = |s| Instant::now() + Duration::from_secs(s);
        fail("/no/permission".into(), false);
        assert!(f.rest_due(later(99_999)).is_empty());
        for _ in 0..3 {
            for p in ["/nas/m/a/b/1", "/nas/m/a/b/2", "/nas/m/a/c/x/y", "/other/z"] {
                fail(p.into(), true);
            }
        }
        assert_eq!(f.snapshot().not_kept, 5, "each counted once");
        assert!(f.rest_due(later(119)).is_empty());
        let both: Vec<PathBuf> = vec!["/nas/m/a".into(), "/other/z".into()];
        assert_eq!(f.rest_due(later(121)), both);
        // One share is still away: tried again soon. The other is walked, and fails in part.
        f.rest_waits(Path::new("/nas/m/a"), later(121));
        f.rest_taken(Path::new("/other/z"), later(121));
        assert_eq!(f.snapshot().not_kept, 4);
        assert!(f.rest_due(later(200)).is_empty());
        fail("/other/z".into(), true);
        assert_eq!(f.rest_due(later(250)), both[..1], "less often each time");
        assert_eq!(f.rest_due(later(1801)), both);
        f.listed(Path::new("/nas/m/a/b/1"));
        assert_eq!(f.snapshot().not_kept, 4);
        for p in &both {
            f.rest_taken(p, later(1801));
        }
        assert_eq!(f.snapshot().not_kept, 1);
        // A walk that left none starts the waits over.
        assert!(f.rest_due(later(0)).is_empty());
        fail("/nas/m/a/b/1".into(), true);
        assert_eq!(f.rest_due(later(121)).len(), 1);
        f.forget_under(Path::new("/nas"));
        assert!(f.rest_due(later(99_999)).is_empty());
    }

    /// Many folders without permission leave room in the log for those to be tried again, and
    /// walks that find them again count each once.
    #[test]
    fn folders_without_permission_do_not_crowd_out_the_others() {
        let f = Failures::new();
        let n = 2 * Failures::KEPT;
        for _ in 0..3 {
            for i in 0..n {
                let p = PathBuf::from(format!("/nas/m/{i}"));
                f.record(&p, FailureKind::NoPermission, &err(), false);
            }
        }
        assert_eq!(f.snapshot().total(), n as u64);
        let p = Path::new("/nas/m/dropped");
        f.record(p, FailureKind::ReadError, &err(), true);
        assert_eq!(f.snapshot().total(), n as u64 + 1);
        let later = Instant::now() + Duration::from_secs(31);
        assert_eq!(f.due(later, 9), vec![p.to_path_buf()]);
        assert!(f.rest_due(later + Duration::from_secs(999)).is_empty());
    }

    /// A folder that failed only when listed again alone leaves the log once it lists; one a
    /// walk could not go into stays for a walk, however its listings alone fare.
    #[test]
    fn a_folder_that_failed_alone_is_done_once_it_lists() {
        let f = Failures::new();
        let (a, b) = (Path::new("/nas/a"), Path::new("/nas/b"));
        f.record_alone(a, &err());
        f.record(b, FailureKind::ReadError, &err(), true);
        f.record_alone(b, &err());
        assert!(f.is_alone(a) && !f.is_alone(b));
        f.relisted(a);
        f.relisted(b);
        let s = f.snapshot();
        assert_eq!(s.total(), 1);
        assert_eq!(s.folders[0].path, b);
        // A walk that cannot go into it makes it one to walk.
        f.record_alone(a, &err());
        f.record(a, FailureKind::ReadError, &err(), true);
        assert!(!f.is_alone(a));
    }

    #[test]
    fn network_drops_are_transient_and_bad_names_are_not() {
        assert!(transient(&io::Error::from(io::ErrorKind::TimedOut)));
        assert!(transient(&io::Error::from(io::ErrorKind::ConnectionReset)));
        assert!(!transient(&io::Error::from(io::ErrorKind::InvalidInput)));
        assert!(!transient(&io::Error::from(
            io::ErrorKind::PermissionDenied
        )));
    }
}
