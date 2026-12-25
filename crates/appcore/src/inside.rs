//! The folders whose files are kept ready to search inside (`content:`): what the person chose,
//! what is known of each folder, and the section of Settings that shows both. Pure, so that the
//! screen and its tests share it; the window's reader does the reading (`crates/ui/src/inside`).
//!
//! The list is its own, not a mark on the places of the Folders section: those say what is
//! searched by name, and drop a folder that says what the one above it does.

use std::path::{Path, PathBuf};
use std::time::Duration;

use engine::FileType;

use crate::data::shown;
use crate::{counted, group, store};

mod scans;

pub use scans::{Language, Model, Scans, LANGUAGES};

/// Kinds of files to choose by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Documents,
    Code,
    Other,
}

impl Group {
    pub const ALL: [Group; 3] = [Group::Documents, Group::Code, Group::Other];

    pub fn name(self) -> &'static str {
        match self {
            Group::Documents => "Documents",
            Group::Code => "Code",
            Group::Other => "Other text",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Group::Documents => "documents",
            Group::Code => "code",
            Group::Other => "other",
        }
    }

    /// The group of a file of plain text or markup, as the type tabs have it.
    pub fn of_text(ext: &str) -> Group {
        match FileType::of(false, ext.as_bytes()) {
            FileType::Code => Group::Code,
            FileType::Documents => Group::Documents,
            _ => Group::Other,
        }
    }
}

/// A folder chosen, or chosen once and turned off.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub path: PathBuf,
    pub on: bool,
    pub groups: Vec<Group>,
    /// Types beside the groups, by their extensions in lower case, without the dot.
    pub types: Vec<String>,
    /// Folders in it that are left out.
    pub except: Vec<PathBuf>,
}

impl Folder {
    pub fn new(path: PathBuf) -> Folder {
        Folder {
            path,
            on: false,
            groups: vec![Group::Documents],
            types: Vec::new(),
            except: Vec::new(),
        }
    }

    pub fn wants(&self, ext: &str, group: Group) -> bool {
        self.groups.contains(&group) || self.types.iter().any(|t| t == ext)
    }

    /// "Documents, code and .log, except Archive".
    pub fn words(&self) -> String {
        let groups = Group::ALL.iter().filter(|g| self.groups.contains(g));
        let mut kinds: Vec<String> = groups.map(|g| g.name().to_string()).collect();
        kinds.iter_mut().skip(1).for_each(|k| *k = k.to_lowercase());
        kinds.extend(self.types.iter().map(|t| format!(".{t}")));
        let mut words = match kinds.is_empty() {
            true => "No types".into(),
            false => listed(&kinds),
        };
        if !self.except.is_empty() {
            let except: Vec<String> = self.except.iter().map(|p| self.inner_words(p)).collect();
            words.push_str(&format!(", except {}", listed(&except)));
        }
        words
    }

    /// A folder in it, by its path from here.
    pub fn inner_words(&self, inner: &Path) -> String {
        let inner = inner.strip_prefix(&self.path).unwrap_or(inner);
        inner.display().to_string()
    }
}

/// "a, b and c".
fn listed(words: &[String]) -> String {
    match words {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// Every folder chosen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Chosen {
    pub folders: Vec<Folder>,
    /// Whether their scanned pages are read.
    pub scans: Scans,
}

impl Chosen {
    /// The folder whose choice decides for the file at `path`: the innermost one that holds it,
    /// on or off. `None` in a folder left out of that one, and outside them all.
    pub fn decides(&self, path: &Path) -> Option<&Folder> {
        let holds = self.folders.iter().filter(|f| path.starts_with(&f.path));
        let inmost = holds.max_by_key(|f| f.path.as_os_str().len())?;
        let left_out = inmost.except.iter().any(|e| path.starts_with(e));
        (!left_out).then_some(inmost)
    }

    pub fn any_on(&self) -> bool {
        self.folders.iter().any(|f| f.on)
    }

    fn get(&mut self, path: &Path) -> &mut Folder {
        let i = self.folders.iter().position(|f| f.path == path);
        let i = i.unwrap_or_else(|| {
            self.folders.push(Folder::new(path.to_path_buf()));
            self.folders.len() - 1
        });
        &mut self.folders[i]
    }

    /// A folder a line, its fields split by tabs: on or off, the path, the types, and each
    /// folder left out. Then a line for `scans`.
    pub fn to_text(&self) -> String {
        let mut text = String::new();
        for f in self.folders.iter().filter(|f| store::storable(&f.path)) {
            let groups = f.groups.iter().map(|g| g.key().to_string());
            let types: Vec<String> = groups
                .chain(f.types.iter().map(|t| format!(".{t}")))
                .collect();
            let on = if f.on { "on" } else { "off" };
            text.push_str(&format!("{on}\t{}\t{}", f.path.display(), types.join(",")));
            for e in f.except.iter().filter(|e| store::storable(e)) {
                text.push_str(&format!("\t{}", e.display()));
            }
            text.push('\n');
        }
        text.extend(self.scans.to_line());
        text
    }

    pub fn from_text(text: &str) -> Chosen {
        let folder = |line: &str| {
            let mut fields = line.split('\t');
            let (on, path, types) = (fields.next()?, fields.next()?, fields.next()?);
            let types = || types.split(',');
            let is = |g: &Group| types().any(|t| t == g.key());
            Some(Folder {
                path: PathBuf::from(path),
                on: on == "on",
                groups: Group::ALL.into_iter().filter(is).collect(),
                types: types()
                    .filter_map(|t| t.strip_prefix('.'))
                    .map(String::from)
                    .collect(),
                except: fields.map(PathBuf::from).collect(),
            })
        };
        Chosen {
            folders: text.lines().filter_map(folder).collect(),
            scans: text.lines().find_map(Scans::from_line).unwrap_or_default(),
        }
    }
}

/// What is known of one folder's files, of the types chosen for it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub path: PathBuf,
    pub files: u64,
    pub bytes: u64,
    /// Those whose words are kept, or that are known to have none to keep. While others are read
    /// ([`Doing::Reading`]), also those just read, which a search finds only once they are
    /// written, within half a minute.
    pub ready: u64,
    /// Those whose bytes are not on this machine, and are not fetched.
    pub online: u64,
    /// Those of `ready` that cannot be read, and the first of them.
    pub unread: u64,
    pub unread_first: Vec<PathBuf>,
    /// Documents with scanned pages, and those of them whose pages were read too.
    pub scans: u64,
    pub scanned: u64,
    /// Those on a network share in a folder that is not: reading a share is asked about, and
    /// that was not.
    pub on_shares: u64,
    /// The share does not answer.
    pub away: bool,
    /// The folder is not there, as when its drive is unplugged.
    pub gone: bool,
    /// It is not in a folder that is searched by name.
    pub not_searched: bool,
}

/// The most files of a folder that are named as not readable.
pub const UNREAD_NAMED: usize = 100;

/// What the background reading is at.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub folders: Vec<Found>,
    /// What the words take on disk.
    pub bytes: u64,
    pub doing: Doing,
    /// The models of the languages chosen for scanned pages, while those are read.
    pub models: Vec<(&'static Language, Model)>,
    /// Why nothing can be kept.
    pub problem: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Doing {
    /// All that can be read is.
    #[default]
    Nothing,
    /// The index of names is not up to date with the disk yet.
    WaitingForNames,
    Counting,
    /// With this long to go, once that can be told.
    Reading(Option<Duration>),
    /// The same, of scanned pages: all else is read.
    Scanning(Option<Duration>),
    /// Battery saver is on.
    Paused,
}

impl Report {
    pub fn of(&self, path: &Path) -> Option<&Found> {
        self.folders.iter().find(|f| f.path == path)
    }

    /// How many documents with scanned pages the folders of `chosen` that are on have, and how
    /// many of them were read.
    pub fn scans(&self, chosen: &Chosen) -> (u64, u64) {
        let on = chosen.folders.iter().filter(|f| f.on);
        let found = on.filter_map(|f| self.of(&f.path));
        found.fold((0, 0), |(all, read), f| (all + f.scans, read + f.scanned))
    }
}

/// What the switch for scanned pages says beneath it: nothing where there are none to speak of.
pub fn scan_words(chosen: &Chosen, report: &Report) -> (String, Tone) {
    let (all, read) = report.scans(chosen);
    let documents = counted(all, "scanned document");
    let plain = |words: String| (words, Tone::Plain);
    if !chosen.scans.on {
        let there = if all == 1 { "is" } else { "are" };
        return plain(match all {
            0 => String::new(),
            _ => format!("{documents} {there} in the folders above."),
        });
    }
    if chosen.scans.languages.is_empty() {
        return plain("Choose the languages that they are written in.".into());
    }
    let model = |is: fn(&Model) -> bool| report.models.iter().any(|(_, m)| is(m));
    if model(|m| matches!(m, Model::Coming(_))) {
        return ("Downloading what it takes to read them.".into(), Tone::Busy);
    }
    if !model(|m| *m == Model::Here) || all == 0 {
        return plain(String::new());
    }
    let of = format!("{} of {documents} read", group(read));
    match &report.doing {
        _ if read >= all => plain(format!("{documents} read.")),
        Doing::Scanning(left) => {
            let left = left.map_or_else(String::new, |l| format!(", {}", left_words(l)));
            (format!("Reading, {of}{left}."), Tone::Busy)
        }
        Doing::Paused => plain(format!("{of}. Paused while battery saver is on.")),
        Doing::Nothing => plain(format!("{of}. The rest is tried again.")),
        _ => plain(format!("{of}. The rest is read after the other files.")),
    }
}

/// How a folder's state is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Plain,
    Busy,
}

/// What a folder's row says under its path.
pub fn state_words(folder: &Folder, report: &Report) -> (String, Tone) {
    let found = report.of(&folder.path);
    let files = |n: u64| counted(n, "file");
    let kinds = folder.words();
    let Some(found) = found else {
        let words = if folder.on {
            format!("{kinds}.")
        } else {
            "Off.".into()
        };
        return (words, Tone::Plain);
    };
    if !folder.on {
        let size = crate::data::size(found.bytes);
        let words = match found.files {
            0 => "Off.".to_string(),
            n => format!("Off. {} ({size}).", files(n)),
        };
        return (words, Tone::Plain);
    }
    if found.gone {
        let words = format!("{kinds}. Not there now. What was read of it is kept.");
        return (words, Tone::Plain);
    }
    if found.not_searched {
        let words = format!("{kinds}. Not searched by name yet: add it under Folders.");
        return (words, Tone::Plain);
    }
    let left = found.files - found.ready.min(found.files);
    let to_read = left.saturating_sub(found.online);
    let online = match found.online {
        0 => String::new(),
        1 => " 1 is only online, and is read when a search asks for it.".into(),
        n => format!(
            " {} are only online, and are read when a search asks for them.",
            group(n)
        ),
    };
    let shares = match found.on_shares {
        0 => String::new(),
        n => format!(
            " {} on a network share in it: add that folder itself to read them.",
            files(n)
        ),
    };
    let of = format!("{} of {}", group(found.ready), group(found.files));
    let (state, tone) = match &report.doing {
        _ if found.away => (
            format!("{of} ready. The share does not answer now."),
            Tone::Plain,
        ),
        Doing::WaitingForNames if found.files == 0 => (
            "Waits until the file names are there.".to_string(),
            Tone::Busy,
        ),
        _ if to_read == 0 && found.files == 0 => ("No such files.".to_string(), Tone::Plain),
        _ if to_read == 0 => (format!("{}, ready.", files(found.ready)), Tone::Plain),
        Doing::WaitingForNames => (
            format!("{of} ready. The rest waits until the file names are up to date."),
            Tone::Busy,
        ),
        Doing::Paused => (
            format!("{of} ready. Paused while battery saver is on."),
            Tone::Plain,
        ),
        Doing::Counting => (format!("{of} ready."), Tone::Busy),
        Doing::Reading(left) => {
            let left = left.map_or_else(String::new, |l| format!(", {}", left_words(l)));
            (format!("Reading, {of} read{left}."), Tone::Busy)
        }
        Doing::Nothing | Doing::Scanning(_) => (
            format!("{of} ready. The rest just changed or could not be read, and is tried again."),
            Tone::Plain,
        ),
    };
    (format!("{kinds}. {state}{online}{shares}"), tone)
}

fn left_words(left: Duration) -> String {
    match left.as_secs().div_ceil(60) {
        0 | 1 => "about a minute left".into(),
        m if m < 90 => format!("about {m} minutes left"),
        m => format!("about {} hours left", (m + 30) / 60),
    }
}

/// A search inside files that took long, and what would have the next one at once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slow {
    /// How many files it read, and for how long.
    pub files: u64,
    pub took: Duration,
    /// The folder to keep ready; `None` where that is one to choose, as nobody wants all their
    /// files, or a whole drive, read ahead without a thought.
    pub folder: Option<PathBuf>,
}

/// How long a search inside files reads before it is one.
pub const SLOW: Duration = Duration::from_secs(5);

impl Slow {
    /// What to offer after a search that read `files` files beneath `folder`: nothing where
    /// they are being read ahead already.
    pub fn new(
        files: u64,
        took: Duration,
        folder: PathBuf,
        chosen: &Chosen,
        home: &Path,
    ) -> Option<Slow> {
        if chosen.decides(&folder).is_some_and(|f| f.on) {
            return None;
        }
        let folder = (folder.parent().is_some() && !home.starts_with(&folder)).then_some(folder);
        Some(Slow {
            files,
            took,
            folder,
        })
    }

    pub fn words(&self) -> String {
        let read = format!(
            "That read {} in {} s.",
            counted(self.files, "file"),
            self.took.as_secs()
        );
        match &self.folder {
            Some(f) => {
                let name = f.file_name().map_or(f.as_os_str(), |n| n);
                let name = shown(&name.to_string_lossy()).into_owned();
                format!("{read} Keep {name} ready, so that the next search there is instant?")
            }
            None => format!("{read} Folders kept ready are searched in an instant."),
        }
    }
}

/// The section of Settings.
#[derive(Clone, Debug, Default)]
pub struct Page {
    pub chosen: Chosen,
    pub report: Report,
    /// Folders offered though they are not chosen: the person's own, and the shares searched.
    pub offered: Vec<PathBuf>,
    /// Those of the folders shown that are on a network share.
    pub shares: Vec<PathBuf>,
    /// The folder whose types and exceptions are being changed.
    pub changing: Option<PathBuf>,
    /// Folders on shares, waiting for a yes to read them.
    pub asking: Vec<PathBuf>,
    /// The folder whose files that cannot be read are listed.
    pub naming: Option<PathBuf>,
    /// The type being typed.
    pub type_field: String,
    /// Every language is shown, not only those chosen.
    pub languages: bool,
    pub problem: Option<String>,
}

#[derive(Clone, Debug)]
pub enum Edit {
    /// Keep a folder's files ready, or not.
    Turn(PathBuf, bool),
    /// The answer for a folder on a share.
    Answer(PathBuf, bool),
    /// Show or hide what can be changed of a folder.
    Change(PathBuf),
    Group(PathBuf, Group),
    TypeField(String),
    AddTypes(PathBuf),
    RemoveType(PathBuf, String),
    /// Folders picked to leave out of one.
    Except(PathBuf, Vec<PathBuf>),
    RemoveExcept(PathBuf, PathBuf),
    /// Folders picked, and whether each is on a share.
    Add(Vec<(PathBuf, bool)>),
    /// Keep every file of a folder ready, by a yes elsewhere than in Settings; and whether it is
    /// on a share, which asks still.
    Keep(PathBuf, bool),
    /// Take a folder that is off from the list.
    Remove(PathBuf),
    /// List a folder's files that cannot be read, or hide them.
    Name(PathBuf),
    /// Read scanned pages, or not. The first time in these languages, which the window fills in.
    Scans(bool, Vec<&'static Language>),
    Language(&'static Language, bool),
    /// Show every language, or only those chosen.
    Languages(bool),
    /// Fetch the models that could not be fetched.
    Fetch,
    /// Forget every file's words, and turn the folders off.
    Clear,
}

impl Page {
    /// The section shows again. What was offered last time still is until it is looked for anew,
    /// and so still asks first where it is on a share.
    pub fn open(&mut self, chosen: Chosen, on_share: &dyn Fn(&Path) -> bool) {
        let paths = chosen.folders.iter().map(|f| &f.path).chain(&self.offered);
        self.shares = paths.filter(|p| on_share(p)).cloned().collect();
        self.chosen = chosen;
    }

    /// The rows: the folders offered, then the others chosen, as they were added.
    pub fn rows(&self) -> Vec<Folder> {
        let chosen = |p: &PathBuf| self.chosen.folders.iter().find(|f| f.path == *p);
        let offered = self.offered.iter();
        let offered = offered.map(|p| chosen(p).cloned().unwrap_or_else(|| Folder::new(p.clone())));
        let others = self.chosen.folders.iter();
        let others = others.filter(|f| !self.offered.contains(&f.path)).cloned();
        offered.chain(others).collect()
    }

    /// Take a change. True when what is chosen changed. `readable`: whether files with an
    /// extension can be read.
    pub fn update(&mut self, edit: Edit, readable: &dyn Fn(&str) -> bool) -> bool {
        self.problem = None;
        let before = self.chosen.clone();
        match edit {
            Edit::Turn(path, true) if !self.storable(&path) => {}
            Edit::Turn(path, true) if self.is_share(&path) => self.ask(path),
            Edit::Turn(path, on) => {
                self.asking.retain(|p| *p != path);
                self.chosen.get(&path).on = on;
            }
            Edit::Answer(path, yes) => {
                self.asking.retain(|p| *p != path);
                if yes {
                    self.chosen.get(&path).on = true;
                }
            }
            Edit::Change(path) => {
                self.type_field.clear();
                self.changing = (self.changing.as_ref() != Some(&path)).then_some(path);
            }
            Edit::Group(path, group) => {
                let groups = &mut self.chosen.get(&path).groups;
                match groups.iter().position(|g| *g == group) {
                    Some(i) => drop(groups.remove(i)),
                    None => groups.push(group),
                }
            }
            Edit::TypeField(text) => self.type_field = text,
            Edit::AddTypes(path) => self.add_types(&path, readable),
            Edit::RemoveType(path, ext) => self.chosen.get(&path).types.retain(|t| *t != ext),
            Edit::Except(path, picked) => {
                for p in picked {
                    if p == path || !p.starts_with(&path) {
                        let (p, path) = (p.display(), path.display());
                        self.problem = Some(format!("{p} is not a folder in {path}."));
                        continue;
                    }
                    if !self.storable(&p) {
                        continue;
                    }
                    let except = &mut self.chosen.get(&path).except;
                    if !except.contains(&p) {
                        except.push(p);
                    }
                }
            }
            Edit::RemoveExcept(path, inner) => {
                self.chosen.get(&path).except.retain(|e| *e != inner);
            }
            Edit::Add(picked) => {
                for (path, share) in picked {
                    self.add(path, share);
                }
            }
            Edit::Keep(path, share) => {
                let listed = self.chosen.folders.iter().any(|f| f.path == path);
                if self.add(path.clone(), share) && !listed {
                    self.chosen.get(&path).groups = Group::ALL.to_vec();
                }
            }
            Edit::Remove(path) => {
                self.asking.retain(|p| *p != path);
                self.chosen.folders.retain(|f| f.path != path);
            }
            Edit::Name(path) => {
                self.naming = (self.naming.as_ref() != Some(&path)).then_some(path);
            }
            Edit::Scans(on, first) => {
                let scans = &mut self.chosen.scans;
                if on && scans.languages.is_empty() {
                    scans.languages = first;
                }
                scans.on = on;
            }
            Edit::Language(language, on) => self.chosen.scans.turn(language, on),
            Edit::Languages(all) => self.languages = all,
            Edit::Fetch => {}
            Edit::Clear => self.chosen.folders.iter_mut().for_each(|f| f.on = false),
        }
        self.chosen != before
    }

    /// List a folder, and turn it on, or ask first where it is on a share. False where it cannot
    /// be listed.
    fn add(&mut self, path: PathBuf, share: bool) -> bool {
        if !self.storable(&path) {
            return false;
        }
        let on = self.chosen.get(&path).on;
        if share && !self.is_share(&path) {
            self.shares.push(path.clone());
        }
        match share && !on {
            true => self.ask(path),
            false => self.chosen.get(&path).on = true,
        }
        true
    }

    /// Whether a folder can be kept in the list; says so where it cannot.
    fn storable(&mut self, path: &Path) -> bool {
        let can = store::storable(path);
        if !can {
            let path = path.display();
            self.problem = Some(format!("The name of {path} cannot be kept in the list."));
        }
        can
    }

    fn ask(&mut self, path: PathBuf) {
        if !self.asking.contains(&path) {
            self.asking.push(path);
        }
    }

    pub fn is_share(&self, path: &Path) -> bool {
        self.shares.iter().any(|p| p == path)
    }

    fn add_types(&mut self, path: &Path, readable: &dyn Fn(&str) -> bool) {
        let typed = std::mem::take(&mut self.type_field).to_lowercase();
        let split = typed.split([' ', ',', ';']).filter(|t| !t.is_empty());
        for ext in split.map(|t| t.trim_start_matches(['*', '.'])) {
            if !readable(ext) {
                self.problem = Some(format!("Dizzy Spell cannot read .{ext} files."));
                self.type_field = typed.clone();
                continue;
            }
            let types = &mut self.chosen.get(path).types;
            if !types.iter().any(|t| t == ext) {
                types.push(ext.to_string());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(path: &str) -> Folder {
        Folder::new(path.into())
    }

    fn page() -> Page {
        Page {
            offered: vec!["/home/me/Documents".into(), "/nas".into()],
            shares: vec!["/nas".into()],
            report: Report {
                folders: vec![Found {
                    path: "/nas".into(),
                    files: 21_300,
                    bytes: 9 << 30,
                    ..Default::default()
                }],
                ..Default::default()
            },
            ..Default::default()
        }
    }

    #[test]
    fn the_innermost_folder_decides() {
        let mut outer = folder("/p");
        outer.on = true;
        outer.except = vec!["/p/old".into()];
        let chosen = Chosen {
            folders: vec![folder("/p/old/kept"), outer, folder("/p/off")],
            ..Chosen::default()
        };
        let of = |p: &str| {
            chosen
                .decides(Path::new(p))
                .map(|f| f.path.to_str().unwrap())
        };
        assert_eq!(of("/p/a.txt"), Some("/p"));
        assert_eq!(of("/p/old/a.txt"), None);
        assert_eq!(of("/p/older/a.txt"), Some("/p"));
        assert_eq!(of("/p/old/kept/a.txt"), Some("/p/old/kept"));
        assert_eq!(of("/p/off/a.txt"), Some("/p/off"));
        assert_eq!(of("/q/a.txt"), None);
    }

    #[test]
    fn what_is_chosen_is_kept_as_text() {
        let mut one = folder("/a b/c");
        one.on = true;
        one.groups = vec![Group::Documents, Group::Other];
        one.types = vec!["rs".into(), "log".into()];
        one.except = vec!["/a b/c/x".into(), "/a b/c/y z".into()];
        let mut two = folder("/d");
        two.groups.clear();
        let chosen = Chosen {
            folders: vec![one, two],
            scans: Scans {
                on: true,
                languages: Scans::start_with(&[]),
            },
        };
        assert_eq!(Chosen::from_text(&chosen.to_text()), chosen);
        assert_eq!(Chosen::from_text("not\na list\n"), Chosen::default());
        assert_eq!(
            chosen.folders[0].words(),
            "Documents, other text, .rs and .log, except x and y z"
        );
        assert_eq!(chosen.folders[1].words(), "No types");
    }

    #[test]
    fn a_folder_starts_at_once_and_one_on_a_share_asks_first() {
        let mut p = page();
        let any = |_: &str| true;
        assert!(p.update(Edit::Turn("/home/me/Documents".into(), true), &any));
        assert!(p.rows()[0].on);
        assert!(!p.update(Edit::Turn("/nas".into(), true), &any), "it asks");
        assert_eq!((p.asking.len(), p.rows()[1].on), (1, false));
        assert!(!p.update(Edit::Answer("/nas".into(), false), &any));
        assert_eq!((p.asking.len(), p.rows()[1].on), (0, false));
        // Shown again, before the folders to offer are looked for.
        p.open(p.chosen.clone(), &|p| p.starts_with("/nas"));
        p.update(Edit::Turn("/nas".into(), true), &any);
        assert!(p.update(Edit::Answer("/nas".into(), true), &any));
        assert_eq!((p.asking.len(), p.rows()[1].on), (0, true));
        // Picked ones too; one already on stays so.
        let picked = vec![
            ("/x".into(), false),
            ("/nas/y".into(), true),
            ("/nas".into(), true),
        ];
        p.update(Edit::Add(picked), &any);
        let on: Vec<bool> = p.rows().iter().map(|f| f.on).collect();
        assert_eq!((on, p.asking.len()), (vec![true, true, true, false], 1));
        p.update(Edit::Remove("/nas/y".into()), &any);
        assert_eq!(p.rows().len(), 3);
        assert!(p.update(Edit::Clear, &any));
        assert!(!p.chosen.any_on());
    }

    /// Every file there was read, so every type is to be kept; one chosen before keeps its own.
    #[test]
    fn a_folder_kept_by_an_offer_has_every_type() {
        let mut p = page();
        let any = |_: &str| true;
        assert!(p.update(Edit::Keep("/work".into(), false), &any));
        assert!(p.chosen.folders[0].on && p.chosen.folders[0].groups == Group::ALL);
        let docs = PathBuf::from("/home/me/Documents");
        p.update(Edit::Turn(docs.clone(), true), &any);
        p.update(Edit::Turn(docs.clone(), false), &any);
        let own = p.chosen.get(&docs).groups.clone();
        assert!(own != Group::ALL && p.update(Edit::Keep(docs.clone(), false), &any));
        assert!(p.chosen.get(&docs).on && p.chosen.get(&docs).groups == own);
        p.update(Edit::Keep("/nas".into(), true), &any);
        assert_eq!(p.asking, [PathBuf::from("/nas")]);
        assert!(
            !p.chosen.get(Path::new("/nas")).on,
            "listed, and off until a yes"
        );
        assert!(p.update(Edit::Answer("/nas".into(), true), &any));
        assert_eq!(p.chosen.get(Path::new("/nas")).groups, Group::ALL);
    }

    #[test]
    fn after_a_slow_search_its_folder_is_offered() {
        let mut chosen = Chosen {
            folders: vec![folder("/work/kept")],
            ..Chosen::default()
        };
        let slow = |chosen: &Chosen, folder: &str| {
            let took = Duration::from_millis(12_900);
            Slow::new(1200, took, folder.into(), chosen, "/home/me".as_ref())
        };
        chosen.folders[0].on = true;
        assert_eq!(
            slow(&chosen, "/work/kept/in it"),
            None,
            "being read already"
        );
        assert_eq!(
            slow(&chosen, "/work").unwrap().words(),
            "That read 1,200 files in 12 s. Keep work ready, so that the next search there is \
             instant?"
        );
        for all in ["/", "/home", "/home/me"] {
            let offer = slow(&chosen, all).unwrap();
            assert_eq!(offer.folder, None, "{all}");
            assert!(offer.words().ends_with("are searched in an instant."));
        }
        chosen.folders[0].on = false;
        assert!(slow(&chosen, "/work/kept").is_some());
    }

    #[test]
    fn types_and_exceptions_are_added_and_taken_away() {
        let mut p = page();
        let docs = PathBuf::from("/home/me/Documents");
        let readable = |ext: &str| ext != "exe";
        let of = |p: &Page| p.rows()[0].clone();
        assert!(!p.update(Edit::Change(docs.clone()), &readable));
        assert_eq!(p.changing.as_ref(), Some(&docs));
        p.update(Edit::Group(docs.clone(), Group::Documents), &readable);
        p.update(Edit::Group(docs.clone(), Group::Code), &readable);
        assert_eq!(of(&p).groups, [Group::Code]);
        p.update(Edit::TypeField(" *.PDF, .log log".into()), &readable);
        assert!(p.update(Edit::AddTypes(docs.clone()), &readable));
        assert_eq!(
            (of(&p).types, p.type_field.as_str()),
            (vec!["pdf".into(), "log".into()], "")
        );
        assert!(of(&p).wants("pdf", Group::Documents) && !of(&p).wants("docx", Group::Documents));
        p.update(Edit::TypeField("exe".into()), &readable);
        assert!(!p.update(Edit::AddTypes(docs.clone()), &readable));
        assert_eq!(
            p.problem.as_deref(),
            Some("Dizzy Spell cannot read .exe files.")
        );
        assert!(p.update(Edit::RemoveType(docs.clone(), "log".into()), &readable));
        assert_eq!(of(&p).types, ["pdf"]);

        let (inner, outer) = (docs.join("Archive"), PathBuf::from("/home/me"));
        let picked = vec![inner.clone(), outer, docs.clone()];
        assert!(p.update(Edit::Except(docs.clone(), picked), &readable));
        assert_eq!(of(&p).except, std::slice::from_ref(&inner));
        assert!(p
            .problem
            .as_ref()
            .unwrap()
            .ends_with("is not a folder in /home/me/Documents."));
        // One that the file of the list has no way to hold would be read after the next start.
        let odd = Edit::Except(docs.clone(), vec![docs.join("a\tb")]);
        assert!(!p.update(odd, &readable));
        assert!(p.problem.as_ref().unwrap().contains("cannot be kept"));
        assert!(p.update(Edit::RemoveExcept(docs, inner), &readable));
        assert!(of(&p).except.is_empty() && p.problem.is_none());
    }

    #[test]
    fn the_switch_for_scanned_pages_says_what_they_are_at() {
        let mut p = page();
        let nas = PathBuf::from("/nas");
        p.update(Edit::Turn(nas.clone(), true), &|_| true);
        p.update(Edit::Answer(nas, true), &|_| true);
        let say = |p: &Page| scan_words(&p.chosen, &p.report).0;
        assert_eq!(say(&p), "");
        p.report.folders[0].scans = 340;
        assert_eq!(say(&p), "340 scanned documents are in the folders above.");
        let first = Scans::start_with(&[]);
        assert!(p.update(Edit::Scans(true, first.clone()), &|_| true));
        p.report.models = vec![(first[0], Model::Coming(7))];
        assert!(say(&p).starts_with("Downloading"));
        p.report.models[0].1 = Model::Failed("no network".into());
        assert_eq!(say(&p), "", "the language says it");
        p.report.models[0].1 = Model::Here;
        p.report.doing = Doing::Scanning(Some(Duration::from_secs(600)));
        p.report.folders[0].scanned = 12;
        assert_eq!(
            say(&p),
            "Reading, 12 of 340 scanned documents read, about 10 minutes left."
        );
        p.report.folders[0].scanned = 340;
        assert_eq!(say(&p), "340 scanned documents read.");
        // Turned on again, it has the languages it had.
        assert!(p.update(Edit::Language(first[0], false), &|_| true));
        assert!(say(&p).starts_with("Choose the languages"));
        let french = LANGUAGES.iter().find(|l| l.code == "fr").unwrap();
        p.update(Edit::Language(french, true), &|_| true);
        p.update(Edit::Scans(false, Vec::new()), &|_| true);
        p.update(Edit::Scans(true, first), &|_| true);
        assert_eq!(p.chosen.scans.languages, [french]);
    }

    #[test]
    fn a_row_says_what_its_folder_is_at() {
        let mut f = folder("/d");
        let mut r = Report::default();
        let say = |f: &Folder, r: &Report| state_words(f, r).0;
        assert_eq!(say(&f, &r), "Off.");
        r.folders = vec![Found {
            path: "/d".into(),
            files: 8930,
            bytes: 3 << 30,
            ready: 1204,
            ..Default::default()
        }];
        assert!(say(&f, &r).starts_with("Off. 8,930 files ("));
        f.on = true;
        r.doing = Doing::Reading(Some(Duration::from_secs(230)));
        assert_eq!(
            state_words(&f, &r),
            (
                "Documents. Reading, 1,204 of 8,930 read, about 4 minutes left.".into(),
                Tone::Busy
            )
        );
        r.doing = Doing::Paused;
        assert!(say(&f, &r).ends_with("Paused while battery saver is on."));
        r.doing = Doing::Nothing;
        assert!(say(&f, &r).ends_with("is tried again."));
        r.folders[0].away = true;
        assert!(say(&f, &r).ends_with("The share does not answer now."));
        r.folders[0].away = false;
        r.folders[0].ready = 8918;
        r.folders[0].online = 12;
        assert_eq!(
            say(&f, &r),
            "Documents. 8,918 files, ready. 12 are only online, and are read when a search asks for them."
        );
        (r.folders[0].online, r.folders[0].files) = (0, 8918);
        r.folders[0].on_shares = 7;
        assert_eq!(
            say(&f, &r),
            "Documents. 8,918 files, ready. 7 files on a network share in it: add that folder itself to read them."
        );
        r.folders[0].not_searched = true;
        assert!(say(&f, &r).ends_with("add it under Folders."));
        r.folders[0].gone = true;
        assert!(say(&f, &r).ends_with("What was read of it is kept."));
        r.folders[0] = Found {
            path: f.path.clone(),
            ..Found::default()
        };
        assert_eq!(say(&f, &r), "Documents. No such files.");
        r.doing = Doing::WaitingForNames;
        let waits = "Documents. Waits until the file names are there.";
        assert_eq!(state_words(&f, &r), (waits.into(), Tone::Busy));
        assert_eq!(left_words(Duration::from_secs(7000)), "about 2 hours left");
    }
}
