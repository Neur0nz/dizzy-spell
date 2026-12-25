//! Linux: the freedesktop trash, through the `trash` crate. Elsewhere nothing is offered.

use std::fs::{FileType, Metadata};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::{Bin, Synced};
use appcore::actions::Stays;
use appcore::aside::{Reach, Stamp};

pub fn stamp(path: &Path) -> io::Result<Stamp> {
    let m = std::fs::symlink_metadata(path)?;
    Ok(Stamp {
        id: (m.dev(), u128::from(m.ino())),
        is_dir: m.is_dir(),
        link: m.file_type().is_symlink(),
        size: if m.is_dir() { 0 } else { m.size() },
        written: written(&m),
        names: if m.is_dir() { 1 } else { m.nlink() },
        online: false,
    })
}

pub fn came(path: &Path) -> io::Result<i64> {
    Ok(std::fs::symlink_metadata(path)?.ctime())
}

/// When it was last written, in nanoseconds.
pub fn written(m: &Metadata) -> i128 {
    i128::from(m.mtime()) * 1_000_000_000 + i128::from(m.mtime_nsec())
}

pub fn online(_: &Metadata) -> bool {
    false
}

/// Every name can be written here.
pub fn misread(_: &Path) -> bool {
    false
}

/// `kept` names them all.
pub fn is_system(_: &Path) -> bool {
    false
}

/// The real path of `path`, links followed.
pub fn real(path: &Path) -> io::Result<PathBuf> {
    path.canonicalize()
}

/// Where something is mounted at or below the real path `path`. Deleting goes into it, and a
/// move to the bin takes it along. A folder mounted a second time is on the same drive, so only
/// the system's own list tells.
pub fn mounted(path: &Path) -> Option<PathBuf> {
    #[cfg(target_os = "linux")]
    if let Ok(all) = oskit::mounts::read() {
        return all
            .into_iter()
            .map(|m| m.point)
            .find(|p| p.starts_with(path));
    }
    let dev = |p: &Path| std::fs::symlink_metadata(p).map(|m| m.dev()).ok();
    let here = path.parent().is_none_or(|up| dev(up) != dev(path));
    here.then(|| path.to_path_buf())
}

pub fn kept() -> Vec<(PathBuf, Reach)> {
    const SYSTEM: [&str; 16] = [
        "/bin", "/boot", "/dev", "/etc", "/lib", "/lib32", "/lib64", "/nix", "/opt", "/proc",
        "/run", "/sbin", "/snap", "/sys", "/usr", "/var",
    ];
    let mut v: Vec<_> = SYSTEM.map(|p| (p.into(), Reach::Below)).into();
    // The mount points of removable drives lie in `/run`, and those of others in `/mnt`.
    v.retain(|(p, _): &(PathBuf, Reach)| p != Path::new("/run"));
    v.extend(["/run", "/run/media", "/mnt", "/media", "/home"].map(|p| (p.into(), Reach::Itself)));
    if let Some(home) = oskit::dirs::home() {
        // Programs' settings and data, as AppData on Windows.
        v.extend([".config", ".local", ".ssh", ".gnupg"].map(|d| (home.join(d), Reach::Below)));
        v.push((home.join(".cache"), Reach::Itself));
        v.push((home, Reach::Itself));
    }
    v
}

/// Dropbox says where its folder is; other services here have no one folder.
pub fn synced() -> Vec<Synced> {
    let dropbox = oskit::dirs::home().map(|h| h.join("Dropbox"));
    let there = dropbox.filter(|d| d.join(".dropbox.cache").is_dir());
    let named = there.map(|folder| Synced {
        folder,
        service: "Dropbox".into(),
    });
    named.into_iter().collect()
}

pub fn bin(_: &Path) -> Bin {
    match cfg!(target_os = "linux") {
        true => Bin::Takes(None),
        false => Bin::Refuses,
    }
}

pub fn throw(path: &Path) -> Result<(), Stays> {
    #[cfg(target_os = "linux")]
    return trash::delete(path).map_err(|e| match e {
        // Of a folder that is not the entry's: the drive has no place for a trash of its own.
        trash::Error::FileSystem { path: at, source } if !at.starts_with(path) => {
            Stays::NoBin(format!("no trash can be used on its drive ({source})"))
        }
        e => Stays::Trouble(e.to_string()),
    });
    #[cfg(not(target_os = "linux"))]
    Err(Stays::Trouble(format!(
        "{} is on a system with no bin",
        path.display()
    )))
}

pub fn move_all(paths: &[PathBuf]) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    return trash::delete_all(paths).map_err(|e| e.to_string());
    #[cfg(not(target_os = "linux"))]
    Err(format!("{} cannot be moved from here", paths[0].display()))
}

#[cfg(target_os = "linux")]
pub fn restore(paths: &[PathBuf], since: std::time::SystemTime) -> Result<usize, String> {
    use trash::os_limited::{list, restore_all};
    // An older thing of the same name stays in the bin: its note there is older too. A file
    // system may keep times by the second.
    let since = since - std::time::Duration::from_secs(1);
    let new = |id: &std::ffi::OsStr| {
        let note = std::fs::metadata(id).and_then(|m| m.modified());
        note.is_ok_and(|at| at >= since)
    };
    let mut items = list().map_err(|e| e.to_string())?;
    items.retain(|i| paths.contains(&i.original_path()) && new(&i.id));
    let n = items.len();
    restore_all(items).map_err(|e| e.to_string())?;
    Ok(n)
}

pub fn delete_one(path: &Path, _: FileType) -> io::Result<()> {
    std::fs::remove_file(path)
}

pub fn show() -> Result<(), String> {
    #[cfg(target_os = "linux")]
    return opener::open("trash:///").map_err(|e| e.to_string());
    #[cfg(not(target_os = "linux"))]
    Err("There is no Trash to show here".into())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn what_the_system_mounts_is_found_at_its_folder_and_above_it() {
        assert_eq!(mounted(Path::new("/proc")), Some("/proc".into()));
        assert!(mounted(Path::new("/")).is_some());
        assert_eq!(mounted(&std::env::temp_dir().join("no such folder")), None);
    }
}
