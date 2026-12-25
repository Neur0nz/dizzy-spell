//! What the window shows: a page and its parts.

use super::*;

/// An entry of the window's lists and map, good for one state of the index.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Entry {
    Index(SpaceItem),
    /// A folder that was measured.
    Folder(u32),
    /// One of the largest files that were measured.
    File(u32),
    /// What a measured folder holds that is too small to list. Nothing can be done to it.
    Small(u32),
    /// All that a rule found.
    Rule(Rule),
}

impl Entry {
    /// Whether it stands for many files, so that it cannot be selected.
    pub fn is_many(self) -> bool {
        matches!(self, Entry::Small(_) | Entry::Rule(_))
    }
}

/// One line of the contents or of the largest files.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Line {
    pub item: Entry,
    pub folder: Option<FolderAt>,
    pub size: u64,
    /// The size of what only its cloud service has, which takes up nothing: not in `size`.
    pub online: u64,
    /// The size of what it is listed in, for its share.
    pub of: u64,
    /// Something in it could not be read.
    pub at_least: bool,
    /// The files in it, for a folder with everything weighed.
    pub files: Option<u64>,
    pub kind: SpaceKind,
    /// How many opened folders it lies in.
    pub depth: u16,
    pub open: bool,
}

/// A folder of the index as boxes.
pub type Boxes = Map<FolderAt, Entry>;

/// A treemap and its picture.
pub struct Picture {
    pub map: Boxes,
    pub pixels: Pixels,
    pub(super) colours: Look,
}

/// The picture of a treemap, four bytes a pixel. A later map that looks the same shares it.
#[derive(Clone)]
pub struct Pixels(Arc<Mutex<Vec<u8>>>);

impl Pixels {
    pub(super) fn new(pixels: Vec<u8>) -> Pixels {
        Pixels(Arc::new(Mutex::new(pixels)))
    }

    /// The pixels, for the toolkit to keep. Empty from then on.
    pub fn take(&self) -> Vec<u8> {
        std::mem::take(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn same(&self, other: &Pixels) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// The files of one kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KindTotal {
    pub kind: SpaceKind,
    pub files: u64,
    pub bytes: u64,
}

/// What a rule found in the folder shown.
#[derive(Debug, Clone)]
pub struct Suggestion {
    pub rule: Rule,
    pub bytes: u64,
    /// The largest first.
    pub items: Vec<Line>,
}

/// An entry as the window shows it.
#[derive(Debug, Clone)]
pub struct Selected {
    pub item: Item,
    /// Its line in the list shown, if it is there.
    pub line: Option<usize>,
    /// Its box in the treemap, if it has one.
    pub tile: Option<u32>,
}

/// What the window shows. Cheap to clone.
#[derive(Clone)]
pub struct Page {
    pub ask: Ask,
    pub(super) state: Arc<State>,
    /// The bytes and files shown: those of the folder, or what the search matched in it.
    pub bytes: u64,
    pub files: u64,
    /// The folder's bytes whatever the search.
    pub whole: u64,
    /// The bytes of its files that are online only, which are in no other size; not with a
    /// search weighed.
    pub online: u64,
    pub at_least: bool,
    /// Only an administrator may look into it: nothing more than its size is known.
    pub closed: bool,
    pub picture: Option<Arc<Picture>>,
    pub types: Arc<Vec<ExtTotal>>,
    /// Those of the kinds there are, the largest first.
    pub kinds: Arc<Vec<KindTotal>>,
    pub(super) lines: Arc<Vec<Line>>,
    /// Made once the tab was shown.
    pub(super) largest: Option<Arc<Vec<Line>>>,
    /// What is not missed first, then the largest, and the lines of its list.
    pub(super) tidy: Arc<Vec<Suggestion>>,
    pub(super) tidy_lines: Arc<Vec<Line>>,
    /// The entries of lines `entries.0..`, those in view and around them.
    pub(super) entries: (usize, Arc<Vec<Option<Item>>>),
    pub selected: Option<Selected>,
    /// Which of the state's drives its folder is on.
    pub(super) drive: Option<usize>,
}

impl std::fmt::Debug for Page {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Page").field("ask", &self.ask).finish()
    }
}

impl Page {
    /// Whether it is made with `beside`.
    pub fn is_with(&self, beside: &Arc<Beside>) -> bool {
        Arc::ptr_eq(&self.state.beside, beside)
    }

    /// The indexed places, with their real paths.
    pub fn places(&self) -> &[PathBuf] {
        &self.state.indexed.places
    }

    /// What the index had for this page.
    pub fn index(&self) -> &Indexed {
        &self.state.indexed
    }

    /// The bytes and files that were measured of the folder `path`, whatever the search.
    pub fn measured_of(&self, path: &Path) -> (u64, u64) {
        let rest = &self.state.rest;
        let sums = rest.folder(path).map(|n| rest.node_at(n).sums);
        sums.map_or((0, 0), |s| (s.bytes, s.files))
    }

    /// Whether `path`, an entry's, is in one of them: not one that was only measured, nor a
    /// folder on the way to a place.
    pub fn indexed(&self, path: &Path) -> bool {
        self.places().iter().any(|p| below(path, p))
    }

    pub fn drives(&self) -> &[OnDrive] {
        &self.state.drives
    }

    /// The drive its folder is on; at the top of everything on Windows, the one of the first
    /// place.
    pub fn drive(&self) -> Option<&OnDrive> {
        self.state.drives.get(self.drive?)
    }

    /// The lines of the list shown; none for the types.
    pub fn lines(&self) -> &[Line] {
        match self.ask.tab {
            Tab::Contents => &self.lines,
            Tab::Largest => self.largest.as_deref().map_or(&[], Vec::as_slice),
            Tab::Types => &[],
            Tab::Tidy => &self.tidy_lines,
        }
    }

    /// What can likely go of the folder shown; nothing with a search weighed.
    pub fn tidy(&self) -> &[Suggestion] {
        &self.tidy
    }

    /// The path and the bytes of each thing `rule` found in the folder shown, with those that are
    /// online only, as it goes with all it holds.
    pub fn suggested(&self, rule: Rule) -> Vec<(PathBuf, u64)> {
        let s = self.tidy.iter().find(|s| s.rule == rule);
        let items = s.into_iter().flat_map(|s| &s.items);
        let one = |l: &Line| Some((entry(&self.state, l.item)?.row.path, l.size + l.online));
        items.filter_map(one).collect()
    }

    /// What is known of `path` as a copy of another file.
    pub fn copy_of(&self, path: &Path) -> Option<&Extra> {
        let mut copies = self.ask.found.copies.iter();
        copies.find(|c| c.path == path)
    }

    /// The bytes of what is at `path`, if it is known.
    pub(crate) fn size_of(&self, path: &Path) -> Option<u64> {
        Some(self.state.lookup(path)?.size)
    }

    /// The paths of what lies right in the folder at `path`, as far as the index has it.
    pub(crate) fn paths_in(&self, path: &Path) -> Vec<PathBuf> {
        let space = &self.state.space;
        let kids = space.folder_named(path).map(|f| space.children(f));
        let row = |k: engine::SpaceChild| Some(space.row(k.item)?.path);
        kids.into_iter().flatten().filter_map(row).collect()
    }

    pub fn rows(&self) -> usize {
        match self.ask.tab {
            Tab::Types => self.types.len(),
            _ => self.lines().len(),
        }
    }

    /// The entry of line `i`, once it is read.
    pub fn entry(&self, i: usize) -> Option<&Item> {
        let (from, entries) = &self.entries;
        entries.get(i.checked_sub(*from)?)?.as_ref()
    }

    /// Whether the entries of all of `rows` are read.
    pub fn covers(&self, rows: &Range<usize>) -> bool {
        let (from, entries) = &self.entries;
        let end = rows.end.min(self.lines().len());
        rows.start >= end || (*from <= rows.start && end <= from + entries.len())
    }

    /// Select line `i` of the list shown; `false` while its entry is not read yet, and for one
    /// that stands for many.
    pub fn select_line(&mut self, i: usize) -> bool {
        let (Some(l), Some(entry)) = (self.lines().get(i).copied(), self.entry(i).cloned()) else {
            return false;
        };
        if l.item.is_many() {
            return false;
        }
        self.select(l.item, entry);
        true
    }

    /// Select an item of this page, whose entry `read` gave.
    pub fn select(&mut self, item: Entry, entry: Item) {
        self.ask.selected = Some(entry.row.path.clone());
        self.selected = Some(self.placed(item, entry));
    }

    pub fn select_none(&mut self) {
        self.ask.selected = None;
        self.selected = None;
    }

    /// `item`, with its line and its box.
    pub(super) fn placed(&self, item: Entry, entry: Item) -> Selected {
        Selected {
            item: entry,
            line: self.lines().iter().position(|l| l.item == item),
            tile: self.picture.as_ref().and_then(|p| p.map.of_item(item)),
        }
    }

    /// Whether this page shows what `ask` wants, but for a change on the disk.
    pub fn answers(&self, ask: &Ask) -> bool {
        let a = &self.ask;
        a.folder == ask.folder
            && a.lens == ask.lens.trim()
            && a.tab == ask.tab
            && a.open == ask.open
            && self.has_found(ask)
            && a.selected == ask.selected
            && a.area == ask.area
            && a.colours == ask.colours
            && self.covers(&ask.rows)
    }

    /// Whether it shows what `ask` has of what can go.
    pub(super) fn has_found(&self, ask: &Ask) -> bool {
        self.ask.rules == ask.rules && Arc::ptr_eq(&self.ask.found, &ask.found)
    }

    /// The entry of an item of this page, read from the index: off the interface thread.
    pub fn read(&self, item: Entry) -> Option<Item> {
        entry(&self.state, item)
    }

    pub fn generation(&self) -> u64 {
        self.state.generation
    }

    /// Whether an item of `other` is one of this page's too: both are of one state of the
    /// index.
    pub fn same_state(&self, other: &Page) -> bool {
        Arc::ptr_eq(&self.state, &other.state)
    }
}

pub(super) fn entry(state: &State, item: Entry) -> Option<Item> {
    let rest = &state.rest;
    let row = match item {
        Entry::Index(i) => {
            let mut row = state.space.row(i)?;
            if let Some(n) = rest.folder(&row.path).filter(|_| row.is_dir) {
                row.size += state.beside(Some(n)).bytes;
            }
            row
        }
        Entry::Folder(n) => {
            let n = rest.node_at(n);
            measured_row(&n.path, true, n.sums.bytes)
        }
        Entry::File(f) => {
            let f = rest.file(f);
            measured_row(&f.path, false, f.bytes)
        }
        Entry::Rule(r) => {
            // As below.
            measured_row(Path::new(r.name()), false, 0)
        }
        Entry::Small(n) => {
            let n = rest.node_at(n);
            // At a path that is not there: nothing done to it can reach the folder.
            let path = n.path.join(state.small_name(n));
            let mut row = measured_row(&path, false, n.small.bytes);
            row.ext.clear();
            row
        }
    };
    Some(Item::new(row, &[]))
}

/// An entry that was measured. When it was changed is not known.
fn measured_row(path: &Path, is_dir: bool, size: u64) -> engine::Row {
    let name = path.file_name().unwrap_or(path.as_os_str());
    let ext = path.extension().filter(|_| !is_dir).unwrap_or_default();
    engine::Row {
        name: name.to_string_lossy().into_owned(),
        folder: path.parent().unwrap_or(path).to_path_buf(),
        path: path.to_path_buf(),
        is_dir,
        size,
        folder_total: is_dir,
        modified: 0,
        ext: ext.to_string_lossy().to_ascii_lowercase(),
        created: None,
        accessed: None,
        owner: None,
        flags: None,
    }
}

impl Page {
    /// The entry at `path`, its line and its box.
    pub(super) fn find(&self, path: &Path) -> Option<Selected> {
        let rest = &self.state.rest;
        let measured = || {
            let lens = &self.state.lens;
            let folder = rest.folder(path).map(Entry::Folder);
            folder
                .or_else(|| rest.file_at(path).map(Entry::File))
                .filter(|_| lens.is_none())
        };
        let item = self.state.space.item(path).map(Entry::Index);
        let item = item.or_else(measured)?;
        Some(self.placed(item, self.read(item)?))
    }
}
