//! What the disk and the system say of entries that are to be deleted together
//! (`appcore::aside`), and the two ways they go: into the bin, or for good once the person said
//! so. All of it waits for the disk: off the interface thread.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io;
use std::path::{Path, PathBuf};

use appcore::actions::Stays;
use appcore::aside::{Held, Kept, Reach, Stamp};
use oskit::path::below;

#[cfg(windows)]
#[path = "recycle/windows.rs"]
mod imp;
#[cfg(not(windows))]
#[path = "recycle/unix.rs"]
mod imp;

#[cfg(any(windows, test))]
mod whole;

/// What happens to an entry of a drive that is sent to the bin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bin {
    /// It is kept there, while there is room, where the system says how much.
    Takes(Option<Room>),
    /// The drive has no bin, or its bin is set to delete at once.
    Refuses,
}

/// A bin's bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Room {
    /// The most it holds: something larger is deleted at once.
    pub most: u64,
    /// What it still holds before the oldest things in it go.
    pub left: u64,
}

/// A folder that a cloud service keeps the same on other devices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Synced {
    pub folder: PathBuf,
    pub service: String,
}

/// Whether only its cloud service has the file `m` is of: reading it would download it.
pub fn online(m: &std::fs::Metadata) -> bool {
    imp::online(m)
}

/// What `path` is now, without following a link; `None` when there is nothing.
pub fn stamp(path: &Path) -> io::Result<Option<Stamp>> {
    match imp::stamp(path) {
        Ok(s) => Ok(Some(s)),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// When what is at `path` came there or was last changed in any way, in Unix seconds, as far as
/// the system says: moving or copying an entry can leave the time it was written as it was.
pub fn came(path: &Path) -> Option<i64> {
    imp::came(path).ok()
}

/// The places never offered, with their real paths: the system's, the account's, the synced
/// folders themselves, and `own`, the folders this program keeps its data in.
pub fn kept(own: &[PathBuf], synced: &[Synced]) -> Kept {
    let mut places = imp::kept();
    places.extend(own.iter().map(|p| (p.clone(), Reach::Below)));
    places.extend(synced.iter().map(|s| (s.folder.clone(), Reach::Itself)));
    let real_of = |p: PathBuf| real(&p).unwrap_or(p);
    let places = places
        .into_iter()
        .filter(|(p, _)| p.is_absolute())
        .map(|(p, reach)| (real_of(p), reach));
    let home = oskit::dirs::home().filter(|_| cfg!(unix)).map(real_of);
    Kept::new(match home {
        Some(home) => places.flat_map(|p| but_home(p, &home)).collect(),
        None => places.collect(),
    })
}

/// `place`, unless `home` lies in it: then the folders on the way to `home` and the others
/// beside that way. Some systems have the accounts in `/var/home`, and `/var` is the system's.
fn but_home(place: (PathBuf, Reach), home: &Path) -> Vec<(PathBuf, Reach)> {
    let (top, reach) = place;
    if reach == Reach::Itself || top == home || !below(home, &top) {
        return vec![(top, reach)];
    }
    let mut v = Vec::new();
    for at in home.ancestors().skip(1).take_while(|p| below(p, &top)) {
        v.push((at.to_path_buf(), Reach::Itself));
        // The other accounts are not the system's.
        if home.parent() == Some(at) && at != top {
            continue;
        }
        let beside = std::fs::read_dir(at).into_iter().flatten().flatten();
        let beside = beside.map(|e| e.path()).filter(|p| !below(home, p));
        v.extend(beside.map(|p| (p, Reach::Below)));
    }
    v
}

/// The cloud services' folders on this computer.
pub fn synced() -> Vec<Synced> {
    let mut v = imp::synced();
    for s in &mut v {
        s.folder = real(&s.folder).unwrap_or(std::mem::take(&mut s.folder));
    }
    v
}

/// The path `path` leads to, links followed. Two are compared in this form only: Windows has
/// more than one way to write the same.
pub fn real(path: &Path) -> io::Result<PathBuf> {
    imp::real(path)
}

/// `path` as something to set aside, which holds `bytes` in `files` files. `Err` says why it
/// may not be.
pub fn hold(path: &Path, bytes: u64, files: u64, kept: &Kept) -> Result<Held, String> {
    let name = path.display();
    if imp::misread(path) {
        return Err(format!(
            "{name} is not deleted from here: Windows takes a name that ends in a dot or a space \
             for another one"
        ));
    }
    let stamp = match stamp(path) {
        Ok(Some(s)) => s,
        Ok(None) => return Err(format!("{name} is not there any more")),
        Err(e) => return Err(format!("{name} cannot be read: {e}")),
    };
    if stamp.link {
        return Err(format!("{name} is a link: what it leads to would stay"));
    }
    let real = real(path).map_err(|e| format!("{name}: {e}"))?;
    if !kept.offers(&real) || imp::is_system(&real) {
        return Err(format!(
            "{name} is not deleted from here: the system, your account or a program needs it"
        ));
    }
    if let Some(at) = imp::mounted(&real) {
        return Err(format!(
            "{name} is not deleted from here: another drive or folder is mounted at {}",
            at.display()
        ));
    }
    Ok(Held {
        path: path.to_path_buf(),
        bytes: if stamp.is_dir { bytes } else { stamp.size },
        files,
        beside: 0,
        online: 0,
        stamp,
    })
}

/// Where another drive or folder is mounted at or below `path`: it would go too.
pub fn mounted(path: &Path) -> Option<PathBuf> {
    imp::mounted(&real(path).ok()?)
}

/// What the disk itself says a folder holds. The index leaves names and places out.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Measured {
    pub bytes: u64,
    pub files: u64,
    /// How much in it could not be read: it holds more than this says.
    pub unread: u64,
    /// The files that only their cloud service has, and their bytes.
    pub online: u64,
    pub online_bytes: u64,
    /// The names of the folders in it that the map leaves out, and all the bytes in them.
    pub left_out: BTreeSet<OsString>,
    pub left_out_bytes: u64,
    /// The same for the same names, sizes and write times, in whatever order they were read.
    pub print: u64,
}

impl Measured {
    fn note(&mut self, what: impl Hash) {
        let mut h = DefaultHasher::new();
        what.hash(&mut h);
        self.print = self.print.wrapping_add(h.finish());
    }
}

/// Go through the folder `path`, never into what a link leads to. `mapped` says whether the map
/// holds a folder, and `stop` ends it early, with what it has so far.
pub fn measure(path: &Path, mapped: impl Fn(&Path) -> bool, stop: impl Fn() -> bool) -> Measured {
    let mut m = Measured::default();
    // On Windows, the form in which a name that ends in a dot is not taken for another.
    let root = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let known = mapped(path);
    // Each by its path in the folder, and whether the map holds it.
    let mut todo = vec![(PathBuf::new(), known)];
    while let Some((at, on_map)) = todo.pop() {
        let Ok(entries) = std::fs::read_dir(root.join(&at)) else {
            m.unread += 1;
            m.note((&at, "unread"));
            continue;
        };
        for e in entries {
            if stop() {
                return m;
            }
            let Ok((e, meta)) = e.and_then(|e| e.metadata().map(|m| (e, m))) else {
                m.unread += 1;
                m.note((&at, "unread in it"));
                continue;
            };
            let inner = at.join(e.file_name());
            if meta.is_dir() {
                let there = on_map && mapped(&path.join(&inner));
                if on_map && !there {
                    m.left_out.insert(e.file_name());
                }
                m.note(&inner);
                todo.push((inner, there));
                continue;
            }
            m.bytes += meta.len();
            m.files += 1;
            if known && !on_map {
                m.left_out_bytes += meta.len();
            }
            if online(&meta) {
                m.online += 1;
                m.online_bytes += meta.len();
            }
            m.note((&inner, meta.len(), imp::written(&meta)));
        }
    }
    m
}

/// What sending `path` to the bin does.
pub fn bin(path: &Path) -> Bin {
    imp::bin(path)
}

/// Move `path` to the bin. It is never deleted for good: where no bin takes it, it stays.
pub fn throw(path: &Path) -> Result<(), Stays> {
    imp::throw(path)
}

/// Send all of `paths` to the bin. `Err` says what the system said; some may
/// have gone all the same (`left`).
pub fn move_all(paths: &[PathBuf]) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    imp::move_all(paths)
}

/// Delete `path` for good, a folder with all in it. A link is deleted, never followed.
pub fn delete(path: &Path) -> io::Result<()> {
    let kind = std::fs::symlink_metadata(path)?.file_type();
    if kind.is_dir() {
        // It takes links in the folder away without going into them.
        std::fs::remove_dir_all(path)
    } else {
        imp::delete_one(path, kind)
    }
}

/// Those of `paths` that may still be there. One is gone only when its folder is there without
/// it: a drive that went away took nothing to the bin.
pub fn left(paths: &[PathBuf]) -> Vec<PathBuf> {
    let gone = |p: &PathBuf| {
        let e = std::fs::symlink_metadata(p).err();
        e.is_some_and(|e| e.kind() == io::ErrorKind::NotFound)
            && p.parent().is_some_and(Path::is_dir)
    };
    paths.iter().filter(|p| !gone(p)).cloned().collect()
}

/// Put back what was moved to the bin from `paths` since `since`. How many came back.
#[cfg(target_os = "linux")]
pub fn restore(paths: &[PathBuf], since: std::time::SystemTime) -> Result<usize, String> {
    imp::restore(paths, since)
}

/// Empty the bins of all drives: Windows asks first.
#[cfg(windows)]
pub fn empty() -> Result<(), String> {
    imp::empty()
}

/// Show the bin in the file manager.
pub fn show() -> Result<(), String> {
    imp::show()
}

#[cfg(test)]
mod tests {
    use super::*;
    use appcore::aside::{check, Changed};

    #[test]
    fn what_was_moved_came_just_now() {
        let d = testkit::TempDir::new();
        std::fs::create_dir(d.join("from")).unwrap();
        let now = oskit::now();
        std::fs::rename(d.join("from"), d.join("to")).unwrap();
        let at = came(&d.join("to")).unwrap();
        assert!((at - now).abs() < 100, "{at} {now}");
        assert_eq!(came(&d.join("from")), None);
    }

    #[test]
    fn a_file_put_in_the_place_of_another_is_another() {
        let d = testkit::TempDir::new();
        let f = d.join("f");
        std::fs::write(&f, b"one").unwrap();
        let held = hold(&f, 0, 1, &Kept::default()).unwrap();
        assert_eq!((held.bytes, held.stamp.names), (3, 1));
        let now = || stamp(&f).unwrap();
        assert_eq!(check(&held, now().as_ref(), None), Ok(()));
        // As an editor saves: a new file, renamed over it.
        std::fs::write(d.join("g"), b"two").unwrap();
        std::fs::rename(d.join("g"), &f).unwrap();
        assert_eq!(check(&held, now().as_ref(), None), Err(Changed::Other));
        std::fs::remove_file(&f).unwrap();
        assert_eq!(check(&held, now().as_ref(), None), Err(Changed::Gone));
    }

    #[test]
    fn a_second_name_is_seen() {
        let d = testkit::TempDir::new();
        std::fs::write(d.join("f"), b"one").unwrap();
        std::fs::hard_link(d.join("f"), d.join("g")).unwrap();
        let held = hold(&d.join("f"), 0, 1, &Kept::default()).unwrap();
        assert_eq!((held.stamp.names, held.frees()), (2, 0));
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn what_was_moved_to_the_bin_comes_back() {
        // Into the bin of the drive of the temporary folder, or of the account; put back at
        // once, and only these.
        let d = testkit::TempDir::new();
        let (a, b) = (d.join("a"), d.join("b"));
        std::fs::create_dir(&a).unwrap();
        std::fs::write(a.join("f"), b"x").unwrap();
        std::fs::write(&b, b"y").unwrap();
        let (paths, since) = ([a.clone(), b.clone()], std::time::SystemTime::now());
        move_all(&paths).unwrap();
        assert!(left(&paths).is_empty());
        assert_eq!(restore(&paths, since), Ok(2));
        assert_eq!(std::fs::read(a.join("f")).unwrap(), b"x");
        assert_eq!(std::fs::read(&b).unwrap(), b"y");
        assert_eq!(restore(&paths, since), Ok(0));
    }

    /// By hand only: what it moves stays in the bin.
    #[test]
    #[ignore]
    #[cfg(windows)]
    fn a_list_goes_to_the_bin_in_one_go() {
        let d = testkit::TempDir::new();
        let (a, b) = (d.join("a"), d.join("b \u{5d0}.txt"));
        std::fs::create_dir(&a).unwrap();
        std::fs::write(a.join("f"), b"x").unwrap();
        std::fs::write(&b, b"y").unwrap();
        std::fs::write(d.join("stays"), b"z").unwrap();
        assert!(matches!(bin(&a), Bin::Takes(_)));
        move_all(&[a.clone(), b.clone()]).unwrap();
        assert!(left(&[a, b]).is_empty() && d.join("stays").exists());
    }

    #[test]
    fn deleting_for_good_takes_a_folder_and_never_what_a_link_leads_to() {
        let d = testkit::TempDir::new();
        let (gone, stays) = (d.join("gone"), d.join("stays"));
        std::fs::create_dir_all(gone.join("deep")).unwrap();
        std::fs::create_dir(&stays).unwrap();
        std::fs::write(gone.join("deep/f"), b"x").unwrap();
        std::fs::write(stays.join("kept"), b"x").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&stays, gone.join("in")).unwrap();
            let link = d.join("link");
            std::os::unix::fs::symlink(&stays, &link).unwrap();
            assert!(hold(&link, 0, 0, &Kept::default()).is_err());
            delete(&link).unwrap();
            assert!(std::fs::symlink_metadata(&link).is_err());
        }
        let paths = [gone.clone(), stays.clone()];
        assert_eq!(left(&paths).len(), 2);
        delete(&gone).unwrap();
        assert_eq!(left(&paths), paths[1..]);
        assert!(stays.join("kept").exists());
        assert!(delete(&gone).is_err());
    }

    #[test]
    fn the_account_and_this_program_s_data_are_never_offered() {
        let d = testkit::TempDir::new();
        let own = d.join("own");
        let cloud = d.join("cloud");
        std::fs::create_dir_all(own.join("index")).unwrap();
        std::fs::create_dir_all(cloud.join("photos")).unwrap();
        let synced = [Synced {
            folder: cloud.clone(),
            service: "Cloud".into(),
        }];
        let k = kept(&[own.join("index")], &synced);
        let ok = |p: &Path| hold(p, 0, 0, &k).is_ok();
        assert!(!ok(&own) && !ok(&own.join("index")) && !ok(&d) && !ok(&cloud));
        assert!(ok(&cloud.join("photos")));
        let home = oskit::dirs::home().unwrap();
        assert!(!k.offers(&real(&home).unwrap()));
        // Reached through a link all the same.
        #[cfg(unix)]
        {
            std::fs::create_dir(d.join("way")).unwrap();
            std::os::unix::fs::symlink(&own, d.join("way/in")).unwrap();
            assert!(!ok(&d.join("way/in/index")));
        }
    }

    #[test]
    fn a_folder_is_measured_by_the_disk_and_links_are_not_followed() {
        let d = testkit::TempDir::new();
        let top = d.join("top");
        std::fs::create_dir_all(top.join("out/deep/out")).unwrap();
        std::fs::create_dir(top.join("in")).unwrap();
        std::fs::write(top.join("a"), [0; 10]).unwrap();
        std::fs::write(top.join("in/b"), [0; 20]).unwrap();
        std::fs::write(top.join("out/deep/c"), [0; 30]).unwrap();
        let of = |p: &Path| measure(p, |p| !p.ends_with("out"), || false);
        let m = of(&top);
        assert_eq!((m.bytes, m.files, m.unread), (60, 3, 0));
        // By the folder where it begins, once.
        assert_eq!(m.left_out, ["out".into()].into());
        assert_eq!(m.left_out_bytes, 30);
        assert_eq!(of(&top), m);
        // Of a folder that the map does not hold itself, nothing can be told apart.
        let unknown = measure(&top, |_| false, || false);
        assert_eq!((unknown.bytes, unknown.left_out_bytes), (60, 0));
        assert!(unknown.left_out.is_empty() && unknown.print == m.print);
        #[cfg(unix)]
        {
            let large = d.join("large");
            std::fs::create_dir(&large).unwrap();
            std::fs::write(large.join("f"), [0; 100_000]).unwrap();
            std::os::unix::fs::symlink(&large, top.join("link")).unwrap();
            let now = of(&top);
            assert!(now.files == 4 && now.bytes < 10_000 && now.print != m.print);
        }
        assert_eq!(of(&d.join("nothing")).unread, 1);
        assert_eq!(measure(&top, |_| true, || true), Measured::default());
    }

    #[test]
    fn what_cannot_be_reached_is_not_taken_for_gone() {
        let d = testkit::TempDir::new();
        let away = d.join("no such folder/f");
        assert_eq!(left(&[d.join("f"), away.clone()]), [away]);
    }

    /// `/home` is a link into `/var` on some systems.
    #[test]
    fn accounts_in_a_system_folder_are_offered_and_the_rest_of_it_is_not() {
        let d = testkit::TempDir::new();
        let (var, home) = (d.join("var"), d.join("var/home/dana"));
        for p in ["lib/x", "log", "home/dana/films", "home/noa/films"] {
            std::fs::create_dir_all(var.join(p)).unwrap();
        }
        let k = Kept::new(but_home((var.clone(), Reach::Below), &home));
        for no in ["", "lib", "lib/x", "log", "home", "home/dana/.."] {
            assert!(!k.offers(&var.join(no)), "{no}");
        }
        assert!(k.offers(&home.join("films")) && k.offers(&var.join("home/noa/films")));
        // A home right in it: what is beside that stays.
        let k = Kept::new(but_home((var.clone(), Reach::Below), &var.join("home")));
        assert!(k.offers(&home) && !k.offers(&var.join("lib/x")) && !k.offers(&var));
        // One that is elsewhere changes nothing.
        let place = (var.join("lib"), Reach::Below);
        assert_eq!(but_home(place.clone(), &home), [place]);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_place_where_something_is_mounted_is_not_set_aside() {
        let why = hold(Path::new("/proc"), 0, 0, &Kept::default()).unwrap_err();
        assert!(why.ends_with("mounted at /proc"), "{why}");
    }

    #[test]
    #[cfg(windows)]
    fn a_name_that_windows_takes_for_another_is_not_set_aside() {
        let d = testkit::TempDir::new();
        std::fs::create_dir(d.join("a")).unwrap();
        assert!(hold(&d.join("a"), 0, 0, &Kept::default()).is_ok());
        let why = hold(&d.join("a."), 0, 0, &Kept::default()).unwrap_err();
        assert!(why.contains("ends in a dot"), "{why}");
        // One is measured as itself all the same, not as the folder without the dot.
        std::fs::write(d.join("a/f"), [0; 10]).unwrap();
        let odd = d.canonicalize().unwrap().join("a.");
        std::fs::create_dir(&odd).unwrap();
        std::fs::write(odd.join("g"), [0; 5]).unwrap();
        let m = measure(&d, |_| true, || false);
        assert_eq!((m.bytes, m.files), (15, 2));
        std::fs::remove_dir_all(&odd).unwrap();
    }
}
