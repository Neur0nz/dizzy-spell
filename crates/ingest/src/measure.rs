//! What a folder takes on the disk, for the places the index does not hold: sizes only, kept
//! apart from the index and never searched.
//!
//! It lists as the index walk does (`dirfd`, `find`), each folder by its name in its parent's
//! open folder, depth first, and follows no link. What it keeps is small: a folder under
//! `fold_under` becomes a part of the one above it, so the rest of a system drive is some
//! thousands of folders. It counts what a file takes on the disk, not its length, and a file
//! with two names once.
//!
//! Given what an index has (`Indexed`), it goes through the index's places by the index's own
//! rules and counts what they leave out: `node_modules`, `.git`, what the system hides.
//!
//! On Windows the listings can come from the drive's own table of files (`admin`), once the
//! person allows it (`MeasureOptions::admin`). That is quicker, knows every file with several
//! names, and says how much is in the folders that the person may not list.

use crate::list::{At, EntryMeta, ListEntry, Rules};
use crate::table::Tables;
use crate::IndexSettings;
use mft::{Want, Within};
#[cfg(target_os = "linux")]
use oskit::mounts::Mount;
use oskit::path::{below, key};
use std::collections::{BinaryHeap, HashSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};

/// How many kinds of file a measure tells apart (`MeasureOptions::kind`).
pub const KINDS: usize = 8;

/// Folders deeper than this below the measured one are not gone into.
const DEEPEST: u16 = 1000;

/// What an index has: a measure beside it counts only the rest.
#[derive(Clone, Debug)]
pub struct Indexed {
    /// Its places, with their real paths (`real_roots`).
    pub places: Vec<PathBuf>,
    pub settings: IndexSettings,
    /// What it never has: its own files.
    pub skip: Vec<PathBuf>,
}

impl Indexed {
    /// The places that decide what of the folder `top` is in the index: those in it, and one
    /// it lies in.
    pub fn touching<'a>(&'a self, top: &'a Path) -> impl Iterator<Item = &'a PathBuf> {
        let touches = move |p: &&PathBuf| below(p, top) || below(top, p);
        self.places.iter().filter(touches)
    }

    /// One number for all that decides what of `top` is in the index: another one, and a
    /// measure of `top` made beside this counts something twice, or misses it.
    pub fn print(&self, top: &Path) -> u64 {
        let s = &self.settings;
        let places: Vec<_> = self.touching(top).map(|p| key(p)).collect();
        let rules = (&s.skip_names, &s.places, s.skip_system, s.skip_hidden);
        let all = format!("{:?}", (places, rules, &self.skip));
        oskit::fnv1a(all.bytes())
    }
}

#[derive(Clone)]
pub struct MeasureOptions {
    pub beside: Option<Indexed>,
    /// With `beside`: count what lies outside its places too, not only what it leaves out in
    /// them.
    pub outside: bool,
    /// Give way to everything else: below-normal priority, and one thread on a hard drive.
    pub low: bool,
    /// Folders not gone into: what is counted elsewhere. The one measured is, all the same.
    /// Another drive or share mounted below it is never gone into.
    pub except: HashSet<PathBuf>,
    /// A folder that takes less is counted in the one above it and not kept, unless it is closed
    /// or has a closed one in it.
    pub fold_under: u64,
    /// How many of the largest files are kept.
    pub largest: usize,
    /// The kind of a file by its name, below `KINDS`.
    pub kind: fn(&OsStr) -> usize,
    /// On Windows a listing does not say whether a file has other names. Below this folder
    /// (Windows' own, which is full of them) each file's number is kept to count it once.
    pub links_below: Option<PathBuf>,
    pub threads: usize,
    /// Read the drive's own table with administrator rights, for which Windows asks the person
    /// (`admin`), and the most bytes that may take. Without a yes each folder is listed.
    pub admin: Option<u64>,
    /// Files and folders seen so far.
    pub progress: Option<Arc<AtomicU64>>,
    pub cancel: Option<Arc<AtomicBool>>,
}

impl Default for MeasureOptions {
    fn default() -> MeasureOptions {
        MeasureOptions {
            beside: None,
            outside: true,
            low: false,
            except: HashSet::new(),
            fold_under: 1 << 20,
            largest: 200,
            kind: |_| 0,
            links_below: None,
            threads: crate::WalkOptions::default().threads,
            admin: None,
            progress: None,
            cancel: None,
        }
    }
}

/// What files take, and how many there are. Damaged drives have files of any size: sums stop at
/// the most there is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sums {
    pub bytes: u64,
    pub files: u64,
    /// The bytes by `MeasureOptions::kind`.
    pub kinds: [u64; KINDS],
}

impl Sums {
    fn add(&mut self, o: &Sums) {
        self.bytes = self.bytes.saturating_add(o.bytes);
        self.files = self.files.saturating_add(o.files);
        for (a, b) in self.kinds.iter_mut().zip(o.kinds) {
            *a = a.saturating_add(b);
        }
    }
}

/// A folder of a measure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeasuredFolder {
    /// The whole path for the measured one itself.
    pub name: PathBuf,
    /// Its place in `Measure::folders`; its own for the measured one.
    pub parent: u32,
    /// With all that is in it.
    pub sums: Sums,
    /// Some of it could not be read, or was not (a cloud folder that listing would fetch).
    pub at_least: bool,
    /// Not the person's to list: only its sums are known, and nothing of what is in it.
    pub closed: bool,
    /// Folders in it that were too small to keep.
    pub folded: u32,
}

/// One of the largest files.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MeasuredFile {
    pub bytes: u64,
    pub path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Measure {
    /// The measured one first, and each before those in it.
    pub folders: Vec<MeasuredFolder>,
    /// The largest first.
    pub largest: Vec<MeasuredFile>,
    /// From the drive's own table: what an index beside it could not read is counted here, so
    /// that only what is `at_least` lacks something.
    pub from_table: bool,
}

/// A folder being measured: done once it and all the folders in it are listed.
struct Node {
    parent: Option<Arc<Node>>,
    name: PathBuf,
    depth: u16,
    /// Itself, until it is listed, and the folders in it that are not done.
    left: AtomicUsize,
    sum: Mutex<Part>,
}

/// What is known of a folder so far, and in the end all of it.
#[derive(Default)]
struct Part {
    sums: Sums,
    at_least: bool,
    closed: bool,
    folded: u32,
    /// The kept folders in it, as places in `Shared::kept`.
    within: Vec<u32>,
}

struct Kept {
    name: PathBuf,
    part: Part,
}

/// What is done with what is in a folder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum How {
    /// It counts, but for the index's places.
    Count,
    /// Only the way to those places is gone on.
    Towards,
    /// It is in the index, but for what the rules leave out.
    Index,
}

struct Job {
    how: How,
    node: Arc<Node>,
    path: PathBuf,
    at: At,
    /// What is in it, where it need not be listed.
    closed: Option<Within>,
}

struct Shared<'a> {
    opt: &'a MeasureOptions,
    /// `MeasureOptions::except` and what is mounted, below the measured one, by `key`.
    except: HashSet<PathBuf>,
    /// The index's rules, its places and the folders above them, by `key`.
    rules: Option<Rules>,
    places: HashSet<PathBuf>,
    ways: HashSet<PathBuf>,
    jobs: Mutex<Jobs>,
    more: Condvar,
    kept: Mutex<Vec<Kept>>,
    /// The files with more than one name that were counted.
    links: Mutex<HashSet<(u64, u64)>>,
    from_table: bool,
    failed: Mutex<Option<io::Error>>,
}

struct Jobs {
    /// The next one last: depth first, so that few folders are half done at a time.
    waiting: Vec<Job>,
    active: usize,
}

/// Measure `top` with everything in it. `None` when it was cancelled; an error when `top`
/// itself cannot be listed.
pub fn measure(top: &Path, opt: &MeasureOptions) -> io::Result<Option<Measure>> {
    let tables = opt.admin.map(|limit| {
        let never = AtomicBool::new(false);
        let cancel = opt.cancel.as_deref().unwrap_or(&never);
        crate::admin::read(&[top.to_path_buf()], Want::Space, limit, cancel)
    });
    measure_from(top, opt, tables.unwrap_or_default())
}

fn measure_from(top: &Path, opt: &MeasureOptions, tables: Tables) -> io::Result<Option<Measure>> {
    let at = tables.at(top);
    let from_table = at.table.is_some();
    let node = Arc::new(Node {
        parent: None,
        name: top.to_path_buf(),
        depth: 0,
        left: AtomicUsize::new(1),
        sum: Mutex::default(),
    });
    let places = opt.beside.iter().flat_map(|i| &i.places);
    let places: HashSet<PathBuf> = places.map(|p| key(p).into_owned()).collect();
    let above = |p: &PathBuf| {
        p.ancestors()
            .skip(1)
            .map(Path::to_path_buf)
            .collect::<Vec<_>>()
    };
    let ways = places.iter().flat_map(above).collect();
    let rules = opt.beside.as_ref().map(rules_of);
    let how = how_at(top, opt, rules.as_ref());
    let except = opt
        .except
        .iter()
        .cloned()
        .chain(mounts(top, opt, rules.as_ref()));
    let except = except.filter(|p| below(p, top) && !below(top, p));
    let shared = Shared {
        opt,
        except: except.map(|p| key(&p).into_owned()).collect(),
        rules,
        places,
        ways,
        jobs: Mutex::new(Jobs {
            waiting: vec![Job {
                how,
                node,
                path: top.to_path_buf(),
                at,
                closed: None,
            }],
            active: 0,
        }),
        more: Condvar::new(),
        kept: Mutex::default(),
        links: Mutex::default(),
        from_table,
        failed: Mutex::default(),
    };
    // One folder after another: several threads would make the head seek between them.
    let spinning = opt.low && crate::polite::all_spinning(&[top]);
    let threads = if spinning { 1 } else { opt.threads.max(1) };
    let mut largest: Vec<MeasuredFile> = std::thread::scope(|s| {
        let work = || {
            if opt.low {
                crate::polite::lower_this_thread(spinning);
            }
            worker(&shared)
        };
        let workers: Vec<_> = (0..threads).map(|_| s.spawn(work)).collect();
        let all = workers.into_iter().flat_map(|w| w.join().unwrap());
        all.map(|r| r.0).collect()
    });
    if let Some(e) = shared.failed.into_inner().unwrap() {
        return Err(e);
    }
    if cancelled(opt) {
        return Ok(None);
    }
    largest.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    largest.truncate(opt.largest);
    Ok(Some(Measure {
        folders: in_order(shared.kept.into_inner().unwrap()),
        largest,
        from_table,
    }))
}

fn rules_of(index: &Indexed) -> Rules {
    let mut rules = Rules::new(&index.skip, &index.settings);
    rules.scope(&index.places, &index.settings.places);
    rules
}

/// What is done with the folder a measure begins with.
fn how_at(top: &Path, opt: &MeasureOptions, rules: Option<&Rules>) -> How {
    let Some((index, rules)) = opt.beside.as_ref().zip(rules) else {
        return How::Count;
    };
    match index.places.iter().find(|p| below(top, p)) {
        Some(p) if rules.skipped(Some(p), top) => How::Count,
        Some(_) => How::Index,
        None if opt.outside => How::Count,
        None => How::Towards,
    }
}

/// Where something is mounted that is not of the drive `top` is on. On Windows a drive in a
/// folder is a link there.
fn mounts(top: &Path, opt: &MeasureOptions, rules: Option<&Rules>) -> Vec<PathBuf> {
    #[cfg(target_os = "linux")]
    if let Ok(all) = oskit::mounts::read() {
        return others(all, top, opt, rules);
    }
    let _ = (top, opt, rules);
    Vec::new()
}

/// The mounts of `all` that a measure of `top` does not go into: all but
/// those of the same disk, such as the second volume of a btrfs, that hold what is indexed.
/// Others on that disk, such as its snapshots, would count twice.
#[cfg(target_os = "linux")]
fn others(
    all: Vec<Mount>,
    top: &Path,
    opt: &MeasureOptions,
    rules: Option<&Rules>,
) -> Vec<PathBuf> {
    // Where two are mounted at one place, the later one is there.
    use crate::drives::is_disk;
    let all: std::collections::HashMap<_, _> =
        all.into_iter().map(|m| (m.point.clone(), m)).collect();
    let on = top.ancestors().find_map(|p| all.get(p));
    let on = on.filter(|m| is_disk(m));
    let indexed = |m: &Path| {
        let places = opt.beside.iter().flat_map(|i| &i.places);
        let mut places = places.zip(rules.into_iter().cycle());
        places.any(|(p, rules)| below(p, m) || below(m, p) && !rules.skipped(Some(p), m))
    };
    let goes_on = |m: &Mount| {
        // A folder of the measured one that shows here too is counted there.
        let same =
            |on: &&Mount| m.source == on.source && !(opt.outside && m.root.starts_with(&on.root));
        on.filter(same).is_some() && is_disk(m) && indexed(&m.point)
    };
    let others = all.values().filter(|m| !goes_on(m));
    others.map(|m| m.point.clone()).collect()
}

/// The kept folders, each before those in it, the largest of them first.
fn in_order(kept: Vec<Kept>) -> Vec<MeasuredFolder> {
    let sizes: Vec<u64> = kept.iter().map(|k| k.part.sums.bytes).collect();
    let mut kept: Vec<Option<Kept>> = kept.into_iter().map(Some).collect();
    let mut out = Vec::with_capacity(kept.len());
    // The measured one was done last.
    let mut next = vec![(kept.len() as u32 - 1, 0)];
    while let Some((i, parent)) = next.pop() {
        let Some(Kept { name, part }) = kept[i as usize].take() else {
            continue;
        };
        let at = out.len() as u32;
        let mut within = part.within;
        within.sort_by_key(|&k| sizes[k as usize]);
        next.extend(within.into_iter().map(|k| (k, at)));
        out.push(MeasuredFolder {
            name,
            parent,
            sums: part.sums,
            at_least: part.at_least,
            closed: part.closed,
            folded: part.folded,
        });
    }
    out
}

fn cancelled(opt: &MeasureOptions) -> bool {
    opt.cancel.as_ref().is_some_and(|c| c.load(Relaxed))
}

type Largest = BinaryHeap<std::cmp::Reverse<MeasuredFile>>;

fn worker(shared: &Shared) -> Largest {
    let mut largest = Largest::new();
    loop {
        let job = {
            let mut jobs = shared.jobs.lock().unwrap();
            loop {
                if cancelled(shared.opt) {
                    jobs.waiting.clear();
                }
                if let Some(j) = jobs.waiting.pop() {
                    jobs.active += 1;
                    break j;
                }
                if jobs.active == 0 {
                    shared.more.notify_all();
                    return largest;
                }
                jobs = shared.more.wait(jobs).unwrap();
            }
        };
        let found = list(&job, shared, &mut largest);
        done(job.node, shared);
        let mut jobs = shared.jobs.lock().unwrap();
        jobs.active -= 1;
        let n = found.len();
        jobs.waiting.extend(found);
        // One is for this worker.
        match n {
            0 if jobs.active == 0 && jobs.waiting.is_empty() => shared.more.notify_all(),
            0 | 1 => {}
            n if n > shared.opt.threads => shared.more.notify_all(),
            n => (1..n).for_each(|_| shared.more.notify_one()),
        }
    }
}

/// List the folder of `job`: its files into its node, and its folders as jobs.
fn list(job: &Job, shared: &Shared, largest: &mut Largest) -> Vec<Job> {
    let mut part = Part::default();
    let mut found = Vec::new();
    if let Some(w) = job.closed {
        part.closed = true;
        part.sums.bytes = w.bytes;
        part.sums.files = w.files;
        part.sums.kinds[(shared.opt.kind)(OsStr::new("")).min(KINDS - 1)] = w.bytes;
    } else if let Err(e) = list_into(job, shared, &mut part, &mut found, largest) {
        // What the index could not read either, it says itself.
        part.at_least = job.how == How::Count || shared.from_table;
        if job.node.parent.is_none() {
            *shared.failed.lock().unwrap() = Some(e);
        }
    }
    job.node.left.fetch_add(found.len(), Relaxed);
    let mut sum = job.node.sum.lock().unwrap();
    // Nothing of the folders in it is in there yet: they are handed on after this.
    *sum = part;
    found
}

fn list_into(
    job: &Job,
    shared: &Shared,
    part: &mut Part,
    found: &mut Vec<Job>,
    largest: &mut Largest,
) -> io::Result<()> {
    if let Some(all) = job.at.table.as_ref().and_then(|t| t.read_dir(&job.path)) {
        let all = all.into_iter().map(Ok);
        return each(job, shared, all, At::default(), part, found, largest);
    }
    #[cfg(any(windows, target_os = "linux"))]
    {
        #[cfg(target_os = "linux")]
        use crate::dirfd as here;
        #[cfg(windows)]
        use crate::find as here;
        let rd = match (&job.at.dir, job.path.file_name()) {
            (Some(parent), Some(name)) => here::read_dir_in(parent, name, &job.path)?,
            _ => here::read_dir(&job.path)?,
        };
        #[cfg(windows)]
        let (rd, at) = {
            let links = shared.opt.links_below.as_ref();
            let rd = match links.is_some_and(|b| below(&job.path, b)) {
                true => rd.with_ids(),
                false => rd,
            };
            let at = At::dir(rd.dir());
            (rd, at)
        };
        #[cfg(target_os = "linux")]
        let at = At::dir(here::may_hold().then(|| rd.dir()));
        each(job, shared, rd, at, part, found, largest)
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let rd = std::fs::read_dir(&job.path)?.map(|e| e.map(crate::list::StdEntry));
        each(job, shared, rd, At::default(), part, found, largest)
    }
}

fn each<E: ListEntry>(
    job: &Job,
    shared: &Shared,
    entries: impl Iterator<Item = io::Result<E>>,
    at: At,
    part: &mut Part,
    found: &mut Vec<Job>,
    largest: &mut Largest,
) -> io::Result<()> {
    let opt = shared.opt;
    let here = key(&job.path);
    let except_here = shared.except.iter().any(|p| p.parent() == Some(&here));
    let near = job.how != How::Index && shared.ways.contains(&*here);
    let rules = shared.rules.as_ref().filter(|_| job.how == How::Index);
    let rules = rules.map(|r| (r, r.in_folder(&job.path)));
    let counts = job.how == How::Count;
    let mut seen = 0;
    for e in entries {
        seen += 1;
        if seen % 1024 == 0 && cancelled(opt) {
            break;
        }
        let e = e?;
        let name = e.file_name();
        let left_out = rules.as_ref().is_some_and(|(_, here)| {
            here.leaves_out(name.as_encoded_bytes(), || e.path())
                .is_some()
        });
        let by_meta = rules
            .as_ref()
            .filter(|(r, _)| !left_out && r.by_meta_applies());
        if !counts && !left_out && by_meta.is_none() && e.is_folder() == Some(false) {
            continue;
        }
        let m = match e.metadata() {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => {
                part.at_least |= counts || left_out;
                continue;
            }
        };
        let counts = counts || left_out || by_meta.is_some_and(|(r, _)| r.by_meta(&m).is_some());
        if m.is_dir() && !m.is_symlink() {
            let path = e.path();
            let known = key(&path);
            if except_here && shared.except.contains(&*known) {
                continue;
            }
            let how = match job.how {
                _ if near && shared.places.contains(&*known) => How::Index,
                How::Towards if !shared.ways.contains(&*known) => continue,
                How::Index if counts => How::Count,
                how => how,
            };
            // With an indexed place in it, not all of that is to be counted.
            let closed = e.closed().filter(|_| !shared.ways.contains(&*known));
            // Listing a cloud folder can fetch it.
            if m.attributes() & crate::list::RECALL != 0 || job.node.depth >= DEEPEST {
                part.at_least |= how == How::Count;
                continue;
            }
            found.push(Job {
                how,
                node: Arc::new(Node {
                    parent: Some(job.node.clone()),
                    name: name.into(),
                    depth: job.node.depth + 1,
                    left: AtomicUsize::new(1),
                    sum: Mutex::default(),
                }),
                path,
                at: match e.in_table() {
                    Some(t) => At::table(Some(t)),
                    None => at.clone(),
                },
                closed,
            });
            continue;
        }
        if !counts {
            continue;
        }
        let bytes = match m.linked() {
            Some(id) if !shared.links.lock().unwrap().insert(id) => 0,
            _ => m.allocated(),
        };
        let mut one = Sums {
            bytes,
            files: 1,
            ..Sums::default()
        };
        one.kinds[(opt.kind)(&name).min(KINDS - 1)] = bytes;
        part.sums.add(&one);
        let full = largest.len() >= opt.largest;
        if bytes > 0 && (!full || largest.peek().is_some_and(|l| l.0.bytes < bytes)) {
            if full {
                largest.pop();
            }
            let path = e.path();
            largest.push(std::cmp::Reverse(MeasuredFile { bytes, path }));
        }
    }
    if let Some(p) = &opt.progress {
        p.fetch_add(seen, Relaxed);
    }
    Ok(())
}

/// `node` was listed, or one in it is done: when nothing is left of it, it goes into the one
/// above, and so on up.
fn done(mut node: Arc<Node>, shared: &Shared) {
    while node.left.fetch_sub(1, std::sync::atomic::Ordering::AcqRel) == 1 {
        let part = std::mem::take(&mut *node.sum.lock().unwrap());
        let Some(up) = node.parent.clone() else {
            let name = node.name.clone();
            shared.kept.lock().unwrap().push(Kept { name, part });
            return;
        };
        let mut above = up.sum.lock().unwrap();
        above.sums.add(&part.sums);
        above.at_least |= part.at_least;
        // A closed one is kept however small, with those it lies in: the index says of it that
        // something is missing.
        let keep = part.closed || !part.within.is_empty();
        if keep || part.sums.bytes >= shared.opt.fold_under {
            let mut kept = shared.kept.lock().unwrap();
            above.within.push(kept.len() as u32);
            let name = node.name.clone();
            kept.push(Kept { name, part });
        } else {
            above.folded += 1 + part.folded;
        }
        drop(above);
        node = up;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(dir: &Path, files: &[(&str, usize)]) {
        for (path, size) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![1; *size]).unwrap();
        }
    }

    fn exact() -> MeasureOptions {
        MeasureOptions {
            fold_under: 0,
            kind: |n| n.to_string_lossy().ends_with(".mkv") as usize,
            ..Default::default()
        }
    }

    fn go(top: &Path, opt: &MeasureOptions) -> Measure {
        measure(top, opt).unwrap().unwrap()
    }

    /// Each folder's path below the measured one, its bytes and its files.
    fn flat(m: &Measure) -> Vec<(String, u64, u64)> {
        let mut paths: Vec<PathBuf> = Vec::new();
        for (i, f) in m.folders.iter().enumerate() {
            let p = match i {
                0 => PathBuf::new(),
                _ => paths[f.parent as usize].join(&f.name),
            };
            paths.push(p);
        }
        let of = |(p, f): (&PathBuf, &MeasuredFolder)| {
            let p = p.to_string_lossy().replace('\\', "/");
            (p, f.sums.bytes, f.sums.files)
        };
        paths.iter().zip(&m.folders).map(of).collect()
    }

    /// What std says each file takes, added up.
    fn by_std(dir: &Path) -> (u64, u64) {
        let mut sum = (0, 0);
        for e in std::fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let m = e.metadata().unwrap();
            let (b, n) = match m.is_dir() {
                true => by_std(&e.path()),
                false => (EntryMeta::allocated(&m), 1),
            };
            sum = (sum.0 + b, sum.1 + n);
        }
        sum
    }

    /// `dir` measured beside an index of `places`.
    fn beside(dir: &Path, places: &[&str], settings: IndexSettings, outside: bool) -> Measure {
        let places = places.iter().map(|p| dir.join(p)).collect();
        let skip = vec![dir.join("home/u/own")];
        go(
            dir,
            &MeasureOptions {
                beside: Some(Indexed {
                    places,
                    settings,
                    skip,
                }),
                outside,
                ..exact()
            },
        )
    }

    const HOME: &[(&str, usize)] = &[
        ("home/u/a.txt", 10_000),
        ("home/u/app/main.js", 10_000),
        ("home/u/app/node_modules/x/x.js", 20_000),
        ("home/u/app/.git/pack", 40_000),
        ("home/u/own/index", 5_000),
        ("home/u/left/b", 50_000),
        ("home/u/left/but/c", 10_000),
        ("home/u/left/but/.git/d", 6_000),
        ("home/else/e", 70_000),
        ("sys/f", 80_000),
    ];

    fn some(m: &Measure) -> Vec<(String, u64)> {
        let mut v = flat(m);
        v.retain(|f| f.1 > 0);
        v.sort();
        v.into_iter()
            .map(|f| (f.0.replace('\\', "/"), f.2))
            .collect()
    }

    fn files(want: &[(&str, u64)]) -> Vec<(String, u64)> {
        want.iter().map(|w| (w.0.to_string(), w.1)).collect()
    }

    #[test]
    fn beside_an_index_only_what_it_leaves_out_counts() {
        let d = testkit::TempDir::new();
        let dir = crate::path::normalise(d.path()).unwrap();
        write(&dir, HOME);
        let place = |p: &str, index| crate::Place {
            path: dir.join(p),
            index,
        };
        let settings = IndexSettings {
            places: vec![
                place("home/u", true),
                place("home/u/left", false),
                place("home/u/left/but", true),
            ],
            ..IndexSettings::default()
        };
        let within = [
            ("home/u", 5),
            ("home/u/app", 2),
            ("home/u/app/.git", 1),
            ("home/u/app/node_modules", 1),
            ("home/u/app/node_modules/x", 1),
            ("home/u/left", 2),
            ("home/u/left/but", 1),
            ("home/u/left/but/.git", 1),
            ("home/u/own", 1),
        ];
        let m = beside(&dir, &["home/u"], settings.clone(), false);
        let mut want = files(&[("", 5), ("home", 5)]);
        want.extend(files(&within));
        assert_eq!(some(&m), want);

        let m = beside(&dir, &["home/u"], settings.clone(), true);
        let mut want = files(&[("", 7), ("home", 6), ("home/else", 1)]);
        want.extend(files(&within));
        want.extend(files(&[("sys", 1)]));
        assert_eq!(some(&m), want);

        // All of it is indexed: what is outside of nothing is nothing.
        for outside in [false, true] {
            let m = beside(&dir, &[""], IndexSettings::default(), outside);
            assert_eq!(m.folders[0].sums.files, 4);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_second_mount_of_the_disk_is_gone_into_where_it_is_indexed() {
        let info = "\
22 1 0:40 /@ / rw - btrfs /dev/sda2 rw
23 22 0:21 / /proc rw - proc proc rw
26 22 0:40 /@home /home rw - btrfs /dev/sda2 rw
27 22 0:40 /@snap /snapshots rw - btrfs /dev/sda2 rw
28 22 8:33 / /home/u/disk rw - ext4 /dev/sdc1 rw
29 22 0:40 /@/data /srv rw - btrfs /dev/sda2 rw
";
        let among = |top: &str, places: &[&str], left_out: &[&str], outside| {
            let beside = Indexed {
                places: places.iter().map(PathBuf::from).collect(),
                settings: IndexSettings {
                    places: left_out
                        .iter()
                        .map(|p| crate::Place {
                            path: p.into(),
                            index: false,
                        })
                        .collect(),
                    ..IndexSettings::default()
                },
                skip: vec![],
            };
            let rules = rules_of(&beside);
            let opt = MeasureOptions {
                beside: Some(beside),
                outside,
                ..exact()
            };
            let mut v = others(
                oskit::mounts::parse(info.as_bytes()),
                Path::new(top),
                &opt,
                Some(&rules),
            );
            v.retain(|p| p != Path::new("/"));
            v.sort();
            v
        };
        let all = ["/home", "/home/u/disk", "/proc", "/snapshots", "/srv"].map(PathBuf::from);
        assert_eq!(among("/", &["/home/u"], &[], true), all[1..]);
        assert_eq!(among("/", &["/"], &[], false), all[1..3]);
        // Left out, its files are not wanted: they are those of `/` once more.
        assert_eq!(among("/", &["/"], &["/snapshots"], false), all[1..4]);
        assert_eq!(among("/", &["/opt"], &[], true), all);
        // A folder of `/` at another path is counted where it is.
        assert_eq!(among("/", &["/srv/x"], &[], true), all);
        assert_eq!(among("/", &["/srv/x"], &[], false), all[..4]);
        assert_eq!(among("/home/u/disk", &["/home/u"], &[], true)[0], all[0]);
    }

    /// What a measure counts and what the walk indexes are all there is, and nothing twice.
    #[test]
    fn the_index_and_the_measure_beside_it_are_all_there_is() {
        let d = testkit::TempDir::new();
        let dir = crate::path::normalise(d.path()).unwrap();
        write(&dir, HOME);
        write(
            &dir,
            &[("home/u/.hidden/x", 9_000), ("home/u/Thumbs.db", 9_000)],
        );
        for skip_hidden in [false, true] {
            let settings = IndexSettings {
                skip_hidden,
                places: vec![
                    crate::Place::leave_out(dir.join("home/u/left")),
                    crate::Place::index(dir.join("home/u/left/but")),
                ],
                ..IndexSettings::default()
            };
            let walked = crate::walk(
                &[dir.join("home/u")],
                &crate::WalkOptions {
                    settings: settings.clone(),
                    skip: vec![dir.join("home/u/own")],
                    ..Default::default()
                },
            )
            .unwrap();
            let m = beside(&dir, &["home/u"], settings, false);
            let all = go(&dir.join("home/u"), &exact());
            let indexed = walked.inputs().iter().filter(|e| !e.is_dir).count() as u64;
            assert_eq!(indexed + m.folders[0].sums.files, all.folders[0].sums.files);
        }
    }

    /// Of a drive read by its own table: a folder that is not the person's to list is its sums,
    /// a file with several names counts once, and only what is not there after all is missing.
    #[test]
    fn from_a_table_closed_folders_are_their_sums() {
        let d = testkit::TempDir::new();
        let dir = crate::path::normalise(d.path()).unwrap();
        write(&dir, &[("listed/x", 0), ("home/listed/x", 0)]);
        let file = |name: &str, size, file| mft::Entry {
            name: mft::Name::Text(name.into()),
            attributes: 0,
            link: false,
            ask: false,
            size,
            modified: 0,
            created: 0,
            accessed: 0,
            folder: None,
            file,
            closed: None,
        };
        let folder = |name: &str, folder, closed: Option<(u64, u64)>| mft::Entry {
            attributes: 0x10,
            folder,
            closed: closed.map(|(bytes, files)| Within { bytes, files }),
            ..file(name, 0, None)
        };
        let measured = |beside: Option<Indexed>, gone: bool, fold_under| {
            let mut home = vec![
                file("indexed.mkv", 50, None),
                folder("listed", None, None),
                folder("theirs", None, Some((3000, 30))),
            ];
            if gone {
                home.push(folder("gone", None, None));
            }
            let all = [
                (
                    0,
                    vec![
                        folder("home", Some(1), None),
                        folder("sys", Some(2), None),
                        folder("listed", None, None),
                        file("film.mkv", 100, None),
                        file("twice", 7, Some(9)),
                    ],
                ),
                (1, home),
                (
                    2,
                    vec![
                        folder("closed", None, Some((2000, 20))),
                        folder("on the way", None, Some((9000, 90))),
                        file("twice too", 7, Some(9)),
                    ],
                ),
            ];
            let mut table = mft::Table::default();
            table.add(mft::chunk_of(Want::Space, &all)).unwrap();
            let opt = MeasureOptions {
                beside,
                fold_under,
                ..exact()
            };
            let tables = Tables::of([(table, vec![(dir.clone(), 0)])]);
            let m = measure_from(&dir, &opt, tables).unwrap().unwrap();
            assert!(m.from_table);
            m
        };
        let of = |m: &Measure, path: &str| {
            let i = flat(m).iter().position(|f| f.0 == path);
            let f = &m.folders[i.unwrap_or_else(|| panic!("no {path}"))];
            (f.sums.bytes, f.sums.files, f.closed, f.at_least)
        };
        let m = measured(None, false, 1 << 20);
        assert_eq!(of(&m, ""), (14_157, 146, false, false));
        assert_eq!(of(&m, "sys/closed"), (2000, 20, true, false));
        assert_eq!(m.folders[0].sums.kinds[..2], [14_007, 150]);

        // Beside an index, which has what it may list. Of a folder with a place in it, the
        // place is not to be counted, and how much that is nobody says.
        let indexed = |places: &[&str]| Indexed {
            places: places.iter().map(|p| dir.join(p)).collect(),
            settings: IndexSettings::default(),
            skip: vec![],
        };
        let m = measured(Some(indexed(&["home"])), false, 0);
        assert_eq!(of(&m, "home"), (3000, 30, false, false));
        assert_eq!(of(&m, ""), (14_107, 144, false, false));
        let m = measured(Some(indexed(&["sys/on the way/mine"])), false, 0);
        assert_eq!(of(&m, "sys/on the way"), (0, 0, false, true));
        assert_eq!(of(&m, "sys/closed"), (2000, 20, true, false));
        // What cannot be listed for another reason is missing, in the index as well.
        for beside in [None, Some(indexed(&["home"]))] {
            let m = measured(beside, true, 0);
            assert!(of(&m, "home").3);
        }
    }

    #[test]
    fn sums_of_a_damaged_drive_stop_at_the_most_there_is() {
        let most = Sums {
            bytes: u64::MAX,
            files: 1,
            kinds: [u64::MAX; KINDS],
        };
        let mut sums = most;
        sums.add(&most);
        assert_eq!(sums, Sums { files: 2, ..most });
    }

    #[test]
    fn it_adds_up_what_std_adds_up() {
        let d = testkit::TempDir::new();
        for i in 0..400 {
            let path = format!("{}/{}/{}/f{i}.txt", i % 3, i % 7, i % 11);
            write(d.path(), &[(&path, i * 37)]);
        }
        for threads in [1, 8] {
            let opt = MeasureOptions { threads, ..exact() };
            let m = go(d.path(), &opt);
            assert_eq!(m.folders.len(), 1 + 3 + 21 + 231);
            assert_eq!(m.folders[0].sums.files, 400);
            for (path, bytes, files) in flat(&m) {
                if cfg!(unix) {
                    assert_eq!((bytes, files), by_std(&d.path().join(path)));
                }
            }
            // Each before those in it, and the larger of two in one folder first.
            for (i, f) in m.folders.iter().enumerate().skip(1) {
                assert!((f.parent as usize) < i);
            }
            let top: Vec<u64> = m.folders[1..]
                .iter()
                .filter(|f| f.parent == 0)
                .map(|f| f.sums.bytes)
                .collect();
            assert!(top.is_sorted_by(|a, b| a >= b));
        }
    }

    #[test]
    fn a_small_folder_is_counted_above_and_not_kept() {
        let d = testkit::TempDir::new();
        write(
            d.path(),
            &[
                ("big/a.mkv", 300_000),
                ("big/small/deep/b", 5_000),
                ("tiny/c", 10_000),
            ],
        );
        let opt = MeasureOptions {
            fold_under: 100_000,
            largest: 2,
            ..exact()
        };
        let m = go(d.path(), &opt);
        let names: Vec<_> = flat(&m).into_iter().map(|f| (f.0, f.2)).collect();
        assert_eq!(names, [("".into(), 3), ("big".into(), 2)]);
        assert_eq!((m.folders[0].folded, m.folders[1].folded), (1, 2));
        let largest: Vec<_> = m.largest.iter().map(|f| f.path.clone()).collect();
        assert_eq!(
            largest,
            [d.path().join("big/a.mkv"), d.path().join("tiny/c")]
        );
        let s = m.folders[0].sums;
        assert_eq!(s.kinds[0] + s.kinds[1], s.bytes);
        assert_eq!(s.kinds[1], m.largest[0].bytes);
    }

    #[test]
    fn what_is_counted_elsewhere_is_left_out() {
        let d = testkit::TempDir::new();
        write(d.path(), &[("in/home/a", 9_000), ("in/b", 1), ("c", 1)]);
        let opt = MeasureOptions {
            except: [d.path().join("in/home"), d.path().to_path_buf()].into(),
            ..exact()
        };
        assert_eq!(go(d.path(), &opt).folders[0].sums.files, 2);
        // The measured one itself, all the same.
        assert_eq!(go(&d.path().join("in/home"), &opt).folders[0].sums.files, 1);
    }

    #[cfg(unix)]
    #[test]
    fn a_second_name_takes_nothing_and_a_link_is_not_followed() {
        let d = testkit::TempDir::new();
        write(d.path(), &[("a/f", 50_000), ("b/g", 1)]);
        std::fs::hard_link(d.path().join("a/f"), d.path().join("b/f")).unwrap();
        std::os::unix::fs::symlink(d.path().join("a"), d.path().join("b/way")).unwrap();
        let m = go(d.path(), &exact());
        let once = go(&d.path().join("a"), &exact()).folders[0].sums.bytes;
        assert!(once >= 50_000);
        let rest = go(&d.path().join("b"), &exact()).folders[0].sums;
        assert_eq!(rest.files, 3);
        assert_eq!(m.folders[0].sums.bytes, rest.bytes);
    }

    #[cfg(windows)]
    #[test]
    fn a_second_name_takes_nothing_below_windows_own_folder() {
        let d = testkit::TempDir::new();
        write(d.path(), &[("a/f", 50_000)]);
        std::fs::create_dir(d.path().join("b")).unwrap();
        std::fs::hard_link(d.path().join("a/f"), d.path().join("b/f")).unwrap();
        let once = go(&d.path().join("a"), &exact()).folders[0].sums.bytes;
        assert!(once >= 50_000);
        assert_eq!(go(d.path(), &exact()).folders[0].sums.bytes, 2 * once);
        // `SystemRoot` need not be written as the disk has it.
        for below in [d.path().to_path_buf(), shouted(d.path())] {
            let opt = MeasureOptions {
                links_below: Some(below),
                ..exact()
            };
            assert_eq!(go(d.path(), &opt).folders[0].sums.bytes, once);
        }
    }

    #[cfg(windows)]
    fn shouted(path: &Path) -> PathBuf {
        path.as_os_str().to_ascii_uppercase().into()
    }

    #[cfg(windows)]
    #[test]
    fn what_is_left_out_is_known_in_any_case() {
        let d = testkit::TempDir::new();
        write(d.path(), &[("$RECYCLE.BIN/a", 9_000), ("in/b", 1)]);
        let opt = MeasureOptions {
            except: [d.path().join("$Recycle.Bin")].into(),
            ..exact()
        };
        assert_eq!(go(d.path(), &opt).folders[0].sums.files, 1);
        assert_eq!(go(&shouted(d.path()), &opt).folders[0].sums.files, 1);
    }

    #[cfg(unix)]
    #[test]
    fn what_cannot_be_read_makes_it_at_least() {
        use std::os::unix::fs::PermissionsExt;
        let d = testkit::TempDir::new();
        write(d.path(), &[("a/shut/f", 1), ("b/g", 1)]);
        let shut = d.path().join("a/shut");
        std::fs::set_permissions(&shut, PermissionsExt::from_mode(0o000)).unwrap();
        // The administrator reads it all the same.
        let shuts = std::fs::read_dir(&shut).is_err();
        let m = go(d.path(), &exact());
        std::fs::set_permissions(&shut, PermissionsExt::from_mode(0o755)).unwrap();
        for f in &m.folders {
            assert_eq!(f.at_least, shuts && f.name != Path::new("b"));
        }
        assert!(measure(&d.path().join("none"), &exact()).is_err());
    }

    #[test]
    fn it_can_be_stopped() {
        let d = testkit::TempDir::new();
        write(d.path(), &[("a/b", 1)]);
        let opt = MeasureOptions {
            cancel: Some(Arc::new(AtomicBool::new(true))),
            ..exact()
        };
        assert_eq!(measure(d.path(), &opt).unwrap(), None);
    }
}
