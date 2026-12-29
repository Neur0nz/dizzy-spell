//! The first index, built and saved while the walk still runs.

use super::options::WalkOptions;
use super::plan::{plan, Plan};
use super::pool::{run, Hook, Job, Out, Walk};
use super::seen::Seen;
use super::walked::{with_attrs, NONE};
use super::whole_walk;
use crate::list::{Child, Rules};
use index_core::{
    AttrSet, BuildError, BuildOptions, FirstIndex, FirstTotals, FolderId, Snapshot, ROOT,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};

/// How a walk builds its first index (`Watcher::walk_first`, `walk_staged`): what it may hold
/// in memory, and what it is finished as.
#[derive(Clone, Debug)]
pub struct FirstOptions {
    pub build: BuildOptions,
    /// Bytes of gathered entries a first index holds in RAM before it moves them to a spill
    /// file: the budget's build grant under a memory limit (`Budget::build_grant`),
    /// `index_core::SPILL_OVER` without one.
    pub spill_over: usize,
    /// Bytes of names past which a first index holds its names compressed before it builds
    /// the rest of each snapshot (`FirstIndex::compress_names_over`): the memory limit when
    /// the save would compress them anyway (`NamePlace::first_build_over`), else `None`.
    pub names_over: Option<u64>,
    /// Names' bytes, as held, past which a first index puts the rows of each snapshot in
    /// scratch files as it builds them, read through the pager
    /// (`FirstIndex::page_rows_over`): the memory limit when the save would page them anyway
    /// (`RowPlace::first_build_over`), else `None`.
    pub rows_over: Option<(u64, index_core::Pager)>,
    /// Where a first index too large for its memory limit is saved as it is built
    /// (`FirstIndex::save`), rather than built whole as a last snapshot: `None` to always
    /// build it.
    pub save_first: Option<SaveFirst>,
    /// How a first index ends, and whether its walk goes on (`Ending`): `None` ends it as
    /// `save_first` says, and never stops it.
    pub ending: Option<Arc<dyn Ending>>,
    /// Where a first index goes when `ending` says `End::Tiny`.
    pub tiny_first: Option<TinyOut>,
    /// A folder on a disk for the first index's spill file and the scratch files of its build
    /// and save, used instead of the system's temporary folder when that is held in memory
    /// (`in_memory_fs`): there a spill file would keep in RAM what it moves out of it, and
    /// without swap the kernel could not take it back. The engine gives the folder the index
    /// is saved in. `None` keeps the temporary folder whatever it is.
    pub scratch_on_disk: Option<PathBuf>,
    /// Set once every folder is listed: what is left is to build the index, and save it.
    pub all_listed: Option<Arc<AtomicBool>>,
}

impl Default for FirstOptions {
    fn default() -> FirstOptions {
        FirstOptions {
            build: BuildOptions::default(),
            spill_over: index_core::SPILL_OVER,
            names_over: None,
            rows_over: None,
            save_first: None,
            ending: None,
            tiny_first: None,
            scratch_on_disk: None,
            all_listed: None,
        }
    }
}

impl FirstOptions {
    /// Where a first index's spill and scratch files go.
    pub fn scratch(&self) -> PathBuf {
        scratch_dir(
            std::env::temp_dir(),
            self.scratch_on_disk.as_deref(),
            crate::polite::in_memory_fs,
            crate::space::free_space,
        )
    }
}

/// Free space on the temporary folder's drive past which it takes a first index's scratch
/// files whatever the other drive has: enough for some 400M entries' (45 B each spilled, and
/// up to 75 B while saving).
const AMPLE: u64 = 50 << 30;

/// Where a first index's spill and scratch files go: the system's temporary folder `temp`,
/// unless `on_disk` is given and `temp` is held in memory (`in_memory(temp)`), or is on a
/// drive short of space that has less of it than `on_disk`'s: the index may have been moved to
/// another drive because of that.
pub(crate) fn scratch_dir(
    temp: PathBuf,
    on_disk: Option<&Path>,
    in_memory: impl Fn(&Path) -> bool,
    free: impl Fn(&Path) -> Option<u64>,
) -> PathBuf {
    let short =
        |d: &Path| matches!((free(&temp), free(d)), (Some(t), Some(d)) if t < AMPLE && t < d);
    match on_disk {
        Some(d) if in_memory(&temp) || short(d) => d.to_path_buf(),
        _ => temp,
    }
}

/// About the most bytes per entry a first index's last snapshot holds while it is built,
/// stages left out: measured 106 at 20M and 73 at 50M NAS-like entries, with the names
/// compressed and the rows paged as under a limit.
pub const BUILD_BYTES_PER_ENTRY: u64 = 128;

/// A first index saved as it is built once its build would pass `limit`
/// (`FirstOptions::save_first`). Such a walk takes no stage that would pass it either.
#[derive(Clone)]
pub struct SaveFirst {
    /// The store's folder, the identity it is saved under, and its options.
    pub dir: PathBuf,
    pub identity: Vec<u8>,
    pub store: index_core::StoreOptions,
    /// The memory limit, in bytes, and the bytes per entry a build is taken to hold
    /// (`BUILD_BYTES_PER_ENTRY`; tests set more to save small walks).
    pub limit: u64,
    pub per_entry: u64,
    /// The most bytes any one step of the save holds besides the folders
    /// (`FirstIndex::save`): the budget's build grant.
    pub grant: usize,
    /// The store saved and opened, when the walk saved: the snapshot the walk returns is then
    /// that store's, with the walk's listed times.
    pub saved: Arc<Mutex<Option<index_core::Store>>>,
}

impl SaveFirst {
    /// Whether a first index of `entries` entries is saved rather than built.
    pub fn saves(&self, entries: usize) -> bool {
        (entries as u64).saturating_mul(self.per_entry) > self.limit
    }
}

/// How a first index is finished.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// Written as the tiny file `FirstOptions::tiny_first`.
    Tiny,
    /// Saved as it is built, as `FirstOptions::save_first` says.
    Save,
    /// Built in memory.
    Build,
    /// Not at all: the walk fails with this reason (`BuildError::NoRoom`).
    Stop(String),
}

/// Chooses how a first index ends from what the walk found, since nothing says how large a
/// tree is before it is walked. An end that fails (a full drive) is not the end of the walk's
/// work: the index is still whole, and another end is asked for.
pub trait Ending: Send + Sync + std::fmt::Debug {
    /// The walk is over and found `t`; the ends in `failed` were tried and failed, each with
    /// why. Never one of them again.
    fn end(&self, t: &FirstTotals, failed: &[(End, String)]) -> End;

    /// Asked every now and then as the walk goes: why it should stop here, if it should.
    fn stop(&self, t: &FirstTotals) -> Option<String>;
}

/// What a walk of a first index made (`Watcher::walk_first`).
pub enum First {
    Index(Box<Snapshot>),
    Tiny(index_core::TinyWritten),
}

/// Entries between two questions to `Ending::stop`.
const ASK_EVERY: usize = 1 << 18;

impl std::fmt::Debug for SaveFirst {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SaveFirst")
            .field("dir", &self.dir)
            .field("limit", &self.limit)
            .field("grant", &self.grant)
            .finish_non_exhaustive()
    }
}

/// One folder's listing on its way to a staged consumer: each child with the number of its
/// folder, when the walk goes into it.
struct Listed {
    folder: u32,
    children: Vec<(Child, Option<u32>)>,
    /// The time to keep as listed (`Seen`).
    kept: Option<i64>,
}

/// A worker's listings go to the consumer a batch at a time (`Out::batch_done`), not one
/// message (and one wake-up of the consumer) per folder.
struct Sending {
    tx: Option<Sender<Vec<Listed>>>,
    held: Vec<Listed>,
}

impl Out for Sending {
    fn listed(
        &mut self,
        job: &Job,
        children: Vec<Child>,
        kept: Option<i64>,
        next: &AtomicU32,
        jobs: &mut Vec<Job>,
        _bases: &[Option<u32>],
    ) {
        let children = children
            .into_iter()
            .map(|mut c| {
                // The open parent goes with the job, not to the consumer.
                let at = std::mem::take(&mut c.at);
                let n = c.descend.then(|| {
                    let f = next.fetch_add(1, Relaxed);
                    jobs.push(Job {
                        folder: f,
                        path: job.path.join(&c.name),
                        modified: Some(c.meta.modified),
                        base: NONE,
                        at,
                    });
                    f
                });
                (c, n)
            })
            .collect();
        self.held.push(Listed {
            folder: job.folder,
            children,
            kept,
        });
    }
    fn unreadable(&mut self, _job: &Job, _cut_short: bool) {}
    fn batch_done(&mut self) {
        // Sent before this batch's children become jobs, so a staged consumer always
        // receives a folder's listing before any of its children's. The consumer ends only
        // after every worker has; a send cannot fail before that.
        if let (Some(tx), false) = (&self.tx, self.held.is_empty()) {
            let _ = tx.send(std::mem::take(&mut self.held));
        }
    }
    fn done(&mut self) {
        self.batch_done();
        // The consumer reads until every worker's sender is gone.
        self.tx = None;
    }
}

/// Walk the roots into a first index, building a snapshot of what was found so far whenever a
/// stage is due and handing it to `on_stage` (if any), so that search works while the walk
/// runs. Then end it as `to.ending` says, trying another end while one fails. Returns the
/// snapshot of everything, to start the writer from, or what the tiny file written holds.
pub(crate) fn walk_first_normalised(
    roots: Vec<PathBuf>,
    rules: &Rules,
    opt: &WalkOptions,
    hook: Option<Hook<'_>>,
    seen: Option<&Seen<'_>>,
    to: &FirstOptions,
    on_stage: Option<&mut dyn FnMut(Snapshot)>,
) -> Result<First, BuildError> {
    let (mut first, kept, attrs) = walk_first(roots, rules, opt, hook, seen, to, on_stage)?;
    let build = &with_attrs(&to.build, attrs);
    let with_times = |mut s: Snapshot| {
        for &(id, t) in &kept {
            s.set_listed(id, Some(t));
        }
        First::Index(Box::new(s))
    };
    let mut failed: Vec<(End, String)> = Vec::new();
    loop {
        let totals = first.totals();
        let end = match &to.ending {
            Some(e) => e.end(&totals, &failed),
            None if failed.is_empty()
                && to.save_first.as_ref().is_some_and(|s| s.saves(first.len())) =>
            {
                End::Save
            }
            None => End::Build,
        };
        let why = match (&end, &to.tiny_first, &to.save_first) {
            (End::Tiny, Some(out), _) => {
                // Listed times are not kept (the first rescan of a share lists it again).
                match first.write_tiny_marked(
                    build.attrs,
                    out.source,
                    &out.identity,
                    out.mark.as_deref(),
                    &out.dir,
                    &out.name,
                    out.grant,
                ) {
                    Ok(w) => return Ok(First::Tiny(w)),
                    Err(e) => e.to_string(),
                }
            }
            (End::Save, _, Some(s)) => {
                match first.save(&s.dir, &s.identity, build, s.store, s.grant) {
                    Ok(()) => match index_core::Store::open(&s.dir, &s.identity, s.store) {
                        Ok((store, snap)) => {
                            *s.saved.lock().unwrap_or_else(|e| e.into_inner()) = Some(store);
                            return Ok(with_times(Arc::unwrap_or_clone(snap)));
                        }
                        Err(e) => e.to_string(),
                    },
                    // A scratch file that could not be written, or more names than a store
                    // holds, may still end another way; entries no index takes cannot.
                    Err(index_core::SaveError::Build(
                        e @ (BuildError::Scratch(_) | BuildError::TooLarge),
                    )) => e.to_string(),
                    Err(index_core::SaveError::Build(e)) => return Err(e),
                    Err(e) => e.to_string(),
                }
            }
            (End::Stop(why), ..) => return Err(BuildError::NoRoom(why.clone())),
            // Built in memory, for the caller to save as usual.
            (End::Build, ..) => return first.snapshot(build).map(with_times),
            _ => "nothing says where to".into(),
        };
        if failed.iter().any(|(e, _)| *e == end) {
            // Asked for again: a chooser that will not choose otherwise.
            return Err(BuildError::Scratch(why));
        }
        failed.push((end, why));
    }
}

/// Where a walk writes its first index as a tiny file (`FirstOptions::tiny_first`).
#[derive(Clone, Debug)]
pub struct TinyOut {
    pub dir: PathBuf,
    pub name: String,
    /// Recorded in the file (`Tiny::source`, `Tiny::identity`).
    pub source: u64,
    pub identity: Vec<u8>,
    /// What the write may hold besides the first index.
    pub grant: usize,
    /// Where the change journal stood before the walk began, recorded in the file
    /// (`Tiny::mark`); `Watcher::walk_first` sets its own.
    pub mark: Option<Vec<u8>>,
}

/// What `walk_first` found: the first index, the listed times to keep, and the attributes the
/// walk read.
type FirstWalk = (FirstIndex, Vec<(FolderId, i64)>, AttrSet);

/// The walk of `walk_first_normalised`; stages only with `on_stage`.
fn walk_first(
    roots: Vec<PathBuf>,
    rules: &Rules,
    opt: &WalkOptions,
    hook: Option<Hook<'_>>,
    seen: Option<&Seen<'_>>,
    to: &FirstOptions,
    mut on_stage: Option<&mut dyn FnMut(Snapshot)>,
) -> Result<FirstWalk, BuildError> {
    // Set when the first index gives up, so that the walk does not go on for nothing.
    let gave_up = opt.cancel.clone().unwrap_or_default();
    let opt = &WalkOptions {
        cancel: Some(gave_up.clone()),
        ..opt.clone()
    };
    let Plan {
        chain,
        folders,
        jobs,
        unreachable: _,
    } = plan(&roots, rules, opt);
    // The first index keeps what the walk reads, as `Walked::build` does.
    let build = &with_attrs(&to.build, rules.wanted);
    // Past its allowance (`spill_over`) the first index moves what it has sealed to a spill
    // file, so that a walk of tens of millions of entries does not hold them all; small walks
    // never spill.
    let mut first = FirstIndex::spilling(to.scratch(), to.spill_over);
    first.compress_names_over(to.names_over);
    if let Some((over, pager)) = &to.rows_over {
        first.page_rows_over(Some(*over), pager);
    }
    // Walk folder number -> first index folder ID.
    let mut ids: Vec<FolderId> = vec![ROOT; folders.len()];
    let folder_of: HashMap<u32, usize> = folders
        .iter()
        .enumerate()
        .filter(|(_, f)| f.entry != NONE)
        .map(|(i, f)| (f.entry, i))
        .collect();
    for (i, r) in chain.recs.iter().enumerate() {
        let name = &chain.names[r.name_at..r.name_at + r.name_len as usize];
        let parent = ids[r.folder as usize];
        let extra = chain.extras.get(i);
        if r.is_dir {
            if let Ok(id) = first.add_folder_with(parent, name, r.modified, &extra) {
                ids[folder_of[&(i as u32)]] = id;
            }
        } else {
            let _ = first.add_file_with(parent, name, r.size, r.modified, &extra);
        }
    }
    let next = AtomicU32::new(folders.len() as u32);
    let (tx, rx) = channel::<Vec<Listed>>();
    // First index folder ID and time, for each folder listed with a time to keep: set on the
    // last snapshot, the one a writer starts from.
    let mut kept: Vec<(FolderId, i64)> = Vec::new();
    let make = move || Sending {
        tx: Some(tx.clone()),
        held: Vec::new(),
    };
    let mut ask_at = ASK_EVERY;
    let (_, result) = run(
        Walk {
            rest: None,
            roots: &roots,
            rules,
            opt,
            hook,
            seen,
            next: &next,
        },
        jobs,
        make,
        || {
            for l in rx.into_iter().flatten() {
                let parent = ids[l.folder as usize];
                if let Some(t) = l.kept.filter(|_| parent != ROOT) {
                    kept.push((parent, t));
                }
                for (c, n) in l.children {
                    let name = c.name.as_encoded_bytes();
                    let m = &c.meta;
                    if m.is_dir {
                        if let Ok(id) = first.add_folder_with(parent, name, m.modified, &m.extra) {
                            if let Some(n) = n {
                                let n = n as usize;
                                if ids.len() <= n {
                                    ids.resize(n + 1, ROOT);
                                }
                                ids[n] = id;
                            }
                        }
                    } else {
                        let _ = first.add_file_with(parent, name, m.size, m.modified, &m.extra);
                    }
                }
                if first.len() >= ask_at {
                    ask_at = first.len() + ASK_EVERY;
                    let why = to.ending.as_ref().and_then(|e| e.stop(&first.totals()));
                    if let Some(why) = why {
                        gave_up.store(true, Relaxed);
                        return Err(BuildError::NoRoom(why));
                    }
                }
                if let Some(on_stage) = on_stage.as_mut() {
                    // A stage past the limit would be a build of the kind the save avoids.
                    let saving = to.save_first.as_ref().is_some_and(|s| s.saves(first.len()));
                    if first.stage_due() && !saving {
                        match first.snapshot(build) {
                            Ok(s) => on_stage(s),
                            Err(e) => {
                                gave_up.store(true, Relaxed);
                                return Err(e);
                            }
                        }
                    }
                }
            }
            Ok(())
        },
    );
    if let Some(f) = &to.all_listed {
        f.store(true, Relaxed);
    }
    result?;
    Ok((first, kept, rules.wanted))
}

/// A caller that wants a snapshot asked for a tiny file.
pub(crate) fn tiny_unasked() -> BuildError {
    BuildError::Scratch("written as a tiny file; walk with `walk_first`".into())
}

/// Walk the roots into a first index, without watching: see `Watcher::walk_staged`.
pub fn walk_staged(
    roots: &[PathBuf],
    opt: &WalkOptions,
    to: &FirstOptions,
    on_stage: &mut dyn FnMut(Snapshot),
) -> Result<Snapshot, crate::Error> {
    let (rules, roots) = whole_walk(roots, opt)?;
    match walk_first_normalised(roots, &rules, opt, None, None, to, Some(on_stage))? {
        First::Index(s) => Ok(*s),
        First::Tiny(_) => Err(tiny_unasked().into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_moves_to_the_disk_folder_only_when_the_temporary_folder_is_in_memory() {
        let temp = PathBuf::from("/tmp");
        let disk = Path::new("/var/lib/dizzy/index");
        assert_eq!(
            scratch_dir(temp.clone(), Some(disk), |_| true, |_| None),
            disk
        );
        assert_eq!(
            scratch_dir(temp.clone(), Some(disk), |_| false, |_| None),
            temp
        );
        assert_eq!(scratch_dir(temp.clone(), None, |_| true, |_| None), temp);
        assert_eq!(scratch_dir(temp.clone(), None, |_| false, |_| None), temp);
    }

    #[test]
    fn scratch_moves_to_the_index_drive_when_the_temporary_drive_is_short() {
        let temp = PathBuf::from("/tmp");
        let disk = Path::new("/big/index");
        let gib = 1u64 << 30;
        let pick = |t: Option<u64>, d: Option<u64>| {
            let free = |p: &Path| if p == disk { d } else { t };
            scratch_dir(temp.clone(), Some(disk), |_| false, free)
        };
        assert_eq!(pick(Some(5 * gib), Some(900 * gib)), disk);
        assert_eq!(pick(Some(5 * gib), Some(2 * gib)), temp);
        assert_eq!(pick(Some(60 * gib), Some(900 * gib)), temp);
        assert_eq!(pick(None, Some(900 * gib)), temp);
        assert_eq!(pick(Some(5 * gib), None), temp);
    }

    /// `in_memory_fs` agrees with the kind of file system `/proc/self/mountinfo` gives for the
    /// longest mount point above each folder, whatever this machine mounts where.
    #[cfg(target_os = "linux")]
    #[test]
    fn in_memory_fs_agrees_with_the_mount_table() {
        let mounts = oskit::mounts::read().unwrap();
        let kind_of = |p: &Path| -> Option<String> {
            let p = p.canonicalize().ok()?;
            let on = mounts.iter().filter(|m| p.starts_with(&m.point));
            Some(on.max_by_key(|m| m.point.as_os_str().len())?.kind.clone())
        };
        let d = testkit::TempDir::new();
        let mut checked = 0;
        for p in [
            Path::new("/dev/shm"),
            d.path(),
            Path::new(env!("CARGO_MANIFEST_DIR")),
        ] {
            let Some(kind) = kind_of(p) else { continue };
            let in_memory = kind == "tmpfs" || kind == "ramfs";
            assert_eq!(crate::in_memory_fs(p), in_memory, "{p:?} is on {kind}");
            checked += 1;
        }
        assert!(checked > 0, "no folder found in the mount table");
        assert!(!crate::in_memory_fs(Path::new("/no/such/folder")));
    }
}
