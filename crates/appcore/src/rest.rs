//! What lies beside the index on the disks: folders measured for their sizes only
//! (`engine::measure`), kept as one tree that the disk space window adds to the index's own.
//!
//! A measure counts only what the index does not have, which in an indexed place is what the
//! index's rules skip there. So what a folder holds is what the index says of it and what this
//! says, added up.

use crate::disk::{kind_index, kind_name};
use crate::treemap::KINDS;
use engine::{Indexed, Measure, MeasureOptions, MeasuredFile, MeasuredFolder, SpaceKind, Sums};
use oskit::path::{below, key};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A measure and when it was made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Measured {
    /// Unix seconds.
    pub at: i64,
    /// The drive it is of (`engine::Drive::id`): another one can have the same path by now.
    pub drive: u64,
    /// What the index had of it then (`engine::Indexed::print`).
    pub print: u64,
    /// Whether what lies outside the indexed places is in it, or only what is skipped in them.
    pub outside: bool,
    pub measure: Measure,
}

impl Measured {
    /// The folder measured.
    pub fn top(&self) -> &Path {
        &self.measure.folders[0].name
    }

    /// Whether it still fits what is `indexed`: otherwise something would count twice, or be
    /// missing.
    pub fn fits(&self, indexed: &Indexed) -> bool {
        self.print == indexed.print(self.top())
    }

    pub fn sums(&self) -> &Sums {
        &self.measure.folders[0].sums
    }

    /// This without what was at the paths `gone`, which is not there any more. `None` when it
    /// had none of that, as far as it can tell: small folders are not told apart. Goes through
    /// all that was measured: call it off the interface thread.
    pub fn without(&self, gone: &[PathBuf]) -> Option<Measured> {
        if gone.is_empty() {
            return None;
        }
        let gone: HashSet<Cow<'_, Path>> = gone.iter().map(|p| key(p)).collect();
        // Whether it, or a folder it lies in, went.
        let is_gone = |p: &Path| key(p).ancestors().any(|a| gone.contains(a));
        let all = is_gone(self.top());
        let was = &self.measure.folders;
        let mut at: HashMap<PathBuf, usize> = HashMap::new();
        let mut paths: Vec<PathBuf> = Vec::with_capacity(was.len());
        // What each folder loses, and the place of those that stay.
        let mut less = vec![Sums::default(); was.len()];
        let mut stays: Vec<Option<u32>> = Vec::with_capacity(was.len());
        let mut n = 0;
        for (i, f) in was.iter().enumerate() {
            let up = f.parent as usize;
            let path = match i {
                0 => f.name.clone(),
                _ => paths[up].join(&f.name),
            };
            let known = key(&path).into_owned();
            // One in a folder that went is told by that one.
            let stay = i == 0 || stays[up].is_some() && !all && !gone.contains(&*known);
            if !stay && stays[up].is_some() {
                put(&mut less[up], &f.sums);
            }
            stays.push(stay.then_some(n));
            n += u32::from(stay);
            at.insert(known, i);
            paths.push(path);
        }
        let mut largest = self.measure.largest.clone();
        largest.retain(|f| {
            if !is_gone(&f.path) {
                return true;
            }
            let path = key(&f.path);
            let up = path.ancestors().skip(1).find_map(|p| at.get(p));
            // In a folder that goes it is counted there.
            if let Some(&up) = up.filter(|&&up| stays[up].is_some()) {
                put(&mut less[up], &one(f));
            }
            false
        });
        for i in (1..was.len()).rev() {
            let l = less[i];
            put(&mut less[was[i].parent as usize], &l);
        }
        if less[0] == Sums::default() {
            return None;
        }
        let mut folders = Vec::with_capacity(n as usize);
        for (i, f) in was.iter().enumerate().filter(|(i, _)| stays[*i].is_some()) {
            let mut f = f.clone();
            take(&mut f.sums, &less[i]);
            f.parent = stays[f.parent as usize].expect("a folder stays with those above it");
            folders.push(f);
        }
        Some(Measured {
            measure: Measure {
                folders,
                largest,
                from_table: self.measure.from_table,
            },
            ..self.clone()
        })
    }
}

/// What there is beside the index. It is not changed once it is made: a page is made for one of
/// them (`disk::Page::is_with`).
#[derive(Debug, Default)]
pub struct Beside {
    /// All that was measured, also what does not fit now, by the folder measured.
    pub measured: Vec<Arc<Measured>>,
    /// The drives that are there: their top folders and which ones they are (`engine::Drive::id`).
    pub drives: Vec<(PathBuf, u64)>,
}

impl Beside {
    /// The measures to show beside what is `indexed`: those that fit it, of a drive that is
    /// there.
    pub fn fitting(&self, indexed: &Indexed) -> Vec<Arc<Measured>> {
        let there = |m: &Measured| {
            let mut drives = self.drives.iter();
            drives.any(|(top, id)| key(top) == key(m.top()) && m.drive == *id)
        };
        let all = self.measured.iter();
        all.filter(|m| there(m) && m.fits(indexed))
            .cloned()
            .collect()
    }

    /// Which of `drives` holds `path`, the innermost, `but` one of them.
    pub fn holding(&self, path: &Path, but: Option<usize>) -> Option<usize> {
        let holds = |&i: &usize| Some(i) != but && below(path, &self.drives[i].0);
        let all = (0..self.drives.len()).filter(holds);
        all.max_by_key(|&i| self.drives[i].0.components().count())
    }
}

/// Put `new` among `all`, in place of an older one of the same folder.
pub fn put_in(all: &mut Vec<Arc<Measured>>, new: Arc<Measured>) {
    all.retain(|m| key(m.top()) != key(new.top()));
    all.push(new);
}

fn kind_of(name: &OsStr) -> usize {
    let ext = Path::new(name).extension().unwrap_or_default();
    kind_index(SpaceKind::of(ext.to_ascii_lowercase().as_encoded_bytes()))
}

/// How the window measures beside what is `indexed`: all of a folder, or without `outside`
/// only what is skipped in the indexed places.
pub fn options(indexed: Indexed, outside: bool) -> MeasureOptions {
    MeasureOptions {
        beside: Some(indexed),
        outside,
        kind: kind_of,
        links_below: std::env::var_os("SystemRoot")
            .filter(|_| cfg!(windows))
            .map(PathBuf::from),
        ..MeasureOptions::default()
    }
}

/// A folder of the tree: one that was measured, or one on the way to it.
#[derive(Debug, Default)]
pub struct Node {
    pub path: PathBuf,
    pub sums: Sums,
    pub at_least: bool,
    /// As `MeasuredFolder::closed`.
    pub closed: bool,
    /// The folders in it, and the largest files that lie in it.
    pub folders: Vec<u32>,
    pub files: Vec<u32>,
    /// What else it holds: small folders, and the files that are not among the largest.
    pub small: Sums,
}

/// How much of a folder was measured from its drive's own table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FromTable {
    All,
    Some,
    Not,
}

/// All that was measured, as one tree. The empty path is its root, as it is the index's.
#[derive(Debug, Default)]
pub struct Rest {
    measured: Vec<Arc<Measured>>,
    nodes: Vec<Node>,
    files: Vec<MeasuredFile>,
    /// By `key`.
    at: HashMap<PathBuf, u32>,
}

/// The folder above `path`; the root is above the top of every drive, and on Unix is `/`.
fn above(path: &Path) -> PathBuf {
    match path.parent() {
        Some(p) if cfg!(unix) && p.parent().is_none() => PathBuf::new(),
        Some(p) => p.to_path_buf(),
        None => PathBuf::new(),
    }
}

fn tidy(path: &Path) -> PathBuf {
    match cfg!(unix) && path.parent().is_none() {
        true => PathBuf::new(),
        false => path.to_path_buf(),
    }
}

impl Rest {
    pub fn new(measured: Vec<Arc<Measured>>) -> Rest {
        let mut r = Rest::default();
        r.node(PathBuf::new());
        for m in &measured {
            r.add(m);
        }
        for n in &mut r.nodes {
            n.small = n.sums;
        }
        for i in 0..r.nodes.len() {
            let mut parts: Vec<Sums> = Vec::new();
            parts.extend(r.nodes[i].folders.iter().map(|&f| r.nodes[f as usize].sums));
            parts.extend(r.nodes[i].files.iter().map(|&f| one(&r.files[f as usize])));
            for p in parts {
                take(&mut r.nodes[i].small, &p);
            }
        }
        r.measured = measured;
        r
    }

    /// The node of `path`, made with those above it if it is new.
    fn node(&mut self, path: PathBuf) -> u32 {
        if let Some(&n) = self.at.get(&*key(&path)) {
            return n;
        }
        let up = (!path.as_os_str().is_empty()).then(|| self.node(above(&path)));
        let n = self.nodes.len() as u32;
        self.nodes.push(Node {
            path: path.clone(),
            ..Node::default()
        });
        self.at.insert(key(&path).into_owned(), n);
        if let Some(up) = up {
            self.nodes[up as usize].folders.push(n);
        }
        n
    }

    fn add(&mut self, m: &Measured) {
        let mut nodes: Vec<u32> = Vec::with_capacity(m.measure.folders.len());
        for (i, f) in m.measure.folders.iter().enumerate() {
            let path = match i {
                0 => tidy(&f.name),
                _ => {
                    let up = &self.nodes[nodes[f.parent as usize] as usize].path;
                    // The root's own path is empty.
                    match up.as_os_str().is_empty() && cfg!(unix) {
                        true => Path::new("/").join(&f.name),
                        false => up.join(&f.name),
                    }
                }
            };
            let n = self.node(path);
            nodes.push(n);
            let node = &mut self.nodes[n as usize];
            put(&mut node.sums, &f.sums);
            node.at_least |= f.at_least;
            node.closed |= f.closed;
        }
        // The measured one's own share goes to those above it.
        let (sums, short) = (m.sums(), m.measure.folders[0].at_least);
        let mut path = tidy(m.top());
        while !path.as_os_str().is_empty() {
            path = above(&path);
            let n = self.at[&*key(&path)] as usize;
            put(&mut self.nodes[n].sums, sums);
            self.nodes[n].at_least |= short;
        }
        for f in &m.measure.largest {
            // In a folder too small to keep, it is one of the small files of the one above.
            let Some(&n) = self.at.get(&*key(&above(&f.path))) else {
                continue;
            };
            self.nodes[n as usize].files.push(self.files.len() as u32);
            self.files.push(f.clone());
        }
    }

    pub fn measured(&self) -> &[Arc<Measured>] {
        &self.measured
    }

    pub fn folder(&self, path: &Path) -> Option<u32> {
        self.at.get(&*key(&tidy(path))).copied()
    }

    /// The one of the largest files at `path`.
    pub fn file_at(&self, path: &Path) -> Option<u32> {
        let path = key(path);
        let i = self.files.iter().position(|f| key(&f.path) == path)?;
        Some(i as u32)
    }

    /// Whether `path` was measured from its drive's own table (`Measure::from_table`), or how
    /// some of what is below it was.
    pub fn from_table(&self, path: &Path) -> FromTable {
        let mut some = FromTable::Not;
        for m in self.measured.iter().filter(|m| m.measure.from_table) {
            if below(path, m.top()) {
                return FromTable::All;
            }
            if path.as_os_str().is_empty() || below(m.top(), path) {
                some = FromTable::Some;
            }
        }
        some
    }

    pub fn node_at(&self, i: u32) -> &Node {
        &self.nodes[i as usize]
    }

    pub fn file(&self, i: u32) -> &MeasuredFile {
        &self.files[i as usize]
    }

    /// The kind most of `sums` is of.
    pub fn main_kind(sums: &Sums) -> SpaceKind {
        let kinds = SpaceKind::ALL.iter().zip(sums.kinds);
        kinds.max_by_key(|k| k.1).map_or(SpaceKind::Other, |k| *k.0)
    }
}

/// What one of the largest files adds to a folder.
fn one(f: &MeasuredFile) -> Sums {
    let mut s = Sums {
        bytes: f.bytes,
        files: 1,
        ..Sums::default()
    };
    let kind = kind_of(f.path.file_name().unwrap_or(OsStr::new("")));
    s.kinds[kind] = f.bytes;
    s
}

fn put(a: &mut Sums, b: &Sums) {
    a.bytes = a.bytes.saturating_add(b.bytes);
    a.files = a.files.saturating_add(b.files);
    let kinds = a.kinds.iter_mut().zip(b.kinds);
    kinds.for_each(|(a, b)| *a = a.saturating_add(b));
}

fn take(a: &mut Sums, b: &Sums) {
    a.bytes = a.bytes.saturating_sub(b.bytes);
    a.files = a.files.saturating_sub(b.files);
    let kinds = a.kinds.iter_mut().zip(b.kinds);
    kinds.for_each(|(a, b)| *a = a.saturating_sub(b));
}

/// What the saved file begins with, and its version.
const HEAD: &[u8] = b"dizzy measured 4\n";

/// The kinds of file as they were when a measure was saved: it is of no use once they changed.
fn kinds_now() -> String {
    SpaceKind::ALL.map(kind_name).join(",")
}

pub fn encode(all: &[Arc<Measured>]) -> Vec<u8> {
    let mut out = HEAD.to_vec();
    let num = |out: &mut Vec<u8>, n: u64| out.extend(n.to_le_bytes());
    fn bytes(out: &mut Vec<u8>, b: &[u8]) {
        out.extend((b.len() as u32).to_le_bytes());
        out.extend(b);
    }
    bytes(&mut out, kinds_now().as_bytes());
    num(&mut out, all.len() as u64);
    for m in all {
        num(&mut out, m.at as u64);
        num(&mut out, m.drive);
        num(&mut out, m.print);
        out.push(m.outside as u8);
        out.push(m.measure.from_table as u8);
        num(&mut out, m.measure.folders.len() as u64);
        for f in &m.measure.folders {
            bytes(&mut out, &oskit::path::to_bytes(&f.name));
            out.extend(f.parent.to_le_bytes());
            out.extend(f.folded.to_le_bytes());
            out.push(f.at_least as u8);
            out.push(f.closed as u8);
            num(&mut out, f.sums.files);
            num(&mut out, f.sums.bytes);
            f.sums.kinds[..KINDS].iter().for_each(|&k| num(&mut out, k));
        }
        num(&mut out, m.measure.largest.len() as u64);
        for f in &m.measure.largest {
            num(&mut out, f.bytes);
            bytes(&mut out, &oskit::path::to_bytes(&f.path));
        }
    }
    let sum = oskit::fnv1a(out.iter().copied());
    num(&mut out, sum);
    out
}

/// What `encode` made; `None` for anything else, a file cut short or of another version.
pub fn decode(file: &[u8]) -> Option<Vec<Arc<Measured>>> {
    let (body, sum) = file.split_last_chunk::<8>()?;
    if u64::from_le_bytes(*sum) != oskit::fnv1a(body.iter().copied()) {
        return None;
    }
    let mut r = Reader(body.strip_prefix(HEAD)?);
    if r.bytes()? != kinds_now().as_bytes() {
        return None;
    }
    let mut all = Vec::new();
    for _ in 0..r.num()? {
        let (at, drive) = (r.num()? as i64, r.num()?);
        let (print, outside) = (r.num()?, r.byte()? != 0);
        let from_table = r.byte()? != 0;
        let mut folders = Vec::new();
        for i in 0..r.num()? {
            let name = oskit::path::from_bytes(r.bytes()?)?;
            let (parent, folded) = (r.short()?, r.short()?);
            let (at_least, closed) = (r.byte()? != 0, r.byte()? != 0);
            // Each after the one it lies in.
            if u64::from(parent) >= i.max(1) {
                return None;
            }
            let mut sums = Sums {
                files: r.num()?,
                bytes: r.num()?,
                ..Sums::default()
            };
            for k in &mut sums.kinds[..KINDS] {
                *k = r.num()?;
            }
            folders.push(MeasuredFolder {
                name,
                parent,
                sums,
                at_least,
                closed,
                folded,
            });
        }
        let mut largest = Vec::new();
        for _ in 0..r.num()? {
            let bytes = r.num()?;
            let path = oskit::path::from_bytes(r.bytes()?)?;
            largest.push(MeasuredFile { bytes, path });
        }
        if !folders.first()?.name.is_absolute() {
            return None;
        }
        let measure = Measure {
            folders,
            largest,
            from_table,
        };
        all.push(Arc::new(Measured {
            at,
            drive,
            print,
            outside,
            measure,
        }));
    }
    r.0.is_empty().then_some(all)
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn some(&mut self, n: usize) -> Option<&'a [u8]> {
        let (a, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(a)
    }
    fn num(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.some(8)?.try_into().ok()?))
    }
    fn short(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.some(4)?.try_into().ok()?))
    }
    fn byte(&mut self) -> Option<u8> {
        Some(self.some(1)?[0])
    }
    fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = self.short()? as usize;
        self.some(n)
    }
}

/// The file beside the index that keeps what was measured.
const FILE: &str = "measured";
/// The most it can hold, many times what whole drives come to. A larger one is not ours.
const MOST: u64 = 64 << 20;

/// What was saved in `dir`; nothing where there is no file, or none of ours. One that cannot be
/// read now is an error, so that nothing writes over it.
pub fn read(dir: &Path) -> io::Result<Vec<Arc<Measured>>> {
    use io::ErrorKind::{NotADirectory, NotFound};
    let file = match read_file(&dir.join(FILE), MOST) {
        Err(e) if matches!(e.kind(), NotFound | NotADirectory) => None,
        file => file?,
    };
    Ok(file.and_then(|b| decode(&b)).unwrap_or_default())
}

/// The file at `path`, unless it is larger than `most`.
fn read_file(path: &Path, most: u64) -> io::Result<Option<Vec<u8>>> {
    let f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    if len > most {
        return Ok(None);
    }
    let mut b = Vec::with_capacity(len as usize);
    f.take(most).read_to_end(&mut b)?;
    Ok(Some(b))
}

/// Keep `all` in `dir`. Not synced: one a power cut spoils is not read, and measured again.
pub fn write(dir: &Path, all: &[Arc<Measured>]) -> io::Result<()> {
    oskit::file::replace_unsynced(&dir.join(FILE), &encode(all))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn top(p: &str) -> String {
        match cfg!(windows) {
            true => format!("C:\\{}", p.replace('/', "\\")),
            false => format!("/{p}"),
        }
    }

    fn folder(name: &str, parent: u32, bytes: u64, files: u64) -> MeasuredFolder {
        let mut sums = Sums {
            bytes,
            files,
            ..Sums::default()
        };
        sums.kinds[kind_index(SpaceKind::Other)] = bytes;
        MeasuredFolder {
            name: name.into(),
            parent,
            sums,
            at_least: false,
            closed: false,
            folded: 0,
        }
    }

    /// An index of `places`.
    fn indexed(places: &[&str]) -> Indexed {
        Indexed {
            places: places.iter().map(|p| top(p).into()).collect(),
            settings: engine::IndexSettings::default(),
            skip: vec![],
        }
    }

    /// The drive, with `usr` and `usr/lib` in it and a large file, and one in a folder not kept.
    fn drive() -> Measured {
        Measured {
            at: 1_000,
            drive: 5_000,
            print: indexed(&["home/u"]).print(Path::new(&top(""))),
            outside: true,
            measure: Measure {
                folders: vec![
                    folder(&top(""), 0, 1_000, 10),
                    folder("usr", 0, 700, 6),
                    folder("lib", 1, 400, 3),
                ],
                largest: vec![
                    MeasuredFile {
                        bytes: 250,
                        path: top("usr/big.zzz").into(),
                    },
                    MeasuredFile {
                        bytes: 20,
                        path: top("usr/share/x/tiny").into(),
                    },
                ],
                from_table: false,
            },
        }
    }

    #[test]
    fn a_folder_is_its_folders_its_largest_files_and_what_is_small() {
        let r = Rest::new(vec![Arc::new(drive())]);
        let at = |p: &str| r.node_at(r.folder(Path::new(&top(p))).unwrap());
        assert_eq!((at("").sums.bytes, at("").small.bytes), (1_000, 300));
        let usr = at("usr");
        assert_eq!((usr.folders.len(), usr.files.len()), (1, 1));
        // 700 less `lib` and the large file: the other is one of the small.
        assert_eq!((usr.small.bytes, usr.small.files), (50, 2));
        assert_eq!(at("usr/lib").small.bytes, 400);
        assert_eq!(r.folder(Path::new(&top("usr/share"))), None);
        // All of it is all there is.
        assert_eq!(
            r.node_at(r.folder(Path::new("")).unwrap()).sums.bytes,
            1_000
        );
    }

    #[test]
    fn what_was_deleted_is_taken_out() {
        let m = drive();
        let gone = |p: &[&str]| {
            let p: Vec<PathBuf> = p.iter().map(|p| top(p).into()).collect();
            let m = m.without(&p)?;
            let sums = m
                .measure
                .folders
                .iter()
                .map(|f| (f.sums.bytes, f.sums.files));
            Some((sums.collect::<Vec<_>>(), m.measure.largest.len()))
        };
        assert_eq!(gone(&["usr/lib"]), Some((vec![(600, 7), (300, 3)], 2)));
        assert_eq!(gone(&["usr"]), Some((vec![(300, 4)], 0)));
        let big = vec![(750, 9), (450, 5), (400, 3)];
        assert_eq!(gone(&["usr/big.zzz"]), Some((big, 1)));
        // Of a folder that is not kept, only the large file is known.
        let share = vec![(980, 9), (680, 5), (400, 3)];
        assert_eq!(gone(&["usr/share"]), Some((share, 1)));
        assert_eq!(gone(&["usr/lib/x", "home"]), None);
        assert_eq!(gone(&[]), None);
        // All that it was made of.
        assert_eq!(gone(&[""]), gone(&["usr"]));
    }

    #[test]
    fn a_folder_measured_alone_counts_in_those_above_it() {
        let alone = |name: &str, bytes| Measured {
            at: 5,
            drive: 5_000,
            print: 0,
            outside: false,
            measure: Measure {
                folders: vec![folder(&top(name), 0, bytes, 1)],
                largest: vec![],
                from_table: false,
            },
        };
        let mut all = Vec::new();
        for m in [
            alone("home/u/p/.git", 30),
            alone("home/u/q/.git", 20),
            drive(),
        ] {
            put_in(&mut all, Arc::new(m));
        }
        let r = Rest::new(all.clone());
        let bytes = |p: &str| r.node_at(r.folder(Path::new(&top(p))).unwrap()).sums.bytes;
        assert_eq!(bytes("home/u"), 50);
        assert_eq!(bytes("home/u/p"), 30);
        assert_eq!(bytes(""), 1_050);
        // Measured again, it takes the place of the one before.
        put_in(&mut all, Arc::new(alone("home/u/p/.git", 5)));
        let r = Rest::new(all);
        assert_eq!(r.measured().len(), 3);
        let node = r.folder(Path::new(&top("home/u"))).unwrap();
        assert_eq!(r.node_at(node).sums.bytes, 25);
        assert_eq!(r.node_at(node).small, Sums::default());
    }

    #[test]
    fn a_measure_fits_only_what_was_indexed_then() {
        let m = drive();
        assert!(m.fits(&indexed(&["home/u"])));
        assert!(!m.fits(&indexed(&["home/u", "work"])));
        assert!(!m.fits(&indexed(&[])));
        assert!(!m.fits(&indexed(&["", "home/u"])));
        let mut now = indexed(&["home/u"]);
        now.settings.skip_names.push("target".into());
        assert!(!m.fits(&now));
        let mut now = indexed(&["home/u"]);
        // What decides nothing of it.
        now.settings.show_unreadable ^= true;
        assert!(m.fits(&now));
    }

    #[test]
    fn a_measure_counts_while_its_drive_is_there() {
        let places = indexed(&["home/u"]);
        let shown = |drives: &[(&str, u64)]| {
            let beside = Beside {
                measured: vec![Arc::new(drive())],
                drives: drives.iter().map(|d| (top(d.0).into(), d.1)).collect(),
            };
            beside.fitting(&places).len()
        };
        assert_eq!(shown(&[("", 5_000), ("home", 80)]), 1);
        // Another one in its place.
        assert_eq!(shown(&[("", 4_990)]), 0);
        assert_eq!(shown(&[("home", 5_000)]), 0);
    }

    #[test]
    fn a_path_is_on_the_innermost_drive() {
        let beside = Beside {
            measured: vec![],
            drives: ["", "home", "home/u/disk"]
                .map(|p| (top(p).into(), 1))
                .into(),
        };
        let on = |p: &str| beside.holding(Path::new(&top(p)), None);
        assert_eq!(["usr", "home/u"].map(on), [Some(0), Some(1)]);
        assert_eq!(on("home/u/disk/x"), Some(2));
        assert_eq!(beside.holding(Path::new(&top("home")), Some(1)), Some(0));
        assert_eq!(beside.holding(Path::new(""), None), None);
    }

    #[test]
    fn one_that_cannot_be_read_now_is_not_taken_for_none() {
        let dir = testkit::TempDir::new();
        assert_eq!(read(&dir).unwrap(), vec![]);
        std::fs::write(dir.join(FILE), "of another version").unwrap();
        assert_eq!(read(&dir).unwrap(), vec![]);
        std::fs::remove_file(dir.join(FILE)).unwrap();
        std::fs::create_dir(dir.join(FILE)).unwrap();
        assert!(read(&dir).is_err());
    }

    #[test]
    fn a_file_too_large_to_be_ours_is_not_read() {
        let dir = testkit::TempDir::new();
        let all = vec![Arc::new(drive())];
        write(&dir, &all).unwrap();
        assert_eq!(read(&dir).unwrap(), all);
        let path = dir.join(FILE);
        let len = path.metadata().unwrap().len();
        assert!(read_file(&path, len).unwrap().is_some());
        assert_eq!(read_file(&path, len - 1).unwrap(), None);
    }

    #[cfg(windows)]
    #[test]
    fn a_place_is_the_same_however_it_is_written() {
        let r = Rest::new(vec![Arc::new(drive())]);
        let usr = r.folder(Path::new(r"C:\usr"));
        assert!(usr.is_some());
        assert_eq!(r.folder(Path::new(r"\\?\c:\USR")), usr);
        let mut now = indexed(&[]);
        now.places = vec![r"\\?\C:\Home\U".into()];
        assert!(drive().fits(&now));
        assert!(below(Path::new(r"c:\Home\u"), Path::new(r"\\?\C:\")));
    }

    #[test]
    fn what_is_saved_comes_back_and_a_broken_file_does_not() {
        let mut m = drive();
        m.measure.folders[1].at_least = true;
        m.measure.folders[2].closed = true;
        m.measure.from_table = true;
        let all = vec![Arc::new(m), Arc::new(drive())];
        let file = encode(&all);
        assert_eq!(decode(&file), Some(all));
        assert_eq!(decode(&encode(&[])), Some(vec![]));
        for cut in [0, 7, 8, file.len() / 2, file.len() - 1] {
            assert_eq!(decode(&file[..cut]), None);
        }
        let mut other = file.clone();
        other[HEAD.len() + 40] ^= 1;
        assert_eq!(decode(&other), None);
    }
}
