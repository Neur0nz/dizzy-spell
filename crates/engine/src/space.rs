//! What takes up the disk space in the indexed places, for the disk space window: a folder's
//! contents by size, the files beneath it by type, and how much of every folder a search
//! matched. All of it comes from the index; the disk is not asked.
//!
//! A [`Space`] is one state of the index, held still while the window reads it: take a new one
//! when the index has changed (`Engine::generation`), and let the old one go after that, not
//! before. It keeps nothing of its own but, under the tiny profile, the folder totals: the
//! tiny file has none, so the first `Space` counts them in one pass over the file, and the
//! ones after it share them for as long as one of them is held. The pass and the calls that say
//! so may take a while: run them off the interface thread.
//!
//! A file whose contents are online only takes up nothing: it is among the files, and its size
//! is given apart (`SpaceChild::online`, `Space::online`).
//!
//! A folder that could not be read holds nothing in the index, so its total, and that of every
//! folder above it, is less than what is on the disk: those are marked `at_least`.
//!
//! Under the tiny profile most calls read the file: make them off the interface thread.

use crate::query::FileType;
use crate::{copies, Activity, Engine, Handle, LiveRow, Pinned, Row, Tab};
use index_core::{
    AttrSet, Attrs, Hit, MatchedSpace, OnlineSpace, QueryWatch, RowOptions, Snapshot, TinyFolder,
    TinyMatched, TinySpace, ROOT,
};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, OnceLock, TryLockError};
use std::time::Duration;

/// The kinds of file the window tells apart, by extension.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SpaceKind {
    /// Films, and music and other sound.
    Media,
    Pictures,
    /// Source, and what builds leave behind.
    Code,
    Documents,
    /// Archives and installers.
    Archives,
    /// Programs, their libraries, and disk images.
    Apps,
    Other,
}

const MEDIA: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "wmv", "webm", "m4v", "mpg", "mpeg", "flv", "vob", "m2ts", "mts",
    "3gp", "ogv", "mp3", "flac", "wav", "m4a", "m4b", "aac", "ogg", "oga", "opus", "wma", "aiff",
    "aif", "alac", "ape", "mid", "midi",
];
/// Beside the code tab's.
const BUILDS: &[&str] = &[
    "o",
    "obj",
    "a",
    "lib",
    "rlib",
    "rmeta",
    "pdb",
    "ilk",
    "exp",
    "pch",
    "gch",
    "idb",
    "ipch",
    "class",
    "pyc",
    "pyo",
    "wasm",
    "map",
    "d",
    "timestamp",
    "tsbuildinfo",
    "nupkg",
    "whl",
    "crate",
];
const ARCHIVES: &[&str] = &[
    "zip",
    "7z",
    "rar",
    "tar",
    "gz",
    "tgz",
    "bz2",
    "tbz2",
    "xz",
    "txz",
    "zst",
    "lz4",
    "lzma",
    "cab",
    "jar",
    "war",
    "msi",
    "msix",
    "msixbundle",
    "appx",
    "appxbundle",
    "msp",
    "msu",
    "deb",
    "rpm",
    "pkg",
    "apk",
    "xapk",
    "crx",
    "vsix",
];
const APPS: &[&str] = &[
    "exe", "dll", "so", "dylib", "sys", "ocx", "drv", "node", "appimage", "iso", "img", "vhd",
    "vhdx", "vmdk", "vdi", "qcow2", "dmg", "wim", "esd", "swm",
];

impl SpaceKind {
    pub const ALL: [SpaceKind; 7] = [
        SpaceKind::Media,
        SpaceKind::Pictures,
        SpaceKind::Code,
        SpaceKind::Documents,
        SpaceKind::Archives,
        SpaceKind::Apps,
        SpaceKind::Other,
    ];

    /// The kind of a file, from its extension in lowercase, without the dot. A file of the
    /// code, documents or images tab is of that kind here, but for `.vhd`: hardware source
    /// there, and here the virtual disk that weighs a million times more.
    pub fn of(ext: &[u8]) -> SpaceKind {
        static MORE: LazyLock<HashMap<&[u8], SpaceKind>> = LazyLock::new(|| {
            [
                (MEDIA, SpaceKind::Media),
                (BUILDS, SpaceKind::Code),
                (ARCHIVES, SpaceKind::Archives),
                (APPS, SpaceKind::Apps),
            ]
            .into_iter()
            .flat_map(|(exts, kind)| exts.iter().map(move |x| (x.as_bytes(), kind)))
            .collect()
        });
        if let Some(&kind) = MORE.get(ext) {
            return kind;
        }
        match FileType::of(false, ext) {
            FileType::Code => SpaceKind::Code,
            FileType::Documents => SpaceKind::Documents,
            FileType::Images => SpaceKind::Pictures,
            _ => SpaceKind::Other,
        }
    }
}

/// A folder of a [`Space`], good for that one only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SpaceFolder(At);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum At {
    Snap(u32),
    Tiny(TinyFolder),
}

/// An entry of a [`Space`], good for that one only: `Space::row` reads it back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpaceItem(Item);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Item {
    Snap(Hit),
    Tiny(LiveRow),
}

/// A child of a folder and what it takes up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SpaceChild {
    pub item: SpaceItem,
    /// Bytes: a file's size, or the total of the files beneath a folder, without what is online
    /// only.
    pub size: u64,
    /// The bytes of it that are online only.
    pub online: u64,
    pub what: SpaceWhat,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpaceWhat {
    File(SpaceKind),
    Folder {
        folder: SpaceFolder,
        /// Something beneath it could not be read (`Space::at_least`).
        at_least: bool,
    },
}

/// The files with one extension beneath a folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtTotal {
    /// Lowercase, without the dot; empty for the files without one.
    pub ext: String,
    pub kind: SpaceKind,
    pub files: u64,
    pub bytes: u64,
}

impl ExtTotal {
    /// `ext` in lowercase.
    fn new(ext: &[u8], files: u64, bytes: u64) -> ExtTotal {
        ExtTotal {
            ext: String::from_utf8_lossy(ext).into_owned(),
            kind: SpaceKind::of(ext),
            files,
            bytes,
        }
    }
}

/// How much of a [`Space`]'s folders a search matched (`Space::lens`): a file that matched
/// counts with its size, a folder that matched with everything beneath it, each file once.
pub struct Lens(Matched);

enum Matched {
    Nothing,
    Snap(MatchedSpace),
    Tiny {
        sums: TinyMatched,
        rows: HashSet<LiveRow>,
    },
}

/// One state of the index, with the size of every folder.
pub struct Space {
    source: Source,
    /// The folders that could not be read and every folder above one.
    short: HashSet<At>,
    /// More folders could not be read than are kept by name: any folder may be short.
    more_short: bool,
    /// Each extension's kind, by its ID in the snapshot.
    kinds: OnceLock<Vec<SpaceKind>>,
    activity: Arc<Activity>,
}

enum Source {
    Snap(Arc<Snapshot>, Option<OnlineSpace>),
    Tiny(TinySpace),
}

/// How often a caller waiting for another's count looks whether it is done.
const WAIT: Duration = Duration::from_millis(5);

impl Engine {
    /// The index as it is now, with the size of every folder. `None` before there is one with
    /// its folders counted (during a first index), once `watch` is stopped while totals are counted, and when a page of
    /// the tiny file is found damaged: the index is then built again, as after a search that
    /// finds one.
    ///
    /// At once with the index in memory. Under the tiny profile the first call reads the
    /// file's rows through (`QueryWatch::progress` tells how far it got): call it off the
    /// interface thread.
    pub fn space(&self, watch: &QueryWatch) -> Option<Space> {
        self.space_over(self.pinned()?, watch)
    }

    /// `space` of the state that `h` searches, so that `Space::lens` can say what `h` matched
    /// in it.
    pub fn space_of(&self, h: &Handle, watch: &QueryWatch) -> Option<Space> {
        self.space_over(h.snap.clone()?, watch)
    }

    fn space_over(&self, pinned: Pinned, watch: &QueryWatch) -> Option<Space> {
        let activity = self.shared.searched.clone();
        let source = match pinned {
            Pinned::Snap(s) if s.has_folder_sizes() => {
                let _busy = activity.enter();
                let online = s.online_space(watch);
                if watch.stopped() && s.attrs().contains(AttrSet::ONLINE) {
                    return None;
                }
                Source::Snap(s, online)
            }
            Pinned::Snap(_) => return None,
            Pinned::Tiny(view) => {
                // Held while counting, so that a second caller waits for the count, or for its
                // own watch to stop, instead of reading the file as well.
                let mut kept = loop {
                    match self.shared.tiny_totals.try_lock() {
                        Ok(kept) => break kept,
                        Err(TryLockError::Poisoned(e)) => break e.into_inner(),
                        Err(TryLockError::WouldBlock) if watch.stopped() => return None,
                        Err(TryLockError::WouldBlock) => std::thread::sleep(WAIT),
                    }
                };
                let held = kept.upgrade().filter(|t| t.are_of(view.tiny()));
                let totals = match held {
                    Some(t) => t,
                    None => {
                        let _busy = activity.enter();
                        let totals = view.tiny().folder_totals(watch);
                        self.check_pages();
                        Arc::new(totals?)
                    }
                };
                *kept = Arc::downgrade(&totals);
                Source::Tiny(TinySpace::new(view, totals)?)
            }
        };
        let mut space = Space {
            source,
            short: HashSet::new(),
            more_short: false,
            kinds: OnceLock::new(),
            activity,
        };
        let failed = self.failed_folders();
        let roots = self.shared.roots();
        space.more_short = failed.not_kept > 0;
        for f in &failed.folders {
            // As the walk spelled it: no disk is asked, which a folder on a lost share would
            // keep waiting.
            let comps = ingest::plain_components(&f.path);
            let refs: Vec<&[u8]> = comps.iter().map(Vec::as_slice).collect();
            // One that is no longer in its folder has gone since. A place out of reach was never
            // in it.
            let known = |n: usize| space.at(&refs[..n]).is_some();
            let gone = !refs.is_empty() && !known(refs.len()) && known(refs.len() - 1);
            if gone && !roots.contains(&f.path) {
                continue;
            }
            // From the bottom up, to a folder already marked: the ones above it are too.
            for n in (0..=refs.len()).rev() {
                let Some(SpaceFolder(at)) = space.at(&refs[..n]) else {
                    continue;
                };
                if !space.short.insert(at) {
                    break;
                }
            }
        }
        Some(space)
    }
}

impl Engine {
    /// Take the files at `paths` for online only, as tests elsewhere than on Windows need: the
    /// index is replaced by one that says so, which follows no changes.
    #[doc(hidden)]
    pub fn pretend_online(&self, paths: &[&Path]) {
        let snap = self.pin().expect("an index in memory");
        let online: Vec<SpaceItem> = {
            let space = self.space(&QueryWatch::default()).expect("counted");
            let item = |p: &&Path| space.item_named(p).expect("a file of the index");
            paths.iter().map(item).collect()
        };
        // Each folder's entries after its own.
        let mut entries = Vec::new();
        let mut open = vec![(ROOT, index_core::NO_PARENT)];
        while let Some((folder, parent)) = open.pop() {
            for hit in snap.children(folder).unwrap_or_default() {
                let e = snap.entry(hit).expect("a child");
                open.extend(e.folder.map(|f| (f, entries.len() as u32)));
                let flags = match online.contains(&SpaceItem(Item::Snap(hit))) {
                    true => Attrs::ONLINE,
                    false => 0,
                };
                entries.push((parent, e.name.to_vec(), e, flags));
            }
        }
        let inputs: Vec<index_core::EntryInput<'_>> = entries
            .iter()
            .map(|(parent, name, e, _)| index_core::EntryInput {
                parent: *parent,
                name,
                is_dir: e.is_dir,
                size: e.size,
                modified: e.modified,
            })
            .collect();
        let extra: Vec<Attrs> = entries
            .iter()
            .map(|&(.., flags)| Attrs {
                flags,
                ..Attrs::default()
            })
            .collect();
        let opt = crate::build_options(AttrSet::ONLINE, false);
        let base = index_core::Base::build_attrs(&inputs, &extra, &opt);
        drop(self.install(base.expect("the same tree")));
    }
}

impl Space {
    fn at(&self, comps: &[&[u8]]) -> Option<SpaceFolder> {
        Some(SpaceFolder(match &self.source {
            Source::Snap(s, _) => At::Snap(s.folder_by_path(comps)?),
            Source::Tiny(t) => At::Tiny(t.folder(comps)?),
        }))
    }

    /// The folder that holds every indexed place: on Windows its children are the drives.
    pub fn root(&self) -> SpaceFolder {
        SpaceFolder(match &self.source {
            Source::Snap(..) => At::Snap(ROOT),
            Source::Tiny(t) => At::Tiny(t.root()),
        })
    }

    /// The indexed folder at `path`.
    pub fn folder(&self, path: &Path) -> Option<SpaceFolder> {
        let comps = crate::components(path);
        let refs: Vec<&[u8]> = comps.iter().map(Vec::as_slice).collect();
        self.at(&refs)
    }

    /// The folder at `path`, written as the index has it (`real_roots`): the disk, which may be
    /// asleep or a share out of reach, is not asked.
    pub fn folder_named(&self, path: &Path) -> Option<SpaceFolder> {
        let comps = ingest::plain_components(path);
        let refs: Vec<&[u8]> = comps.iter().map(Vec::as_slice).collect();
        self.at(&refs)
    }

    /// The entry at `path`, a file or a folder.
    pub fn item(&self, path: &Path) -> Option<SpaceItem> {
        self.item_at(&crate::components(path))
    }

    /// The entry at `path`, written as the index has it, as for `folder_named`.
    pub fn item_named(&self, path: &Path) -> Option<SpaceItem> {
        self.item_at(&ingest::plain_components(path))
    }

    fn item_at(&self, comps: &[Vec<u8>]) -> Option<SpaceItem> {
        let refs: Vec<&[u8]> = comps.iter().map(Vec::as_slice).collect();
        let (name, above) = refs.split_last()?;
        let item = match (&self.source, self.at(above)?.0) {
            (Source::Snap(s, _), At::Snap(f)) => Item::Snap(s.lookup(f, name)?),
            (Source::Tiny(t), At::Tiny(f)) => {
                Item::Tiny(t.children(f).into_iter().find(|c| c.name == *name)?.row)
            }
            _ => return None,
        };
        Some(SpaceItem(item))
    }

    /// The path of `folder`; empty for the root.
    pub fn path(&self, folder: SpaceFolder) -> PathBuf {
        let comps: Vec<Vec<u8>> = match (&self.source, folder.0) {
            (Source::Snap(s, _), At::Snap(f)) => s.folder_names(f),
            (Source::Tiny(t), At::Tiny(f)) => t.path(f),
            _ => Vec::new(),
        };
        let refs: Vec<&[u8]> = comps.iter().map(Vec::as_slice).collect();
        crate::path_of(&refs)
    }

    /// The bytes that the files beneath `folder` take up, at every depth, and how many files
    /// there are, with those that are online only.
    pub fn total(&self, folder: SpaceFolder) -> (u64, u64) {
        match (&self.source, folder.0) {
            (Source::Snap(s, _), At::Snap(f)) => (
                s.folder_size(f)
                    .unwrap_or(0)
                    .wrapping_sub(self.online(folder)),
                s.files_beneath(f).unwrap_or(0),
            ),
            (Source::Tiny(t), At::Tiny(f)) => {
                let sum = t.space(f);
                (sum.bytes, sum.files)
            }
            _ => (0, 0),
        }
    }

    /// The bytes of the files beneath `folder` that are online only.
    pub fn online(&self, folder: SpaceFolder) -> u64 {
        match (&self.source, folder.0) {
            (Source::Snap(_, online), At::Snap(f)) => online.as_ref().map_or(0, |o| o.size(f)),
            (Source::Tiny(t), At::Tiny(f)) => t.space(f).online,
            _ => 0,
        }
    }

    /// Whether `item` is a file that is online only.
    pub fn is_online(&self, item: SpaceItem) -> bool {
        let extra = match (&self.source, item.0) {
            (Source::Snap(s, _), Item::Snap(h)) => s.entry(h).map(|e| e.extra),
            (Source::Tiny(t), Item::Tiny(r)) => t.view().entries(&[r]).pop().map(|e| e.extra),
            _ => None,
        };
        extra.is_some_and(|x| x.flags & Attrs::ONLINE != 0)
    }

    /// Whether something beneath `folder`, or the folder itself, could not be read, so that its
    /// total is at least what `total` says and may be more.
    pub fn at_least(&self, folder: SpaceFolder) -> bool {
        self.more_short || self.short.contains(&folder.0)
    }

    /// The contents of `folder`, the largest first.
    pub fn children(&self, folder: SpaceFolder) -> Vec<SpaceChild> {
        let _busy = self.activity.enter();
        let what = |at: Option<At>, kind: &dyn Fn() -> SpaceKind| match at {
            Some(at) => SpaceWhat::Folder {
                folder: SpaceFolder(at),
                at_least: self.at_least(SpaceFolder(at)),
            },
            None => SpaceWhat::File(kind()),
        };
        match (&self.source, folder.0) {
            (Source::Snap(s, online), At::Snap(f)) => {
                let kinds = self.kinds(s);
                let mut kids = Vec::new();
                s.sized_children(f, online.as_ref(), &mut kids);
                kids.into_iter()
                    .map(|k| SpaceChild {
                        item: SpaceItem(Item::Snap(k.hit)),
                        size: k.size,
                        online: k.online,
                        what: what(k.folder.map(At::Snap), &|| {
                            let kind = kinds.get(k.ext as usize);
                            kind.copied().unwrap_or(SpaceKind::Other)
                        }),
                    })
                    .collect()
            }
            (Source::Tiny(t), At::Tiny(f)) => t
                .children(f)
                .into_iter()
                .map(|k| SpaceChild {
                    item: SpaceItem(Item::Tiny(k.row)),
                    size: k.size,
                    online: k.online,
                    what: what(k.folder.map(At::Tiny), &|| {
                        let ext = index_core::extension_of(&k.name).unwrap_or_default();
                        SpaceKind::of(&ext.to_ascii_lowercase())
                    }),
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The kind of every extension of `s`, worked out once: there are far fewer extensions
    /// than files.
    fn kinds(&self, s: &Snapshot) -> &[SpaceKind] {
        self.kinds.get_or_init(|| {
            (0..s.extension_count())
                .map(|x| SpaceKind::of(s.extension(x)))
                .collect()
        })
    }

    /// How many files lie beneath each child folder of `folder`, in no order: for a table that
    /// shows counts, which `children` leaves out.
    pub fn child_files(&self, folder: SpaceFolder) -> Vec<(SpaceFolder, u64)> {
        let _busy = self.activity.enter();
        match (&self.source, folder.0) {
            (Source::Snap(s, _), At::Snap(f)) => s
                .files_beneath_children(f)
                .unwrap_or_default()
                .into_iter()
                .map(|(f, n)| (SpaceFolder(At::Snap(f)), n))
                .collect(),
            (Source::Tiny(t), At::Tiny(f)) => t
                .children(f)
                .into_iter()
                .filter_map(|k| k.folder)
                .map(|f| (SpaceFolder(At::Tiny(f)), t.space(f).files))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The entry as a search would show it: the size of a file, or the total of a folder, is how
    /// long the files are, also of those that are online only. `None` for another `Space`'s.
    pub fn row(&self, item: SpaceItem) -> Option<Row> {
        match (&self.source, item.0) {
            (Source::Snap(s, _), Item::Snap(h)) => crate::row(s, h),
            (Source::Tiny(t), Item::Tiny(r)) => {
                let e = t.view().entries(&[r]).pop()?;
                let mut row = crate::tiny::row(t.view().tiny(), e);
                if row.is_dir {
                    let comps = ingest::plain_components(&row.path);
                    let refs: Vec<&[u8]> = comps.iter().map(Vec::as_slice).collect();
                    let sum = t.space(t.folder(&refs)?);
                    row.size = sum.bytes.wrapping_add(sum.online);
                    row.folder_total = true;
                }
                Some(row)
            }
            _ => None,
        }
    }

    /// The files beneath `folder` by extension, the largest total first. Reads every row
    /// beneath the folder, and from disk under the profiles that keep the names there: call it
    /// off the interface thread. `watch` tells how far it got, and `None` comes back once it
    /// is stopped.
    pub fn by_type(&self, folder: SpaceFolder, watch: &QueryWatch) -> Option<Vec<ExtTotal>> {
        let _busy = self.activity.enter();
        match (&self.source, folder.0) {
            (Source::Snap(s, _), At::Snap(f)) => Some(
                s.space_by_extension(f, watch)?
                    .into_iter()
                    .map(|x| ExtTotal::new(s.extension(x.ext), x.files, x.bytes))
                    .collect(),
            ),
            (Source::Tiny(t), At::Tiny(f)) => Some(
                t.by_extension(f, watch)?
                    .into_iter()
                    .map(|x| ExtTotal::new(&x.ext, x.files, x.bytes))
                    .collect(),
            ),
            _ => Some(Vec::new()),
        }
    }

    /// How much of every folder `h` matched, whatever its order. `h` must search the state
    /// this is of (`Engine::space_of`).
    ///
    /// `None` when it does not, when it searches inside files (`content:`), once it is
    /// cancelled, and under the tiny profile for a search with more than 65,536 matches, each of
    /// which is read back there. Copies count one by one, merged or not. Call it off the
    /// interface thread.
    pub fn lens(&self, h: &Handle) -> Option<Lens> {
        if h.content.is_some() || h.cancelled() {
            return None;
        }
        let _busy = self.activity.enter();
        match (&self.source, h.snap.as_ref()?) {
            (Source::Snap(s, online), Pinned::Snap(of)) if Arc::ptr_eq(s, of) => {
                let found = h.full_query(Tab::Own, |_, rq| {
                    let mut rq = *rq;
                    rq.watch = Some(&h.watch);
                    s.matched_space(&rq, &RowOptions::default(), online.as_ref())
                });
                match found {
                    None => Some(Lens(Matched::Nothing)),
                    Some(m) => Some(Lens(Matched::Snap(m.ok()??))),
                }
            }
            (Source::Tiny(t), Pinned::Tiny(of)) if Arc::ptr_eq(t.view(), of) => {
                let n = h.raw_count();
                if h.cancelled() || n > copies::MERGE_MAX_TINY as u64 {
                    return None;
                }
                let rows = match h.run(0, n as usize, false, Tab::Own) {
                    Some((_, crate::Hits::Tiny(rows))) => rows,
                    _ if h.cancelled() => return None,
                    _ => return Some(Lens(Matched::Nothing)),
                };
                Some(Lens(Matched::Tiny {
                    sums: t.matched(&rows),
                    rows: rows.into_iter().collect(),
                }))
            }
            _ => None,
        }
    }

    /// `by_type` of what `lens`, which is of `h`, matched: the files that match, and those
    /// beneath a folder that does. `None` once `watch` is stopped or `h` is cancelled.
    pub fn matched_by_type(
        &self,
        h: &Handle,
        lens: &Lens,
        folder: SpaceFolder,
        watch: &QueryWatch,
    ) -> Option<Vec<ExtTotal>> {
        let _busy = self.activity.enter();
        match (&lens.0, &self.source, folder.0) {
            (Matched::Snap(m), Source::Snap(s, _), At::Snap(f)) => {
                let found = h.full_query(Tab::Own, |_, rq| {
                    let mut rq = *rq;
                    rq.watch = Some(&h.watch);
                    s.matched_by_extension(&rq, &RowOptions::default(), m, f, watch)
                });
                let exts = found?.ok()??;
                Some(
                    exts.into_iter()
                        .map(|x| ExtTotal::new(s.extension(x.ext), x.files, x.bytes))
                        .collect(),
                )
            }
            (Matched::Tiny { sums: m, .. }, Source::Tiny(t), At::Tiny(_)) => {
                // A search has few matches there: folder by folder, those that hold some.
                let mut sums: HashMap<String, ExtTotal> = HashMap::new();
                let mut open = vec![folder];
                while let Some(f) = open.pop() {
                    if watch.stopped() || h.cancelled() {
                        return None;
                    }
                    let At::Tiny(at) = f.0 else { continue };
                    let mut add = |x: ExtTotal| match sums.get_mut(&x.ext) {
                        Some(sum) => {
                            sum.files += x.files;
                            sum.bytes = sum.bytes.wrapping_add(x.bytes);
                        }
                        None => {
                            sums.insert(x.ext.clone(), x);
                        }
                    };
                    if t.matched_whole(m, at) {
                        self.by_type(f, watch)?.into_iter().for_each(add);
                        continue;
                    }
                    let (kids, items): (Vec<_>, Vec<_>) = t
                        .children(at)
                        .into_iter()
                        .map(|k| {
                            let item = SpaceItem(Item::Tiny(k.row));
                            (k, item)
                        })
                        .unzip();
                    let hits = self.matches(h, lens, f, &items);
                    for (k, hit) in kids.into_iter().zip(hits) {
                        match k.folder {
                            Some(d) if hit || t.matched_size(m, d) > 0 => {
                                open.push(SpaceFolder(At::Tiny(d)));
                            }
                            None if hit => {
                                let ext = index_core::extension_of(&k.name).unwrap_or_default();
                                add(ExtTotal::new(&ext.to_ascii_lowercase(), 1, k.size));
                            }
                            _ => {}
                        }
                    }
                }
                let mut out: Vec<ExtTotal> = sums.into_values().collect();
                out.sort_unstable_by(|a, b| b.bytes.cmp(&a.bytes).then(a.ext.cmp(&b.ext)));
                Some(out)
            }
            _ => Some(Vec::new()),
        }
    }

    /// The bytes beneath `folder` that `lens` matched: all of them for a folder that matched
    /// or lies beneath one that did.
    pub fn matched(&self, lens: &Lens, folder: SpaceFolder) -> u64 {
        match (&lens.0, &self.source, folder.0) {
            (Matched::Snap(m), _, At::Snap(f)) => m.size(f),
            (Matched::Tiny { sums, .. }, Source::Tiny(t), At::Tiny(f)) => t.matched_size(sums, f),
            _ => 0,
        }
    }

    /// For each of `items`, children of `folder`, whether `lens`, which is of `h`, matched it:
    /// the entry itself, or a folder above it.
    pub fn matches(
        &self,
        h: &Handle,
        lens: &Lens,
        folder: SpaceFolder,
        items: &[SpaceItem],
    ) -> Vec<bool> {
        match (&lens.0, &self.source, folder.0) {
            (Matched::Snap(m), Source::Snap(s, _), At::Snap(f)) if !m.whole(f) => h
                .full_query(Tab::Own, |_, rq| {
                    let test = s.row_test(rq).ok()?;
                    let holds = |i: &SpaceItem| matches!(i.0, Item::Snap(h) if test.holds(h));
                    Some(items.iter().map(holds).collect())
                })
                .flatten()
                .unwrap_or_else(|| vec![false; items.len()]),
            (Matched::Tiny { sums, rows }, Source::Tiny(t), At::Tiny(f))
                if !t.matched_whole(sums, f) =>
            {
                let holds = |i: &SpaceItem| matches!(i.0, Item::Tiny(r) if rows.contains(&r));
                items.iter().map(holds).collect()
            }
            (Matched::Nothing, ..) => vec![false; items.len()],
            _ => vec![true; items.len()],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{engine_of, fill, tree, wait_tiny};
    use crate::{MemoryLimit, MemorySettings, Profile, Sort, Status};
    use std::collections::BTreeMap;

    /// What a `Space` says of one folder, by paths.
    #[derive(Debug, Default, PartialEq)]
    struct Seen {
        total: (u64, u64),
        at_least: bool,
        /// Each child: its size, whether it is a folder, and whether the search matched it.
        children: BTreeMap<PathBuf, (u64, bool, bool)>,
        by_type: BTreeMap<String, (u64, u64)>,
        matched: u64,
        matched_by_type: BTreeMap<String, (u64, u64)>,
    }

    /// Everything a `Space` says of every folder and of what `text` matches in them.
    fn seen(e: &Engine, text: &str) -> BTreeMap<PathBuf, Seen> {
        let watch = QueryWatch::default();
        let h = e.search(text, Sort::default()).unwrap();
        let space = e.space_of(&h, &watch).unwrap();
        let lens = space.lens(&h).unwrap();
        let mut out = BTreeMap::new();
        let mut open = vec![space.root()];
        while let Some(f) = open.pop() {
            let kids = space.children(f);
            assert!(kids.windows(2).all(|w| w[0].size >= w[1].size));
            let items: Vec<SpaceItem> = kids.iter().map(|k| k.item).collect();
            let hit = space.matches(&h, &lens, f, &items);
            let mut children = BTreeMap::new();
            let files: HashMap<SpaceFolder, u64> = space.child_files(f).into_iter().collect();
            let mut folders = 0;
            for (k, hit) in kids.iter().zip(hit) {
                let row = space.row(k.item).unwrap();
                assert_eq!(row.size, k.size + k.online, "{:?}", row.path);
                let online = matches!(k.what, SpaceWhat::File(_)) && k.online > 0;
                assert!(!online || space.is_online(k.item));
                assert_eq!(space.item(&row.path), Some(k.item));
                match k.what {
                    SpaceWhat::File(kind) => {
                        assert_eq!(kind, SpaceKind::of(row.ext.as_bytes()))
                    }
                    SpaceWhat::Folder { folder, at_least } => {
                        assert!(row.folder_total);
                        assert_eq!(space.path(folder), row.path);
                        assert_eq!(space.folder(&row.path), Some(folder));
                        assert_eq!(space.total(folder), (k.size, files[&folder]));
                        assert_eq!(space.at_least(folder), at_least);
                        folders += 1;
                        open.push(folder);
                    }
                }
                children.insert(row.path, (k.size, row.is_dir, hit));
            }
            assert_eq!(files.len(), folders);
            let sums = |types: Vec<ExtTotal>| {
                assert!(types.windows(2).all(|w| w[0].bytes >= w[1].bytes));
                let sums = types.into_iter().map(|t| (t.ext, (t.files, t.bytes)));
                sums.collect::<BTreeMap<_, _>>()
            };
            let matched = space.matched_by_type(&h, &lens, f, &watch).unwrap();
            let seen = Seen {
                total: space.total(f),
                at_least: space.at_least(f),
                children,
                by_type: sums(space.by_type(f, &watch).unwrap()),
                matched: space.matched(&lens, f),
                matched_by_type: sums(matched),
            };
            assert!(out.insert(space.path(f), seen).is_none());
        }
        out
    }

    /// The same worked out from the rows of searches: every entry, and the matches of `text`.
    fn from_rows(e: &Engine, text: &str) -> BTreeMap<PathBuf, Seen> {
        let rows = e.search("", Sort::default()).unwrap().rows(0, 100_000);
        let hits: HashSet<PathBuf> = e
            .search(text, Sort::default())
            .unwrap()
            .rows(0, 100_000)
            .into_iter()
            .map(|r| r.path)
            .collect();
        let mut out: BTreeMap<PathBuf, Seen> = BTreeMap::new();
        out.insert(PathBuf::new(), Seen::default());
        for r in rows.iter().filter(|r| r.is_dir) {
            out.insert(r.path.clone(), Seen::default());
        }
        for r in &rows {
            let hit = r.path.ancestors().any(|p| hits.contains(p));
            // The root of the index is the empty path here; the folder above the first name
            // stands for it.
            let mut above: Vec<PathBuf> = r
                .path
                .ancestors()
                .skip(1)
                .map(Path::to_path_buf)
                .filter(|p| out.contains_key(p))
                .collect();
            above.push(PathBuf::new());
            let parent = out.get_mut(&above[0]).unwrap();
            parent
                .children
                .insert(r.path.clone(), (r.size, r.is_dir, hit));
            if r.is_dir {
                continue;
            }
            for p in above {
                let s = out.get_mut(&p).unwrap();
                s.total.0 += r.size;
                s.total.1 += 1;
                let t = s.by_type.entry(r.ext.clone()).or_default();
                *t = (t.0 + 1, t.1 + r.size);
                if hit {
                    s.matched += r.size;
                    let t = s.matched_by_type.entry(r.ext.clone()).or_default();
                    *t = (t.0 + 1, t.1 + r.size);
                }
            }
        }
        out
    }

    const SEARCHES: [&str; 6] = ["a", "ext:rs", "type:folder b", "size:>1kb", "zzz", "a|b !c"];

    #[test]
    fn a_space_says_what_the_entries_add_up_to() {
        let e = engine_of(&tree(5, 1200));
        for text in SEARCHES {
            assert_eq!(seen(&e, text), from_rows(&e, text), "{text}");
        }
    }

    /// What is online only counts as a file of no size, wherever sizes are added up.
    #[test]
    fn files_that_are_online_only_take_up_nothing() {
        let mut es = tree(11, 1200);
        let is_online = |i: usize| i.is_multiple_of(3);
        let online: u64 = {
            let files = es
                .iter()
                .enumerate()
                .filter(|(i, e)| is_online(*i) && !e.is_dir);
            files.map(|(_, e)| e.size).sum()
        };
        let extra: Vec<Attrs> = (0..es.len())
            .map(|i| Attrs {
                flags: is_online(i) as u8 * Attrs::ONLINE,
                ..Attrs::default()
            })
            .collect();
        let some = Engine::new(vec![PathBuf::from("/r")]);
        drop(some.install(crate::tests::base_with(&es, &extra, AttrSet::ONLINE)));
        for (i, e) in es.iter_mut().enumerate() {
            e.size *= u64::from(!is_online(i));
        }
        let none = engine_of(&es);
        for text in ["", "a", "ext:rs", "type:folder b", "zzz", "a|b !c"] {
            assert_eq!(seen(&some, text), seen(&none, text), "{text}");
        }
        let watch = QueryWatch::default();
        let (some, none) = (some.space(&watch).unwrap(), none.space(&watch).unwrap());
        assert!(online > 0);
        assert_eq!(some.online(some.root()), online);
        assert_eq!(none.online(none.root()), 0);
    }

    #[test]
    fn folders_above_one_that_could_not_be_read_are_at_least() {
        let e = engine_of(&tree(9, 300));
        let deep = e
            .search("type:folder", Sort::default())
            .unwrap()
            .rows(0, 1000)
            .into_iter()
            .map(|r| r.path)
            .max_by_key(|p| p.components().count())
            .unwrap();
        assert!(seen(&e, "a").values().all(|s| !s.at_least));
        let why = "no permission";
        let failures = e.shared.failures.lock().unwrap().clone();
        failures.record(&deep, ingest::FailureKind::ReadError, &why, false);
        // One the index has no folder for counts against the nearest it has.
        let lost = deep.join("not there").join("nor this");
        failures.record(&lost, ingest::FailureKind::ReadError, &why, false);
        for (path, s) in seen(&e, "a") {
            assert_eq!(s.at_least, deep.starts_with(&path), "{path:?}");
        }
        // A place that is out of reach is missing from the folder above it. A folder that has
        // gone since is not.
        let place = PathBuf::from("/away");
        let short = |p: &Path| {
            let e = Engine::new(vec![place.clone()]);
            drop(e.install(crate::tests::base_of(&tree(9, 300))));
            let failures = e.shared.failures.lock().unwrap().clone();
            failures.record(p, ingest::FailureKind::Unreachable, &why, false);
            seen(&e, "a").values().filter(|s| s.at_least).count()
        };
        assert_eq!(short(&place), 1);
        assert_eq!(short(&PathBuf::from("/gone")), 0);
    }

    #[test]
    fn folders_that_could_not_be_read_are_known_after_a_restart() {
        let base = testkit::TempDir::new();
        let (root, store) = (base.join("root"), base.join("store"));
        fill(&root, 3, 4, "item");
        let app = Engine::saved(vec![root.clone()], store.clone());
        app.index_now();
        let shut = root.join("d1");
        let failures = app.shared.failures.lock().unwrap().clone();
        failures.record(&shut, ingest::FailureKind::NoPermission, &"denied", false);
        app.shutdown();
        // Opened as it is, without a walk.
        let again = Engine::saved(vec![root.clone()], store.clone());
        again.index_once();
        for (path, s) in seen(&again, "item") {
            assert_eq!(s.at_least, shut.starts_with(&path), "{path:?}");
        }
        // A walk that reads the folder forgets it, on the disk too.
        let app = Engine::saved(vec![root], store.clone());
        app.index_now();
        assert!(seen(&app, "item").values().all(|s| !s.at_least));
        assert!(!store.join("failed").exists());
        app.shutdown();
    }

    #[test]
    fn an_index_kept_in_memory_leaves_the_note_of_the_saved_one() {
        let base = testkit::TempDir::new();
        let (store, note) = (base.join("store"), base.join("store").join("failed"));
        let (mine, theirs) = (base.join("mine"), base.join("theirs"));
        fill(&mine, 1, 1, "mine");
        fill(&theirs, 1, 1, "theirs");
        let owner = Engine::saved(vec![theirs.clone()], store.clone());
        owner.index_now();
        std::fs::write(&note, b"DZF1").unwrap();
        // Of other roots, while the first holds the folder.
        let app = Engine::saved(vec![mine.clone()], store.clone());
        app.index_now();
        let status = app.status();
        assert!(
            matches!(
                &status,
                Status::Ready {
                    unsaved: Some(_),
                    ..
                }
            ),
            "{status:?}"
        );
        assert_eq!(std::fs::read(&note).unwrap(), b"DZF1");
        let failures = app.shared.failures.lock().unwrap().clone();
        let shut = mine.join("d0");
        failures.record(&shut, ingest::FailureKind::NoPermission, &"denied", false);
        app.shutdown();
        assert_eq!(std::fs::read(&note).unwrap(), b"DZF1");
        owner.shutdown();
    }

    #[test]
    fn a_lens_is_of_the_state_its_search_reads() {
        let e = engine_of(&tree(3, 200));
        let watch = QueryWatch::default();
        let h = e.search("a", Sort::default()).unwrap();
        let space = e.space_of(&h, &watch).unwrap();
        let other = engine_of(&tree(4, 200));
        let elsewhere = other.search("a", Sort::default()).unwrap();
        assert!(space.lens(&elsewhere).is_none());
        h.cancel();
        assert!(space.lens(&h).is_none());
        // Nothing indexed yet: nothing to show.
        assert!(Engine::new(vec![]).space(&watch).is_none());
        // Refused for an attribute the index does not keep: nothing matched.
        let refused = e.search("dc:2020", Sort::default()).unwrap();
        assert!(refused.refused().is_some());
        let lens = space.lens(&refused).unwrap();
        assert_eq!(space.matched(&lens, space.root()), 0);
    }

    /// The tiny profile's file, with changes made since it was written, says what the index
    /// held whole says of the same folder.
    #[test]
    fn the_tiny_profile_says_the_same() {
        let base = testkit::TempDir::new();
        let (root, store) = (base.join("root"), base.join("store"));
        fill(&root, 6, 25, "item");
        std::fs::create_dir_all(root.join("d3").join("sub").join("deep")).unwrap();
        std::fs::write(root.join("d3/sub/deep/film.MKV"), vec![0; 9000]).unwrap();
        std::fs::write(root.join("d3/sub/notes.md"), vec![0; 700]).unwrap();
        let app = Engine::saved(vec![root.clone()], store);
        app.set_memory_settings(MemorySettings {
            limit: MemoryLimit::Auto,
            profile: Profile::Tiny,
        })
        .unwrap();
        app.index_now();
        wait_tiny(&app);

        // Changes since: a file in a folder whose subfolder is left alone, and a folder gone.
        std::fs::write(root.join("d3/added.iso"), vec![0; 4321]).unwrap();
        std::fs::remove_dir_all(root.join("d4")).unwrap();
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let count = |q: &str| app.search(q, Sort::default()).unwrap().count();
        let gone = format!("in:{} item", root.join("d4").display());
        while count("added.iso") != 1 || count(&gone) != 0 {
            assert!(std::time::Instant::now() < end, "{:?}", app.status());
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let whole = Engine::new(vec![root.clone()]);
        whole.index_once();
        for text in ["item-1", "sub", "added", "zzz", "ext:md"] {
            let tiny = seen(&app, text);
            assert_eq!(tiny, seen(&whole, text), "{text}");
            assert_eq!(tiny[&crate::path_of(&[])].total.0, {
                let rows = whole.search("", Sort::default()).unwrap().rows(0, 10_000);
                let files = rows.iter().filter(|r| !r.is_dir);
                files.map(|r| r.size).sum::<u64>()
            });
        }
        // The totals are counted once for as long as a `Space` is held.
        let watch = QueryWatch::default();
        let space = app.space(&watch).unwrap();
        let stopped = QueryWatch::default();
        stopped.stop();
        assert!(app.space(&stopped).is_some());
        drop(space);
        assert!(app.space(&stopped).is_none());
        // One caller that waits for another's count can give up.
        let counting = app.shared.tiny_totals.lock().unwrap();
        assert!(app.space(&stopped).is_none());
        drop(counting);
        app.shutdown();
    }

    #[test]
    fn kinds_agree_with_the_type_tabs() {
        for ext in [MEDIA, BUILDS, ARCHIVES, APPS].concat() {
            assert_eq!(ext, ext.to_ascii_lowercase());
            let tab = FileType::of(false, ext.as_bytes());
            assert!(
                tab == FileType::Other || ext == "vhd",
                "{ext} is in two lists"
            );
        }
        let all = [MEDIA, BUILDS, ARCHIVES, APPS].concat();
        assert_eq!(all.iter().collect::<HashSet<_>>().len(), all.len());
        assert_eq!(SpaceKind::of(b"rs"), SpaceKind::Code);
        assert_eq!(SpaceKind::of(b"rlib"), SpaceKind::Code);
        assert_eq!(SpaceKind::of(b"mkv"), SpaceKind::Media);
        assert_eq!(SpaceKind::of(b"vhd"), SpaceKind::Apps);
        assert_eq!(SpaceKind::of(b"pdf"), SpaceKind::Documents);
        assert_eq!(SpaceKind::of(b""), SpaceKind::Other);
    }
}
