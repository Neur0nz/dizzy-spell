//! The index in a folder the person chose, on another drive say: the choice is kept beside the
//! default folder (`index-folder.conf`), and the index there now is moved at the next start,
//! before anything opens it. Not in the settings folder: the file also holds how far a move has
//! got, and an older copy of it put back there would have the wrong folder cleared.

use crate::{limit, tiny, Engine, Progress, Shared, Status};
use oskit::lock;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// How often a chosen folder that is not there is looked for (`Engine::wait_for_folder`): at
/// first, and once that has lasted `LOOK_OFTEN_FOR`.
const LOOK: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 3000 });
const LOOK_LATER: Duration = Duration::from_secs(60);
const LOOK_OFTEN_FOR: Duration = Duration::from_secs(300);
/// How long a network drive may take to say anything at all: a NAS starting its disks takes
/// some ten seconds.
const ANSWERS_WITHIN: Duration = Duration::from_secs(15);

/// The folder made for the index inside the one chosen: the index owns every file in its folder.
pub const FOLDER: &str = "dizzy-spell-index";

/// The name of the folder to make in `chosen`. On a network drive it says whose it is: another
/// computer may choose the same folder, and would open this one's index as its own.
fn name_in(chosen: &Path) -> String {
    match ingest::on_network(chosen) {
        true => oskit::dirs::index_folder_on_share(),
        false => FOLDER.into(),
    }
}

const HEADER: &str = "# Where Dizzy Spell keeps its index. Set in Settings.";
/// The lock file of a save folder (`index_core::lock_folder`): it stays where it is.
const LOCK: &str = "lock";

/// Where the choice is kept for an index saved in `home` by default.
pub fn index_folder_path(home: &Path) -> PathBuf {
    home.with_file_name("index-folder.conf")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Choice {
    /// The index's folder; `None` for the default one.
    pub(crate) folder: Option<PathBuf>,
    /// Where the index still is, until it has been moved to `folder`.
    pub(crate) was: Option<PathBuf>,
    /// The files are being renamed from `was` into `folder`, which was cleared before: each is
    /// in one of the two. Such a move is gone on with; neither folder is an index until then.
    moving: bool,
    /// A folder the index was copied from, whose files are still to be removed.
    left: Option<PathBuf>,
}

impl Choice {
    /// Where the index is now.
    pub(crate) fn now(&self, home: &Path) -> PathBuf {
        self.was.clone().unwrap_or_else(|| self.next(home))
    }

    /// Where it is from the next start on.
    fn next(&self, home: &Path) -> PathBuf {
        self.folder.clone().unwrap_or_else(|| home.to_path_buf())
    }

    /// `Err` for a folder whose name the file cannot hold: it would name another one.
    fn to_text(&self) -> io::Result<String> {
        let mut s = format!("{HEADER}\n");
        for (key, dir) in [
            ("folder", &self.folder),
            ("move_from", &self.was),
            ("remove", &self.left),
        ] {
            let Some(dir) = dir else { continue };
            let name = dir.to_str().filter(|d| !d.contains(['\n', '\r']));
            let Some(name) = name else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("the name of {} is not plain text", dir.display()),
                ));
            };
            s.push_str(&format!("{key} = {name}\n"));
        }
        if self.moving {
            s.push_str("moving = yes\n");
        }
        Ok(s)
    }

    fn from_text(text: &str) -> io::Result<Choice> {
        let mut c = Choice::default();
        for l in text.lines().filter(|l| !l.starts_with('#')) {
            // Not trimmed at the end: a folder's name may end in a space.
            let Some((k, v)) = l.split_once(" = ") else {
                continue;
            };
            let slot = match k {
                "folder" => &mut c.folder,
                "move_from" => &mut c.was,
                "remove" => &mut c.left,
                "moving" => {
                    c.moving = v == "yes";
                    continue;
                }
                _ => continue,
            };
            let dir = PathBuf::from(v);
            if !dir.is_absolute() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("not a whole path: {v}"),
                ));
            }
            *slot = Some(dir);
        }
        Ok(c)
    }

    /// The choice kept for `home`; the default folder when there is none.
    fn load(home: &Path) -> io::Result<Choice> {
        match std::fs::read_to_string(index_folder_path(home)) {
            Ok(t) => Choice::from_text(&t),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Choice::default()),
            Err(e) => Err(e),
        }
    }

    fn save(&self, home: &Path) -> io::Result<()> {
        let path = index_folder_path(home);
        if *self == Choice::default() {
            return match std::fs::remove_file(&path) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        let text = self.to_text()?;
        let dir = path.parent().unwrap_or(home);
        std::fs::create_dir_all(dir)?;
        #[cfg(test)]
        if tests::unwritable(&path).exists() {
            return Err(io::Error::other("a test blocks it"));
        }
        oskit::file::replace(&path, text.as_bytes())?;
        sync_folder(dir);
        Ok(())
    }
}

/// The choice as the engine holds it.
#[derive(Clone, Debug, Default)]
pub(crate) struct Kept {
    pub(crate) choice: Choice,
    /// Why the index was not moved, or the choice could not be read.
    problem: Option<String>,
    /// The choice could not be read, so nobody knows where the index is: nothing is opened or
    /// built until it reads or a folder is chosen again.
    unread: bool,
}

impl Kept {
    pub(crate) fn load(home: &Path) -> Kept {
        match Choice::load(home) {
            Ok(choice) => Kept {
                choice,
                ..Kept::default()
            },
            Err(e) => Kept {
                choice: Choice::default(),
                problem: Some(format!(
                    "the folder chosen for the index cannot be read from {} ({e}). Choose the \
                     folder again in Settings",
                    index_folder_path(home).display()
                )),
                unread: true,
            },
        }
    }
}

/// Where the index is kept, for a settings screen (`Engine::index_folder`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexFolder {
    /// The folder it is in now.
    pub now: PathBuf,
    /// The folder it moves to at the next start.
    pub next: Option<PathBuf>,
    /// Whether the choice in force, `next` when there is one, is the default folder. False
    /// while the choice cannot be read.
    pub default: bool,
    /// Why the index was not moved at this start, or the choice could not be read.
    pub problem: Option<String>,
}

/// Bytes read at a time while an index is copied to another drive.
const BLOCK: usize = 4 << 20;

impl Shared {
    /// Where the index is saved; `None` keeps it in memory only.
    pub(crate) fn store_dir(&self) -> Option<PathBuf> {
        lock(&self.store_dir).clone()
    }
}

impl Engine {
    /// Where the index is kept and where it goes next; `None` for one kept in memory only.
    pub fn index_folder(&self) -> Option<IndexFolder> {
        let home = self.shared.home_dir.as_deref()?;
        let c = lock(&self.shared.folder);
        Some(IndexFolder {
            now: c.choice.now(home),
            next: c.choice.was.as_ref().map(|_| c.choice.next(home)),
            default: c.choice.folder.is_none() && !c.unread,
            problem: c.problem.clone(),
        })
    }

    /// Keep `kept` as the choice, and what it says of where the index is now.
    fn keep(&self, home: &Path, kept: Kept) {
        let now = Some(kept.choice.now(home));
        *lock(&self.shared.folder) = kept;
        let old = std::mem::replace(&mut *lock(&self.shared.store_dir), now.clone());
        if old != now {
            *lock(&self.shared.slow_drive) = None;
        }
    }

    /// Keep the index in a folder of its own inside `chosen`, or in the default folder with
    /// `None`, from the next start on; the index there now is moved then. When the folder it is
    /// in is gone already, there is nothing to move, and the next start indexes afresh. `Err`
    /// says why the folder cannot hold it, and nothing changes. May wait for drives to wake.
    pub fn set_index_folder(&self, chosen: Option<&Path>) -> Result<(), String> {
        let home = self
            .shared
            .home_dir
            .clone()
            .ok_or("this index is kept in memory only")?;
        let _one = self.shared.folder_use.try_lock().map_err(|_| {
            "the index is being moved, or another folder is being looked at. Choose again in a \
             moment"
        })?;
        // Not locked while drives are looked at: the window reads it (`index_folder`).
        let held = lock(&self.shared.folder).clone();
        let old = &held.choice;
        let (now, old_next) = (old.now(&home), old.next(&home));
        let folder = chosen
            .map(|c| {
                let name = name_in(c);
                if c.file_name().is_some_and(|n| *n == *name) || c == home {
                    c.to_path_buf()
                } else {
                    c.join(name)
                }
            })
            .filter(|f| *f != home);
        let next = folder.clone().unwrap_or_else(|| home.clone());
        // A move cut short has files in both folders: it can end in either.
        let halfway = old.moving && now.is_dir() && old_next.is_dir();
        let was = if halfway && next == now {
            Some(old_next.clone())
        } else if halfway && next != old_next {
            return Err(format!(
                "the index is still being moved to {}. Start again to end that first",
                old_next.display()
            ));
        } else {
            // With the choice unread, the index is taken to be where the person says. A folder
            // gone now leaves nothing to move; one gone at the next start is waited for
            // (`folder_unusable`).
            (next != now && !held.unread && now.is_dir()).then(|| now.clone())
        };
        if next != now || !next.is_dir() {
            if let Some(f) = &folder {
                self.check_folder(f)?;
            }
        }
        if was.as_ref() == Some(&now) && !halfway && !ingest::same_drive(&now, &next) {
            let size = limit::disk_use(&now).unwrap_or(0);
            if let Some(why) = self.no_space_for(size, 0, &next) {
                leave(&next);
                return Err(why);
            }
        }
        let choice = Choice {
            folder,
            was,
            moving: halfway,
            left: old.left.clone().filter(|l| *l != next),
        };
        choice.save(&home).map_err(|e| {
            if next != now && next != old_next {
                leave(&next);
            }
            format!(
                "cannot write {} ({e}); nothing changed",
                index_folder_path(&home).display()
            )
        })?;
        // A folder made for a choice since taken back.
        if old.was.is_some() && old_next != next && !halfway {
            leave(&old_next);
        }
        self.keep(
            &home,
            Kept {
                choice,
                ..Kept::default()
            },
        );
        Ok(())
    }

    /// Whether the index can be kept in `f`, made if it is not there.
    fn check_folder(&self, f: &Path) -> Result<(), String> {
        if !f.is_absolute() || f.to_str().is_none_or(|s| s.contains(['\n', '\r'])) {
            return Err("this folder's name cannot be kept in the settings".into());
        }
        // Taking the lock shows that files can be written there.
        index_core::lock_folder(f)
            .map(drop)
            .map_err(|e| format!("{} cannot hold the index: {e}", f.display()))
    }

    /// Read the choice again when it could not be read before.
    pub(crate) fn read_folder_again(&self) {
        let Some(home) = self.shared.home_dir.as_deref() else {
            return;
        };
        let _one = lock(&self.shared.folder_use);
        if lock(&self.shared.folder).unread {
            self.keep(home, Kept::load(home));
        }
    }

    /// Why the index's folder cannot be used: the choice cannot be read, a move is halfway, or
    /// the folder was chosen by the person and its drive is not there. It was made when it was
    /// chosen, so a missing one is not made anew: on Linux that would be a folder under the
    /// empty mount point, on the very drive the index was moved from.
    pub(crate) fn folder_unusable(&self) -> Option<String> {
        let home = self.shared.home_dir.as_deref()?;
        let c = lock(&self.shared.folder).clone();
        if c.unread {
            return c.problem;
        }
        let now = c.choice.now(home);
        if now != home && !now.is_dir() {
            return Some(format!(
                "the index is kept in {}, which is not there. Connect its drive, or choose \
                 another folder in Settings",
                now.display()
            ));
        }
        c.choice.moving.then(|| {
            format!(
                "the index is partly in {} and partly in {}: {}. Start again to end the move",
                now.display(),
                c.choice.next(home).display(),
                c.problem
                    .as_deref()
                    .unwrap_or("another process may be moving it")
            )
        })
    }

    /// Whether the index's folder can be asked about: a network drive may keep whoever asks
    /// waiting for as long as its server is silent.
    pub(crate) fn folder_answers(&self) -> bool {
        let Some(dir) = self.shared.store_dir() else {
            return true;
        };
        self.slow_drive() != Some(crate::SlowDrive::Network)
            || oskit::done_within(ANSWERS_WITHIN, "ask", move || {
                let _ = std::fs::metadata(dir);
            })
    }

    /// Index once the chosen folder is there, where it was not and the status says `why`: a
    /// network drive may be connected only after the person signed in, and the app started.
    pub(crate) fn wait_for_folder(&self, why: String) {
        let there = |e: &Engine| e.shared.store_dir().is_some_and(|d| d.is_dir());
        let unread = lock(&self.shared.folder).unread;
        if unread || there(self) || self.shared.folder_awaited.swap(true, Ordering::SeqCst) {
            return;
        }
        let left = self.downgrade();
        oskit::spawn("folder", move || {
            let since = Instant::now();
            loop {
                std::thread::sleep(match since.elapsed() < LOOK_OFTEN_FOR {
                    true => LOOK,
                    false => LOOK_LATER,
                });
                let Some(e) = left.upgrade() else {
                    return;
                };
                let Ok(one) = e.shared.restarting.try_lock() else {
                    continue;
                };
                // Closed, or indexed some other way meanwhile (another folder chosen, say).
                let as_left = matches!(&*lock(&e.shared.status), Status::Failed(w) if *w == why);
                let over = e.is_shut_down() || !as_left || !e.nothing_runs();
                if over || there(&e) {
                    e.shared.folder_awaited.store(false, Ordering::SeqCst);
                    if !over {
                        e.index_now();
                    }
                    return;
                }
                drop(one);
            }
        });
    }

    /// Move the index to the folder chosen since it was last opened. Left where it is while
    /// another process has either folder, when its drive is not there (`folder_unusable`), or
    /// when it cannot be moved (`IndexFolder::problem`).
    pub(crate) fn move_index(&self) {
        let Some(home) = self.shared.home_dir.clone() else {
            return;
        };
        let _one = lock(&self.shared.folder_use);
        self.clear_left(&home);
        let Some(from) = lock(&self.shared.folder).choice.was.clone() else {
            return;
        };
        let held = if from.is_dir() {
            match index_core::lock_folder(&from) {
                Ok(l) => Some(l),
                Err(_) => return,
            }
        } else if from == home {
            // The default folder is on the drive the choice was read from: it was never made,
            // or is empty and gone, and there is nothing to move.
            None
        } else {
            return;
        };
        // Read again now that the folder is held: another engine may have moved the index
        // since, and clearing the new folder for a second move would lose it.
        let mut kept = Kept::load(&home);
        if kept.unread || kept.choice.was.as_ref() != Some(&from) {
            return self.keep(&home, kept);
        }
        let to = kept.choice.next(&home);
        let locked = if to == home || to.is_dir() {
            index_core::lock_folder(&to).map_err(|e| e.to_string())
        } else {
            Err(format!("{} is not there", to.display()))
        };
        let moved = locked.and_then(|lock| {
            let old = match &held {
                Some(_) => self.move_files(&home, &mut kept.choice, &from, &to)?,
                None => Vec::new(),
            };
            let done = Choice {
                folder: kept.choice.folder.clone(),
                left: (!old.is_empty()).then(|| from.clone()),
                ..Choice::default()
            };
            // Copied files are the index once that is recorded, and only then do the old ones
            // go. Renamed ones are the index already: unrecorded, the next start finds the
            // move begun and nothing left to rename.
            let saved = done.save(&home);
            if let (Err(e), false) = (&saved, old.is_empty()) {
                remove_copies(&old, &to);
                return Err(e.to_string());
            }
            Ok((lock, done, old, saved.is_ok()))
        });
        match moved {
            Ok((lock, choice, old, saved)) => {
                self.keep(
                    &home,
                    Kept {
                        choice,
                        ..Kept::default()
                    },
                );
                for f in &old {
                    let _ = std::fs::remove_file(f);
                }
                drop((lock, held));
                if !old.is_empty() {
                    self.clear_left(&home);
                } else if saved {
                    leave(&from);
                }
            }
            Err(why) => {
                kept.problem = Some(format!("the index was not moved: {why}"));
                self.keep(&home, kept);
            }
        }
        self.shared.bump();
    }

    /// Remove the index's files from the folder it was copied from, where the app ended before
    /// it did or a file was in use; tried at each start until the folder is gone.
    fn clear_left(&self, home: &Path) {
        let mut kept = lock(&self.shared.folder).clone();
        let Some(dir) = kept.choice.left.take() else {
            return;
        };
        if dir != kept.choice.now(home) && dir != kept.choice.next(home) {
            if dir.is_dir() {
                let Ok(lock) = index_core::lock_folder(&dir) else {
                    return;
                };
                tiny::clear_for_tiny(&dir);
                drop(lock);
                leave(&dir);
            }
            // Not there: gone, or its drive is.
            if dir.is_dir() || !dir.parent().is_some_and(Path::is_dir) {
                return;
            }
        }
        if kept.choice.save(home).is_ok() {
            self.keep(home, kept);
        }
    }

    /// Put the index's files in `from` into `to`: renamed on one drive, else copied. Answers
    /// the files to remove once the move is recorded. On an error `from` has them all, unless
    /// `choice` still says `moving`.
    fn move_files(
        &self,
        home: &Path,
        choice: &mut Choice,
        from: &Path,
        to: &Path,
    ) -> Result<Vec<PathBuf>, String> {
        let files = files_in(from).map_err(|e| e.to_string())?;
        if choice.moving {
            return self.rename_files(home, choice, from, to);
        }
        if files.is_empty() {
            // No index to move: one in `to` may be the only one.
            return Ok(Vec::new());
        }
        // What an earlier try or an index of before left there.
        tiny::clear_for_tiny(to);
        if ingest::same_drive(from, to) {
            // Recorded before the first file goes, so that a start after a crash goes on
            // rather than clear the files already there.
            choice.moving = true;
            if let Err(e) = choice.save(home) {
                choice.moving = false;
                return Err(e.to_string());
            }
            return self.rename_files(home, choice, from, to);
        }
        let size = limit::disk_use(from).unwrap_or(0);
        if let Some(why) = self.no_space_for(size, 0, to) {
            return Err(why);
        }
        self.report(None, Status::Indexing(Progress::Starting));
        let mut buf = vec![0; BLOCK];
        for f in &files {
            let there = to.join(f.file_name().unwrap_or_default());
            if let Err(e) = self.copy(f, &there, &mut buf) {
                remove_copies(&files, to);
                return Err(e.to_string());
            }
        }
        sync_folder(to);
        Ok(files)
    }

    /// Rename what is left of the index in `from` into `to`; when that fails, all of it back.
    fn rename_files(
        &self,
        home: &Path,
        choice: &mut Choice,
        from: &Path,
        to: &Path,
    ) -> Result<Vec<PathBuf>, String> {
        if let Err(e) = rename_all(from, to) {
            if rename_all(to, from).is_ok() {
                choice.moving = false;
                // Unrecorded, the next start goes on with the move without clearing `to`.
                let _ = choice.save(home);
            }
            return Err(e.to_string());
        }
        sync_folder(to);
        Ok(Vec::new())
    }

    /// Copy one file and make it durable; stops when the engine closes.
    fn copy(&self, from: &Path, to: &Path, buf: &mut [u8]) -> io::Result<()> {
        let mut r = std::fs::File::open(from)?;
        let mut w = std::fs::File::create(to)?;
        loop {
            if self.shared.closing.load(Ordering::SeqCst) {
                return Err(io::Error::other("the app closed"));
            }
            let n = r.read(buf)?;
            if n == 0 {
                return w.sync_all();
            }
            w.write_all(&buf[..n])?;
        }
    }
}

/// The files of the index in `dir`, all but its lock.
fn files_in(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut v = Vec::new();
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        if e.file_type()?.is_file() && e.file_name() != LOCK {
            v.push(e.path());
        }
    }
    Ok(v)
}

/// Rename the index's files in `from` into `to`, up to the first that fails.
fn rename_all(from: &Path, to: &Path) -> io::Result<()> {
    for f in files_in(from)? {
        std::fs::rename(&f, to.join(f.file_name().unwrap_or_default()))?;
    }
    Ok(())
}

/// Remove the copies of `files` in `to`.
fn remove_copies(files: &[PathBuf], to: &Path) {
    for f in files {
        let _ = std::fs::remove_file(to.join(f.file_name().unwrap_or_default()));
    }
}

/// Make the renames in `dir` so far durable. Windows cannot open a folder to flush it; NTFS
/// journals its renames.
fn sync_folder(dir: &Path) {
    #[cfg(unix)]
    let _ = std::fs::File::open(dir).and_then(|d| d.sync_all());
    #[cfg(not(unix))]
    let _ = dir;
}

/// Remove a folder of the index that holds nothing but its lock.
fn leave(dir: &Path) {
    // Of the files there that are written whole and not the store's or the tiny file's.
    for note in [
        crate::FAILED,
        crate::left_off::LEFT_OFF,
        crate::share_listings::SHARED_ON,
    ] {
        oskit::file::clear_unfinished(&dir.join(note), std::time::Duration::ZERO);
    }
    if files_in(dir).is_ok_and(|f| f.is_empty()) {
        let _ = std::fs::remove_file(dir.join(LOCK));
        let _ = std::fs::remove_dir(dir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// While a folder is here, the choice at `path` cannot be saved.
    pub(super) fn unwritable(path: &Path) -> PathBuf {
        path.with_extension("unwritable")
    }
    use crate::{Engine, Sort};
    use std::sync::Arc;

    fn start(root: &Path, home: &Path) -> Engine {
        let e = Engine::saved(vec![root.to_path_buf()], home.to_path_buf());
        e.index_now();
        e
    }

    fn found(e: &Engine) -> u64 {
        e.search("moved", Sort::default()).unwrap().count()
    }

    fn setup() -> (testkit::TempDir, PathBuf, PathBuf, PathBuf) {
        let base = testkit::TempDir::new();
        let (root, home, other) = (base.join("root"), base.join("index"), base.join("other"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        for i in 0..20 {
            std::fs::write(root.join(format!("moved-{i}.txt")), b"x").unwrap();
        }
        (base, root, home, other)
    }

    #[test]
    fn a_choice_round_trips_through_its_text() {
        let abs = |s: &str| std::env::temp_dir().join(s);
        for c in [
            Choice::default(),
            Choice {
                folder: Some(abs("a = b ")),
                was: Some(abs("# c")),
                moving: true,
                left: Some(abs("d")),
            },
        ] {
            assert_eq!(Choice::from_text(&c.to_text().unwrap()).unwrap(), c);
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let was = Path::new("/").join(std::ffi::OsStr::from_bytes(b"caf\xe9"));
            let c = Choice {
                was: Some(was),
                ..Choice::default()
            };
            assert!(c.to_text().is_err(), "it would name another folder");
        }
        assert!(Choice::from_text("folder = not/whole\n").is_err());
    }

    /// The index moves at the start after the choice, whatever its layout, without a walk, and
    /// back again; the old folder keeps nothing of it.
    #[test]
    fn the_index_moves_at_the_next_start_and_back() {
        for profile in [crate::Profile::Auto, crate::Profile::Tiny] {
            let (_base, root, home, other) = setup();
            let there = other.join(FOLDER);
            let e = Engine::saved(vec![root.clone()], home.clone());
            e.set_memory_settings(crate::MemorySettings {
                limit: crate::MemoryLimit::Auto,
                profile,
            })
            .unwrap();
            e.index_now();
            e.set_index_folder(Some(&other)).unwrap();
            let f = e.index_folder().unwrap();
            assert_eq!((&f.now, f.next.as_ref()), (&home, Some(&there)));
            assert_eq!(found(&e), 20);
            e.shutdown();
            drop(e);

            // A start that may not walk finds the index in its new folder.
            let e = Engine::saved(vec![root.clone()], home.clone());
            e.shared.catch_up_only.store(true, Ordering::SeqCst);
            e.move_index();
            assert_eq!(e.shared.store_dir(), Some(there.clone()));
            e.shutdown();
            drop(e);
            assert!(!home.exists() && !files_in(&there).unwrap().is_empty());

            let e = start(&root, &home);
            assert_eq!(found(&e), 20);
            assert_eq!(e.first_saves(), 0);
            assert_eq!(e.uses_tiny(), profile == crate::Profile::Tiny);
            let f = e.index_folder().unwrap();
            assert_eq!((f.now, f.next, f.default), (there.clone(), None, false));
            assert!(!home.exists(), "nothing is written in the old folder");
            // Taken back before a start: nothing moves.
            e.set_index_folder(None).unwrap();
            e.set_index_folder(Some(&other)).unwrap();
            assert_eq!(e.index_folder().unwrap().next, None);
            e.set_index_folder(None).unwrap();
            e.shutdown();
            drop(e);

            let e = start(&root, &home);
            assert_eq!(found(&e), 20);
            assert!(e.index_folder().unwrap().default);
            assert!(!there.exists() && !index_folder_path(&home).exists());
            e.shutdown();
        }
    }

    /// While another engine has the index, a second one leaves it where it is.
    #[test]
    fn an_index_in_use_is_not_moved() {
        let (_base, root, home, other) = setup();
        let app = start(&root, &home);
        app.set_index_folder(Some(&other)).unwrap();
        let second = start(&root, &home);
        assert_eq!(second.index_folder().unwrap().now, home);
        assert_eq!((found(&app), found(&second)), (20, 20));
        second.shutdown();
        app.shutdown();
    }

    /// A chosen folder that is gone (its drive is unplugged) fails with the reason and is not
    /// made anew; one gone before the move leaves the index where it was.
    #[test]
    fn a_missing_folder_is_told_and_not_made_anew() {
        let (base, root, home, other) = setup();
        let e = start(&root, &home);
        e.set_index_folder(Some(&other)).unwrap();
        e.shutdown();
        drop(e);
        std::fs::rename(&other, base.join("unplugged")).unwrap();
        let e = start(&root, &home);
        assert_eq!(found(&e), 20);
        let f = e.index_folder().unwrap();
        assert_eq!(f.now, home);
        assert!(f.problem.unwrap().contains("is not there"));
        e.shutdown();
        drop(e);

        std::fs::rename(base.join("unplugged"), &other).unwrap();
        start(&root, &home).shutdown();
        std::fs::rename(&other, base.join("unplugged")).unwrap();
        let e = start(&root, &home);
        match e.status() {
            Status::Failed(why) => assert!(why.contains("is not there"), "{why}"),
            s => panic!("{s:?}"),
        }
        assert!(!other.exists() && !home.exists());
        // Another folder chosen: there is nothing to move, and it is indexed afresh.
        e.set_index_folder(None).unwrap();
        e.index_now();
        assert_eq!(found(&e), 20);
        e.shutdown();
    }

    /// The index is opened by itself once the drive it is kept on is there.
    #[test]
    fn a_folder_that_comes_back_is_opened() {
        let (base, root, home, other) = chosen();
        start(&root, &home).shutdown();
        let away = base.join("unplugged");
        std::fs::rename(&other, &away).unwrap();
        let e = start(&root, &home);
        assert!(matches!(e.status(), Status::Failed(_)), "{:?}", e.status());
        // The window asks while it is not there, which tells nothing about it.
        assert_eq!(e.slow_drive(), None);
        assert_eq!(*lock(&e.shared.slow_drive), None);
        std::fs::rename(&away, &other).unwrap();
        let until = Instant::now() + Duration::from_secs(20);
        while found(&e) != 20 {
            assert!(Instant::now() < until, "{:?}", e.status());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!walked(&e));
        e.shutdown();
    }

    /// Too small a drive is refused when it is chosen.
    #[test]
    fn a_folder_without_room_is_refused() {
        let (_base, root, home, _) = setup();
        // Two drives: the temporary folder's and the memory's.
        let shm = Path::new("/dev/shm");
        let e = start(&root, &home);
        if shm.is_dir() && !ingest::same_drive(shm, &home) {
            let far = testkit::TempDir::new_in(shm);
            // The window reads the folder while a drive is slow to answer.
            let window = e.downgrade();
            e.pretend_free_space(Some(Arc::new(move |_: &Path| {
                window.upgrade().unwrap().index_folder().unwrap();
                Some(10)
            })));
            let why = e.set_index_folder(Some(&far)).unwrap_err();
            assert!(why.contains("not enough free space"), "{why}");
            assert_eq!(std::fs::read_dir(&far).unwrap().count(), 0);
            // With room it is copied there, the original going last.
            e.pretend_free_space(None);
            e.set_index_folder(Some(&far)).unwrap();
            e.shutdown();
            // Not while the choice cannot be recorded: then no copy is left either.
            let block = unwritable(&index_folder_path(&home));
            std::fs::create_dir(&block).unwrap();
            let e = start(&root, &home);
            assert_eq!(found(&e), 20);
            assert!(e.index_folder().unwrap().problem.is_some());
            assert_eq!(files_in(&far.join(FOLDER)).unwrap(), Vec::<PathBuf>::new());
            e.shutdown();
            std::fs::remove_dir(&block).unwrap();
            let e = start(&root, &home);
            assert_eq!(found(&e), 20);
            assert_eq!(Choice::load(&home).unwrap().left, None);
            assert_eq!(e.index_folder().unwrap().now, far.join(FOLDER));
            assert!(!home.exists());
            e.shutdown();
        }
        assert!(e.set_index_folder(Some(Path::new("relative"))).is_err());
        e.shutdown();
    }

    /// Whether `e` walked for an index of its own rather than open the one saved.
    fn walked(e: &Engine) -> bool {
        let h = e.shared.history.lock().unwrap();
        h.iter().any(|s| matches!(s, Status::Indexing(_)))
    }

    /// An index of 20 files in `home`, with `other` chosen for it and the app closed.
    fn chosen() -> (testkit::TempDir, PathBuf, PathBuf, PathBuf) {
        let (base, root, home, other) = setup();
        let e = start(&root, &home);
        assert_eq!(found(&e), 20);
        e.set_index_folder(Some(&other)).unwrap();
        e.shutdown();
        assert!(files_in(&home).unwrap().len() > 2);
        (base, root, home, other)
    }

    /// While the choice's file cannot be written the index is found all the same, wherever it
    /// is, at every start; once it can, the index is in the chosen folder.
    #[test]
    fn a_move_that_cannot_be_recorded_loses_nothing() {
        let (_base, root, home, other) = chosen();
        let block = unwritable(&index_folder_path(&home));
        std::fs::create_dir(&block).unwrap();
        for _ in 0..2 {
            let e = start(&root, &home);
            assert_eq!((found(&e), walked(&e)), (20, false));
            e.shutdown();
        }
        std::fs::remove_dir(&block).unwrap();
        let e = start(&root, &home);
        assert_eq!((found(&e), walked(&e)), (20, false));
        assert_eq!(e.index_folder().unwrap().now, other.join(FOLDER));
        e.shutdown();
    }

    /// The index on a drive that is unplugged after another folder was chosen: the start says
    /// so instead of indexing everything anew, and moves it once the drive is back.
    #[test]
    fn an_index_to_move_from_a_missing_drive_is_waited_for() {
        let (base, root, home, other) = chosen();
        let e = start(&root, &home);
        assert_eq!(e.index_folder().unwrap().now, other.join(FOLDER));
        e.set_index_folder(None).unwrap();
        e.shutdown();
        let away = base.join("unplugged");
        std::fs::rename(&other, &away).unwrap();
        let e = start(&root, &home);
        match e.status() {
            Status::Failed(why) => assert!(why.contains("is not there"), "{why}"),
            s => panic!("{s:?}"),
        }
        assert!(!home.exists() && !other.exists());
        e.shutdown();

        std::fs::rename(&away, &other).unwrap();
        let e = start(&root, &home);
        assert_eq!((found(&e), walked(&e)), (20, false));
        assert_eq!(e.index_folder().unwrap().now, home);
        e.shutdown();
    }

    /// A choice that cannot be read stops with the reason, and the index is not made anew in
    /// the default folder; the file put right, or the folder chosen again, finds it.
    #[test]
    fn a_choice_that_cannot_be_read_is_told_and_nothing_is_indexed() {
        let (_base, root, home, other) = chosen();
        start(&root, &home).shutdown();
        let conf = index_folder_path(&home);
        let good = std::fs::read(&conf).unwrap();
        std::fs::write(&conf, b"folder = not/whole\n").unwrap();
        let e = start(&root, &home);
        let failed = |e: &Engine| match e.status() {
            Status::Failed(why) => assert!(why.contains("not a whole path"), "{why}"),
            s => panic!("{s:?}"),
        };
        failed(&e);
        assert!(!home.exists());
        assert!(
            !e.index_folder().unwrap().default,
            "the default can be chosen"
        );
        std::fs::write(&conf, &good).unwrap();
        e.index_now();
        assert_eq!((found(&e), walked(&e)), (20, false));
        e.shutdown();

        std::fs::write(&conf, b"\xff").unwrap();
        let e = start(&root, &home);
        assert!(matches!(e.status(), Status::Failed(_)), "{:?}", e.status());
        e.set_index_folder(Some(&other)).unwrap();
        e.index_now();
        assert_eq!((found(&e), walked(&e)), (20, false));
        assert_eq!(std::fs::read(&conf).unwrap(), good);
        e.shutdown();
    }

    /// A move cut short by a crash goes on where it was: the files already in the new folder
    /// stay.
    #[test]
    fn a_move_cut_short_goes_on() {
        let (_base, root, home, other) = chosen();
        let there = other.join(FOLDER);
        let mut c = Choice::load(&home).unwrap();
        assert_eq!(c.was.as_ref(), Some(&home));
        c.moving = true;
        c.save(&home).unwrap();
        for f in files_in(&home).unwrap().iter().step_by(2) {
            std::fs::rename(f, there.join(f.file_name().unwrap())).unwrap();
        }
        assert!(!files_in(&home).unwrap().is_empty() && !files_in(&there).unwrap().is_empty());
        let e = start(&root, &home);
        assert_eq!((found(&e), walked(&e)), (20, false));
        assert!(!home.exists());
        assert!(!Choice::load(&home).unwrap().moving);
        e.shutdown();
    }

    /// A file that cannot be renamed takes the others back, and the index is used where it
    /// was. When they cannot go back either, nothing is opened or built until the move ends,
    /// there or where it began.
    #[test]
    fn a_move_that_fails_goes_back_or_stops() {
        let (base, root, home, other) = chosen();
        let there = other.join(FOLDER);
        // A folder in the place of a file refuses the rename.
        let files = files_in(&home).unwrap();
        let in_way = there.join(files.last().unwrap().file_name().unwrap());
        std::fs::create_dir(&in_way).unwrap();
        let e = start(&root, &home);
        assert_eq!((found(&e), walked(&e)), (20, false));
        let f = e.index_folder().unwrap();
        assert_eq!((&f.now, f.next.as_ref()), (&home, Some(&there)));
        assert!(f.problem.unwrap().contains("was not moved"));
        assert_eq!(files_in(&there).unwrap(), Vec::<PathBuf>::new());
        e.shutdown();

        // One file is there already, and its place here is taken.
        let mut c = Choice::load(&home).unwrap();
        assert!(!c.moving);
        c.moving = true;
        c.save(&home).unwrap();
        // The files may have other names since the last start saved them.
        std::fs::remove_dir(&in_way).unwrap();
        let files = files_in(&home).unwrap();
        let (first, last) = (&files[0], files.last().unwrap());
        assert_ne!(first, last);
        std::fs::rename(first, there.join(first.file_name().unwrap())).unwrap();
        std::fs::create_dir(first).unwrap();
        let in_way = there.join(last.file_name().unwrap());
        std::fs::create_dir(&in_way).unwrap();
        let e = start(&root, &home);
        match e.status() {
            Status::Failed(why) => assert!(why.contains("partly in"), "{why}"),
            s => panic!("{s:?}"),
        }
        let third = e.set_index_folder(Some(&base)).unwrap_err();
        assert!(third.contains("still being moved"), "{third}");
        std::fs::remove_dir(first).unwrap();
        std::fs::remove_dir(&in_way).unwrap();
        e.set_index_folder(None).unwrap();
        e.index_now();
        assert_eq!((found(&e), walked(&e)), (20, false));
        assert!(!there.exists() && !index_folder_path(&home).exists());
        e.shutdown();
    }

    /// A crash after a copy was recorded and before the old files went: the next start removes
    /// them.
    #[test]
    fn an_old_copy_is_removed_at_a_later_start() {
        let (_base, root, home, other) = chosen();
        start(&root, &home).shutdown();
        let there = other.join(FOLDER);
        std::fs::create_dir(&home).unwrap();
        for f in files_in(&there).unwrap() {
            std::fs::copy(&f, home.join(f.file_name().unwrap())).unwrap();
        }
        // It could not read some folders, and its note of them was copied with it.
        std::fs::write(home.join(crate::FAILED), b"DZF1").unwrap();
        let mut c = Choice::load(&home).unwrap();
        assert_eq!((c.now(&home), &c.left), (there.clone(), &None));
        c.left = Some(home.clone());
        c.save(&home).unwrap();
        let e = start(&root, &home);
        assert_eq!((found(&e), walked(&e)), (20, false));
        assert!(!home.exists());
        assert_eq!(Choice::load(&home).unwrap().left, None);
        e.shutdown();
    }
}
