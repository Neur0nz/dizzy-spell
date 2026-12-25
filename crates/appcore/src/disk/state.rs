//! A state of the index with what was measured beside it, and a folder of it as sizes.

use super::*;

/// A state of the index, the search weighed over it, and what was measured beside it. A search
/// is weighed over the index alone.
pub(super) struct State {
    pub(super) space: Arc<Space>,
    pub(super) generation: u64,
    pub(super) lens: Option<(Arc<Handle>, Arc<Lens>)>,
    pub(super) beside: Arc<Beside>,
    /// What of `beside` fits.
    pub(super) rest: Arc<Rest>,
    /// The places to index as they were given, and as the index and the disk have them.
    pub(super) roots: Vec<PathBuf>,
    pub(super) indexed: Indexed,
    /// When `indexed.places` was asked of the disk.
    pub(super) resolved: Instant,
    /// As in `beside`.
    pub(super) drives: Vec<OnDrive>,
}

/// How long the real paths of the places are good for.
pub(super) const RESOLVED_FOR: Duration = match cfg!(test) {
    true => Duration::ZERO,
    false => Duration::from_secs(10),
};

/// The index as it was looked at, its generation, and the search weighed over it.
pub(super) type Seen = (Arc<Space>, u64, Option<(Arc<Handle>, Arc<Lens>)>);

/// What is known of a drive.
#[derive(Debug, Clone)]
pub struct OnDrive {
    /// Its top folder.
    pub path: PathBuf,
    /// The bytes of the files on it that the index has.
    pub indexed: u64,
    /// Whether it lies in an indexed place, so that nothing of it is outside.
    pub whole: bool,
    pub measured: Option<Arc<Measured>>,
}

/// A folder as the index has it, as it was measured (`Rest::node_at`), or both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FolderAt {
    pub(super) index: Option<SpaceFolder>,
    pub(super) rest: Option<u32>,
}

impl State {
    /// `seen` with what of `beside` fits the places indexed now. Asks the disk where they are.
    pub(super) fn new(
        engine: &Engine,
        beside: &Arc<Beside>,
        old: Option<&State>,
        seen: Seen,
    ) -> State {
        let roots = engine.roots();
        // Not at every change: a share among them that is out of reach takes its time to say
        // so. But again: a link among them may lead somewhere by now.
        let good = |s: &&State| s.roots == roots && s.resolved.elapsed() < RESOLVED_FOR;
        let (places, resolved) = match old.filter(good) {
            Some(s) => (s.indexed.places.clone(), s.resolved),
            None => (engine::real_roots(&roots), Instant::now()),
        };
        let remote = engine::remote(&places);
        let indexed = engine.indexed(places);
        let fit = beside.fitting(&indexed);
        // A tree of whole drives takes a while to make.
        let same = |r: &&Arc<Rest>| {
            let had = r.measured().iter().map(Arc::as_ptr);
            had.eq(fit.iter().map(Arc::as_ptr))
        };
        let rest = match old.map(|s| &s.rest).filter(same) {
            Some(r) => r.clone(),
            None => Arc::new(Rest::new(fit)),
        };
        let (space, generation, lens) = seen;
        State {
            drives: on_drives(&space, &indexed.places, &remote, beside, &rest),
            space,
            generation,
            lens,
            beside: beside.clone(),
            rest,
            roots,
            indexed,
            resolved,
        }
    }

    /// Which drive the folder `f` is on.
    pub(super) fn drive_of(&self, f: FolderAt) -> Option<usize> {
        let path = match (f.index, f.rest) {
            (Some(i), _) => self.space.path(i),
            (None, Some(n)) => self.rest.node_at(n).path.clone(),
            (None, None) => PathBuf::new(),
        };
        let path = match path.as_os_str().is_empty() && cfg!(unix) {
            true => PathBuf::from("/"),
            false => path,
        };
        let on = |p: &Path| self.beside.holding(p, None);
        on(&path).or_else(|| on(self.indexed.places.first()?))
    }

    /// What was measured of the folder `n`; nothing with a search weighed.
    pub(super) fn beside(&self, n: Option<u32>) -> Sums {
        match n.filter(|_| self.lens.is_none()) {
            Some(n) => self.rest.node_at(n).sums,
            None => Sums::default(),
        }
    }

    pub(super) fn folder(&self, path: &Path) -> Option<FolderAt> {
        let rest = self.rest.folder(path).filter(|_| self.lens.is_none());
        // What is not in the index is not asked of the disk either (`Space::folder` resolves).
        let index = match path.as_os_str().is_empty() {
            true => Some(self.space.root()),
            false => self.space.folder(path),
        };
        (index.is_some() || rest.is_some()).then_some(FolderAt { index, rest })
    }

    /// What is at `path`, written as the index has it, in the index or measured.
    pub(super) fn lookup(&self, path: &Path) -> Option<Child> {
        let index = self.space.folder_named(path);
        let folder = (index, self.rest.folder(path));
        if let (Some(_), _) | (_, Some(_)) = folder {
            let (index, rest) = folder;
            let f = FolderAt { index, rest };
            let of_index = index.and_then(|_| self.space.item_named(path));
            return Some(Child {
                item: match (of_index, rest) {
                    (Some(i), _) => Entry::Index(i),
                    (None, n) => Entry::Folder(n?),
                },
                size: self.total(f).0,
                online: self.online(f),
                folder: Some(f),
                at_least: self.at_least(f),
                kind: SpaceKind::Other,
            });
        }
        let ext = path.extension().unwrap_or_default().to_ascii_lowercase();
        let (item, (size, online)) = match self.space.item_named(path) {
            Some(i) => {
                let size = self.space.row(i)?.size;
                let online = self.space.is_online(i);
                let parts = if online { (0, size) } else { (size, 0) };
                (Entry::Index(i), parts)
            }
            None => {
                let f = self.rest.file_at(path)?;
                (Entry::File(f), (self.rest.file(f).bytes, 0))
            }
        };
        Some(Child {
            item,
            size,
            online,
            folder: None,
            at_least: false,
            kind: SpaceKind::of(ext.as_encoded_bytes()),
        })
    }

    /// The bytes and files of `f`, whatever the search.
    pub(super) fn total(&self, f: FolderAt) -> (u64, u64) {
        let (bytes, files) = f.index.map_or((0, 0), |i| self.space.total(i));
        let more = self.beside(f.rest);
        (bytes + more.bytes, files + more.files)
    }

    /// The bytes of `f` that are online only, as far as it is in the index: a measure goes by
    /// the space that files take.
    pub(super) fn online(&self, f: FolderAt) -> u64 {
        f.index.map_or(0, |i| self.space.online(i))
    }

    /// What stands for the small files and folders of a measured folder.
    pub(super) fn small_name(&self, n: &Node) -> String {
        let mut places = self.indexed.places.iter();
        if n.closed {
            return match n.small.files {
                1 => "1 file only an administrator can see".into(),
                n => format!("{} files only an administrator can see", crate::group(n)),
            };
        }
        // What it is among is in the index, and told apart by not being there.
        let skipped =
            places.any(|p| below(&n.path, p)) && self.space.folder_named(&n.path).is_some();
        match (n.small.files, skipped) {
            (1, true) => "1 file the index skips".into(),
            (n, true) => format!("{} files the index skips", crate::group(n)),
            (1, false) => "1 smaller file".into(),
            (n, false) => format!("{} smaller files", crate::group(n)),
        }
    }

    /// Whether something in `f` could not be read.
    pub(super) fn at_least(&self, f: FolderAt) -> bool {
        f.index.is_some_and(|i| self.unread(i))
            || f.rest.is_some_and(|n| self.rest.node_at(n).at_least)
    }

    /// Whether the index could not read something in `folder` that no measure from a drive's own
    /// table has either. A search is not weighed over a measure: what the index lacks, it lacks.
    fn unread(&self, folder: SpaceFolder) -> bool {
        if !self.space.at_least(folder) || self.lens.is_some() {
            return self.space.at_least(folder);
        }
        match self.rest.from_table(&self.space.path(folder)) {
            FromTable::All => false,
            FromTable::Not => true,
            // One above a drive's top.
            FromTable::Some => {
                let kids = self.space.children(folder);
                kids.iter().any(|k| match k.what {
                    SpaceWhat::Folder { folder, .. } => self.unread(folder),
                    SpaceWhat::File(_) => false,
                })
            }
        }
    }

    /// Whether only an administrator may look into `f`.
    pub(super) fn closed(&self, f: FolderAt) -> bool {
        f.rest.is_some_and(|n| self.rest.node_at(n).closed)
    }
}

/// The folder and what the search matched in it, as sizes.
pub(super) struct Weighed<'a>(pub(super) &'a State);

/// An entry of a folder.
#[derive(Clone, Copy)]
pub(super) struct Child {
    pub(super) item: Entry,
    pub(super) size: u64,
    /// As `Line::online`.
    pub(super) online: u64,
    pub(super) folder: Option<FolderAt>,
    pub(super) at_least: bool,
    /// A file's.
    pub(super) kind: SpaceKind,
}

impl Weighed<'_> {
    pub(super) fn of(&self, folder: FolderAt) -> u64 {
        match (&self.0.lens, folder.index) {
            (Some((_, lens)), Some(i)) => self.0.space.matched(lens, i),
            _ => self.0.total(folder).0,
        }
    }

    /// The children of `folder` with anything to show, the largest first.
    pub(super) fn children(&self, folder: FolderAt) -> Vec<Child> {
        let mut kids: Vec<Child> = folder
            .index
            .map_or_else(Vec::new, |i| self.indexed(i))
            .into_iter()
            .map(|k| {
                let (folder, at_least, kind) = match k.what {
                    SpaceWhat::File(kind) => (None, false, kind),
                    SpaceWhat::Folder { folder, at_least } => {
                        let unread = at_least && self.0.unread(folder);
                        (Some(folder), unread, SpaceKind::Other)
                    }
                };
                Child {
                    item: Entry::Index(k.item),
                    size: k.size,
                    online: k.online,
                    folder: folder.map(|i| FolderAt {
                        index: Some(i),
                        rest: None,
                    }),
                    at_least,
                    kind,
                }
            })
            .collect();
        if let Some(n) = folder.rest {
            self.add_measured(n, &mut kids);
            // Only there is the order the index gave broken.
            kids.sort_by_key(|k| std::cmp::Reverse(k.size));
        }
        // Those that take up nothing are at the end: there by what is online.
        let end = kids.partition_point(|k| k.size > 0);
        kids[end..].sort_by_key(|k| std::cmp::Reverse(k.online));
        kids
    }

    /// What was measured of the folder `n`, put with what the index has of it, `kids`.
    pub(super) fn add_measured(&self, n: u32, kids: &mut Vec<Child>) {
        let (space, rest) = (&self.0.space, &self.0.rest);
        let node = rest.node_at(n);
        // Few folders are in both: those on the way to an indexed place, or to a folder that
        // was left out of one.
        let mut both: HashMap<PathBuf, usize> = HashMap::new();
        if !node.folders.is_empty() {
            for (i, k) in kids.iter().enumerate() {
                if let Some(f) = k.folder.and_then(|f| f.index) {
                    both.insert(key(&space.path(f)).into_owned(), i);
                }
            }
        }
        for &f in &node.folders {
            let m = rest.node_at(f);
            if let Some(&i) = both.get(&*key(&m.path)) {
                let k = &mut kids[i];
                k.size += m.sums.bytes;
                k.at_least |= m.at_least;
                k.folder = k.folder.map(|k| FolderAt { rest: Some(f), ..k });
                continue;
            }
            kids.push(Child {
                item: Entry::Folder(f),
                size: m.sums.bytes,
                online: 0,
                folder: Some(FolderAt {
                    index: None,
                    rest: Some(f),
                }),
                at_least: m.at_least,
                kind: SpaceKind::Other,
            });
        }
        let file = |item, size, kind| Child {
            item,
            size,
            online: 0,
            folder: None,
            at_least: false,
            kind,
        };
        for &f in &node.files {
            let m = rest.file(f);
            let ext = m.path.extension().unwrap_or_default().to_ascii_lowercase();
            let kind = SpaceKind::of(ext.as_encoded_bytes());
            kids.push(file(Entry::File(f), m.bytes, kind));
        }
        if node.small.files > 0 {
            let kind = Rest::main_kind(&node.small);
            kids.push(file(Entry::Small(n), node.small.bytes, kind));
        }
    }

    /// The indexed children of `folder`.
    pub(super) fn indexed(&self, folder: SpaceFolder) -> Vec<engine::SpaceChild> {
        let (space, lens) = (&self.0.space, &self.0.lens);
        let mut kids = space.children(folder);
        if let Some((h, lens)) = lens {
            let items: Vec<SpaceItem> = kids.iter().map(|k| k.item).collect();
            let hits = space.matches(h, lens, folder, &items);
            let mut hits = hits.into_iter();
            kids.retain_mut(|k| {
                let hit = hits.next().unwrap_or(false);
                k.size = match k.what {
                    SpaceWhat::File(_) if hit => k.size,
                    SpaceWhat::File(_) => 0,
                    SpaceWhat::Folder { folder, .. } => space.matched(lens, folder),
                };
                // Of a folder that holds matches, how much of them is online is not known.
                k.online *= u64::from(hit);
                hit || k.size > 0
            });
            kids.sort_by_key(|k| std::cmp::Reverse(k.size));
        }
        kids
    }
}

impl Tree for Weighed<'_> {
    type Folder = FolderAt;
    type Item = Entry;

    fn kids(&self, folder: FolderAt) -> Vec<Kid<FolderAt, Entry>> {
        let kid = |k: Child| Kid {
            item: k.item,
            size: k.size,
            what: match k.folder {
                None => What::File(kind_index(k.kind) as u8),
                Some(folder) => What::Folder(folder),
            },
        };
        self.children(folder).into_iter().map(kid).collect()
    }

    fn name(&self, item: Entry) -> Option<String> {
        let rest = &self.0.rest;
        let name = |p: &Path| {
            let name = p.file_name().unwrap_or(p.as_os_str());
            data::shown(&name.to_string_lossy()).into_owned()
        };
        Some(match item {
            Entry::Index(i) => data::shown(&self.0.space.row(i)?.name).into_owned(),
            Entry::Folder(n) => name(&rest.node_at(n).path),
            Entry::File(f) => name(&rest.file(f).path),
            Entry::Rule(r) => r.name().into(),
            Entry::Small(n) => self.0.small_name(rest.node_at(n)),
        })
    }
}

/// The drives of `beside` with what `space`, an index of `places`, has on each. What it has in
/// the top folder of a drive is all it has there, also of the drives and the `remote` places
/// mounted in it: those less.
pub(super) fn on_drives(
    space: &Space,
    places: &[PathBuf],
    remote: &[PathBuf],
    beside: &Beside,
    rest: &Rest,
) -> Vec<OnDrive> {
    let total = |path: &Path| space.folder_named(path).map_or(0, |f| space.total(f).0);
    let one = |path: &PathBuf| {
        let whole = places.iter().any(|p| below(path, p));
        OnDrive {
            indexed: total(path),
            whole,
            measured: rest.measured().iter().find(|m| m.top() == path).cloned(),
            path: path.clone(),
        }
    };
    let mut v: Vec<OnDrive> = beside.drives.iter().map(|d| one(&d.0)).collect();
    let all: Vec<u64> = v.iter().map(|d| d.indexed).collect();
    for (i, bytes) in all.into_iter().enumerate() {
        if let Some(around) = beside.holding(&v[i].path, Some(i)) {
            v[around].indexed = v[around].indexed.saturating_sub(bytes);
        }
    }
    for p in remote {
        if let Some(on) = beside.holding(p, None) {
            v[on].indexed = v[on].indexed.saturating_sub(total(p));
        }
    }
    v
}
