//! Catch-up from Android's MediaStore, the system's database of every file in shared storage.
//!
//! MediaProvider keeps one row per file and folder in shared storage, non-media files
//! included, and an app with all files access may read the whole table
//! (`MediaStore.Files`). Each row carries `GENERATION_MODIFIED`, the volume's change counter
//! when the row was last written, and `MediaStore.getGeneration` says where the counter is
//! now. So "what changed since generation N" is one query, where a walk lists every folder
//! through the FUSE mount one round trip at a time. `getVersion` changes when the database
//! is made again, which makes every saved generation meaningless.
//!
//! A deleted file leaves no row behind to say so. So a mark also keeps a *census*: how many
//! rows each folder had (by the folder's row id). At catch-up a folder whose count differs
//! now is listed again, which finds what left it; a folder that a file arrived in or was
//! renamed in is named by the file's row. A folder removed whole is found through its
//! parent's count. Listing a folder again is always safe, so a census that is off (one taken
//! while files changed) only costs listings.
//!
//! A census reads one number per row, so it is not taken every time the watcher samples:
//! a mark holds the last census taken and the generation read right after it, and a new
//! census is taken only once the counter has moved and the last one is `CENSUS_EVERY` old.
//! An older mark is still a true one; catch-up from it reads a little more.
//!
//! What this cannot see falls back to walking: a volume MediaStore does not answer for (no
//! volume, another database version, a counter behind the mark), a query that fails, or more
//! changed folders than listing them would beat a walk (`journal::MAX_FOLDERS`). What it
//! does not record at all (if a phone leaves files under `.nomedia` folders out of the
//! table) is a gap the probe run on a phone settles before this is relied on alone.
//!
//! The app registers the system's side (`MediaStore`, JNI in crates/android) before the
//! watcher starts (`set_media_store`); a fake stands in for it in tests, so all of this runs
//! on Linux.

use crate::changes::{under, Changes, Wake};
use crate::journal::{Plan, WhyWalked, MAX_FOLDERS};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// One row of `MediaStore.Files` that changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaRow {
    /// The file's path (`_data`), in the form the roots are in.
    pub path: PathBuf,
    /// A folder (`FORMAT` is MTP's association, or the path is a folder).
    pub dir: bool,
}

/// A query to MediaStore that failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaError(pub String);

/// The system's side of MediaStore, for catch-up: Android's, over JNI, or a fake in tests.
/// Every call may block on MediaProvider (a binder call, a query), and is made on the
/// watcher's or catch-up's thread, never the window's.
pub trait MediaStore: Send + Sync {
    /// The MediaStore volume that holds `path` (`external_primary` for the phone's shared
    /// storage), or `None` when no volume does.
    fn volume_of(&self, path: &Path) -> Option<String>;
    /// `MediaStore.getVersion` of the volume: another one means the database was made again.
    fn version(&self, volume: &str) -> Option<String>;
    /// `MediaStore.getGeneration` of the volume.
    fn generation(&self, volume: &str) -> Option<i64>;
    /// Hand each row of the volume whose `GENERATION_MODIFIED` is above `since` to `each`,
    /// which returns false to stop early.
    fn changed(
        &self,
        volume: &str,
        since: i64,
        each: &mut dyn FnMut(MediaRow) -> bool,
    ) -> Result<(), MediaError>;
    /// How many rows each folder of the volume holds now, by a key that names the folder
    /// (its row id, `PARENT` of the rows in it), in any order. Folders with none may be left
    /// out.
    fn census(&self, volume: &str) -> Result<Vec<(u64, u32)>, MediaError>;
    /// The path of each folder key, in order; `None` for one that is gone.
    fn folders(&self, volume: &str, keys: &[u64]) -> Vec<Option<PathBuf>>;
    /// Hand the path of every folder row of the volume to `each`.
    fn every_folder(&self, volume: &str, each: &mut dyn FnMut(PathBuf)) -> Result<(), MediaError>;
    /// Call `wake` whenever MediaStore's files may have changed (a `ContentObserver`), from
    /// any thread; it returns at once. False when this store cannot.
    fn observe(&self, _wake: Arc<dyn Fn() + Send + Sync>) -> bool {
        false
    }
}

static STORE: OnceLock<Arc<dyn MediaStore>> = OnceLock::new();

/// Use `store` for catch-up and live changes from now on: watchers made after this read it.
/// Once per process; false when one was registered already.
pub fn set_media_store(store: Arc<dyn MediaStore>) -> bool {
    STORE.set(store).is_ok()
}

pub(crate) fn registered() -> Option<Arc<dyn MediaStore>> {
    STORE.get().cloned()
}

/// How old a census may grow before the next mark takes another, once the counter moved.
pub(crate) const CENSUS_EVERY: Duration = Duration::from_secs(120);

/// A census held as the mark keeps it: folder keys in order, with their row counts.
type Census = Vec<(u64, u32)>;

/// Where one volume stood.
#[derive(Clone, Debug, PartialEq, Eq)]
struct VolPos {
    name: String,
    version: String,
    /// Read right after the census.
    generation: i64,
    census: Census,
}

/// What a mark holds: the settings it was taken under, each volume's position, and each root
/// with the volume it is on (an index into `vols`).
#[derive(Clone, Debug, PartialEq, Eq)]
struct MediaMark {
    settings: u64,
    vols: Vec<VolPos>,
    roots: Vec<(PathBuf, u32)>,
}

const MAGIC: &[u8; 4] = b"DZM1";

fn put_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(v as u8 | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn put_bytes(out: &mut Vec<u8>, b: &[u8]) {
    put_varint(out, b.len() as u64);
    out.extend_from_slice(b);
}

struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(s)
    }

    fn varint(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = *self.take(1)?.first()?;
            v |= u64::from(b & 0x7f).checked_shl(shift)?;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }

    fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = usize::try_from(self.varint()?).ok()?;
        self.take(n)
    }

    fn string(&mut self) -> Option<String> {
        String::from_utf8(self.bytes()?.to_vec()).ok()
    }
}

impl MediaMark {
    fn encode(&self) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&self.settings.to_le_bytes());
        put_varint(&mut out, self.vols.len() as u64);
        for v in &self.vols {
            put_bytes(&mut out, v.name.as_bytes());
            put_bytes(&mut out, v.version.as_bytes());
            out.extend_from_slice(&v.generation.to_le_bytes());
            // Keys in order, as differences: folder row ids cluster, so most take a byte or
            // two, and most counts one.
            put_varint(&mut out, v.census.len() as u64);
            let mut last = 0u64;
            for &(k, n) in &v.census {
                put_varint(&mut out, k - last);
                put_varint(&mut out, u64::from(n));
                last = k;
            }
        }
        put_varint(&mut out, self.roots.len() as u64);
        for (r, v) in &self.roots {
            put_bytes(&mut out, r.as_os_str().as_encoded_bytes());
            put_varint(&mut out, u64::from(*v));
        }
        out
    }

    /// `None` for anything that is not a whole mark of this format (a journal's mark, one
    /// cut at `index_core::MAX_MARK`).
    fn decode(b: &[u8]) -> Option<MediaMark> {
        let mut r = Reader { b, at: 0 };
        if r.take(4)? != MAGIC {
            return None;
        }
        let settings = u64::from_le_bytes(r.take(8)?.try_into().ok()?);
        let nvols = r.varint()?;
        let mut vols = Vec::new();
        for _ in 0..nvols {
            let name = r.string()?;
            let version = r.string()?;
            let generation = i64::from_le_bytes(r.take(8)?.try_into().ok()?);
            let n = r.varint()?;
            // Each entry takes two bytes at least: a length beyond that is damage.
            if n > (b.len() as u64) / 2 {
                return None;
            }
            let mut census = Vec::with_capacity(n as usize);
            let mut last = 0u64;
            for _ in 0..n {
                last = last.checked_add(r.varint()?)?;
                census.push((last, u32::try_from(r.varint()?).ok()?));
            }
            vols.push(VolPos {
                name,
                version,
                generation,
                census,
            });
        }
        let nroots = r.varint()?;
        let mut roots = Vec::new();
        for _ in 0..nroots {
            let path = crate::journal::path_from(r.bytes()?)?;
            let v = u32::try_from(r.varint()?).ok()?;
            if v as usize >= vols.len() {
                return None;
            }
            roots.push((path, v));
        }
        (r.at == b.len()).then_some(MediaMark {
            settings,
            vols,
            roots,
        })
    }
}

/// The last position taken whole, census included.
struct Held {
    taken: Instant,
    mark: MediaMark,
}

/// MediaStore as the watcher's record of changes, for its roots under one settings key.
pub(crate) struct Media {
    store: Arc<dyn MediaStore>,
    settings: u64,
    roots: Vec<PathBuf>,
    held: Mutex<Option<Held>>,
    /// Each volume's counter as of the last `since_last`.
    live: Mutex<BTreeMap<String, i64>>,
}

impl Media {
    pub fn new(store: Arc<dyn MediaStore>, settings: u64, roots: &[PathBuf]) -> Media {
        Media {
            store,
            settings,
            roots: roots.to_vec(),
            held: Mutex::new(None),
            live: Mutex::new(BTreeMap::new()),
        }
    }

    /// The volumes of the roots, in order of first use, and each root with its volume's index.
    /// Roots on no volume are left out.
    fn volumes(&self) -> (Vec<String>, Vec<(PathBuf, u32)>) {
        let mut names: Vec<String> = Vec::new();
        let mut roots = Vec::new();
        for r in &self.roots {
            let Some(v) = self.store.volume_of(r) else {
                continue;
            };
            let i = match names.iter().position(|n| *n == v) {
                Some(i) => i,
                None => {
                    names.push(v);
                    names.len() - 1
                }
            };
            roots.push((r.clone(), i as u32));
        }
        (names, roots)
    }

    /// A census of `volume`, keys in order.
    fn census(&self, volume: &str) -> Result<Census, MediaError> {
        let mut c = self.store.census(volume)?;
        c.sort_unstable();
        c.dedup_by(|a, b| {
            // The same folder twice: add them up.
            if a.0 == b.0 {
                b.1 = b.1.saturating_add(a.1);
                true
            } else {
                false
            }
        });
        Ok(c)
    }

    /// Take a whole position now: for each volume its version, a census, then the counter.
    fn take(&self) -> Option<Held> {
        let (names, roots) = self.volumes();
        if roots.is_empty() {
            return None;
        }
        let mut vols = Vec::new();
        for name in names {
            let version = self.store.version(&name)?;
            let census = self.census(&name).ok()?;
            // After the census: a change while it counted is above the mark, read again.
            let generation = self.store.generation(&name)?;
            vols.push(VolPos {
                name,
                version,
                generation,
                census,
            });
        }
        Some(Held {
            taken: Instant::now(),
            mark: MediaMark {
                settings: self.settings,
                vols,
                roots,
            },
        })
    }

    /// The census of `volume` to compare a saved one with. The one held serves while young
    /// and the counter has not moved since; `fresh` asks for a new one in any case.
    fn census_now(&self, volume: &str, generation: i64, fresh: bool) -> Result<Census, MediaError> {
        if !fresh {
            let held = self.held.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(h) = held.as_ref().filter(|h| h.taken.elapsed() < REUSE) {
                if let Some(v) = h.mark.vols.iter().find(|v| v.name == volume) {
                    if v.generation == generation {
                        return Ok(v.census.clone());
                    }
                }
            }
        }
        self.census(volume)
    }

    fn plan_with(&self, saved: Option<&[u8]>, fresh: bool, max_folders: usize) -> Plan {
        let Some(saved) = saved.and_then(MediaMark::decode) else {
            return Plan::walk_all(&self.roots, WhyWalked::NoMark);
        };
        if saved.settings != self.settings {
            return Plan::walk_all(&self.roots, WhyWalked::OtherSettings);
        }
        let mut out = Plan::default();
        // Volume name -> the roots on it that the saved mark answers for.
        let mut groups: BTreeMap<String, (VolPos, Vec<PathBuf>)> = BTreeMap::new();
        for r in &self.roots {
            let Some(now) = self.store.volume_of(r) else {
                out.walk(r.clone(), WhyWalked::NoJournal);
                continue;
            };
            let then = saved
                .roots
                .iter()
                .find(|(p, _)| p == r)
                .map(|(_, v)| &saved.vols[*v as usize]);
            match then {
                None => out.walk(r.clone(), WhyWalked::NoMark),
                Some(v) if v.name != now => out.walk(r.clone(), WhyWalked::Replaced),
                Some(v) => groups
                    .entry(now)
                    .or_insert_with(|| (v.clone(), Vec::new()))
                    .1
                    .push(r.clone()),
            }
        }
        for (name, (then, roots)) in groups {
            match self.read(&name, &then, &roots, fresh, max_folders, &mut out) {
                Ok(()) => out.answered.extend(roots),
                Err(why) => {
                    for r in roots {
                        out.walk(r, why);
                    }
                }
            }
        }
        out
    }

    /// Add what changed on volume `name` since `then` under `roots` to `out`.
    fn read(
        &self,
        name: &str,
        then: &VolPos,
        roots: &[PathBuf],
        fresh: bool,
        max_folders: usize,
        out: &mut Plan,
    ) -> Result<(), WhyWalked> {
        if self.store.version(name).as_deref() != Some(then.version.as_str()) {
            return Err(WhyWalked::Replaced);
        }
        let generation = self.store.generation(name).ok_or(WhyWalked::Unreadable)?;
        if generation < then.generation {
            return Err(WhyWalked::Replaced);
        }
        // The census first: a change after it is in the rows read next.
        let census = self
            .census_now(name, generation, fresh)
            .map_err(|_| WhyWalked::Unreadable)?;
        let mut lists = BTreeSet::new();
        let mut trees = BTreeSet::new();
        let mut records = 0u64;
        let mut too_many = false;
        self.store
            .changed(name, then.generation, &mut |row| {
                records += 1;
                if !under(roots, &row.path) {
                    return true;
                }
                if roots.contains(&row.path) {
                    // A root's parent is not ours to list; the root itself is.
                    lists.insert(row.path);
                } else {
                    if let Some(p) = row.path.parent() {
                        lists.insert(p.to_path_buf());
                    }
                    // A folder renamed or moved here, or made: what is in it may be new too.
                    if row.dir {
                        trees.insert(row.path);
                    }
                }
                too_many = lists.len() + trees.len() > max_folders;
                !too_many
            })
            .map_err(|_| WhyWalked::Unreadable)?;
        out.records += records;
        if too_many {
            return Err(WhyWalked::TooMany);
        }
        let differ = census_differs(&then.census, &census);
        if lists.len() + trees.len() + differ.len() > max_folders {
            return Err(WhyWalked::TooMany);
        }
        let mut unknown = false;
        for p in self.store.folders(name, &differ) {
            match p {
                Some(p) if under(roots, &p) => {
                    lists.insert(p);
                }
                Some(_) => {}
                // A folder gone (its parent's count moved too, and is listed), or a key with
                // no row of its own: the top of the volume may have no row, and its files
                // name it all the same. Listing the roots once covers both.
                None => unknown = true,
            }
        }
        if unknown {
            lists.extend(roots.iter().cloned());
        }
        out.lists.extend(lists);
        out.trees.extend(trees);
        Ok(())
    }
}

/// How long a census taken for a mark may serve catch-up's comparison, when the counter has
/// not moved since: the start's catch-up comes right after the watcher's first mark.
const REUSE: Duration = Duration::from_secs(10);

/// The keys whose counts differ between two censuses (keys in order), a key in only one of
/// them included.
fn census_differs(a: &[(u64, u32)], b: &[(u64, u32)]) -> Vec<u64> {
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < a.len() || j < b.len() {
        match (a.get(i), b.get(j)) {
            (Some(x), Some(y)) if x.0 == y.0 => {
                if x.1 != y.1 {
                    out.push(x.0);
                }
                i += 1;
                j += 1;
            }
            (Some(x), Some(y)) if x.0 < y.0 => {
                out.push(x.0);
                i += 1;
            }
            (Some(_), Some(y)) => {
                out.push(y.0);
                j += 1;
            }
            (Some(x), None) => {
                out.push(x.0);
                i += 1;
            }
            (None, Some(y)) => {
                out.push(y.0);
                j += 1;
            }
            (None, None) => break,
        }
    }
    out
}

impl Changes for Media {
    fn sample(&self) -> Option<(Instant, Vec<u8>)> {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = held.as_ref() {
            let (names, _) = self.volumes();
            let same_vols = names.len() == h.mark.vols.len()
                && names.iter().zip(&h.mark.vols).all(|(n, v)| *n == v.name);
            let moved = || {
                h.mark
                    .vols
                    .iter()
                    .any(|v| self.store.generation(&v.name) != Some(v.generation))
            };
            // The census held is a true mark as long as the volumes are the same: kept with
            // when it was taken, until the counter moved and it is old enough to take again.
            if same_vols && (h.taken.elapsed() < CENSUS_EVERY || !moved()) {
                return Some((h.taken, h.mark.encode()));
            }
        }
        *held = self.take();
        held.as_ref().map(|h| (h.taken, h.mark.encode()))
    }

    fn sample_now(&self) -> Option<(Instant, Vec<u8>)> {
        let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        *held = self.take();
        held.as_ref().map(|h| (h.taken, h.mark.encode()))
    }

    fn folders(&self) -> Option<Vec<PathBuf>> {
        let (names, _) = self.volumes();
        let mut out = Vec::new();
        for name in names {
            let got = self.store.every_folder(&name, &mut |p| {
                if under(&self.roots, &p) {
                    out.push(p);
                }
            });
            if got.is_err() {
                return None;
            }
        }
        Some(out)
    }

    fn plan(&self, saved: Option<&[u8]>) -> Plan {
        self.plan_with(saved, false, MAX_FOLDERS)
    }

    fn plan_fresh(&self, saved: Option<&[u8]>) -> Plan {
        self.plan_with(saved, true, MAX_FOLDERS)
    }

    fn without(&self, mark: &[u8], drop: &[PathBuf]) -> Option<Vec<u8>> {
        let mut m = MediaMark::decode(mark)?;
        m.roots.retain(|(r, _)| !drop.contains(r));
        (!m.roots.is_empty()).then(|| m.encode())
    }

    fn renew(&self, settings: u64, roots: &[PathBuf]) -> Box<dyn Changes> {
        let m = Media::new(self.store.clone(), settings, roots);
        *m.live.lock().unwrap_or_else(|e| e.into_inner()) =
            self.live.lock().unwrap_or_else(|e| e.into_inner()).clone();
        Box::new(m)
    }

    fn observe(&self, wake: Wake) -> bool {
        // Only where MediaStore answers for every root: elsewhere (no volume, as before
        // Android 11) the observer would stay silent while files change, and polling on a
        // timer is what keeps those folders current.
        let (names, roots) = self.volumes();
        if roots.len() != self.roots.len()
            || names
                .iter()
                .any(|n| self.store.version(n).is_none() || self.store.generation(n).is_none())
        {
            return false;
        }
        // Counting starts here: what changed before is the walk's or catch-up's.
        drop(self.since_last());
        self.store.observe(wake)
    }

    fn since_last(&self) -> Option<Vec<PathBuf>> {
        let (names, _) = self.volumes();
        let mut live = self.live.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = BTreeSet::new();
        let mut known = true;
        for name in names {
            // Read first: a change after it is read again next time, never missed.
            let Some(now) = self.store.generation(&name) else {
                known = false;
                continue;
            };
            if let Some(&last) = live.get(&name) {
                if now > last {
                    let mut whole = true;
                    let read = self.store.changed(&name, last, &mut |row| {
                        if let Some(p) = row.path.parent().filter(|p| under(&self.roots, p)) {
                            out.insert(p.to_path_buf());
                        }
                        whole = out.len() <= MAX_FOLDERS;
                        whole
                    });
                    if read.is_err() || !whole {
                        // Unknown: the caller looks at every folder it does not watch, which
                        // covers these changes, so counting goes on from here.
                        known = false;
                    }
                }
            }
            live.insert(name, now);
        }
        known.then(|| out.into_iter().collect())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    /// A MediaStore a test writes: rows by id, each with its path, folder, generation.
    #[derive(Default)]
    pub(crate) struct FakeStore {
        pub volume: Mutex<Option<String>>,
        pub version: Mutex<String>,
        pub generation: Mutex<i64>,
        /// id -> (path, parent id, is a folder, generation modified)
        pub rows: Mutex<BTreeMap<u64, (PathBuf, u64, bool, i64)>>,
        pub fail: Mutex<bool>,
        pub censuses: AtomicU64,
        pub wake: Mutex<Option<Wake>>,
    }

    impl FakeStore {
        pub fn new(root: &Path) -> Arc<FakeStore> {
            let f = FakeStore::default();
            *f.volume.lock().unwrap() = Some("external_primary".into());
            *f.version.lock().unwrap() = "v1".into();
            f.rows
                .lock()
                .unwrap()
                .insert(1, (root.to_path_buf(), 0, true, 1));
            *f.generation.lock().unwrap() = 1;
            Arc::new(f)
        }

        fn id_of(&self, p: &Path) -> Option<u64> {
            let rows = self.rows.lock().unwrap();
            rows.iter().find(|(_, r)| r.0 == p).map(|(k, _)| *k)
        }

        /// A file or folder appears (or is written) at `p`, its parent known already.
        pub fn put(&self, p: &Path, dir: bool) {
            let parent = self.id_of(p.parent().unwrap()).expect("parent known");
            let mut g = self.generation.lock().unwrap();
            *g += 1;
            let mut rows = self.rows.lock().unwrap();
            let id = match rows.iter().find(|(_, r)| r.0 == p) {
                Some((k, _)) => *k,
                None => rows.keys().max().copied().unwrap_or(0) + 1,
            };
            rows.insert(id, (p.to_path_buf(), parent, dir, *g));
        }

        /// `p` is deleted: its row goes, and the counter does not move.
        pub fn delete(&self, p: &Path) {
            let id = self.id_of(p).expect("row known");
            self.rows.lock().unwrap().remove(&id);
        }
    }

    impl MediaStore for FakeStore {
        fn volume_of(&self, _path: &Path) -> Option<String> {
            self.volume.lock().unwrap().clone()
        }
        fn version(&self, _volume: &str) -> Option<String> {
            Some(self.version.lock().unwrap().clone())
        }
        fn generation(&self, _volume: &str) -> Option<i64> {
            Some(*self.generation.lock().unwrap())
        }
        fn changed(
            &self,
            _volume: &str,
            since: i64,
            each: &mut dyn FnMut(MediaRow) -> bool,
        ) -> Result<(), MediaError> {
            if *self.fail.lock().unwrap() {
                return Err(MediaError("failed".into()));
            }
            let rows: Vec<_> = self.rows.lock().unwrap().values().cloned().collect();
            for (path, _, dir, g) in rows {
                if g > since && !each(MediaRow { path, dir }) {
                    break;
                }
            }
            Ok(())
        }
        fn census(&self, _volume: &str) -> Result<Vec<(u64, u32)>, MediaError> {
            if *self.fail.lock().unwrap() {
                return Err(MediaError("failed".into()));
            }
            self.censuses.fetch_add(1, Relaxed);
            let mut n: HashMap<u64, u32> = HashMap::new();
            for r in self.rows.lock().unwrap().values() {
                *n.entry(r.1).or_default() += 1;
            }
            Ok(n.into_iter().collect())
        }
        fn folders(&self, _volume: &str, keys: &[u64]) -> Vec<Option<PathBuf>> {
            let rows = self.rows.lock().unwrap();
            keys.iter()
                .map(|k| rows.get(k).filter(|r| r.2).map(|r| r.0.clone()))
                .collect()
        }
        fn every_folder(
            &self,
            _volume: &str,
            each: &mut dyn FnMut(PathBuf),
        ) -> Result<(), MediaError> {
            if *self.fail.lock().unwrap() {
                return Err(MediaError("failed".into()));
            }
            let rows: Vec<_> = self.rows.lock().unwrap().values().cloned().collect();
            for (path, _, dir, _) in rows {
                if dir {
                    each(path);
                }
            }
            Ok(())
        }
        fn observe(&self, wake: Wake) -> bool {
            *self.wake.lock().unwrap() = Some(wake);
            true
        }
    }

    fn setup() -> (Arc<FakeStore>, Media, PathBuf) {
        let root = PathBuf::from("/storage/emulated/0");
        let f = FakeStore::new(&root);
        f.put(&root.join("DCIM"), true);
        f.put(&root.join("DCIM/a.jpg"), false);
        f.put(&root.join("Download"), true);
        f.put(&root.join("Download/b.pdf"), false);
        let m = Media::new(f.clone(), 5, std::slice::from_ref(&root));
        (f, m, root)
    }

    fn set(paths: &[PathBuf]) -> BTreeSet<PathBuf> {
        paths.iter().cloned().collect()
    }

    #[test]
    fn a_mark_survives_encoding_and_refuses_damage() {
        let (_f, m, _root) = setup();
        let (_, mark) = m.sample().unwrap();
        let decoded = MediaMark::decode(&mark).unwrap();
        assert_eq!(decoded.encode(), mark);
        assert_eq!(
            decoded.vols[0].census.len(),
            4,
            "above the root, root, DCIM, Download"
        );
        for cut in 0..mark.len() {
            assert!(MediaMark::decode(&mark[..cut]).is_none(), "cut at {cut}");
        }
        let mut longer = mark.clone();
        longer.push(0);
        assert!(MediaMark::decode(&longer).is_none());
        // A journal's mark is not one.
        assert!(MediaMark::decode(b"DZJ1....").is_none());
    }

    #[test]
    fn nothing_changed_lists_nothing() {
        let (_f, m, root) = setup();
        let (_, mark) = m.sample().unwrap();
        let p = m.plan_with(Some(&mark), true, MAX_FOLDERS);
        assert_eq!(p.answered, vec![root]);
        assert!(p.walk.is_empty() && p.lists.is_empty() && p.trees.is_empty());
    }

    #[test]
    fn a_new_file_lists_its_folder_and_a_new_folder_is_walked() {
        let (f, m, root) = setup();
        let (_, mark) = m.sample().unwrap();
        f.put(&root.join("DCIM/c.jpg"), false);
        f.put(&root.join("Music"), true);
        f.put(&root.join("Music/d.mp3"), false);
        let p = m.plan_with(Some(&mark), true, MAX_FOLDERS);
        assert_eq!(
            p.lists,
            set(&[root.clone(), root.join("DCIM"), root.join("Music")])
        );
        assert_eq!(p.trees, set(&[root.join("Music")]));
        assert_eq!(p.records, 3);
    }

    #[test]
    fn a_deletion_is_found_by_its_folders_count() {
        let (f, m, root) = setup();
        let (_, mark) = m.sample().unwrap();
        f.delete(&root.join("Download/b.pdf"));
        let p = m.plan_with(Some(&mark), true, MAX_FOLDERS);
        assert_eq!(p.lists, set(&[root.join("Download")]));
        assert!(p.walk.is_empty());
    }

    #[test]
    fn a_folder_deleted_whole_is_found_through_its_parent() {
        let (f, m, root) = setup();
        let (_, mark) = m.sample().unwrap();
        f.delete(&root.join("DCIM/a.jpg"));
        f.delete(&root.join("DCIM"));
        let p = m.plan_with(Some(&mark), true, MAX_FOLDERS);
        // DCIM's own key is gone: only its parent can be listed.
        assert_eq!(p.lists, set(std::slice::from_ref(&root)));
    }

    #[test]
    fn walks_whole_when_mediastore_cannot_answer() {
        let (f, m, root) = setup();
        let (_, mark) = m.sample().unwrap();
        let why = |m: &Media, mark: &[u8]| m.plan_with(Some(mark), true, MAX_FOLDERS).why;
        assert_eq!(m.plan(None).why, vec![WhyWalked::NoMark]);
        let other = Media::new(f.clone(), 6, std::slice::from_ref(&root));
        assert_eq!(why(&other, &mark), vec![WhyWalked::OtherSettings]);
        *f.fail.lock().unwrap() = true;
        assert_eq!(why(&m, &mark), vec![WhyWalked::Unreadable]);
        *f.fail.lock().unwrap() = false;
        *f.version.lock().unwrap() = "v2".into();
        assert_eq!(why(&m, &mark), vec![WhyWalked::Replaced]);
        *f.version.lock().unwrap() = "v1".into();
        *f.generation.lock().unwrap() = 0;
        assert_eq!(why(&m, &mark), vec![WhyWalked::Replaced]);
        *f.generation.lock().unwrap() = 99;
        *f.volume.lock().unwrap() = None;
        assert_eq!(why(&m, &mark), vec![WhyWalked::NoJournal]);
        *f.volume.lock().unwrap() = Some("external_primary".into());
        for i in 0..5 {
            f.put(&root.join(format!("f{i}")), true);
        }
        assert_eq!(
            m.plan_with(Some(&mark), true, 3).why,
            vec![WhyWalked::TooMany]
        );
        // A root added since the mark was taken is walked; the others still answered.
        let two = vec![root.clone(), PathBuf::from("/storage/emulated/0/f0")];
        let m2 = Media::new(f.clone(), 5, &two);
        let p = m2.plan_with(Some(&mark), true, MAX_FOLDERS);
        assert_eq!(p.walk, vec![two[1].clone()]);
        assert_eq!(p.why, vec![WhyWalked::NoMark]);
        assert_eq!(p.answered, vec![root]);
    }

    #[test]
    fn rows_outside_the_roots_are_left_out() {
        let (f, _m, root) = setup();
        let docs = root.join("Documents");
        f.put(&docs, true);
        let m = Media::new(f.clone(), 5, std::slice::from_ref(&docs));
        let (_, mark) = m.sample().unwrap();
        f.put(&root.join("DCIM/e.jpg"), false);
        f.put(&docs.join("g.txt"), false);
        let p = m.plan_with(Some(&mark), true, MAX_FOLDERS);
        assert_eq!(p.lists, set(&[docs]));
    }

    #[test]
    fn a_census_is_taken_again_only_once_old_and_moved() {
        let (f, m, root) = setup();
        let (t1, a) = m.sample().unwrap();
        assert_eq!(f.censuses.load(Relaxed), 1);
        f.put(&root.join("DCIM/h.jpg"), false);
        // Young: the same mark, from when it was taken.
        let (t2, b) = m.sample().unwrap();
        assert_eq!((t1, &a), (t2, &b));
        assert_eq!(f.censuses.load(Relaxed), 1);
        // Old and moved: a new one.
        m.held.lock().unwrap().as_mut().unwrap().taken -= CENSUS_EVERY;
        let (_, c) = m.sample().unwrap();
        assert_ne!(c, a);
        assert_eq!(f.censuses.load(Relaxed), 2);
        // Old, not moved: still the same.
        m.held.lock().unwrap().as_mut().unwrap().taken -= CENSUS_EVERY;
        let (_, d) = m.sample().unwrap();
        assert_eq!(c, d);
        assert_eq!(f.censuses.load(Relaxed), 2);
    }

    #[test]
    fn catch_up_right_after_the_first_mark_reuses_its_census() {
        let (f, m, _root) = setup();
        let (_, mark) = m.sample().unwrap();
        let _ = m.plan(Some(&mark));
        assert_eq!(f.censuses.load(Relaxed), 1);
        let _ = m.plan_fresh(Some(&mark));
        assert_eq!(f.censuses.load(Relaxed), 2);
    }

    #[test]
    fn live_changes_name_their_folders_once() {
        let (f, m, root) = setup();
        let woke = Arc::new(AtomicU64::new(0));
        let w = woke.clone();
        assert!(m.observe(Arc::new(move || {
            w.fetch_add(1, Relaxed);
        })));
        (f.wake.lock().unwrap().as_ref().unwrap())();
        assert_eq!(woke.load(Relaxed), 1);
        assert_eq!(m.since_last(), Some(vec![]));
        f.put(&root.join("Download/i.pdf"), false);
        assert_eq!(m.since_last(), Some(vec![root.join("Download")]));
        assert_eq!(m.since_last(), Some(vec![]));
        // A read that fails says so (the caller then looks at every folder), and counting
        // goes on from there.
        f.put(&root.join("DCIM/j.jpg"), false);
        *f.fail.lock().unwrap() = true;
        assert_eq!(m.since_last(), None);
        *f.fail.lock().unwrap() = false;
        assert_eq!(m.since_last(), Some(vec![]));
    }

    #[test]
    fn no_observer_where_mediastore_does_not_answer() {
        let (f, m, _root) = setup();
        *f.volume.lock().unwrap() = None;
        assert!(!m.observe(Arc::new(|| {})));
        assert!(f.wake.lock().unwrap().is_none());
    }

    #[test]
    fn a_key_with_no_row_lists_the_roots() {
        let (f, m, root) = setup();
        let (_, mark) = m.sample().unwrap();
        // A file at the top whose parent has no row (key 99): only listing the root finds
        // that it left.
        f.rows
            .lock()
            .unwrap()
            .insert(50, (root.join("top.txt"), 99, false, 0));
        let p = m.plan_with(Some(&mark), true, MAX_FOLDERS);
        assert_eq!(p.lists, set(std::slice::from_ref(&root)));
    }

    #[test]
    fn census_differences() {
        let a = [(1, 2), (3, 1), (5, 5)];
        let b = [(1, 2), (2, 1), (5, 4), (9, 1)];
        assert_eq!(census_differs(&a, &b), vec![2, 3, 5, 9]);
        assert!(census_differs(&a, &a).is_empty());
    }

    #[test]
    fn without_drops_roots() {
        let (f, _m, root) = setup();
        let docs = root.join("Documents");
        f.put(&docs, true);
        let m = Media::new(f.clone(), 5, &[root.clone(), docs.clone()]);
        let (_, mark) = m.sample().unwrap();
        let kept = m.without(&mark, std::slice::from_ref(&docs)).unwrap();
        let k = MediaMark::decode(&kept).unwrap();
        assert_eq!(k.roots, vec![(root.clone(), 0)]);
        assert!(m.without(&mark, &[root, docs]).is_none());
    }
}
