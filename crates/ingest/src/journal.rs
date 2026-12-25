//! Restart catch-up from a volume's change journal (NTFS's USN journal), read without
//! administrator rights.
//!
//! Every change on an NTFS volume appends a record to the volume's journal, naming the file
//! (by file id) and the folder it is in (by the folder's file id). While the watcher follows
//! changes it keeps a *mark* with the index: for each root, the journal's id and the position
//! of its next record, taken when every change before that position had reached the index.
//! The mark is saved with the index (`Writer::set_mark`). At the next start the journal is
//! read from the saved position: each folder it names is listed again and each folder that
//! appeared is walked, instead of walking the roots whole. A root is walked whole when the
//! journal cannot answer for it: no journal (another file system, a share), another journal
//! (deleted and made again), records dropped since the mark (the journal wrapped), the root
//! itself replaced, other indexing settings, or too many changed folders.
//!
//! Records read without rights leave the names out, but keep both file ids, which is all this
//! needs: a file id is turned back into a path with `OpenFileById`, so no table of file ids is
//! kept. A folder that no longer exists cannot be opened; the record of its removal names the
//! folder above it, which is listed again and drops it.
//!
//! Why a mark stays right: it is taken from the journal only after the watcher has set up its
//! watches, so a change after it is either in the journal after the mark or seen by the
//! watcher, and is sent to the writer only once every event that arrived before it was
//! sent. Listing a folder again is always safe ("this folder holds exactly this"), so reading
//! the journal from too early only costs time. Two things would break that, and keep the mark
//! where it was instead: a writer that dropped changes (an item failed) refuses later marks
//! (`Writer::restart`), and a root deleted and made again while running, whose old watch saw
//! nothing of the new folder, is left out of later marks (`Journal::sample`), so it is walked.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Where a root's volume and its journal stand now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RootPos {
    /// The volume's serial number.
    pub volume: u32,
    /// The root folder's own file id: another folder at the same path has another one.
    pub root_id: u64,
    /// The journal's id: another journal on the volume has another one.
    pub journal: u64,
    /// The oldest record still kept.
    pub first: i64,
    /// Where the next record will go.
    pub next: i64,
    /// How large the journal may grow, in bytes, before its oldest records are dropped (0
    /// when not known). Not saved in marks.
    pub size: u64,
}

/// One journal record, as far as catch-up reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Record {
    pub id: u64,
    pub parent: u64,
    pub reason: u32,
    pub dir: bool,
}

/// For a folder, reasons to walk it: it was created (`USN_REASON_FILE_CREATE`), renamed or
/// moved to here (`RENAME_NEW_NAME`), had its permissions changed (`SECURITY_CHANGE`: a folder
/// that could not be read may be readable now), or its attributes (`BASIC_INFO_CHANGE`: hidden
/// and system cleared, a folder the rules left out is in now; its parent's listing adds only
/// the folder, not what is in it).
const ARRIVED: u32 = 0x100 | 0x2000 | 0x800 | 0x8000;

/// Why the journal cannot say what changed since a position.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) enum Gap {
    /// Another journal, records dropped since the position, or too much changed: walk.
    Lost,
    /// No journal here, or reading it failed.
    Unreadable,
}

/// The operating system's side: journals, records and file ids. A fake in tests.
pub(crate) trait Volumes: Send + Sync {
    /// The journal of the volume holding `root`, a folder; `None` when it has none.
    fn locate(&self, root: &Path) -> Option<RootPos>;
    /// Hand every record from `from` up to at least `to` of journal `journal` to `each`, on the
    /// volume holding `root`. `each` returns false to stop early.
    fn read(
        &self,
        root: &Path,
        journal: u64,
        from: i64,
        to: i64,
        each: &mut dyn FnMut(Record) -> bool,
    ) -> Result<(), Gap>;
    /// The path of the entry with file id `id` on the volume holding `root`, in the form roots
    /// are normalised to; `None` when it is gone or cannot be opened.
    fn path_of(&self, root: &Path, id: u64) -> Option<PathBuf>;
    /// `path_of` for each of `ids`, in order. One thread runs a batch: a platform can share
    /// work between the ids of one batch (Windows opens the root once).
    fn paths_of(&self, root: &Path, ids: &[u64]) -> Vec<Option<PathBuf>> {
        ids.iter().map(|&id| self.path_of(root, id)).collect()
    }
}

/// A volume's journal, as it stands.
#[cfg(windows)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct JournalState {
    pub id: u64,
    /// Where the first record since it was made went, and where the next will go.
    pub lowest: i64,
    pub next: i64,
    /// How large it may grow, in bytes.
    pub size: u64,
}

/// The journal of the volume holding `folder`, or `None` when it keeps none.
#[cfg(windows)]
pub(crate) fn state_of(folder: &Path) -> std::io::Result<Option<JournalState>> {
    win::state_of(folder)
}

/// The same, by an open file or folder of the volume, or the volume itself.
#[cfg(windows)]
pub(crate) use win::state;

/// The volumes of this platform: the NTFS journal on Windows, nothing elsewhere.
pub(crate) fn system() -> Option<Arc<dyn Volumes>> {
    #[cfg(windows)]
    {
        Some(Arc::new(win::Ntfs))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// More changed folders than this and walking is about as quick as listing them one by one.
pub(crate) const MAX_FOLDERS: usize = 100_000;

/// What a mark holds: the settings it was taken under, and each root's journal position.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Mark {
    pub settings: u64,
    pub roots: Vec<(PathBuf, RootPos)>,
}

const MAGIC: &[u8; 4] = b"DZJ1";

impl Mark {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&self.settings.to_le_bytes());
        out.extend_from_slice(&(self.roots.len() as u32).to_le_bytes());
        for (path, p) in &self.roots {
            let b = path.as_os_str().as_encoded_bytes();
            out.extend_from_slice(&(b.len() as u32).to_le_bytes());
            out.extend_from_slice(b);
            out.extend_from_slice(&p.volume.to_le_bytes());
            out.extend_from_slice(&p.root_id.to_le_bytes());
            out.extend_from_slice(&p.journal.to_le_bytes());
            out.extend_from_slice(&p.next.to_le_bytes());
        }
        out
    }

    /// `None` for anything that is not a whole mark of this format.
    pub fn decode(b: &[u8]) -> Option<Mark> {
        let mut at = 0usize;
        let mut take = |n: usize| -> Option<&[u8]> {
            let s = b.get(at..at.checked_add(n)?)?;
            at += n;
            Some(s)
        };
        if take(4)? != MAGIC {
            return None;
        }
        let settings = u64::from_le_bytes(take(8)?.try_into().ok()?);
        let n = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
        let mut roots = Vec::new();
        for _ in 0..n {
            let len = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
            let bytes = take(len)?;
            // Saved by this program on this platform: the bytes came from `as_encoded_bytes`.
            // Checked as far as the platform allows before they become a path again.
            let path = path_from(bytes)?;
            let volume = u32::from_le_bytes(take(4)?.try_into().ok()?);
            let root_id = u64::from_le_bytes(take(8)?.try_into().ok()?);
            let journal = u64::from_le_bytes(take(8)?.try_into().ok()?);
            let next = i64::from_le_bytes(take(8)?.try_into().ok()?);
            roots.push((
                path,
                RootPos {
                    volume,
                    root_id,
                    journal,
                    first: 0,
                    next,
                    size: 0,
                },
            ));
        }
        (at == b.len()).then_some(Mark { settings, roots })
    }
}

#[cfg(unix)]
pub(crate) fn path_from(b: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(b)))
}

#[cfg(not(unix))]
pub(crate) fn path_from(b: &[u8]) -> Option<PathBuf> {
    // Valid UTF-8 is valid WTF-8; a path with unpaired surrogates is refused, so that root
    // is walked.
    std::str::from_utf8(b).ok().map(PathBuf::from)
}

/// A stable hash of anything with a `Debug` form: FNV-1a over that form. For the settings a
/// mark was taken under; a change of form between versions only costs one walk.
pub(crate) fn settings_hash(x: &impl std::fmt::Debug) -> u64 {
    oskit::fnv1a(format!("{x:?}").bytes())
}

/// The journal state a watcher keeps: which volumes, the settings hash marks carry, and which
/// folder each root was when the watcher started.
pub(crate) struct Journal {
    vols: Arc<dyn Volumes>,
    settings: u64,
    /// The roots, normalised, each with its folder's file id when the watcher started (`None`
    /// without a journal then).
    roots: Vec<(PathBuf, Option<u64>)>,
    /// How fast each journal fills, from the positions `sample` took.
    fill: Mutex<Fill>,
}

impl Journal {
    /// Call once the watches are in place: each root's folder is taken as it is now.
    pub fn new(vols: Arc<dyn Volumes>, settings: u64, roots: &[PathBuf]) -> Journal {
        let roots = roots
            .iter()
            .map(|r| (r.clone(), vols.locate(r).map(|p| p.root_id)))
            .collect();
        Journal {
            vols,
            settings,
            roots,
            fill: Mutex::default(),
        }
    }

    /// Where every root's journal stands now. Roots without one are left out of the mark, and
    /// so are walked at the next start. So is a root whose folder is not the one it was when
    /// the watcher started (deleted and made again since): the watch stayed on the old folder
    /// and saw nothing of the new one, so a mark must not claim it. `None` when no root is
    /// left.
    pub fn sample(&self) -> Option<Mark> {
        self.sample_at(Instant::now())
    }

    fn sample_at(&self, now: Instant) -> Option<Mark> {
        // A root without a journal at the start is never asked for again: it may be on a share,
        // where each look is a round trip, or a long wait while the share is offline.
        let located: Vec<(PathBuf, u64, RootPos)> = self
            .roots
            .iter()
            .filter_map(|(r, id)| Some((r.clone(), (*id)?, self.vols.locate(r)?)))
            .collect();
        self.fill
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .see(now, located.iter().map(|(r, _, p)| (r, p)));
        let roots: Vec<(PathBuf, RootPos)> = located
            .into_iter()
            .filter(|(_, id, p)| p.root_id == *id)
            .map(|(r, _, p)| (r, p))
            .collect();
        (!roots.is_empty()).then_some(Mark {
            settings: self.settings,
            roots,
        })
    }

    /// A journal for other roots or settings that keeps what `self` learnt of how fast the
    /// journals fill (keyed by volume and journal, so still right for the ones kept), and which
    /// folder each root was: one made again since is still not to be claimed (`sample`).
    pub fn renew(&self, settings: u64, roots: &[PathBuf]) -> Journal {
        let mut j = Journal::new(self.vols.clone(), settings, roots);
        for (r, id) in &mut j.roots {
            let was = self.roots.iter().find(|(old, _)| old == r);
            *id = was.and_then(|w| w.1).or(*id);
        }
        *j.fill.lock().unwrap_or_else(|e| e.into_inner()) =
            std::mem::take(&mut *self.fill.lock().unwrap_or_else(|e| e.into_inner()));
        j
    }

    /// How fast each journal fills and how long it holds, as of the last `sample`.
    pub fn fill(&self) -> Vec<JournalNow> {
        self.fill.lock().unwrap_or_else(|e| e.into_inner()).now()
    }

    /// What to do to bring an index saved with `saved` up to date.
    pub fn plan(&self, saved: Option<&[u8]>) -> Plan {
        let roots: Vec<PathBuf> = self.roots.iter().map(|(r, _)| r.clone()).collect();
        plan(
            &roots,
            saved.and_then(Mark::decode).as_ref(),
            self.settings,
            &*self.vols,
            MAX_FOLDERS,
        )
    }
}

/// A change journal as the watcher sees it fill (`WatchHandle::journals_now`): how much it
/// keeps, how fast it grows, and so how long the app may stay closed before a start has to
/// walk the roots on it whole (`WhyWalked::Wrapped`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalNow {
    /// The first root on the journal's volume.
    pub root: PathBuf,
    /// How large the journal may grow, in bytes (0 when not known).
    pub size: u64,
    /// Bytes of records it holds now.
    pub kept: u64,
    /// Bytes of records written per hour since the watcher began watching it, once it has
    /// watched for `FILL_SPAN`.
    pub per_hour: Option<u64>,
    /// How long `size` bytes of records last at that rate: the longest the app can stay
    /// closed (with the PC as busy as it was) and still catch up from the journal.
    /// `Duration::MAX` when nothing was written while watched.
    pub holds: Option<Duration>,
}

/// How long a journal is watched before its rate is told: a few minutes of a burst (a build,
/// an update) would say it holds far less than it does.
pub const FILL_SPAN: Duration = Duration::from_secs(600);

/// The journals' positions over time, for `JournalNow`.
#[derive(Default)]
struct Fill {
    /// (volume, journal) -> the first root on it, its size, the first position seen and when,
    /// and the last position seen and when, with the oldest record then.
    seen: BTreeMap<(u32, u64), Seen>,
}

struct Seen {
    root: PathBuf,
    size: u64,
    began: (Instant, i64),
    last: (Instant, i64),
    first: i64,
}

impl Fill {
    /// Positions taken at `now`. A journal not among them (deleted, or its volume gone) is
    /// forgotten; one made again is a new journal and starts over.
    fn see<'a>(&mut self, now: Instant, at: impl Iterator<Item = (&'a PathBuf, &'a RootPos)>) {
        let mut seen = BTreeMap::new();
        for (r, p) in at {
            let key = (p.volume, p.journal);
            if seen.contains_key(&key) {
                continue;
            }
            let began = match self.seen.remove(&key) {
                Some(s) if s.began.1 <= p.next => s.began,
                _ => (now, p.next),
            };
            seen.insert(
                key,
                Seen {
                    root: r.clone(),
                    size: p.size,
                    began,
                    last: (now, p.next),
                    first: p.first,
                },
            );
        }
        self.seen = seen;
    }

    fn now(&self) -> Vec<JournalNow> {
        self.seen
            .values()
            .map(|s| {
                let span = s.last.0.saturating_duration_since(s.began.0);
                let grew = u64::try_from(s.last.1 - s.began.1).unwrap_or(0);
                let sat = |x: u128| u64::try_from(x).unwrap_or(u64::MAX);
                let per_hour = (span >= FILL_SPAN)
                    .then(|| sat(u128::from(grew) * 3600 / u128::from(span.as_secs().max(1))));
                // Nothing written yet: it holds longer than anyone waits.
                let holds = per_hour.filter(|_| s.size > 0).map(|r| match r {
                    0 => Duration::MAX,
                    r => Duration::from_secs(sat(u128::from(s.size) * 3600 / u128::from(r))),
                });
                JournalNow {
                    root: s.root.clone(),
                    size: s.size,
                    kept: u64::try_from(s.last.1 - s.first).unwrap_or(0),
                    per_hour,
                    holds,
                }
            })
            .collect()
    }
}

/// Why catch-up walked a root whole instead of reading its changes from the journal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum WhyWalked {
    /// No mark was saved for it: the first start, a root added since, or an index saved by a
    /// version that kept none.
    NoMark,
    /// The mark was taken under other indexing settings.
    OtherSettings,
    /// No change journal answers for it: its volume keeps none (another file system, a
    /// share), this platform reads none, or the root could not be opened (gone, offline,
    /// access denied).
    NoJournal,
    /// The volume, the root folder or the journal is not the one the mark was taken on: the
    /// journal was deleted and made again, or the folder replaced.
    Replaced,
    /// The journal dropped records since the mark: it is too small for the changes made
    /// while the app was not running. A larger journal would have answered.
    Wrapped,
    /// More folders changed than listing them one by one would beat a walk (`MAX_FOLDERS`).
    TooMany,
    /// Reading the journal failed.
    Unreadable,
}

/// What catch-up does: walk some roots whole, list some folders again and walk the folders
/// that appeared, under the roots the journal answered for.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Plan {
    pub walk: Vec<PathBuf>,
    /// Why each root in `walk` is walked, in the same order.
    pub why: Vec<WhyWalked>,
    pub lists: BTreeSet<PathBuf>,
    pub trees: BTreeSet<PathBuf>,
    /// The roots the journal answered for.
    pub answered: Vec<PathBuf>,
    /// Records read.
    pub records: u64,
}

impl Plan {
    /// Every root walked whole, for one reason.
    pub fn walk_all(roots: &[PathBuf], why: WhyWalked) -> Plan {
        Plan {
            walk: roots.to_vec(),
            why: vec![why; roots.len()],
            ..Plan::default()
        }
    }

    pub(crate) fn walk(&mut self, root: PathBuf, why: WhyWalked) {
        self.walk.push(root);
        self.why.push(why);
    }

    /// Keep only the walked roots `keep` says to.
    pub fn retain_walk(&mut self, mut keep: impl FnMut(&Path) -> bool) {
        let mut why = self.why.iter();
        let (walk, whys) = std::mem::take(&mut self.walk)
            .into_iter()
            .map(|r| (r, *why.next().expect("a reason for each walked root")))
            .filter(|(r, _)| keep(r))
            .unzip();
        self.walk = walk;
        self.why = whys;
    }
}

/// File ids up to this many are turned into paths on the calling thread; more are shared
/// between threads, since each takes a file open (about 57 µs on a fast NTFS disk).
const PATHS_ONE_THREAD: usize = 256;

/// `vols.paths_of` for `ids`, side by side on up to `threads` threads, in order.
fn paths_side_by_side(
    vols: &dyn Volumes,
    root: &Path,
    ids: &[u64],
    threads: usize,
) -> Vec<Option<PathBuf>> {
    if ids.len() <= PATHS_ONE_THREAD || threads <= 1 {
        return vols.paths_of(root, ids);
    }
    let chunk = ids.len().div_ceil(threads).max(PATHS_ONE_THREAD / 4);
    std::thread::scope(|s| {
        let parts: Vec<_> = ids
            .chunks(chunk)
            .map(|c| s.spawn(move || vols.paths_of(root, c)))
            .collect();
        parts
            .into_iter()
            .flat_map(|p| p.join().expect("a path lookup thread panicked"))
            .collect()
    })
}

/// Threads for turning file ids into paths: opens wait on the disk and the file system more
/// than on a core, so a few more than the cores, within reason.
fn path_threads() -> usize {
    std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .clamp(2, 16)
}

pub(crate) fn plan(
    roots: &[PathBuf],
    saved: Option<&Mark>,
    settings: u64,
    vols: &dyn Volumes,
    max_folders: usize,
) -> Plan {
    let Some(saved) = saved else {
        return Plan::walk_all(roots, WhyWalked::NoMark);
    };
    if saved.settings != settings {
        return Plan::walk_all(roots, WhyWalked::OtherSettings);
    }
    let mut out = Plan::default();
    // Roots the journal may answer for, grouped by volume and journal: one read each.
    // (volume, journal) -> each root with its saved and current position.
    type Group = Vec<(PathBuf, i64, i64)>;
    let mut groups: BTreeMap<(u32, u64), Group> = BTreeMap::new();
    for r in roots {
        let then = saved.roots.iter().find(|(p, _)| p == r).map(|(_, p)| *p);
        let now = vols.locate(r);
        let (t, n) = match (then, now) {
            (_, None) => {
                out.walk(r.clone(), WhyWalked::NoJournal);
                continue;
            }
            (None, Some(_)) => {
                out.walk(r.clone(), WhyWalked::NoMark);
                continue;
            }
            (Some(t), Some(n)) => (t, n),
        };
        if t.volume != n.volume || t.root_id != n.root_id || t.journal != n.journal {
            out.walk(r.clone(), WhyWalked::Replaced);
        } else if t.next < n.first {
            out.walk(r.clone(), WhyWalked::Wrapped);
        } else if t.next > n.next {
            // The journal is behind the mark: not the journal the mark was taken from.
            out.walk(r.clone(), WhyWalked::Replaced);
        } else {
            groups
                .entry((n.volume, n.journal))
                .or_default()
                .push((r.clone(), t.next, n.next));
        }
    }
    for ((_, journal), group) in groups {
        let from = group.iter().map(|g| g.1).min().expect("a group has a root");
        let to = group.iter().map(|g| g.2).max().expect("a group has a root");
        let first = group[0].0.clone();
        let first = &first;
        let mut lists: HashSet<u64> = HashSet::new();
        let mut trees: HashSet<u64> = HashSet::new();
        let mut records = 0u64;
        let mut too_many = false;
        let read = vols.read(first, journal, from, to, &mut |rec| {
            records += 1;
            lists.insert(rec.parent);
            if rec.dir && rec.reason & ARRIVED != 0 {
                trees.insert(rec.id);
            }
            too_many = lists.len() + trees.len() > max_folders;
            !too_many
        });
        out.records += records;
        let group_roots: Vec<PathBuf> = group.into_iter().map(|g| g.0).collect();
        let why = match read {
            // Records dropped while reading, or the journal made again meanwhile.
            Err(Gap::Lost) => Some(match vols.locate(first) {
                Some(n) if n.journal == journal => WhyWalked::Wrapped,
                _ => WhyWalked::Replaced,
            }),
            Err(Gap::Unreadable) => Some(WhyWalked::Unreadable),
            Ok(()) if too_many => Some(WhyWalked::TooMany),
            Ok(()) => None,
        };
        if let Some(why) = why {
            for r in group_roots {
                out.walk(r, why);
            }
            continue;
        }
        let mine = |p: &Path| group_roots.iter().any(|r| p.starts_with(r));
        // Lists first, then trees, in one batch: the lookups are most of catch-up's time when
        // much changed, and each waits on a file open.
        let n_lists = lists.len();
        let ids: Vec<u64> = lists.into_iter().chain(trees).collect();
        let paths = paths_side_by_side(vols, first, &ids, path_threads());
        for (k, p) in paths.into_iter().enumerate() {
            let Some(p) = p.filter(|p| mine(p)) else {
                continue;
            };
            if k < n_lists {
                out.lists.insert(p);
            } else {
                out.trees.insert(p);
            }
        }
        out.answered.extend(group_roots);
    }
    out
}

/// The records in a buffer `FSCTL_READ_UNPRIVILEGED_USN_JOURNAL` filled: the next position,
/// then version 2 records, each 8-byte aligned. Records of other versions are skipped; a
/// damaged length ends the buffer.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn parse_records(buf: &[u8]) -> (Option<i64>, Vec<Record>) {
    let u16_at = |o: usize| buf.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let u32_at = |o: usize| {
        buf.get(o..o + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    };
    let u64_at = |o: usize| {
        buf.get(o..o + 8)
            .map(|b| u64::from_le_bytes(b.try_into().unwrap()))
    };
    let next = u64_at(0).map(|n| n as i64);
    let mut out = Vec::new();
    let mut off = 8usize;
    // The fixed part of a version 2 record, up to the name.
    const V2: usize = 60;
    while let Some(len) = u32_at(off) {
        let len = len as usize;
        if len < 8 || off + len > buf.len() {
            break;
        }
        if u16_at(off + 4) == Some(2) && len >= V2 {
            let (Some(id), Some(parent), Some(reason), Some(attrs)) = (
                u64_at(off + 8),
                u64_at(off + 16),
                u32_at(off + 40),
                u32_at(off + 52),
            ) else {
                break;
            };
            out.push(Record {
                id,
                parent,
                reason,
                dir: attrs & 0x10 != 0,
            });
        }
        off += len;
    }
    (next, out)
}

#[cfg(windows)]
mod win {
    use super::{parse_records, Gap, JournalState, Record, RootPos, Volumes};
    use std::ffi::c_void;
    use std::io;
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::{AsRawHandle, BorrowedHandle};
    use std::path::{Path, PathBuf};
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_JOURNAL_NOT_ACTIVE, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FileIdType, GetFileInformationByHandle, GetFinalPathNameByHandleW,
        OpenFileById, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_DESCRIPTOR,
        FILE_ID_DESCRIPTOR_0, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, VOLUME_NAME_DOS,
    };
    use windows_sys::Win32::System::Ioctl::{
        FSCTL_QUERY_USN_JOURNAL, FSCTL_READ_UNPRIVILEGED_USN_JOURNAL, READ_USN_JOURNAL_DATA_V1,
        USN_JOURNAL_DATA_V0,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;

    pub(crate) struct Ntfs;

    struct Handle(HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: an open handle, made by this module and closed only here.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    const SHARE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

    /// A folder opened for its attributes only: enough to query and read its volume's journal
    /// without rights.
    fn open(path: &Path) -> Option<Handle> {
        let w = oskit::wide(path);
        // SAFETY: a path that ends in a zero, read during the call; the null pointers are
        // for what is optional.
        let h = unsafe {
            CreateFileW(
                w.as_ptr(),
                FILE_READ_ATTRIBUTES,
                SHARE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        (h != INVALID_HANDLE_VALUE && !h.is_null()).then_some(Handle(h))
    }

    pub(crate) fn state_of(folder: &Path) -> io::Result<Option<JournalState>> {
        let h = open(folder).ok_or_else(io::Error::last_os_error)?;
        // SAFETY: open until the end of this function.
        state(unsafe { BorrowedHandle::borrow_raw(h.0) })
    }

    pub(crate) fn state(h: BorrowedHandle) -> io::Result<Option<JournalState>> {
        match query(h.as_raw_handle()) {
            Ok(jd) => Ok(Some(JournalState {
                id: jd.UsnJournalID,
                lowest: jd.LowestValidUsn,
                next: jd.NextUsn,
                size: jd.MaximumSize,
            })),
            Err(e) if e.raw_os_error() == Some(ERROR_JOURNAL_NOT_ACTIVE as i32) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn query(h: HANDLE) -> io::Result<USN_JOURNAL_DATA_V0> {
        let mut jd = USN_JOURNAL_DATA_V0::default();
        let mut got = 0u32;
        // SAFETY: an open handle, no input, and `jd` to fill, with its size; not overlapped,
        // so the call is done with both pointers when it returns.
        let ok = unsafe {
            DeviceIoControl(
                h,
                FSCTL_QUERY_USN_JOURNAL,
                std::ptr::null(),
                0,
                &mut jd as *mut _ as *mut c_void,
                std::mem::size_of_val(&jd) as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        };
        match ok {
            0 => Err(io::Error::last_os_error()),
            _ => Ok(jd),
        }
    }

    fn info(h: &Handle) -> Option<BY_HANDLE_FILE_INFORMATION> {
        let mut i = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: an open handle, and a structure of the call's own type to fill.
        (unsafe { GetFileInformationByHandle(h.0, &mut i) } != 0).then_some(i)
    }

    /// The path of an open handle, normalised as roots are (`path::normalise`).
    fn final_path(h: &Handle) -> Option<PathBuf> {
        let mut buf = vec![0u16; 512];
        loop {
            // SAFETY: an open handle, and a buffer of the length given.
            let n = unsafe {
                GetFinalPathNameByHandleW(
                    h.0,
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    FILE_NAME_NORMALIZED | VOLUME_NAME_DOS,
                )
            } as usize;
            if n == 0 {
                return None;
            }
            if n < buf.len() {
                buf.truncate(n);
                break;
            }
            buf.resize(n + 1, 0);
        }
        let p = PathBuf::from(std::ffi::OsString::from_wide(&buf));
        Some(crate::path::normalise_verbatim(p))
    }

    impl Volumes for Ntfs {
        fn locate(&self, root: &Path) -> Option<RootPos> {
            let h = open(root)?;
            let jd = query(h.0).ok()?;
            let i = info(&h)?;
            Some(RootPos {
                volume: i.dwVolumeSerialNumber,
                root_id: (u64::from(i.nFileIndexHigh) << 32) | u64::from(i.nFileIndexLow),
                journal: jd.UsnJournalID,
                first: jd.FirstUsn,
                next: jd.NextUsn,
                size: jd.MaximumSize,
            })
        }

        fn read(
            &self,
            root: &Path,
            journal: u64,
            from: i64,
            to: i64,
            each: &mut dyn FnMut(Record) -> bool,
        ) -> Result<(), Gap> {
            let h = open(root).ok_or(Gap::Unreadable)?;
            let mut req = READ_USN_JOURNAL_DATA_V1 {
                StartUsn: from,
                ReasonMask: u32::MAX,
                ReturnOnlyOnClose: 0,
                Timeout: 0,
                BytesToWaitFor: 0,
                UsnJournalID: journal,
                MinMajorVersion: 2,
                MaxMajorVersion: 2,
            };
            let mut buf = vec![0u64; 1 << 13]; // 64 KiB, 8-byte aligned
            let mut at = from;
            while at < to {
                let mut got = 0u32;
                // SAFETY: as in `query`, with `req` to read and `buf` to fill, each with its
                // size.
                let ok = unsafe {
                    DeviceIoControl(
                        h.0,
                        FSCTL_READ_UNPRIVILEGED_USN_JOURNAL,
                        &req as *const _ as *const c_void,
                        std::mem::size_of_val(&req) as u32,
                        buf.as_mut_ptr() as *mut c_void,
                        (buf.len() * 8) as u32,
                        &mut got,
                        std::ptr::null_mut(),
                    )
                };
                if ok == 0 {
                    // Records dropped while reading, or the journal was made again.
                    return Err(match query(h.0).ok() {
                        Some(now) if now.UsnJournalID == journal && at >= now.FirstUsn => {
                            Gap::Unreadable
                        }
                        _ => Gap::Lost,
                    });
                }
                // SAFETY: `buf`'s own bytes, all initialised, of which the call filled `got`,
                // no more than the buffer it was given.
                let bytes =
                    unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const u8, got as usize) };
                let (next, records) = parse_records(bytes);
                for r in records {
                    if !each(r) {
                        return Ok(());
                    }
                }
                match next {
                    Some(n) if n > at => {
                        at = n;
                        req.StartUsn = n;
                    }
                    _ => break,
                }
            }
            Ok(())
        }

        fn path_of(&self, root: &Path, id: u64) -> Option<PathBuf> {
            by_id(&open(root)?, id)
        }

        fn paths_of(&self, root: &Path, ids: &[u64]) -> Vec<Option<PathBuf>> {
            match open(root) {
                Some(hint) => ids.iter().map(|&id| by_id(&hint, id)).collect(),
                None => vec![None; ids.len()],
            }
        }
    }

    /// The path of the entry with file id `id` on the volume of the open folder `hint`.
    fn by_id(hint: &Handle, id: u64) -> Option<PathBuf> {
        let desc = FILE_ID_DESCRIPTOR {
            dwSize: std::mem::size_of::<FILE_ID_DESCRIPTOR>() as u32,
            Type: FileIdType,
            Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: id as i64 },
        };
        // SAFETY: an open handle on the volume, and a descriptor of the kind it says, read
        // during the call.
        let h = unsafe {
            OpenFileById(
                hint.0,
                &desc,
                FILE_READ_ATTRIBUTES,
                SHARE,
                std::ptr::null(),
                FILE_FLAG_BACKUP_SEMANTICS,
            )
        };
        if h == INVALID_HANDLE_VALUE || h.is_null() {
            return None;
        }
        final_path(&Handle(h))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    /// A volume whose journal and file ids a test writes.
    #[derive(Default)]
    pub(crate) struct Fake {
        pub pos: Mutex<HashMap<PathBuf, RootPos>>,
        pub records: Mutex<Vec<(i64, Record)>>,
        pub paths: Mutex<HashMap<u64, PathBuf>>,
        pub lost: Mutex<bool>,
        /// Folders `locate` was asked for.
        pub located: Mutex<Vec<PathBuf>>,
    }

    impl Volumes for Fake {
        fn locate(&self, root: &Path) -> Option<RootPos> {
            self.located.lock().unwrap().push(root.to_path_buf());
            self.pos.lock().unwrap().get(root).copied()
        }
        fn read(
            &self,
            _root: &Path,
            _journal: u64,
            from: i64,
            _to: i64,
            each: &mut dyn FnMut(Record) -> bool,
        ) -> Result<(), Gap> {
            if *self.lost.lock().unwrap() {
                return Err(Gap::Lost);
            }
            for (usn, r) in self.records.lock().unwrap().iter() {
                if *usn >= from && !each(*r) {
                    break;
                }
            }
            Ok(())
        }
        fn path_of(&self, _root: &Path, id: u64) -> Option<PathBuf> {
            self.paths.lock().unwrap().get(&id).cloned()
        }
    }

    fn pos(next: i64) -> RootPos {
        RootPos {
            volume: 7,
            root_id: 1,
            journal: 42,
            first: 0,
            next,
            size: 0,
        }
    }

    fn rec(id: u64, parent: u64, reason: u32, dir: bool) -> Record {
        Record {
            id,
            parent,
            reason,
            dir,
        }
    }

    fn setup() -> (Fake, Vec<PathBuf>) {
        let f = Fake::default();
        let root = PathBuf::from("/v/root");
        f.pos.lock().unwrap().insert(root.clone(), pos(100));
        let mut paths = f.paths.lock().unwrap();
        paths.insert(1, root.clone());
        paths.insert(2, root.join("a"));
        paths.insert(3, root.join("a/new"));
        paths.insert(9, PathBuf::from("/v/elsewhere"));
        drop(paths);
        (f, vec![root])
    }

    fn saved(next: i64) -> Mark {
        Mark {
            settings: 5,
            roots: vec![(PathBuf::from("/v/root"), pos(next))],
        }
    }

    #[test]
    fn a_mark_round_trips_and_damage_is_refused() {
        let m = saved(77);
        let b = m.encode();
        let mut back = Mark::decode(&b).unwrap();
        back.roots[0].1.first = 0;
        assert_eq!(back, m);
        for n in 0..b.len() {
            assert_eq!(Mark::decode(&b[..n]), None, "cut at {n}");
        }
        let mut longer = b.clone();
        longer.push(0);
        assert_eq!(Mark::decode(&longer), None);
        assert_eq!(Mark::decode(b"DZJ2"), None);
    }

    /// A root with no journal (a share, say) is looked at once, not at every sample.
    #[test]
    fn a_root_without_a_journal_is_not_asked_again() {
        let (f, mut roots) = setup();
        let share = PathBuf::from("/share");
        roots.push(share.clone());
        let f = Arc::new(f);
        let j = Journal::new(f.clone(), 5, &roots);
        assert_eq!(*f.located.lock().unwrap(), roots);
        f.located.lock().unwrap().clear();
        assert!(j.sample().is_some());
        assert_eq!(*f.located.lock().unwrap(), roots[..1]);
    }

    #[test]
    fn changed_folders_are_listed_and_new_ones_walked() {
        let (f, roots) = setup();
        f.records.lock().unwrap().extend([
            (50, rec(10, 2, 0x2, false)),     // a file in a changed: list a
            (60, rec(3, 2, 0x100, true)),     // a/new created: list a, walk a/new
            (70, rec(11, 9, 0x100, false)),   // outside the root: nothing
            (80, rec(12, 404, 0x200, false)), // in a folder gone since: nothing
            (10, rec(13, 1, 0x2, false)),     // before the mark: nothing
        ]);
        let p = plan(&roots, Some(&saved(40)), 5, &f, 100);
        assert_eq!(p.walk, Vec::<PathBuf>::new());
        assert_eq!(p.answered, roots);
        assert_eq!(p.lists, BTreeSet::from([roots[0].join("a")]));
        assert_eq!(p.trees, BTreeSet::from([roots[0].join("a/new")]));
        assert_eq!(p.records, 4);
    }

    /// A folder whose attributes changed (hidden and system cleared, so the rules no longer
    /// leave it out) is walked: its parent's listing only adds the folder, not what is in it.
    #[test]
    fn a_folder_whose_attributes_changed_is_walked() {
        let (f, roots) = setup();
        f.paths.lock().unwrap().insert(4, roots[0].join("a/shown"));
        f.paths.lock().unwrap().insert(5, roots[0].join("a/file"));
        f.records.lock().unwrap().extend([
            (50, rec(4, 2, 0x8000, true)),
            (51, rec(5, 2, 0x8000, false)),
        ]);
        let p = plan(&roots, Some(&saved(40)), 5, &f, 100);
        assert_eq!(p.lists, BTreeSet::from([roots[0].join("a")]));
        assert_eq!(p.trees, BTreeSet::from([roots[0].join("a/shown")]));
    }

    /// A root deleted and made again while the watcher runs: the watch stayed on the old
    /// folder, so no mark taken after that may claim the root, and it is walked at the next
    /// start. The other roots keep their place in the mark.
    #[test]
    fn a_root_made_again_while_running_is_left_out_of_marks() {
        let (f, mut roots) = setup();
        let other = PathBuf::from("/v/other");
        let other_pos = RootPos {
            root_id: 5,
            ..pos(100)
        };
        f.pos.lock().unwrap().insert(other.clone(), other_pos);
        roots.push(other.clone());
        let f = Arc::new(f);
        let j = Journal::new(f.clone(), 5, &roots);
        let roots_of = |m: Option<Mark>| -> Vec<PathBuf> {
            m.map(|m| m.roots.into_iter().map(|(r, _)| r).collect())
                .unwrap_or_default()
        };
        assert_eq!(roots_of(j.sample()), roots);
        f.pos.lock().unwrap().get_mut(&roots[0]).unwrap().root_id = 99;
        assert_eq!(roots_of(j.sample()), vec![other.clone()]);
        // Nor when the places change.
        assert_eq!(roots_of(j.renew(6, &roots).sample()), vec![other.clone()]);
        // Gone for good: no mark at all.
        f.pos.lock().unwrap().get_mut(&other).unwrap().root_id = 98;
        assert!(j.sample().is_none());
        // A root without a journal when the watcher started is never claimed.
        f.pos.lock().unwrap().clear();
        let j = Journal::new(f.clone(), 5, &roots);
        f.pos.lock().unwrap().insert(other.clone(), other_pos);
        assert!(j.sample().is_none());
    }

    #[test]
    fn the_journal_cannot_answer_so_the_root_is_walked() {
        use WhyWalked::*;
        let (f, roots) = setup();
        f.records.lock().unwrap().push((50, rec(10, 2, 0x2, false)));
        let walk_all = |p: Plan, why: WhyWalked| {
            assert_eq!(p.walk, roots);
            assert_eq!(p.why, vec![why]);
            assert!(p.lists.is_empty() && p.trees.is_empty() && p.answered.is_empty());
        };
        // No mark, or one taken under other settings, or one without this root.
        walk_all(plan(&roots, None, 5, &f, 100), NoMark);
        walk_all(plan(&roots, Some(&saved(40)), 6, &f, 100), OtherSettings);
        let mut m = saved(40);
        m.roots[0].0 = PathBuf::from("/v/gone");
        walk_all(plan(&roots, Some(&m), 5, &f, 100), NoMark);
        // A position past the journal's end, or before its first record.
        walk_all(plan(&roots, Some(&saved(101)), 5, &f, 100), Replaced);
        f.pos.lock().unwrap().get_mut(&roots[0]).unwrap().first = 45;
        walk_all(plan(&roots, Some(&saved(40)), 5, &f, 100), Wrapped);
        f.pos.lock().unwrap().get_mut(&roots[0]).unwrap().first = 0;
        // Another journal, another root folder at the same path, another volume.
        for change in [
            |p: &mut RootPos| p.journal += 1,
            |p: &mut RootPos| p.root_id += 1,
            |p: &mut RootPos| p.volume += 1,
        ] {
            let mut m = saved(40);
            change(&mut m.roots[0].1);
            walk_all(plan(&roots, Some(&m), 5, &f, 100), Replaced);
        }
        // Too many folders changed.
        walk_all(plan(&roots, Some(&saved(40)), 5, &f, 0), TooMany);
        // Records dropped while reading.
        *f.lost.lock().unwrap() = true;
        walk_all(plan(&roots, Some(&saved(40)), 5, &f, 100), Wrapped);
        *f.lost.lock().unwrap() = false;
        // No journal now.
        f.pos.lock().unwrap().clear();
        walk_all(plan(&roots, Some(&saved(40)), 5, &f, 100), NoJournal);
    }

    /// Dropping walked roots keeps each one's reason with it.
    #[test]
    fn retain_walk_keeps_the_reasons_in_step() {
        let r = |s: &str| PathBuf::from(s);
        let mut p = Plan::walk_all(&[r("/a"), r("/b")], WhyWalked::NoMark);
        p.walk(r("/c"), WhyWalked::Wrapped);
        p.retain_walk(|x| x != Path::new("/b"));
        assert_eq!(p.walk, vec![r("/a"), r("/c")]);
        assert_eq!(p.why, vec![WhyWalked::NoMark, WhyWalked::Wrapped]);
    }

    /// Many changed folders are looked up on several threads, and the answer is the same as
    /// one thread's, in order.
    #[test]
    fn many_lookups_side_by_side_answer_as_one_thread_does() {
        let (f, roots) = setup();
        let n = 3 * PATHS_ONE_THREAD as u64;
        {
            let mut paths = f.paths.lock().unwrap();
            let mut records = f.records.lock().unwrap();
            for k in 0..n {
                // Every third id is gone: its lookup answers nothing.
                if k % 3 != 0 {
                    paths.insert(1000 + k, roots[0].join(format!("d{k}")));
                }
                records.push((50, rec(5000 + k, 1000 + k, 0x2, false)));
            }
        }
        let ids: Vec<u64> = (1000..1000 + n).collect();
        let one = paths_side_by_side(&f, &roots[0], &ids, 1);
        for threads in [2, 3, 7, 16] {
            assert_eq!(paths_side_by_side(&f, &roots[0], &ids, threads), one);
        }
        let p = plan(&roots, Some(&saved(40)), 5, &f, 10_000);
        assert_eq!(p.lists.len() as u64, n - n.div_ceil(3));
        assert!(p.lists.contains(&roots[0].join("d1")));
        assert!(!p.lists.contains(&roots[0].join("d0")));
    }

    /// How fast a journal fills is told once it has been watched long enough, from the
    /// positions samples took; a journal made again starts over.
    #[test]
    fn the_fill_rate_comes_from_samples() {
        let root = PathBuf::from("/v/root");
        let mut p = RootPos {
            size: 32 << 20,
            ..pos(1_000)
        };
        let t0 = Instant::now();
        let mut fill = Fill::default();
        fill.see(t0, [(&root, &p)].into_iter());
        let now = fill.now();
        assert_eq!(now.len(), 1);
        assert_eq!(
            (now[0].kept, now[0].per_hour, now[0].holds),
            (1_000, None, None)
        );
        // Ten minutes later, 2 MiB more: 12 MiB an hour, so 32 MiB hold 2 h 40 min.
        p.next += 2 << 20;
        fill.see(t0 + FILL_SPAN, [(&root, &p)].into_iter());
        let now = &fill.now()[0];
        assert_eq!(now.per_hour, Some(12 << 20));
        assert_eq!(now.holds, Some(Duration::from_secs(160 * 60)));
        assert_eq!(now.size, 32 << 20);
        // Nothing more written for another span: still 6 MiB an hour over both.
        fill.see(t0 + 2 * FILL_SPAN, [(&root, &p)].into_iter());
        assert_eq!(fill.now()[0].per_hour, Some(6 << 20));
        // A journal nothing was written to holds for ever.
        let mut idle = Fill::default();
        idle.see(t0, [(&root, &p)].into_iter());
        idle.see(t0 + FILL_SPAN, [(&root, &p)].into_iter());
        assert_eq!(idle.now()[0].holds, Some(Duration::MAX));
        // Two roots on one journal count once.
        let other = PathBuf::from("/v/other");
        fill.see(t0 + FILL_SPAN, [(&root, &p), (&other, &p)].into_iter());
        assert_eq!(fill.now().len(), 1);
        // The journal made again: watched afresh.
        p.journal += 1;
        fill.see(t0 + 3 * FILL_SPAN, [(&root, &p)].into_iter());
        assert_eq!(fill.now()[0].per_hour, None);
        // Gone: forgotten.
        fill.see(t0 + 4 * FILL_SPAN, std::iter::empty());
        assert!(fill.now().is_empty());
    }

    /// The real journal of the volume holding the temporary folder: a file made there names
    /// the folder, the folder's id resolves back to its path, and a new folder is a tree.
    #[cfg(windows)]
    #[test]
    fn the_real_journal_names_changed_and_new_folders() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let vols = system().unwrap();
        // The test volume is NTFS: no journal there is a failure, not a reason to skip.
        let before = vols
            .locate(&root)
            .expect("the volume holding the temporary folder has a change journal (NTFS)");
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub").join("f.txt"), b"x").unwrap();
        std::fs::write(root.join("g.txt"), b"x").unwrap();
        let now = vols.locate(&root).unwrap();
        assert!(now.next > before.next);
        assert_eq!(
            (now.journal, now.root_id, now.volume),
            (before.journal, before.root_id, before.volume)
        );
        let j = Journal::new(vols.clone(), 1, std::slice::from_ref(&root));
        let saved = Mark {
            settings: 1,
            roots: vec![(root.clone(), before)],
        }
        .encode();
        let p = j.plan(Some(&saved));
        assert_eq!(p.answered, vec![root.clone()], "{p:?}");
        assert!(p.lists.contains(&root), "{p:?}");
        assert!(p.lists.contains(&root.join("sub")), "{p:?}");
        assert!(p.trees.contains(&root.join("sub")), "{p:?}");
        // Another journal id is refused.
        let mut other = Mark::decode(&saved).unwrap();
        other.roots[0].1.journal ^= 1;
        assert_eq!(j.plan(Some(&other.encode())).walk, vec![root.clone()]);
    }

    #[test]
    fn records_parse_from_the_buffer_layout() {
        let mut buf = 1234i64.to_le_bytes().to_vec();
        let mut put = |id: u64, parent: u64, reason: u32, attrs: u32, major: u16| {
            let start = buf.len();
            buf.extend_from_slice(&72u32.to_le_bytes());
            buf.extend_from_slice(&major.to_le_bytes());
            buf.extend_from_slice(&0u16.to_le_bytes());
            buf.extend_from_slice(&id.to_le_bytes());
            buf.extend_from_slice(&parent.to_le_bytes());
            buf.extend_from_slice(&[0; 16]); // usn, time stamp
            buf.extend_from_slice(&reason.to_le_bytes());
            buf.extend_from_slice(&[0; 8]); // source info, security id
            buf.extend_from_slice(&attrs.to_le_bytes());
            buf.resize(start + 72, 0);
        };
        put(5, 6, 0x100, 0x10, 2);
        put(7, 8, 0x200, 0x20, 3);
        put(9, 6, 0x2, 0x20, 2);
        let (next, recs) = parse_records(&buf);
        assert_eq!(next, Some(1234));
        assert_eq!(recs, vec![rec(5, 6, 0x100, true), rec(9, 6, 0x2, false)]);
        // A length running past the end stops reading there.
        let mut cut = buf.clone();
        cut.truncate(buf.len() - 1);
        assert_eq!(parse_records(&cut).1.len(), 1);
        assert_eq!(parse_records(&[]), (None, vec![]));
    }
}
