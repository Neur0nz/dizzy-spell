//! Listing one folder: the one place that decides what a folder's children are. The walker and
//! the watcher both list through here, so a re-list can never disagree with the first walk.

use crate::path::{seconds, Roots};
use crate::settings::{IndexSettings, Pattern, Place, WalkReport, SYSTEM_NAMES};
use crate::walk::WalkOptions;
use index_core::{AttrSet, Attrs};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

/// One child of a listed folder.
#[derive(Clone, Debug)]
pub(crate) struct Child {
    pub name: std::ffi::OsString,
    pub meta: Meta,
    /// Whether the walker goes into this folder.
    pub descend: bool,
    /// For a folder the walker goes into: the folder it was listed in, open, to open it from.
    pub at: At,
}

/// The open folder a folder to list was found in, so that listing it opens it by its name
/// there rather than by its whole path (Windows, on a local disk: `find::read_dir_in`; Linux:
/// `dirfd::read_dir_in`). Nothing elsewhere, and nothing for a folder found otherwise (a root,
/// a watcher's event). Held only until the folder is listed, never by what the walk sends on.
#[derive(Clone, Debug, Default)]
pub(crate) struct At {
    #[cfg(windows)]
    pub dir: Option<Arc<crate::find::Dir>>,
    #[cfg(target_os = "linux")]
    pub dir: Option<Arc<crate::dirfd::Dir>>,
    /// Its listing in its drive's own table, where that was read (`table`).
    pub table: Option<crate::table::InTable>,
}

impl At {
    /// In a table, and with no folder held open.
    pub fn table(table: Option<crate::table::InTable>) -> At {
        At {
            #[cfg(any(windows, target_os = "linux"))]
            dir: None,
            table,
        }
    }

    #[cfg(windows)]
    pub fn dir(dir: Option<Arc<crate::find::Dir>>) -> At {
        At { dir, table: None }
    }
    #[cfg(target_os = "linux")]
    pub fn dir(dir: Option<Arc<crate::dirfd::Dir>>) -> At {
        At { dir, table: None }
    }
}

/// What the index keeps of one entry's metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Meta {
    /// A link to a folder is not a folder.
    pub is_dir: bool,
    /// 0 for a folder.
    pub size: u64,
    /// Unix seconds.
    pub modified: i64,
    /// The attributes the rules want; the others stay unknown.
    pub extra: Attrs,
}

/// Read what the index keeps from `m`, the metadata of an entry called `name` (never followed
/// through a link). The attributes in `wanted` come from the same call that gave `m`, so they
/// cost nothing more to read; see `Attributes` for what they mean on each platform.
pub(crate) fn meta_of(m: &impl EntryMeta, name: &[u8], wanted: AttrSet) -> Meta {
    let is_dir = m.is_dir() && !m.is_symlink();
    let mut extra = Attrs::default();
    if !wanted.is_empty() {
        if wanted.contains(AttrSet::CREATED) {
            // An error where the file system keeps no birth time: unknown, never the ctime.
            if let Ok(t) = m.created() {
                extra.created = seconds(Ok(t));
            }
        }
        if wanted.contains(AttrSet::ACCESSED) {
            if let Ok(t) = m.accessed() {
                extra.accessed = seconds(Ok(t));
            }
        }
        if wanted.contains(AttrSet::OWNER) {
            extra.owner = m.owner();
        }
        if wanted.contains(AttrSet::FLAGS) {
            extra.flags = m.flags(name);
        }
        if wanted.contains(AttrSet::ONLINE) && !is_dir && m.attributes() & ONLINE != 0 {
            extra.flags |= Attrs::ONLINE;
        }
    }
    Meta {
        is_dir,
        size: if is_dir { 0 } else { m.len() },
        modified: seconds(m.modified()),
        extra,
    }
}

/// The Windows attributes of a file or folder that reading or opening fetches from its cloud
/// service: `FILE_ATTRIBUTE_RECALL_ON_OPEN` and `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`.
pub(crate) const RECALL: u32 = 0x0004_0000 | 0x0040_0000;

/// Those of a file whose contents are not on this disk: also `FILE_ATTRIBUTE_OFFLINE`, which
/// older services and archives set alone.
const ONLINE: u32 = RECALL | 0x1000;

/// The metadata of one entry, as a listing gives it: `fs::Metadata`, or on Windows a share
/// listing's own find data (`find`), which `fs::Metadata` cannot be made from.
pub(crate) trait EntryMeta {
    /// A folder, or a link to one (see `is_symlink`).
    fn is_dir(&self) -> bool;
    fn is_symlink(&self) -> bool;
    fn len(&self) -> u64;
    fn modified(&self) -> io::Result<std::time::SystemTime>;
    fn created(&self) -> io::Result<std::time::SystemTime>;
    fn accessed(&self) -> io::Result<std::time::SystemTime>;
    fn owner(&self) -> u32;
    fn flags(&self, name: &[u8]) -> u8;
    /// The Windows file attributes; 0 elsewhere.
    fn attributes(&self) -> u32;
    /// The bytes it takes on the disk, as far as the listing says.
    fn allocated(&self) -> u64;
    /// The file's own number, for one that has or may have more than one name.
    fn linked(&self) -> Option<(u64, u64)>;
}

impl EntryMeta for fs::Metadata {
    fn is_dir(&self) -> bool {
        self.file_type().is_dir()
    }
    fn is_symlink(&self) -> bool {
        self.file_type().is_symlink()
    }
    fn len(&self) -> u64 {
        fs::Metadata::len(self)
    }
    fn modified(&self) -> io::Result<std::time::SystemTime> {
        fs::Metadata::modified(self)
    }
    fn created(&self) -> io::Result<std::time::SystemTime> {
        fs::Metadata::created(self)
    }
    fn accessed(&self) -> io::Result<std::time::SystemTime> {
        fs::Metadata::accessed(self)
    }
    fn owner(&self) -> u32 {
        owner(self)
    }
    fn flags(&self, name: &[u8]) -> u8 {
        flags(self, name)
    }
    fn attributes(&self) -> u32 {
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            self.file_attributes()
        }
        #[cfg(not(windows))]
        0
    }
    fn allocated(&self) -> u64 {
        #[cfg(unix)]
        {
            std::os::unix::fs::MetadataExt::blocks(self) * 512
        }
        #[cfg(not(unix))]
        self.len()
    }
    fn linked(&self) -> Option<(u64, u64)> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            (self.nlink() > 1).then(|| (self.dev(), self.ino()))
        }
        #[cfg(not(unix))]
        None
    }
}

#[cfg(unix)]
fn owner(m: &fs::Metadata) -> u32 {
    use std::os::unix::fs::MetadataExt;
    m.uid()
}

/// Not read on Windows (see `Attributes`), so never wanted there.
#[cfg(not(unix))]
fn owner(_: &fs::Metadata) -> u32 {
    Attrs::UNKNOWN_OWNER
}

#[cfg(unix)]
fn flags(m: &fs::Metadata, name: &[u8]) -> u8 {
    use std::os::unix::fs::MetadataExt;
    #[allow(unused_mut)]
    let mut f = flags_of_mode(m.mode(), name);
    #[cfg(target_os = "macos")]
    {
        use std::os::macos::fs::MetadataExt as _;
        const UF_HIDDEN: u32 = 0x8000;
        if m.st_flags() & UF_HIDDEN != 0 {
            f |= Attrs::HIDDEN;
        }
    }
    f
}

/// Unix has no such flags: hidden is a name starting with `.` (or, on macOS, the hidden flag),
/// read-only is no write permission for anyone, and nothing is system.
#[cfg(unix)]
pub(crate) fn flags_of_mode(mode: u32, name: &[u8]) -> u8 {
    let mut f = 0;
    if name.first() == Some(&b'.') {
        f |= Attrs::HIDDEN;
    }
    if mode & 0o222 == 0 {
        f |= Attrs::READONLY;
    }
    f
}

#[cfg(windows)]
fn flags(m: &fs::Metadata, _: &[u8]) -> u8 {
    use std::os::windows::fs::MetadataExt;
    flags_of_attributes(m.file_attributes())
}

pub(crate) fn flags_of_attributes(a: u32) -> u8 {
    const READONLY: u32 = 0x1;
    const HIDDEN: u32 = 0x2;
    const SYSTEM: u32 = 0x4;
    let mut f = 0;
    for (bit, flag) in [
        (READONLY, Attrs::READONLY),
        (HIDDEN, Attrs::HIDDEN),
        (SYSTEM, Attrs::SYSTEM),
    ] {
        if a & bit != 0 {
            f |= flag;
        }
    }
    f
}

#[cfg(not(any(unix, windows)))]
fn flags(_: &fs::Metadata, _: &[u8]) -> u8 {
    0
}

/// What the walker leaves out. Shared by the walker and the watcher, so that they agree.
#[derive(Clone, Debug, Default)]
pub(crate) struct Rules {
    /// Folders listed as entries but not gone into: pseudo file system mount points.
    pub no_descend: HashSet<PathBuf>,
    /// Paths left out entirely: the app's own index folders, the places marked Leave out, and
    /// network shares below a root that no place chose (`scope`).
    pub skip: HashSet<PathBuf>,
    /// Folders inside a left-out place that lead to a place marked Index below it: each is
    /// listed, but only for its children that are on such a way or are that place
    /// (`opened`). Empty unless a place re-includes something inside a left-out one.
    pub way: HashSet<PathBuf>,
    /// Places marked Index inside a left-out place: below each, everything is indexed again.
    pub opened: HashSet<PathBuf>,
    /// Of `skip`, the network mounts left out because no place chose them (`scope`).
    pub implied: HashSet<PathBuf>,
    names: Vec<Pattern>,
    system_names: Vec<Pattern>,
    skip_hidden: bool,
    skip_system: bool,
    show_unreadable: bool,
    /// The optional attributes read for each entry.
    pub wanted: AttrSet,
    /// What listing with these rules found out. Other places with the same skipped names keep
    /// it (`Watcher`'s change of places).
    pub learnt: Arc<Learnt>,
    /// Where network file systems are mounted, as at the start.
    pub net: Arc<crate::net::NetMounts>,
    /// Roots that did not resolve (`path::Roots::unresolved`): the walk reports each
    /// unreachable without looking, since a link on the way to it can be read but is not it.
    pub unresolved: Vec<PathBuf>,
    /// Those of `unresolved` that were gone, not out of reach (`path::Roots::gone`): the walk
    /// looks at each, so that one still gone has its entries removed.
    pub gone: Vec<PathBuf>,
}

/// What listing found out about folders, beside their entries.
#[derive(Debug, Default)]
pub(crate) struct Learnt {
    /// What was left out, for `WalkReport`.
    counts: Counts,
    /// Folders found unreadable, so that the watcher walks one when it becomes readable.
    unreadable: Folders,
    /// Folders left out by their attributes (hidden, system), so that the watcher walks one
    /// whose attributes change: otherwise only its entry would be put, without its contents,
    /// and a journal mark taken after that would claim them (see `journal`).
    pub skipped_dirs: Folders,
    /// Folders that could not be listed, and why (`Failures`): shared with the engine when it
    /// gives one (`WalkOptions::failures`).
    pub failures: Arc<crate::failed::Failures>,
}

/// Counters of what the rules left out.
#[derive(Debug, Default)]
struct Counts {
    by_name: Vec<AtomicU64>,
    hidden: AtomicU64,
    system: AtomicU64,
    unreadable: AtomicU64,
}

/// A set of folders, asked about for most events and listings, and nearly always empty: asking
/// takes no lock while no folder was ever put in.
#[derive(Debug, Default)]
pub(crate) struct Folders {
    any: AtomicBool,
    set: Mutex<BTreeSet<PathBuf>>,
}

impl Folders {
    pub fn insert(&self, dir: PathBuf) {
        self.any.store(true, Relaxed);
        self.set.lock().unwrap().insert(dir);
    }

    fn remove(&self, dir: &Path) {
        if self.any.load(Relaxed) {
            self.set.lock().unwrap().remove(dir);
        }
    }

    /// Take out `p` and what is beneath it.
    fn forget_under(&self, p: &Path) {
        if self.any.load(Relaxed) {
            crate::path::take_under(&mut self.set.lock().unwrap(), p);
        }
    }

    fn contains(&self, dir: &Path) -> bool {
        self.any.load(Relaxed) && self.set.lock().unwrap().contains(dir)
    }
}

/// Why an entry is left out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Skip {
    Name(usize),
    Hidden,
    System,
    /// By a place, or as one of the app's own folders: not in the report.
    Path,
}

/// What the rules leave out of one folder by name and path (`Rules::in_folder`): the one
/// answer for the walk, and for a measure of what the index leaves out.
pub(crate) struct InFolder<'a> {
    rules: &'a Rules,
    restricted: bool,
    /// Whether an entry can be left out by its path, asked once for the folder, so that a
    /// path is not made and hashed for every entry (most folders hold none of `skip`).
    by_path: bool,
}

impl InFolder<'_> {
    /// The rule that leaves out the entry called `name`, at `path`, before its metadata is
    /// read.
    pub fn leaves_out(&self, name: &[u8], path: impl FnOnce() -> PathBuf) -> Option<Skip> {
        self.rules.by_name(name).or_else(|| {
            let p = self.by_path.then(path)?;
            let out =
                self.rules.skip.contains(&p) || (self.restricted && !self.rules.on_the_way(&p));
            out.then_some(Skip::Path)
        })
    }
}

/// Whether one of `paths` is right in `dir`.
fn holds_one_of(dir: &Path, paths: &HashSet<PathBuf>) -> bool {
    paths.iter().any(|p| p.parent() == Some(dir))
}

impl Rules {
    /// The rules of a walk of `roots` as `opt` says, and the roots to walk.
    pub fn for_roots(opt: &WalkOptions, roots: Roots) -> (Rules, Vec<PathBuf>) {
        let failures = opt.failures.clone().unwrap_or_default();
        let mut rules = Rules::with_failures(&opt.skip, &opt.settings, failures);
        rules.scope(&roots.roots, &opt.settings.places);
        rules.gone = roots.gone;
        rules.unresolved = roots.unresolved;
        (rules, roots.roots)
    }

    pub fn new(skip: &[PathBuf], settings: &IndexSettings) -> Rules {
        Rules::with_failures(skip, settings, Arc::default())
    }

    fn with_failures(
        skip: &[PathBuf],
        settings: &IndexSettings,
        failures: Arc<crate::failed::Failures>,
    ) -> Rules {
        let names: Vec<Pattern> = settings
            .skip_names
            .iter()
            .map(|n| Pattern::new(n))
            .collect();
        let mut r = Rules {
            no_descend: HashSet::new(),
            skip: skip
                .iter()
                // As event and walk paths have them, also for a path not there yet.
                .map(|p| crate::path::normalise_lenient(p))
                .collect(),
            way: HashSet::new(),
            opened: HashSet::new(),
            implied: HashSet::new(),
            learnt: Arc::new(Learnt {
                counts: Counts {
                    by_name: names.iter().map(|_| AtomicU64::new(0)).collect(),
                    ..Counts::default()
                },
                failures,
                ..Learnt::default()
            }),
            names,
            system_names: SYSTEM_NAMES.iter().map(|n| Pattern::new(n)).collect(),
            skip_hidden: settings.skip_hidden,
            skip_system: settings.skip_system,
            show_unreadable: settings.show_unreadable,
            wanted: settings.attributes.set(),
            net: Arc::new(crate::net::NetMounts::read()),
            unresolved: Vec::new(),
            gone: Vec::new(),
        };
        if settings.skip_system {
            r.no_descend = pseudo_mounts();
        }
        r
    }

    /// Apply the places (`IndexSettings::places`) to a walk of `roots` (normalised): the
    /// nearest place at or above an entry decides, and a root counts as a place marked Index.
    /// A network file system mounted below a root, and not inside another, is left out unless
    /// a place at or below its mount point says Index: shares are indexed only when chosen,
    /// and one mounted inside a share goes with it. Call once, after the roots
    /// are normalised and before walking.
    pub fn scope(&mut self, roots: &[PathBuf], places: &[Place]) {
        let mut marks: HashMap<PathBuf, bool> = HashMap::new();
        for p in places {
            // A later line for the same path wins, as a later choice would.
            marks.insert(crate::path::normalise_lenient(&p.path), p.index);
        }
        // Only a share that is not inside another: one mounted inside a share is chosen with
        // it, as `places::shares` lists only the outer one.
        for m in crate::path::outermost_only(self.net.network_mounts()) {
            if roots.iter().any(|r| m != *r && m.starts_with(r)) && !marks.contains_key(&m) {
                marks.insert(m.clone(), false);
                self.implied.insert(m);
            }
        }
        // The nearest mark strictly above `p`, below or at its root.
        let above = |p: &Path| -> Option<(PathBuf, bool)> {
            for a in p.ancestors().skip(1) {
                if roots.iter().any(|r| r == a) {
                    return Some((a.to_path_buf(), true));
                }
                if let Some(&i) = marks.get(a) {
                    return Some((a.to_path_buf(), i));
                }
            }
            None
        };
        let mut leave: Vec<PathBuf> = Vec::new();
        for (p, &index) in &marks {
            if !roots.iter().any(|r| p != r && p.starts_with(r)) {
                // Outside every root, or a root itself: roots are walked as they are.
                continue;
            }
            if !index {
                leave.push(p.clone());
                continue;
            }
            if let Some((l, false)) = above(p) {
                self.opened.insert(p.clone());
                for a in p.ancestors().skip(1) {
                    self.way.insert(a.to_path_buf());
                    if a == l {
                        break;
                    }
                }
            }
        }
        for l in leave {
            if !self.way.contains(&l) {
                self.skip.insert(l);
            }
        }
        let skip = &self.skip;
        self.implied.retain(|m| skip.contains(m));
    }

    /// Whether listing `dir` keeps only the children on a way to a place marked Index
    /// (`way`): `dir` is left out, or inside a left-out place, but leads to one.
    pub fn restricted(&self, dir: &Path) -> bool {
        !self.way.is_empty() && self.way.contains(dir)
    }

    /// Whether a child at `path` of a folder that `restricted` lists is kept.
    pub fn on_the_way(&self, path: &Path) -> bool {
        self.way.contains(path) || self.opened.contains(path)
    }

    /// These rules for the entries of `dir`, one after the other.
    pub fn in_folder(&self, dir: &Path) -> InFolder<'_> {
        let restricted = self.restricted(dir);
        InFolder {
            rules: self,
            restricted,
            by_path: restricted || holds_one_of(dir, &self.skip),
        }
    }

    /// Whether `a`, below `root`, is left out by a place: it is a left-out place, or its
    /// folder lists only the way to a re-included place and `a` is not on it.
    fn place_skips(&self, root: Option<&Path>, a: &Path) -> bool {
        if self.skip.contains(a) {
            return true;
        }
        if self.way.is_empty() || root.is_some_and(|r| a == r) {
            return false;
        }
        a.parent()
            .is_some_and(|d| self.restricted(d) && !self.on_the_way(a))
    }

    /// Whether `path` is left out: it or a folder above it is a skipped path (or not on the way
    /// to a re-included place, see `way`), or a name below `root` (the root of the walk it is
    /// under) is skipped.
    pub fn skipped(&self, root: Option<&Path>, path: &Path) -> bool {
        if (!self.skip.is_empty() || !self.way.is_empty())
            && path.ancestors().any(|a| self.place_skips(root, a))
        {
            return true;
        }
        let Some(rest) = root.and_then(|r| path.strip_prefix(r).ok()) else {
            return false;
        };
        rest.components()
            .any(|c| self.by_name(c.as_os_str().as_encoded_bytes()).is_some())
    }

    /// The highest path at or above `path` that is left out (see `skipped`), so that a caller
    /// can act on the folder holding it. `None` when `path` is not left out.
    pub fn skipped_at(&self, root: Option<&Path>, path: &Path) -> Option<PathBuf> {
        let by_path = (!self.skip.is_empty() || !self.way.is_empty())
            .then(|| {
                path.ancestors()
                    .filter(|a| self.place_skips(root, a))
                    .last()
            })
            .flatten();
        let by_name = root.and_then(|r| {
            let rest = path.strip_prefix(r).ok()?;
            let mut at = r.to_path_buf();
            for c in rest.components() {
                at.push(c);
                if self.by_name(c.as_os_str().as_encoded_bytes()).is_some() {
                    return Some(at);
                }
            }
            None
        });
        // Both are ancestors of `path`: the shorter is the higher.
        match (by_path, by_name) {
            (Some(a), Some(b)) => Some(if a.as_os_str().len() <= b.as_os_str().len() {
                a.to_path_buf()
            } else {
                b
            }),
            (a, b) => a.map(Path::to_path_buf).or(b),
        }
    }

    /// Whether any entry can be left out by its metadata (`by_meta`): on Windows, with hidden
    /// or system entries skipped. Elsewhere metadata leaves nothing out.
    pub fn by_meta_applies(&self) -> bool {
        cfg!(windows) && (self.skip_hidden || self.skip_system)
    }

    /// The rule that leaves out an entry called `name`, judged by name alone.
    pub fn by_name(&self, name: &[u8]) -> Option<Skip> {
        // This program's own, whatever the settings.
        if name == crate::shared::FOLDER.as_bytes() {
            return Some(Skip::System);
        }
        if oskit::dirs::is_kept_by_a_copy(name) {
            return Some(Skip::Path);
        }
        if let Some(i) = self.names.iter().position(|p| p.matches(name)) {
            return Some(Skip::Name(i));
        }
        if self.skip_hidden && name.first() == Some(&b'.') {
            return Some(Skip::Hidden);
        }
        if self.skip_system
            && (self.system_names.iter().any(|p| p.matches(name))
                || crate::settings::is_share_copy(name)
                || (cfg!(target_os = "android") && crate::settings::is_media_store_temp(name)))
        {
            return Some(Skip::System);
        }
        None
    }

    /// The rule that leaves out an entry by its metadata (Windows attributes).
    #[allow(unused_variables)]
    pub fn by_meta(&self, m: &impl EntryMeta) -> Option<Skip> {
        #[cfg(windows)]
        {
            const HIDDEN: u32 = 0x2;
            const SYSTEM: u32 = 0x4;
            let a = m.attributes();
            if self.skip_system && a & (HIDDEN | SYSTEM) == HIDDEN | SYSTEM {
                return Some(Skip::System);
            }
            if self.skip_hidden && a & HIDDEN != 0 {
                return Some(Skip::Hidden);
            }
        }
        None
    }

    fn count(&self, s: Skip) {
        let c = &self.learnt.counts;
        match s {
            Skip::Name(i) => &c.by_name[i],
            Skip::Hidden => &c.hidden,
            Skip::System => &c.system,
            Skip::Path => return,
        }
        .fetch_add(1, Relaxed);
    }

    /// Note a folder that could not be listed.
    pub fn note_unreadable(&self, dir: &Path) {
        self.learnt.counts.unreadable.fetch_add(1, Relaxed);
        self.learnt.unreadable.insert(dir.to_path_buf());
    }

    /// Start counting afresh, for a new full walk, with no failures either.
    pub fn reset(&self) {
        self.reset_counts();
        self.learnt.failures.clear();
    }

    /// Start counting what is left out afresh.
    pub fn reset_counts(&self) {
        let c = &self.learnt.counts;
        for a in c
            .by_name
            .iter()
            .chain([&c.hidden, &c.system, &c.unreadable])
        {
            a.store(0, Relaxed);
        }
    }

    /// What was left out since the last `reset_counts`.
    pub fn report(&self, settings_names: &[String]) -> WalkReport {
        let c = &self.learnt.counts;
        WalkReport {
            skipped_by_name: settings_names
                .iter()
                .zip(&c.by_name)
                .map(|(n, a)| (n.clone(), a.load(Relaxed)))
                .collect(),
            skipped_hidden: c.hidden.load(Relaxed),
            skipped_system: c.system.load(Relaxed),
            unreadable: c.unreadable.load(Relaxed),
        }
    }
}

/// List a folder. Links are entries, never followed. A child that went away mid-listing is
/// left out. Any other failure fails the whole listing, so that its
/// callers keep what the index has: the folder could not be read to its end, a child's
/// metadata could not be read, or the folder is where a network file system was mounted and
/// is no longer (`NetMounts::check_mounted`).
pub(crate) fn list(dir: &Path, rules: &Rules) -> io::Result<Vec<Child>> {
    list_at(dir, &At::default(), rules)
}

/// `list`, for a folder found in the open folder `at` (`Child::at`).
pub(crate) fn list_at(dir: &Path, at: &At, rules: &Rules) -> io::Result<Vec<Child>> {
    #[cfg(test)]
    crate::net::wait_while_held(dir);
    #[cfg(test)]
    crate::net::down_fault(dir)?;
    if let Some(entries) = at.table.as_ref().and_then(|t| t.read_dir(dir)) {
        return list_from(dir, rules, Ok(entries.into_iter().map(Ok)), At::default());
    }
    #[cfg(windows)]
    {
        // A share's folders with large buffers, by their paths; a local disk's by their names
        // in their parents' open folders, each child folder then from this one's handle.
        let remote = rules.net.is_remote(dir);
        // Our own SMB client, when on, for what it lists to the end (`smb`).
        if remote {
            if let Some(rd) = crate::smb::read_dir(dir) {
                return list_from(dir, rules, rd, At::default());
            }
        }
        let relative = if remote {
            crate::tuning::tuning().share_handles
        } else {
            crate::tuning::tuning().local_handles
        };
        if (remote && crate::tuning::tuning().large_fetch) || (!remote && relative) {
            let rd = match (&at.dir, dir.file_name()) {
                (Some(parent), Some(name)) if relative => {
                    crate::find::read_dir_in(parent, name, dir)
                }
                _ => crate::find::read_dir(dir),
            };
            let here = At::dir(rd.as_ref().ok().and_then(|r| r.dir()).filter(|_| relative));
            return list_from(dir, rules, rd, here);
        }
    }
    #[cfg(target_os = "linux")]
    if crate::tuning::tuning().local_handles {
        // Each folder by its name in its parent's open folder, while not too many are open
        // (`dirfd::may_hold`); a root, or a folder found when too many were, by its path.
        let rd = match (&at.dir, dir.file_name()) {
            (Some(parent), Some(name)) => crate::dirfd::read_dir_in(parent, name, dir),
            _ => crate::dirfd::read_dir(dir),
        };
        let here = At::dir(
            rd.as_ref()
                .ok()
                .filter(|_| crate::dirfd::may_hold())
                .map(|r| r.dir()),
        );
        return list_from(dir, rules, rd, here);
    }
    let rd = fs::read_dir(dir).map(|rd| rd.map(|e| e.map(StdEntry)));
    list_from(dir, rules, rd, At::default())
}

/// One entry of a listing: its name, and its metadata when asked (on Linux an `lstat`; from
/// the listing itself on Windows).
pub(crate) trait ListEntry {
    type Meta: EntryMeta;
    fn file_name(&self) -> std::ffi::OsString;
    fn path(&self) -> PathBuf;
    fn metadata(&self) -> io::Result<Self::Meta>;
    /// Whether it is a folder and no link, where the listing says so by itself.
    fn is_folder(&self) -> Option<bool> {
        None
    }
    /// Where its own listing is to be had without opening it.
    fn in_table(&self) -> Option<crate::table::InTable> {
        None
    }
    /// What lies in it, for a folder that is known not to be the person's to list.
    fn closed(&self) -> Option<mft::Within> {
        None
    }
}

pub(crate) struct StdEntry(pub fs::DirEntry);

impl ListEntry for StdEntry {
    type Meta = fs::Metadata;
    fn file_name(&self) -> std::ffi::OsString {
        self.0.file_name()
    }
    fn path(&self) -> PathBuf {
        self.0.path()
    }
    fn metadata(&self) -> io::Result<fs::Metadata> {
        crate::net::entry_metadata(&self.0)
    }
}

/// `here` is `dir` open, for the child folders to be opened from (`Child::at`).
fn list_from<E: ListEntry>(
    dir: &Path,
    rules: &Rules,
    rd: io::Result<impl Iterator<Item = io::Result<E>>>,
    here: At,
) -> io::Result<Vec<Child>> {
    let mut out = Vec::new();
    let rd = match rd {
        Ok(rd) => rd,
        Err(e) => {
            if e.kind() == io::ErrorKind::PermissionDenied {
                rules.note_unreadable(dir);
            }
            return Err(e);
        }
    };
    rules.lists_now(dir);
    let here_rules = rules.in_folder(dir);
    let no_descend_here = holds_one_of(dir, &rules.no_descend);
    for e in rd {
        // The folder could not be read to the end, as when the network drops: a listing
        // without the rest would remove those children. std stops after the first error.
        let e = e?;
        let name = e.file_name();
        if let Some(s) = here_rules.leaves_out(name.as_encoded_bytes(), || e.path()) {
            rules.count(s);
            continue;
        }
        // On Linux this is an lstat; on Windows it comes with the listing. Neither follows links.
        // Only a child that is gone is left out; any other failure (the share went away)
        // fails the listing, as above.
        let m = match e.metadata() {
            Ok(m) => m,
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err),
        };
        if let Some(s) = rules.by_meta(&m) {
            rules.count(s);
            if m.is_dir() {
                rules.learnt.skipped_dirs.insert(e.path());
            }
            continue;
        }
        let meta = meta_of(&m, name.as_encoded_bytes(), rules.wanted);
        let mut descend = meta.is_dir;
        let in_table = e.in_table().filter(|_| descend);
        if meta.is_dir {
            // Listing a cloud folder can fetch it: never go into one.
            if m.attributes() & RECALL != 0 {
                descend = false;
            }
            if no_descend_here && rules.no_descend.contains(&e.path()) {
                descend = false;
            }
            if cfg!(target_os = "android") && descend && walled_off(&e.path()) {
                descend = false;
            }
            // One in the table was found to open when that was read.
            if descend && !rules.show_unreadable && in_table.is_none() {
                // Find out now, so that the folder is never put: one extra open per folder.
                let p = e.path();
                if let Err(err) = fs::read_dir(&p) {
                    if err.kind() == io::ErrorKind::PermissionDenied {
                        rules.note_unreadable(&p);
                        continue;
                    }
                }
            }
        }
        out.push(Child {
            name,
            meta,
            descend,
            at: match in_table {
                _ if !descend => At::default(),
                Some(t) => At::table(Some(t)),
                None => here.clone(),
            },
        });
    }
    // Checked after listing, which may itself mount the share again (an automount).
    rules.net.check_mounted(dir)?;
    Ok(out)
}

impl Rules {
    /// `dir` lists now: forget that it was unreadable or left out, if it was.
    fn lists_now(&self, dir: &Path) {
        self.learnt.unreadable.remove(dir);
        self.learnt.skipped_dirs.remove(dir);
    }

    /// Whether `dir` was left out by its attributes when its folder was last listed.
    pub fn was_skipped_dir(&self, dir: &Path) -> bool {
        // Listing it (walking it) forgets it again, in `lists_now`.
        self.learnt.skipped_dirs.contains(dir)
    }

    /// `p` went: what was learnt of it and of the folders beneath it goes too.
    pub fn went(&self, p: &Path) {
        self.learnt.unreadable.forget_under(p);
        self.learnt.skipped_dirs.forget_under(p);
    }

    /// Whether `dir` was found unreadable and has not listed since.
    pub fn was_unreadable(&self, dir: &Path) -> bool {
        self.learnt.unreadable.contains(dir)
    }
}

/// Whether `dir` is one of the folders Android keeps for each app in shared storage:
/// `Android/data` and `Android/obb` directly inside a storage volume (`/storage/emulated/0`,
/// `/sdcard`, an SD card's `/storage/1234-ABCD`). Since Android 11 no other app may list
/// them, even with all-files access, so the walk lists them as entries and never goes in:
/// trying only reports two folders that could not be read on every phone.
pub(crate) fn walled_off(dir: &Path) -> bool {
    use std::path::Component::{Normal, RootDir};
    let mut c = dir.components().rev();
    if !matches!(c.next(), Some(Normal(n)) if n == "data" || n == "obb")
        || !matches!(c.next(), Some(Normal(n)) if n == "Android")
    {
        return false;
    }
    let volume: Vec<_> = c.rev().collect();
    match volume.as_slice() {
        [RootDir, Normal(s)] => s == &"sdcard",
        [RootDir, Normal(s), Normal(_)] => s == &"storage",
        [RootDir, Normal(s), Normal(e), Normal(_)] => s == &"storage" && e == &"emulated",
        _ => false,
    }
}

/// File system types that hold no files a person looks for, and whose listing can be slow,
/// endless or have side effects.
#[cfg(target_os = "linux")]
const PSEUDO: &[&str] = &[
    "proc",
    "sysfs",
    "devtmpfs",
    "devpts",
    "cgroup",
    "cgroup2",
    "debugfs",
    "tracefs",
    "securityfs",
    "pstore",
    "bpf",
    "configfs",
    "fusectl",
    "mqueue",
    "hugetlbfs",
    "autofs",
    "binfmt_misc",
    "efivarfs",
    "nsfs",
    "selinuxfs",
    "rpc_pipefs",
    "nfsd",
    "ramfs",
];

/// Mount points of pseudo file systems, from the mount table.
#[cfg(target_os = "linux")]
pub(crate) fn pseudo_mounts() -> HashSet<PathBuf> {
    match oskit::mounts::read() {
        Ok(all) => all.into_iter().filter(is_pseudo).map(|m| m.point).collect(),
        Err(_) => ["/proc", "/sys", "/dev"]
            .iter()
            .map(PathBuf::from)
            .collect(),
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn pseudo_mounts() -> HashSet<PathBuf> {
    HashSet::new()
}

#[cfg(target_os = "linux")]
fn is_pseudo(m: &oskit::mounts::Mount) -> bool {
    PSEUDO.contains(&&*m.kind) && m.point != Path::new("/")
}

#[cfg(all(test, target_os = "linux"))]
mod tests {

    #[test]
    fn only_android_data_and_obb_at_a_volume_top_are_walled_off() {
        for p in [
            "/storage/emulated/0/Android/data",
            "/storage/emulated/10/Android/obb",
            "/sdcard/Android/data",
            "/storage/1234-ABCD/Android/obb",
        ] {
            assert!(walled_off(Path::new(p)), "{p}");
        }
        for p in [
            "/storage/emulated/0/Android/media",
            "/storage/emulated/0/Documents/Android/data",
            "/storage/emulated/0/Android",
            "/home/me/Android/data",
            "/data",
            "Android/data",
        ] {
            assert!(!walled_off(Path::new(p)), "{p}");
        }
    }
    use super::*;

    #[test]
    fn pseudo_file_systems_are_told_by_their_kind() {
        let of = |line: &str| is_pseudo(&oskit::mounts::parse(line.as_bytes())[0]);
        assert!(of("22 1 0:21 / /proc rw,nosuid - proc proc rw"));
        assert!(of("23 1 0:22 / /sys rw shared:7 - sysfs sysfs rw"));
        assert!(of("25 1 0:30 / /mnt/a\\040b rw - cgroup2 cgroup2 rw"));
        assert!(!of("24 1 8:1 / / rw - ext4 /dev/sda1 rw"));
        assert!(!of("24 1 8:1 / / rw - ramfs ramfs rw"));
        assert!(!of("26 1 0:31 / /tmp rw - tmpfs tmpfs rw"));
    }

    /// A child that vanished while its folder was listed is left out; any other failure to
    /// read a child (the network dropped mid-listing) fails the whole listing, which keeps
    /// what the index has instead of removing the children not read.
    #[test]
    fn a_listing_cut_short_fails_whole() {
        let d = testkit::TempDir::new();
        for n in ["a", "b", "c"] {
            std::fs::write(d.path().join(n), b"1").unwrap();
        }
        let rules = Rules::new(&[], &IndexSettings::default());
        let b = d.path().join("b");
        crate::net::FAULTS
            .lock()
            .unwrap()
            .push((b.clone(), io::ErrorKind::NotFound));
        let l = list(d.path(), &rules).unwrap();
        assert_eq!(l.len(), 2);

        crate::net::FAULTS.lock().unwrap().retain(|(p, _)| p != &b);
        crate::net::FAULTS
            .lock()
            .unwrap()
            .push((b.clone(), io::ErrorKind::NotConnected));
        let e = list(d.path(), &rules).unwrap_err();
        crate::net::FAULTS.lock().unwrap().retain(|(p, _)| p != &b);
        assert_eq!(e.kind(), io::ErrorKind::NotConnected);
        // Not a folder that cannot be read for lack of permission.
        assert!(!rules.was_unreadable(d.path()));
    }

    /// A folder a network file system was mounted on at the start, listed after it was
    /// unmounted, shows the folder beneath: that is not the share's listing.
    #[test]
    fn an_unmounted_share_does_not_list() {
        let d = testkit::TempDir::new();
        let nas = d.path().join("nas");
        std::fs::create_dir_all(nas.join("a")).unwrap();
        let mut rules = Rules::new(&[], &IndexSettings::default());
        rules.net = Arc::new(crate::net::NetMounts::parse(&format!(
            "24 1 8:1 / / rw - ext4 /dev/sda1 rw\n30 24 0:40 / {} rw - cifs //nas/s rw\n",
            nas.display()
        )));
        crate::net::MOUNTED.lock().unwrap().push(nas.clone());
        assert_eq!(list(&nas, &rules).unwrap().len(), 1);
        // Folders below the mount point and beside it list as ever.
        assert!(list(&nas.join("a"), &rules).is_ok());

        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);
        let e = list(&nas, &rules).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotConnected);
        assert!(list(d.path(), &rules).is_ok());
    }

    /// The nearest place decides; a share below a root is left out until chosen, whole or by
    /// folders inside it.
    #[test]
    fn places_and_shares_follow_the_nearest_place() {
        let p = PathBuf::from;
        let mut rules = Rules::new(&[], &IndexSettings::default());
        rules.net = Arc::new(crate::net::NetMounts::parse(
            "24 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
             30 24 0:40 / /h/nas rw - cifs //nas/a rw\n\
             31 24 0:41 / /h/nas2 rw - nfs4 nas:/b rw\n\
             32 24 0:42 / /h/nas3 rw - cifs //nas/c rw\n",
        ));
        rules.scope(
            &[p("/h")],
            &[
                Place::leave_out("/h/dl"),
                Place::index("/h/dl/keep"),
                Place::index("/h/nas2"),
                Place::index("/h/nas3/photos"),
                Place::leave_out("/h/nas3/photos/raw"),
            ],
        );
        let root = Some(Path::new("/h"));
        let skipped = |x: &str| rules.skipped(root, Path::new(x));
        assert!(!skipped("/h/docs/a"));
        // Left out, with a way to the folder inside it that is indexed again.
        assert!(!skipped("/h/dl"));
        assert!(skipped("/h/dl/other"));
        assert!(!skipped("/h/dl/keep"));
        assert!(!skipped("/h/dl/keep/x/y"));
        // A share nobody chose; one chosen whole; one chosen by a folder.
        assert!(skipped("/h/nas"));
        assert!(skipped("/h/nas/x"));
        assert!(!skipped("/h/nas2/x"));
        assert!(!skipped("/h/nas3"));
        assert!(skipped("/h/nas3/music"));
        assert!(!skipped("/h/nas3/photos/2024"));
        assert!(skipped("/h/nas3/photos/raw/1"));
        assert_eq!(
            rules.skipped_at(root, Path::new("/h/nas3/music/a/b")),
            Some(p("/h/nas3/music"))
        );
        assert!(rules.restricted(Path::new("/h/dl")));
        assert!(rules.restricted(Path::new("/h/nas3")));
        assert!(!rules.restricted(Path::new("/h/nas3/photos")));
        // A share that is itself a root is walked as it is.
        let mut own = Rules::new(&[], &IndexSettings::default());
        own.net = rules.net.clone();
        own.scope(&[p("/h/nas")], &[]);
        assert!(!own.skipped(Some(Path::new("/h/nas")), Path::new("/h/nas/x")));
    }

    /// A share mounted inside another is chosen with it, as `shares` lists only the outer one:
    /// only a network mount that is not inside another is left out by itself.
    #[test]
    fn a_share_inside_a_share_is_chosen_with_it() {
        let p = PathBuf::from;
        let net = Arc::new(crate::net::NetMounts::parse(
            "24 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
             30 24 0:40 / /h/nas rw - cifs //nas/a rw\n\
             31 30 0:41 / /h/nas/inner rw - nfs4 nas:/b rw\n\
             32 24 0:42 / /h/off rw - cifs //nas/c rw\n\
             33 32 0:43 / /h/off/inner rw - cifs //nas/d rw\n\
             34 24 0:44 / /h/some rw - cifs //nas/e rw\n\
             35 34 0:45 / /h/some/photos/inner rw - cifs //nas/f rw\n",
        ));
        let mut rules = Rules::new(&[], &IndexSettings::default());
        rules.net = net.clone();
        rules.scope(
            &[p("/h")],
            &[Place::index("/h/nas"), Place::index("/h/some/photos")],
        );
        let root = Some(Path::new("/h"));
        let skipped = |x: &str| rules.skipped(root, Path::new(x));
        assert!(!skipped("/h/nas/inner/x"));
        assert!(skipped("/h/off/x"));
        assert!(skipped("/h/off/inner/x"));
        assert!(!skipped("/h/some/photos/inner/x"));
        assert!(skipped("/h/some/music"));
        // A share named as a root is chosen, with the shares inside it.
        let mut own = Rules::new(&[], &IndexSettings::default());
        own.net = net;
        own.scope(&[p("/h/nas")], &[]);
        assert!(!own.skipped(Some(Path::new("/h/nas")), Path::new("/h/nas/inner/x")));
    }

    #[test]
    fn listing_inside_a_left_out_place_keeps_only_the_way() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        for f in ["dl/keep/a", "dl/other/b", "docs/c"] {
            fs::create_dir_all(root.join(f)).unwrap();
        }
        let mut rules = Rules::new(&[], &IndexSettings::default());
        rules.scope(
            std::slice::from_ref(&root),
            &[
                Place::leave_out(root.join("dl")),
                Place::index(root.join("dl/keep")),
            ],
        );
        let names = |dir: &Path| {
            let mut v: Vec<String> = list(dir, &rules)
                .unwrap()
                .into_iter()
                .map(|c| c.name.to_string_lossy().into_owned())
                .collect();
            v.sort();
            v
        };
        assert_eq!(names(&root), ["dl", "docs"]);
        assert_eq!(names(&root.join("dl")), ["keep"]);
        assert_eq!(names(&root.join("dl/keep")), ["a"]);
    }
}

#[cfg(test)]
mod online_tests {
    use super::*;
    use std::time::SystemTime;

    /// An entry with these Windows attributes.
    struct Listed(u32);

    impl EntryMeta for Listed {
        fn is_dir(&self) -> bool {
            self.0 & 0x10 != 0
        }
        fn is_symlink(&self) -> bool {
            false
        }
        fn len(&self) -> u64 {
            7
        }
        fn modified(&self) -> io::Result<SystemTime> {
            Ok(SystemTime::UNIX_EPOCH)
        }
        fn created(&self) -> io::Result<SystemTime> {
            self.modified()
        }
        fn accessed(&self) -> io::Result<SystemTime> {
            self.modified()
        }
        fn owner(&self) -> u32 {
            0
        }
        fn flags(&self, _: &[u8]) -> u8 {
            Attrs::READONLY
        }
        fn attributes(&self) -> u32 {
            self.0
        }
        fn allocated(&self) -> u64 {
            0
        }
        fn linked(&self) -> Option<(u64, u64)> {
            None
        }
    }

    #[test]
    fn a_file_is_online_only_by_its_attributes() {
        let flags = |a: u32, wanted| meta_of(&Listed(a), b"f", wanted).extra.flags;
        // As OneDrive leaves a file it freed, one it downloaded, and one always kept here.
        assert_eq!(flags(0x50_1620, AttrSet::ONLINE), Attrs::ONLINE);
        assert_eq!(flags(0x420, AttrSet::ONLINE), 0);
        assert_eq!(flags(0x8_0420, AttrSet::ONLINE), 0);
        // One an older service moved away.
        assert_eq!(flags(0x1020, AttrSet::ONLINE), Attrs::ONLINE);
        // A folder takes no space, wherever its contents are.
        assert_eq!(flags(0x50_1630, AttrSet::ONLINE), 0);
        // Only what the index keeps is read.
        assert_eq!(flags(0x50_1620, AttrSet::FLAGS), Attrs::READONLY);
        let both = AttrSet::FLAGS.union(AttrSet::ONLINE);
        assert_eq!(flags(0x50_1620, both), Attrs::READONLY | Attrs::ONLINE);
        assert_eq!(flags(0x50_1620, AttrSet::EMPTY), 0);
    }
}

#[cfg(all(test, unix))]
mod attr_tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn all() -> AttrSet {
        AttrSet::CREATED
            .union(AttrSet::ACCESSED)
            .union(AttrSet::OWNER)
            .union(AttrSet::FLAGS)
    }

    #[test]
    fn meta_of_reads_only_what_is_wanted() {
        let d = testkit::TempDir::new();
        let p = d.path().join(".dot");
        fs::write(&p, b"abc").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o444)).unwrap();
        let m = fs::symlink_metadata(&p).unwrap();

        let off = meta_of(&m, b".dot", AttrSet::EMPTY);
        assert_eq!((off.is_dir, off.size), (false, 3));
        assert_eq!(off.modified, seconds(m.modified()));
        assert_eq!(off.extra, Attrs::default());

        let on = meta_of(&m, b".dot", all());
        assert_eq!((on.is_dir, on.size, on.modified), (false, 3, off.modified));
        let created = m.created().map_or(Attrs::UNKNOWN_TIME, |t| seconds(Ok(t)));
        assert_eq!(on.extra.created, created);
        assert_eq!(on.extra.accessed, seconds(m.accessed()));
        assert_eq!(on.extra.owner, m.uid());
        assert_eq!(on.extra.flags, Attrs::HIDDEN | Attrs::READONLY);

        let only_flags = meta_of(&m, b".dot", AttrSet::FLAGS);
        assert_eq!(
            only_flags.extra,
            Attrs {
                flags: Attrs::HIDDEN | Attrs::READONLY,
                ..Attrs::default()
            }
        );
        // Writable by its owner only is not read-only.
        fs::set_permissions(&p, fs::Permissions::from_mode(0o600)).unwrap();
        let m = fs::symlink_metadata(&p).unwrap();
        assert_eq!(meta_of(&m, b"plain", AttrSet::FLAGS).extra.flags, 0);
    }

    #[test]
    fn listing_again_sees_a_chmod() {
        let d = testkit::TempDir::new();
        let p = d.path().join("f");
        fs::write(&p, b"1").unwrap();
        let settings = IndexSettings {
            attributes: crate::Attributes {
                flags: true,
                ..Default::default()
            },
            ..IndexSettings::default()
        };
        let rules = Rules::new(&[], &settings);
        let flags = || {
            let c = list(d.path(), &rules).unwrap();
            assert_eq!(c.len(), 1);
            c[0].meta.extra.flags
        };
        assert_eq!(flags(), 0);
        fs::set_permissions(&p, fs::Permissions::from_mode(0o444)).unwrap();
        assert_eq!(flags(), Attrs::READONLY);
    }
}
