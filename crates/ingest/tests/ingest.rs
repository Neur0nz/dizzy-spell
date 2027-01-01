//! The index must equal the file system: after a walk, after a reconcile, and once the watcher
//! has caught up with a burst of changes.

use index_core::{
    spawn, BuildOptions, Cell, CellKind, Change as Item, SendError, Snapshot, ThreadOptions,
    Writer, WriterOptions,
};
use ingest::{
    reconcile, walk, walk_staged, FirstOptions, Sink, WalkOptions, WatchOptions, Watcher,
};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Relative path -> (is_dir, size); size 0 for folders.
type Tree = BTreeMap<Vec<u8>, (bool, u64)>;

/// What is on disk under `root`, links not followed.
fn disk(root: &Path) -> Tree {
    disk_without(root, &|_| false)
}

/// What is on disk under `root`, leaving out each entry `skip` says (by name) and what is
/// below it, and folders that cannot be listed.
fn disk_without(root: &Path, skip: &dyn Fn(&[u8]) -> bool) -> Tree {
    fn go(dir: &Path, prefix: &[u8], out: &mut Tree, skip: &dyn Fn(&[u8]) -> bool) {
        let Ok(rd) = fs::read_dir(dir) else {
            return;
        };
        for e in rd {
            let e = e.unwrap();
            if skip(e.file_name().as_encoded_bytes()) {
                continue;
            }
            let m = fs::symlink_metadata(e.path()).unwrap();
            let is_dir = m.is_dir();
            let mut key = prefix.to_vec();
            if !key.is_empty() {
                key.push(b'/');
            }
            key.extend_from_slice(e.file_name().as_encoded_bytes());
            out.insert(key.clone(), (is_dir, if is_dir { 0 } else { m.len() }));
            if is_dir {
                go(&e.path(), &key, out, skip);
            }
        }
    }
    let mut out = Tree::new();
    go(root, b"", &mut out, skip);
    out
}

fn comps(p: &Path) -> Vec<Vec<u8>> {
    p.components()
        .filter_map(|c| match c {
            std::path::Component::Normal(n) => Some(n.as_encoded_bytes().to_vec()),
            // The index names a drive `C:` (src/path.rs); the tests run on local drives only.
            std::path::Component::Prefix(p) => match p.kind() {
                std::path::Prefix::Disk(d) | std::path::Prefix::VerbatimDisk(d) => {
                    Some(vec![d.to_ascii_uppercase(), b':'])
                }
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// What the snapshot holds under `root`.
fn index(s: &Snapshot, root: &Path) -> Option<Tree> {
    let c = comps(&fs::canonicalize(root).unwrap());
    let refs: Vec<&[u8]> = c.iter().map(|v| v.as_slice()).collect();
    let f = s.folder_by_path(&refs)?;
    fn go(s: &Snapshot, f: u32, prefix: &[u8], out: &mut Tree) {
        for h in s.children(f).unwrap() {
            let e = s.entry(h).unwrap();
            let mut key = prefix.to_vec();
            if !key.is_empty() {
                key.push(b'/');
            }
            key.extend_from_slice(&e.name);
            out.insert(key.clone(), (e.is_dir, e.size));
            if let Some(g) = e.folder {
                go(s, g, &key, out);
            }
        }
    }
    let mut out = Tree::new();
    go(s, f, b"", &mut out);
    Some(out)
}

fn write(p: impl AsRef<Path>, bytes: usize) {
    fs::write(p, vec![b'x'; bytes]).unwrap();
}

fn sample(root: &Path) {
    fs::create_dir_all(root.join("a/b/c")).unwrap();
    fs::create_dir_all(root.join("d")).unwrap();
    write(root.join("a/x.txt"), 3);
    write(root.join("a/b/y.rs"), 10);
    write(root.join("a/b/c/z"), 0);
    write(root.join("top"), 7);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.join("a"), root.join("link-to-a")).unwrap();
        std::os::unix::fs::symlink("/nowhere", root.join("dangling")).unwrap();
    }
}

#[test]
fn walk_matches_disk_and_never_follows_links() {
    let d = testkit::TempDir::new();
    sample(d.path());
    let walked = walk(&[d.path().to_path_buf()], &WalkOptions::default()).unwrap();
    let base = walked.build(&BuildOptions::default()).unwrap();
    let s = Snapshot::new(Arc::new(base));
    let got = index(&s, d.path()).unwrap();
    assert_eq!(got, disk(d.path()));
    #[cfg(unix)]
    assert_eq!(got.get(&b"link-to-a"[..]).map(|e| e.0), Some(false));
    assert_eq!(walked.unreadable(), 0);
}

#[test]
fn overlapping_roots_share_one_chain() {
    let d = testkit::TempDir::new();
    sample(d.path());
    let roots = vec![d.path().join("a"), d.path().join("d"), d.path().join("a/b")];
    let walked = walk(&roots, &WalkOptions::default()).unwrap();
    let s = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
    assert_eq!(
        index(&s, &d.path().join("a")).unwrap(),
        disk(&d.path().join("a"))
    );
    assert_eq!(index(&s, &d.path().join("d")).unwrap(), Tree::new());
    // The common parent holds only the two roots.
    let parent = index(&s, d.path()).unwrap();
    assert!(parent.contains_key(&b"a"[..]) && parent.contains_key(&b"d"[..]));
    assert!(!parent.contains_key(&b"top"[..]));
}

#[test]
fn many_threads_many_folders() {
    let d = testkit::TempDir::new();
    for i in 0..40 {
        for j in 0..10 {
            let p = d.path().join(format!("f{i}/g{j}"));
            fs::create_dir_all(&p).unwrap();
            for k in 0..5 {
                write(p.join(format!("file{k}")), k);
            }
        }
    }
    let mut opt = WalkOptions::default();
    opt.threads = 8;
    let progress = Arc::new(std::sync::atomic::AtomicU64::new(0));
    opt.progress = Some(progress.clone());
    let walked = walk(&[d.path().to_path_buf()], &opt).unwrap();
    let s = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
    let want = disk(d.path());
    assert_eq!(index(&s, d.path()).unwrap(), want);
    assert_eq!(
        progress.load(std::sync::atomic::Ordering::Relaxed),
        want.len() as u64
    );
}

/// Two copies on one share would otherwise each index, and save, what the other saves.
#[test]
fn what_copies_of_the_app_keep_on_a_share_is_left_out() {
    let base = testkit::TempDir::new();
    for dir in [
        "dizzy-spell-index-PC-me",
        "apps/dizzy-spell-data/me/on-PC",
        "dizzy-spell-indexes",
    ] {
        fs::create_dir_all(base.join(dir)).unwrap();
        write(base.join(dir).join("file"), 1);
    }
    let kept = |n: &[u8]| n == b"dizzy-spell-data" || n.starts_with(b"dizzy-spell-index-");
    let roots = [base.to_path_buf()];
    let walked = walk(&roots, &WalkOptions::default()).unwrap();
    let snap = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
    assert_eq!(index(&snap, &base), Some(disk_without(&base, &kept)));
}

#[test]
fn skipped_paths_are_left_out() {
    let d = testkit::TempDir::new();
    sample(d.path());
    let mut opt = WalkOptions::default();
    opt.skip = vec![d.path().join("a/b")];
    let walked = walk(&[d.path().to_path_buf()], &opt).unwrap();
    let s = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
    let got = index(&s, d.path()).unwrap();
    assert!(got.contains_key(&b"a/x.txt"[..]));
    assert!(!got.keys().any(|k| k.starts_with(b"a/b")));
}

struct Collect(Mutex<Vec<Item>>);

impl Sink for Collect {
    fn send(&self, item: Item) -> Result<(), SendError> {
        self.0.lock().unwrap().push(item);
        Ok(())
    }
}

/// Walk the roots and apply the walk to `w`, as a catch-up after a restart does.
fn catch_up(w: &mut Writer, roots: &[PathBuf], opt: &WalkOptions) {
    let sink = Collect(Mutex::new(Vec::new()));
    reconcile(roots, opt, &sink).unwrap();
    for item in sink.0.into_inner().unwrap() {
        item(w);
    }
}

/// The modified times of the folders above `root`. The index holds them as the root's chain,
/// and they are not the test's: a temporary folder that another test makes or removes moves
/// the time of the folder holding them all (`/tmp`).
/// On Windows the test's own changes can also land late: a file another process (an
/// antivirus scan) holds open stays listed after its delete until that process lets go, and
/// its folder's time moves then. So the times of the folders below the root count too.
fn above(root: &Path) -> Vec<Option<std::time::SystemTime>> {
    fn below(dir: &Path, out: &mut Vec<Option<std::time::SystemTime>>) {
        out.push(fs::symlink_metadata(dir).and_then(|m| m.modified()).ok());
        let Ok(rd) = fs::read_dir(dir) else {
            return;
        };
        let mut dirs: Vec<PathBuf> = rd
            .filter_map(|e| e.ok())
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .collect();
        dirs.sort();
        for d in dirs {
            below(&d, out);
        }
    }
    let mut out: Vec<_> = fs::canonicalize(root)
        .unwrap()
        .ancestors()
        .skip(1)
        .map(|a| fs::symlink_metadata(a).and_then(|m| m.modified()).ok())
        .collect();
    below(root, &mut out);
    out
}

/// A temporary folder for a test that uses [`catch_up_twice`], in a folder of its own under
/// cargo's per-crate temporary folder. The index records the times of the folders above the
/// root, and in the system's temporary folder every test of every binary run beside this one
/// moves that time when it makes or removes its own folder: under `ptest.py` it moved through
/// all ten tries in about half the fast-tier runs. Only the catch-up tests make folders here.
fn quiet_tempdir() -> testkit::TempDir {
    let parent = Path::new(env!("CARGO_TARGET_TMPDIR")).join("ingest-catch-up");
    fs::create_dir_all(&parent).unwrap();
    testkit::TempDir::new_in(&parent)
}

/// Catch up, hand the published snapshot to `check`, then catch up again: the second catch-up
/// must change nothing. A catch-up rightly records the new time of a folder above the root, so
/// when one of those moved while the pair ran, the second pass had something real to change and
/// says nothing about the catch-up: the pair runs again, up to ten times. The first catch-up
/// must publish.
fn catch_up_twice(w: &mut Writer, roots: &[PathBuf], opt: &WalkOptions, check: impl Fn(&Snapshot)) {
    let mut last: Option<Arc<Snapshot>> = None;
    for _ in 0..10 {
        let still = above(&roots[0]);
        catch_up(w, roots, opt);
        // After a retry there may be nothing new to publish.
        let s = match (w.publish(), last.take()) {
            (Some(s), _) | (None, Some(s)) => s,
            (None, None) => panic!("the first catch-up changed nothing"),
        };
        check(&s);
        last = Some(s);
        catch_up(w, roots, opt);
        if above(&roots[0]) == still {
            assert!(!w.has_unpublished(), "a second catch-up changed something");
            return;
        }
    }
    panic!("the folders above or below the root kept changing");
}

#[test]
fn reconcile_brings_a_stale_writer_up_to_date() {
    let d = testkit::TempDir::new();
    sample(d.path());
    let roots = vec![d.path().to_path_buf()];
    let walked = walk(&roots, &WalkOptions::default()).unwrap();
    let first = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
    let mut w = Writer::new(&first, WriterOptions::default());

    // Change everything that can change.
    fs::remove_file(d.path().join("a/x.txt")).unwrap();
    fs::remove_dir_all(d.path().join("a/b/c")).unwrap();
    fs::rename(d.path().join("top"), d.path().join("top2")).unwrap();
    write(d.path().join("a/b/y.rs"), 99);
    fs::create_dir_all(d.path().join("new/deep/er")).unwrap();
    write(d.path().join("new/deep/er/f"), 5);
    fs::remove_dir(d.path().join("d")).unwrap();
    write(d.path().join("d"), 1); // a folder became a file

    let sink = Collect(Mutex::new(Vec::new()));
    reconcile(&roots, &WalkOptions::default(), &sink).unwrap();
    for item in sink.0.into_inner().unwrap() {
        item(&mut w);
    }
    let s = w.publish().unwrap();
    assert_eq!(index(&s, d.path()).unwrap(), disk(d.path()));
}

/// Catching up hands each folder its ID from its parent's item. Swaps between file and folder
/// at several depths, folders that differ only in case, and folders that moved must still give
/// the disk, and a second catch-up must find nothing to change.
#[test]
fn reconcile_hands_folder_ids_down_through_swaps_and_case_twins() {
    let d = quiet_tempdir();
    let r = d.path();
    for p in ["a/b/c/d", "a/B/c", "e/f", "g", "m/n/o"] {
        fs::create_dir_all(r.join(p)).unwrap();
    }
    write(r.join("a/b/c/d/leaf"), 1);
    write(r.join("a/B/c/leaf"), 2);
    write(r.join("e/f/file"), 3);
    write(r.join("h"), 4);
    write(r.join("m/n/o/p"), 5);
    let roots = vec![r.to_path_buf()];
    let walked = walk(&roots, &WalkOptions::default()).unwrap();
    let first = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
    let mut w = Writer::new(&first, WriterOptions::default());

    // A folder becomes a file and a file becomes a folder with things in it, at two depths.
    fs::remove_dir_all(r.join("e/f")).unwrap();
    write(r.join("e/f"), 6);
    fs::remove_file(r.join("h")).unwrap();
    fs::create_dir_all(r.join("h/i/j")).unwrap();
    write(r.join("h/i/j/k"), 7);
    // A case twin appears beside each existing folder, and one goes.
    fs::create_dir_all(r.join("a/b/C/d")).unwrap();
    write(r.join("a/b/C/d/twin"), 8);
    fs::create_dir_all(r.join("G")).unwrap();
    fs::remove_dir_all(r.join("a/B")).unwrap();
    // A folder moves to where another was, holding a different tree.
    fs::remove_dir_all(r.join("g")).unwrap();
    fs::rename(r.join("m/n"), r.join("g")).unwrap();

    catch_up_twice(&mut w, &roots, &WalkOptions::default(), |s| {
        assert_eq!(index(s, r).unwrap(), disk(r));
    });
}

/// A writer restarted part way through a catch-up (after an item panicked) gives out again
/// the folder IDs given since the last publish. Folder IDs the catch-up learned before must not
/// lead later items into other folders: the index may miss what was dropped, but never shows
/// an entry that is not on disk, and a second catch-up gives the disk.
#[test]
fn a_restart_during_catch_up_never_puts_a_listing_in_the_wrong_folder() {
    const NAMES: [&str; 5] = ["a", "b", "y", "z", "c"];
    for seed in 0..40u64 {
        let d = testkit::TempDir::new();
        let r = d.path();
        let roots = vec![r.to_path_buf()];
        let first = Snapshot::new(Arc::new(
            walk(&roots, &WalkOptions::default())
                .unwrap()
                .build(&BuildOptions::default())
                .unwrap(),
        ));
        // A small tree of folders with the same few names at every depth, and a file in each.
        let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut next = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        let mut folders = vec![r.to_path_buf()];
        let mut i = 0;
        while i < folders.len() && folders.len() < 16 {
            let here = folders[i].clone();
            let depth = here.strip_prefix(r).unwrap().components().count();
            if depth < 3 {
                for _ in 0..next(4) {
                    let f = here.join(NAMES[next(5) as usize]);
                    if fs::create_dir(&f).is_ok() {
                        folders.push(f);
                    }
                }
            }
            write(here.join(format!("f{i}")), 1);
            i += 1;
        }
        let items = || {
            let sink = Collect(Mutex::new(Vec::new()));
            reconcile(&roots, &WalkOptions::default(), &sink).unwrap();
            sink.0.into_inner().unwrap()
        };
        let n = items().len();
        let on_disk = disk(r);
        for k in 0..=n {
            let mut w = Writer::new(&first, WriterOptions::default());
            for (j, item) in items().into_iter().enumerate() {
                if j == k {
                    w = w.restart();
                }
                item(&mut w);
            }
            let s = w.publish().unwrap_or_else(|| Arc::new(first.clone()));
            let got = index(&s, r).unwrap_or_default();
            let caught_up = s.clone();
            for (path, entry) in &got {
                assert_eq!(
                    on_disk.get(path),
                    Some(entry),
                    "seed {seed}, restart before item {k}: {} is not on disk",
                    String::from_utf8_lossy(path)
                );
            }
            for item in items() {
                item(&mut w);
            }
            let s = w.publish().unwrap_or(caught_up);
            assert_eq!(index(&s, r).unwrap(), on_disk, "seed {seed}, k {k}");
        }
    }
}

/// Wait until the published snapshot under `root` equals the disk.
fn converges(cell: &Arc<Cell<Snapshot>>, root: &Path, within: Duration) -> Result<(), String> {
    converges_without(cell, root, within, &|_| false)
}

fn converges_without(
    cell: &Arc<Cell<Snapshot>>,
    root: &Path,
    within: Duration,
    skip: &dyn Fn(&[u8]) -> bool,
) -> Result<(), String> {
    let reader = Cell::reader(cell).unwrap();
    let start = Instant::now();
    loop {
        let want = disk_without(root, skip);
        let got = index(&reader.pin(), root);
        if got.as_ref() == Some(&want) {
            return Ok(());
        }
        if start.elapsed() > within {
            let got = got.unwrap_or_default();
            let missing: Vec<_> = want
                .iter()
                .filter(|(k, v)| got.get(*k) != Some(v))
                .map(|(k, v)| (String::from_utf8_lossy(k).into_owned(), *v))
                .collect();
            let extra: Vec<_> = got
                .iter()
                .filter(|(k, v)| want.get(*k) != Some(v))
                .map(|(k, v)| (String::from_utf8_lossy(k).into_owned(), *v))
                .collect();
            return Err(format!(
                "missing or wrong {missing:?}, extra or wrong {extra:?}"
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct Live {
    cell: Arc<Cell<Snapshot>>,
    handle: ingest::WatchHandle,
    root: PathBuf,
}

fn live(root: &Path) -> Live {
    live_with(root, false)
}

fn live_with(root: &Path, staged: bool) -> Live {
    live_opt(root, staged, WatchOptions::default())
}

fn live_opt(root: &Path, staged: bool, opt: WatchOptions) -> Live {
    let roots = vec![root.to_path_buf()];
    let watcher = Watcher::new(&roots, &opt).unwrap();
    let first = if staged {
        Arc::new(
            watcher
                .walk_staged(&BuildOptions::default(), &mut |_| {})
                .unwrap(),
        )
    } else {
        let walked = watcher.walk();
        Arc::new(Snapshot::new(Arc::new(
            walked.build(&BuildOptions::default()).unwrap(),
        )))
    };
    let writer = Writer::new(&first, WriterOptions::default());
    let (publisher, cell) = Cell::new(first, 0, 4, CellKind::LockFree);
    let mut topt = ThreadOptions::default();
    topt.interval = Duration::from_millis(5);
    let (feed, _thread) = spawn(writer, publisher, topt);
    let handle = watcher.attach(feed);
    Live {
        cell,
        handle,
        root: root.to_path_buf(),
    }
}

impl Live {
    fn check(&self) {
        if let Err(e) = converges(&self.cell, &self.root, Duration::from_secs(10)) {
            panic!("{e}; stats {:?}", self.handle.stats());
        }
    }
}

#[test]
fn watcher_follows_a_burst_of_changes() {
    let d = testkit::TempDir::new();
    sample(d.path());
    let l = live(d.path());
    let r = d.path();

    // Files: create, grow, delete.
    write(r.join("new.txt"), 4);
    write(r.join("a/b/y.rs"), 1234);
    fs::remove_file(r.join("a/x.txt")).unwrap();
    l.check();

    // A folder made with contents at once: the contents land before any watch on it.
    fs::create_dir_all(r.join("p/q/r/s")).unwrap();
    write(r.join("p/q/r/s/deep"), 8);
    write(r.join("p/q/one"), 1);
    l.check();

    // Rename a folder, then change inside it under its new name.
    fs::rename(r.join("a/b"), r.join("d/b2")).unwrap();
    write(r.join("d/b2/after-move"), 2);
    l.check();

    // Remove a tree.
    fs::remove_dir_all(r.join("p")).unwrap();
    l.check();

    // Move a folder in from outside the root, and one out.
    let outside = testkit::TempDir::new();
    fs::create_dir_all(outside.path().join("in/side")).unwrap();
    write(outside.path().join("in/side/f"), 3);
    fs::rename(outside.path().join("in"), r.join("in")).unwrap();
    fs::rename(r.join("d"), outside.path().join("d")).unwrap();
    l.check();
}

/// Changes drawn at random under a live index, a burst at a time: files and folders made,
/// written, renamed (over one another, too), swapped, moved in and out, and removed.
fn follows_random_changes(seed: u64, opt: WatchOptions) {
    const NAMES: [&str; 6] = ["a", "b", "c", "A", "d.txt", "e"];
    let (d, outside) = (testkit::TempDir::new(), testkit::TempDir::new());
    sample(d.path());
    let l = live_opt(d.path(), false, opt);
    let mut r = testkit::Rng(seed);
    let mut log = Vec::new();
    for burst in 0..testkit::scaled(40) {
        log.clear();
        for _ in 0..1 + r.below(12) {
            // The folders as they are now, and a place in one of them.
            let mut folders = vec![d.path().to_path_buf()];
            let tree = disk(d.path());
            folders.extend(tree.iter().filter(|(_, v)| v.0).map(|(k, _)| {
                d.path()
                    .join(std::str::from_utf8(k).expect("names are ASCII"))
            }));
            let place = |r: &mut testkit::Rng| r.pick(&folders).join(r.pick(&NAMES));
            let (p, q) = (place(&mut r), place(&mut r));
            // Each may fail, as a rename into itself does: then nothing changed.
            let (what, done) = match r.below(9) {
                0 | 1 => ("write", fs::write(&p, vec![b'x'; r.below(99) as usize])),
                2 => ("folder", fs::create_dir_all(p.join("a/b"))),
                3 | 4 => ("rename", fs::rename(&p, &q)),
                5 => {
                    let aside = outside.path().join("swap");
                    let both = p.exists() && q.exists() && !p.starts_with(&q) && !q.starts_with(&p);
                    let swap = || {
                        fs::rename(&p, &aside)?;
                        fs::rename(&q, &p)?;
                        fs::rename(&aside, &q)
                    };
                    ("swap", if both { swap() } else { Ok(()) })
                }
                6 => ("out", fs::rename(&p, outside.path().join(r.pick(&NAMES)))),
                7 => ("in", fs::rename(outside.path().join(r.pick(&NAMES)), &p)),
                _ => (
                    "remove",
                    fs::remove_dir_all(&p).or_else(|_| fs::remove_file(&p)),
                ),
            };
            log.push((what, p, q, done.is_ok()));
            if r.below(4) == 0 {
                std::thread::sleep(Duration::from_millis(r.below(30)));
            }
        }
        if let Err(e) = converges(&l.cell, &l.root, Duration::from_secs(10)) {
            panic!(
                "seed {seed}, burst {burst}: {e}; stats {:?}; {log:#?}",
                l.handle.stats()
            );
        }
    }
}

#[test]
fn watcher_follows_random_changes_1() {
    follows_random_changes(1, WatchOptions::default());
}

#[test]
fn watcher_follows_random_changes_2() {
    follows_random_changes(2, WatchOptions::default());
}

/// Most folders polled.
#[cfg(target_os = "linux")]
#[test]
fn watcher_follows_random_changes_past_the_watch_budget() {
    let mut opt = WatchOptions::default();
    opt.max_watches = Some(3);
    opt.min_round = Duration::from_millis(20);
    opt.poll_share = 1.0;
    opt.full_every = 3;
    follows_random_changes(3, opt);
}

#[test]
fn watcher_survives_many_changes_in_one_folder() {
    let d = testkit::TempDir::new();
    let l = live(d.path());
    for i in 0..2000 {
        write(d.path().join(format!("f{i}")), i % 7);
    }
    for i in (0..2000).step_by(3) {
        fs::remove_file(d.path().join(format!("f{i}"))).unwrap();
    }
    l.check();
}

/// A file written all the time does not have its folder listed for each write, and the index
/// still ends with its last size.
#[test]
fn a_file_written_all_the_time_lists_its_folder_now_and_then() {
    use std::io::Write;
    use std::sync::atomic::Ordering::Relaxed;
    let d = testkit::TempDir::new();
    sample(d.path());
    let l = live(d.path());
    let st = l.handle.stats().clone();
    let before = st.relists.load(Relaxed);
    let mut log = fs::File::create(d.path().join("app.log")).unwrap();
    let began = std::time::Instant::now();
    let mut writes = 0;
    while began.elapsed() < Duration::from_millis(2500) {
        log.write_all(b"one more line\n").unwrap();
        writes += 1;
        std::thread::sleep(Duration::from_millis(50));
    }
    l.check();
    let lists = st.relists.load(Relaxed) - before;
    // At once, then once a second.
    assert!((2..=6).contains(&lists), "{lists} for {writes} writes");
}

/// Enough events at once to overflow the kernel's queue on a small limit; either way the index
/// must converge.
#[test]
fn watcher_converges_after_a_flood() {
    let d = testkit::TempDir::new();
    for i in 0..20 {
        fs::create_dir(d.path().join(format!("d{i}"))).unwrap();
    }
    let l = live(d.path());
    for round in 0..3 {
        for i in 0..20 {
            for j in 0..500 {
                write(d.path().join(format!("d{i}/r{round}-{j}")), j % 5);
            }
        }
    }
    l.check();
    eprintln!("flood stats {:?}", l.handle.stats());
}

/// A staged walk hands over growing snapshots while it runs; each holds only what is on disk,
/// and the last holds all of it.
#[test]
fn staged_walk_hands_over_stages_then_everything() {
    let d = testkit::TempDir::new();
    for i in 0..100 {
        let p = d.path().join(format!("f{i}"));
        fs::create_dir(&p).unwrap();
        for j in 0..700 {
            fs::write(p.join(format!("{j}")), b"").unwrap();
        }
    }
    let want = disk(d.path());
    assert!(want.len() > 65_536, "enough entries for one stage");
    let mut stages: Vec<(u64, usize)> = Vec::new();
    let last = walk_staged(
        &[d.path().to_path_buf()],
        &WalkOptions::default(),
        &FirstOptions::default(),
        &mut |s| {
            let got = index(&s, d.path()).unwrap();
            assert!(got.iter().all(|(k, v)| want.get(k) == Some(v)));
            stages.push((s.version(), got.len()));
        },
    )
    .unwrap();
    assert!(!stages.is_empty());
    assert!(stages
        .windows(2)
        .all(|w| w[0].0 < w[1].0 && w[0].1 < w[1].1));
    assert!(last.version() > stages.last().unwrap().0);
    assert_eq!(index(&last, d.path()).unwrap(), want);
}

#[test]
fn watcher_follows_changes_after_a_staged_walk() {
    let d = testkit::TempDir::new();
    sample(d.path());
    let l = live_with(d.path(), true);
    let r = d.path();
    write(r.join("new.txt"), 4);
    fs::create_dir_all(r.join("p/q")).unwrap();
    write(r.join("p/q/deep"), 8);
    fs::rename(r.join("a/b"), r.join("d/b2")).unwrap();
    write(r.join("d/b2/after-move"), 2);
    fs::remove_file(r.join("top")).unwrap();
    l.check();
}

/// Past the watch budget, folders are polled: changes in them still arrive, including in a
/// folder made after the budget ran out, and a file changed in place is caught by a full round.
#[cfg(target_os = "linux")]
#[test]
fn folders_beyond_the_watch_budget_are_polled() {
    let d = testkit::TempDir::new();
    for i in 0..6 {
        fs::create_dir_all(d.path().join(format!("f{i}/sub"))).unwrap();
        write(d.path().join(format!("f{i}/sub/x")), 1);
    }
    let mut opt = WatchOptions::default();
    opt.max_watches = Some(3);
    opt.min_round = Duration::from_millis(20);
    opt.poll_share = 1.0;
    opt.full_every = 3;
    let l = live_opt(d.path(), false, opt);
    let st = l.handle.stats().clone();
    assert_eq!(st.watches.load(std::sync::atomic::Ordering::Relaxed), 3);
    assert_eq!(st.unwatched.load(std::sync::atomic::Ordering::Relaxed), 10);

    let r = d.path();
    for i in 0..6 {
        write(r.join(format!("f{i}/sub/new")), 2);
        fs::remove_file(r.join(format!("f{i}/sub/x"))).unwrap();
    }
    // A folder made after the budget ran out, filled at once.
    fs::create_dir(r.join("f5/sub/burst")).unwrap();
    for j in 0..2000 {
        write(r.join(format!("f5/sub/burst/b{j}")), 0);
    }
    l.check();
    // A file changed in place leaves its folder's time alone; a full round finds it.
    write(r.join("f4/sub/new"), 77);
    l.check();
    assert!(st.rounds.load(std::sync::atomic::Ordering::Relaxed) > 0);
    eprintln!("polled stats {:?}", l.handle.stats());
}

/// Settings that skip node_modules, `*.log` and hidden names, and the same rule for the oracle.
fn skipping() -> (ingest::IndexSettings, impl Fn(&[u8]) -> bool) {
    let settings = ingest::IndexSettings {
        skip_names: vec!["node_modules".into(), "*.log".into()],
        skip_hidden: true,
        ..ingest::IndexSettings::default()
    };
    let rule = |n: &[u8]| n == b"node_modules" || n.ends_with(b".log") || n.starts_with(b".");
    (settings, rule)
}

fn messy(root: &Path) {
    sample(root);
    fs::create_dir_all(root.join("node_modules/pkg/lib")).unwrap();
    write(root.join("node_modules/pkg/lib/index.js"), 5);
    fs::create_dir_all(root.join("a/.hidden/inner")).unwrap();
    write(root.join("a/.hidden/inner/f"), 1);
    write(root.join("a/run.log"), 2);
    write(root.join("a/.DS_Store"), 2);
}

#[test]
fn walk_leaves_out_skipped_names_with_what_is_below() {
    let d = testkit::TempDir::new();
    messy(d.path());
    let (settings, rule) = skipping();
    let mut wopt = WatchOptions::default();
    wopt.walk.settings = settings;
    let w = Watcher::new(&[d.path().to_path_buf()], &wopt).unwrap();
    let walked = w.walk();
    let s = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
    assert_eq!(index(&s, d.path()).unwrap(), disk_without(d.path(), &rule));
    let r = w.report();
    assert_eq!(
        r.skipped_by_name,
        vec![("node_modules".to_string(), 1), ("*.log".to_string(), 1)]
    );
    assert_eq!(r.skipped_hidden, 2, "{r:?}"); // .hidden and .DS_Store
}

#[test]
fn default_settings_skip_node_modules_and_system_names() {
    let d = testkit::TempDir::new();
    messy(d.path());
    let walked = walk(&[d.path().to_path_buf()], &WalkOptions::default()).unwrap();
    let s = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
    let got = index(&s, d.path()).unwrap();
    assert!(!got.keys().any(|k| k.starts_with(b"node_modules")));
    assert!(!got.contains_key(&b"a/.DS_Store"[..]));
    assert!(got.contains_key(&b"a/.hidden/inner/f"[..]));
    assert!(got.contains_key(&b"a/run.log"[..]));
}

#[test]
fn staged_walk_and_watcher_apply_the_same_rules() {
    let d = testkit::TempDir::new();
    messy(d.path());
    let (settings, rule) = skipping();
    let mut opt = WatchOptions::default();
    opt.walk.settings = settings;
    let l = live_opt(d.path(), true, opt);
    let r = d.path();
    let check = |l: &Live| {
        if let Err(e) = converges_without(&l.cell, &l.root, Duration::from_secs(10), &rule) {
            panic!("{e}");
        }
    };
    check(&l);
    // New skipped things, at every depth, and a folder made with its contents at once.
    fs::create_dir_all(r.join("d/node_modules/x/y")).unwrap();
    write(r.join("d/node_modules/x/y/z"), 1);
    fs::create_dir_all(r.join("new/.cache/deep")).unwrap();
    write(r.join("new/.cache/deep/f"), 1);
    write(r.join("new/kept"), 1);
    write(r.join("new/also.log"), 1);
    write(r.join("node_modules/pkg/changed"), 3);
    check(&l);
    // Renaming into and out of a skipped name.
    fs::rename(r.join("new"), r.join("node_modules2")).unwrap();
    fs::rename(r.join("a/b"), r.join("a/.b")).unwrap();
    fs::rename(r.join("node_modules"), r.join("was_modules")).unwrap();
    check(&l);
}

#[test]
fn reconciling_with_changed_settings_updates_the_index() {
    let d = testkit::TempDir::new();
    messy(d.path());
    let roots = vec![d.path().to_path_buf()];
    let open = WalkOptions::default();
    let mut none = WalkOptions::default();
    none.settings = ingest::IndexSettings {
        skip_names: Vec::new(),
        skip_system: false,
        ..ingest::IndexSettings::default()
    };
    let walked = walk(&roots, &none).unwrap();
    let first = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
    assert_eq!(index(&first, d.path()).unwrap(), disk(d.path()));
    let mut w = Writer::new(&first, WriterOptions::default());
    let mut apply = |opt: &WalkOptions| {
        let sink = Collect(Mutex::new(Vec::new()));
        reconcile(&roots, opt, &sink).unwrap();
        for item in sink.0.into_inner().unwrap() {
            item(&mut w);
        }
        w.publish().unwrap()
    };
    // Narrow: the now skipped entries go.
    let (settings, rule) = skipping();
    let mut narrow = WalkOptions::default();
    narrow.settings = settings;
    let s = apply(&narrow);
    assert_eq!(index(&s, d.path()).unwrap(), disk_without(d.path(), &rule));
    // Widen again: they come back.
    let s = apply(&none);
    assert_eq!(index(&s, d.path()).unwrap(), disk(d.path()));
    let _ = open;
}

/// Whether this process is refused a folder with no permissions (not so for root).
#[cfg(unix)]
fn permissions_apply(dir: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let p = dir.join("probe");
    fs::create_dir(&p).unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o000)).unwrap();
    let refused = fs::read_dir(&p).is_err();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    fs::remove_dir(&p).unwrap();
    refused
}

#[cfg(unix)]
#[test]
fn unreadable_folders_are_shown_or_hidden_and_walked_once_readable() {
    use std::os::unix::fs::PermissionsExt;
    let d = testkit::TempDir::new();
    if !permissions_apply(d.path()) {
        eprintln!("skipped: permissions do not apply to this user");
        return;
    }
    sample(d.path());
    fs::create_dir_all(d.path().join("locked/inside")).unwrap();
    write(d.path().join("locked/inside/f"), 1);
    let lock = |mode| {
        fs::set_permissions(d.path().join("locked"), fs::Permissions::from_mode(mode)).unwrap()
    };
    lock(0o000);
    let roots = vec![d.path().to_path_buf()];
    for show in [true, false] {
        let mut opt = WatchOptions::default();
        opt.walk.settings.show_unreadable = show;
        let w = Watcher::new(&roots, &opt).unwrap();
        let s = Snapshot::new(Arc::new(w.walk().build(&BuildOptions::default()).unwrap()));
        let got = index(&s, d.path()).unwrap();
        assert_eq!(got.contains_key(&b"locked"[..]), show);
        assert!(!got.keys().any(|k| k.starts_with(b"locked/")));
        assert_eq!(w.report().unreadable, 1);
    }
    for show in [true, false] {
        lock(0o000);
        let mut opt = WatchOptions::default();
        opt.walk.settings.show_unreadable = show;
        let l = live_opt(d.path(), false, opt);
        let hidden = |n: &[u8]| !show && n == b"locked";
        converges_without(&l.cell, &l.root, Duration::from_secs(10), &hidden).unwrap();
        lock(0o755);
        // Readable now: its contents come in.
        if let Err(e) = converges(&l.cell, &l.root, Duration::from_secs(10)) {
            panic!("show {show}: {e}");
        }
    }
}

#[cfg(unix)]
fn all_attributes() -> ingest::Attributes {
    ingest::Attributes {
        created: true,
        accessed: true,
        flags: true,
        owner: true,
    }
}

/// Each attribute a walk reads is what `symlink_metadata` says of the same entry.
#[cfg(unix)]
#[test]
fn walked_attributes_match_the_metadata() {
    use index_core::{Attrs, NO_PARENT};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::time::{SystemTime, UNIX_EPOCH};
    let d = testkit::TempDir::new();
    sample(d.path());
    write(d.path().join(".hidden"), 1);
    write(d.path().join("a/locked"), 2);
    fs::set_permissions(d.path().join("a/locked"), fs::Permissions::from_mode(0o444)).unwrap();
    let mut opt = WalkOptions::default();
    opt.settings.attributes = all_attributes();
    let walked = walk(&[d.path().to_path_buf()], &opt).unwrap();
    let inputs = walked.inputs();

    // A parent can come after its children in the walk's order.
    fn path_of(i: usize, inputs: &[index_core::EntryInput<'_>], memo: &mut [Option<PathBuf>]) {
        if memo[i].is_some() {
            return;
        }
        let e = &inputs[i];
        let above = if e.parent == NO_PARENT {
            PathBuf::from("/")
        } else {
            path_of(e.parent as usize, inputs, memo);
            memo[e.parent as usize].clone().unwrap()
        };
        memo[i] = Some(above.join(std::ffi::OsStr::from_bytes(e.name)));
    }
    let mut memo = vec![None; inputs.len()];
    let secs = |t: SystemTime| t.duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let mut seen = (false, false);
    for (i, e) in inputs.iter().enumerate() {
        path_of(i, &inputs, &mut memo);
        let p = memo[i].as_ref().unwrap();
        let m = fs::symlink_metadata(p).unwrap();
        let a = walked.attrs(i);
        let created = m.created().map_or(Attrs::UNKNOWN_TIME, secs);
        assert_eq!(a.created, created, "{p:?}");
        // Listing a folder can move its access time; nothing reads the files.
        if !e.is_dir {
            assert_eq!(a.accessed, secs(m.accessed().unwrap()), "{p:?}");
        }
        assert_eq!(a.owner, m.uid(), "{p:?}");
        let mut flags = 0;
        if e.name.starts_with(b".") {
            flags |= Attrs::HIDDEN;
            seen.0 = true;
        }
        if m.mode() & 0o222 == 0 {
            flags |= Attrs::READONLY;
            seen.1 = true;
        }
        assert_eq!(a.flags, flags, "{p:?}");
    }
    assert_eq!(
        seen,
        (true, true),
        "hidden and read-only entries were checked"
    );
}

/// A chmod reaches the watcher and lists the folder again, which reads the new flags.
#[cfg(unix)]
#[test]
fn a_chmod_lists_its_folder_again() {
    use std::os::unix::fs::PermissionsExt;
    let d = testkit::TempDir::new();
    sample(d.path());
    let mut opt = WatchOptions::default();
    opt.walk.settings.attributes.flags = true;
    let live = live_opt(d.path(), false, opt);
    live.check();
    let relists = || {
        live.handle
            .stats()
            .relists
            .load(std::sync::atomic::Ordering::Relaxed)
    };
    let before = relists();
    fs::set_permissions(d.path().join("a/x.txt"), fs::Permissions::from_mode(0o444)).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while relists() == before {
        assert!(Instant::now() < end, "{:?}", live.handle.stats());
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Relative path -> (is_dir, the optional values the snapshot holds).
#[cfg(unix)]
fn index_attrs(s: &Snapshot, root: &Path) -> BTreeMap<Vec<u8>, (bool, index_core::Attrs)> {
    let c = comps(&fs::canonicalize(root).unwrap());
    let refs: Vec<&[u8]> = c.iter().map(|v| v.as_slice()).collect();
    let f = s.folder_by_path(&refs).unwrap();
    fn go(
        s: &Snapshot,
        f: u32,
        prefix: &[u8],
        out: &mut BTreeMap<Vec<u8>, (bool, index_core::Attrs)>,
    ) {
        for h in s.children(f).unwrap() {
            let e = s.entry(h).unwrap();
            let mut key = prefix.to_vec();
            if !key.is_empty() {
                key.push(b'/');
            }
            key.extend_from_slice(&e.name);
            out.insert(key.clone(), (e.is_dir, e.extra));
            if let Some(g) = e.folder {
                go(s, g, &key, out);
            }
        }
    }
    let mut out = BTreeMap::new();
    go(s, f, b"", &mut out);
    out
}

/// A walk's base and a staged walk's last snapshot keep what the walk read, whatever the build
/// options asked for: the values the walk gives each entry.
#[cfg(unix)]
#[test]
fn bases_keep_the_attributes_the_walk_read() {
    use index_core::{AttrSet, Attrs};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let d = testkit::TempDir::new();
    sample(d.path());
    write(d.path().join(".hidden"), 1);
    write(d.path().join("a/locked"), 2);
    fs::set_permissions(d.path().join("a/locked"), fs::Permissions::from_mode(0o444)).unwrap();
    let mut opt = WalkOptions::default();
    opt.settings.attributes = all_attributes();
    let roots = vec![d.path().to_path_buf()];
    let walked = walk(&roots, &opt).unwrap();
    let all = AttrSet::CREATED
        .union(AttrSet::ACCESSED)
        .union(AttrSet::OWNER)
        .union(AttrSet::FLAGS);
    assert_eq!(walked.wanted(), all);
    assert_eq!(walked.extra().len(), walked.entries());
    let built = Snapshot::new(Arc::new(walked.build(&BuildOptions::default()).unwrap()));
    assert_eq!(built.attrs(), all);
    let staged = walk_staged(&roots, &opt, &FirstOptions::default(), &mut |_| {}).unwrap();
    assert_eq!(staged.attrs(), all);

    let (b, s) = (
        index_attrs(&built, d.path()),
        index_attrs(&staged, d.path()),
    );
    assert_eq!(b.keys().collect::<Vec<_>>(), s.keys().collect::<Vec<_>>());
    let me = fs::symlink_metadata(d.path().join("top")).unwrap().uid();
    for (k, (is_dir, x)) in &b {
        let (_, y) = s[k];
        // Listing a folder can move its access time between the two walks.
        let same = |a: Attrs| Attrs {
            accessed: if *is_dir { 0 } else { a.accessed },
            ..a
        };
        assert_eq!(same(*x), same(y), "{}", String::from_utf8_lossy(k));
        assert_eq!(x.owner, me);
        assert_ne!(x.accessed, Attrs::UNKNOWN_TIME);
    }
    assert_eq!(b[&b".hidden"[..]].1.flags, Attrs::HIDDEN);
    assert_eq!(b[&b"a/locked"[..]].1.flags, Attrs::READONLY);
    assert_eq!(b[&b"a"[..]].1.flags, 0);

    // With every attribute off the walk reads none, and the base keeps none.
    let mut off = WalkOptions::default();
    off.settings.attributes = ingest::Attributes::NONE;
    let plain = walk(&roots, &off).unwrap();
    assert!(plain.extra().is_empty());
    let base = plain.build(&BuildOptions::default()).unwrap();
    assert_eq!(base.attrs(), AttrSet::EMPTY);
}

/// A catch-up after a restart (a whole walk sent to a writer on the saved index) keeps the
/// optional values of what did not change and takes the new ones, for files and for folders
/// at every depth, including the folders whose ID the catch-up learned from its parent's item;
/// a second catch-up changes nothing.
#[cfg(unix)]
#[test]
fn a_catch_up_keeps_and_updates_the_attribute_values() {
    use std::os::unix::fs::PermissionsExt;
    let d = quiet_tempdir();
    let r = d.path();
    sample(r);
    fs::create_dir_all(r.join("a/b/c/deep")).unwrap();
    write(r.join("a/b/c/deep/f"), 1);
    write(r.join("a/b/.hid"), 1);
    let mode = |p: &str, m| fs::set_permissions(r.join(p), fs::Permissions::from_mode(m)).unwrap();
    mode("a/b/y.rs", 0o444);
    mode("a/b/c", 0o555);
    let mut opt = WalkOptions::default();
    // Not the access time: listing a folder moves it.
    opt.settings.attributes.flags = true;
    opt.settings.attributes.owner = true;
    let roots = vec![r.to_path_buf()];
    let first = Snapshot::new(Arc::new(
        walk(&roots, &opt)
            .unwrap()
            .build(&BuildOptions::default())
            .unwrap(),
    ));
    let mut w = Writer::new(&first, WriterOptions::default());

    // While the app was not running: flags change on a file and a folder deep down, and back.
    mode("a/b/y.rs", 0o644);
    mode("a/b/c", 0o755);
    mode("a/b/c/deep/f", 0o400);
    mode("a/x.txt", 0o444);
    catch_up_twice(&mut w, &roots, &opt, |s| {
        let fresh = Snapshot::new(Arc::new(
            walk(&roots, &opt)
                .unwrap()
                .build(&BuildOptions::default())
                .unwrap(),
        ));
        assert_eq!(index_attrs(s, r), index_attrs(&fresh, r));
        let got = index_attrs(s, r);
        assert_eq!(got[&b"a/b/.hid"[..]].1.flags, index_core::Attrs::HIDDEN);
        assert_eq!(
            got[&b"a/b/c/deep/f"[..]].1.flags,
            index_core::Attrs::READONLY
        );
        assert_eq!(got[&b"a/b/c"[..]].1.flags, 0);
        assert_ne!(
            got[&b"a/b/c/deep"[..]].1.owner,
            index_core::Attrs::UNKNOWN_OWNER
        );
    });
}

/// A chmod reaches the stored flags: of a file through its folder's listing, and of a folder
/// both through its parent's listing and its own, which never resets the folder's values.
#[cfg(unix)]
#[test]
fn a_chmod_updates_the_stored_flags() {
    use index_core::{Attrs, RowOptions, RowQuery};
    use std::os::unix::fs::PermissionsExt;
    let d = testkit::TempDir::new();
    sample(d.path());
    write(d.path().join("a/.dot"), 1);
    let mut opt = WatchOptions::default();
    opt.walk.settings.attributes.flags = true;
    let live = live_opt(d.path(), true, opt);
    live.check();
    let reader = Cell::reader(&live.cell).unwrap();
    let flags_of = |k: &[u8]| index_attrs(&reader.pin(), d.path())[k].1.flags;
    // Read-only entries under the root (attrib:r).
    let read_only = || {
        let s = reader.pin();
        let mut q = RowQuery::default();
        q.flags = Some((Attrs::READONLY, Attrs::READONLY));
        q.limit = 100;
        s.query(&q, &RowOptions::default())
            .unwrap()
            .rows
            .iter()
            .map(|&h| s.entry(h).unwrap().name.to_vec())
            .collect::<Vec<_>>()
    };
    let wait = |k: &[u8], want: u8| {
        let end = Instant::now() + Duration::from_secs(10);
        while flags_of(k) != want {
            assert!(
                Instant::now() < end,
                "{}: {} not {want}; {:?}",
                String::from_utf8_lossy(k),
                flags_of(k),
                live.handle.stats()
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    assert_eq!(flags_of(b"a/x.txt"), 0);
    assert_eq!(flags_of(b"a/.dot"), Attrs::HIDDEN);
    assert!(read_only().is_empty());

    let mode =
        |p: &str, m| fs::set_permissions(d.path().join(p), fs::Permissions::from_mode(m)).unwrap();
    mode("a/x.txt", 0o444);
    wait(b"a/x.txt", Attrs::READONLY);
    assert_eq!(read_only(), vec![b"x.txt".to_vec()]);
    mode("a/.dot", 0o400);
    wait(b"a/.dot", Attrs::HIDDEN | Attrs::READONLY);

    // A folder: its parent's listing and its own both see it. A file changed inside it lists
    // the folder again, which keeps its flags.
    mode("a/b", 0o555);
    wait(b"a/b", Attrs::READONLY);
    write(d.path().join("a/b/y.rs"), 3);
    let size_of_y = || index(&reader.pin(), d.path()).unwrap()[&b"a/b/y.rs"[..]].1;
    let end = Instant::now() + Duration::from_secs(10);
    while size_of_y() != 3 {
        assert!(Instant::now() < end, "{:?}", live.handle.stats());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(flags_of(b"a/b"), Attrs::READONLY);
    mode("a/b", 0o755);
    wait(b"a/b", 0);
    mode("a/x.txt", 0o644);
    wait(b"a/x.txt", 0);
    assert!(read_only().contains(&b".dot".to_vec()));
}
