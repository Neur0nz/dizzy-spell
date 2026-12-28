//! Free space on the drive that holds a folder.

use std::path::{Path, PathBuf};

/// Bytes this user can still write on the drive of `dir`, or of the nearest folder above it
/// that exists; `None` when the system cannot tell.
pub fn free_space(dir: &Path) -> Option<u64> {
    free_of(existing(dir)?)
}

/// Whether two folders (or the nearest that exist above them) are on one drive; true when
/// that cannot be told.
pub fn same_drive(a: &Path, b: &Path) -> bool {
    match (
        existing(a).and_then(drive_of),
        existing(b).and_then(drive_of),
    ) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// Whether `dir` is on a network file system, once links in it and, on Windows, the drive
/// letter of a mapped share are followed.
pub fn on_network(dir: &Path) -> bool {
    crate::net::NetMounts::read().is_remote(&crate::path::normalise_lenient(dir))
}

/// What of `places`, real paths, is on network file systems: those that are, and the shares
/// mounted in the others. No share is asked.
pub fn remote(places: &[PathBuf]) -> Vec<PathBuf> {
    remote_by(&crate::net::NetMounts::read(), places)
}

fn remote_by(net: &crate::net::NetMounts, places: &[PathBuf]) -> Vec<PathBuf> {
    let of = |p: &PathBuf| match net.is_remote(p) {
        true => vec![p.clone()],
        false => net.mounts_under(p),
    };
    places.iter().flat_map(of).collect()
}

fn existing(dir: &Path) -> Option<&Path> {
    dir.ancestors().find(|p| p.is_dir())
}

#[cfg(unix)]
fn free_of(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: `c` is a NUL-terminated path and `st` a statvfs the call fills; both live for
    // the whole call.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    // The fields' integer types differ between platforms.
    #[allow(clippy::unnecessary_cast)]
    Some((st.f_bavail as u64).saturating_mul(st.f_frsize as u64))
}

#[cfg(unix)]
fn drive_of(dir: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(std::fs::metadata(dir).ok()?.dev())
}

/// A browser has no drives.
#[cfg(target_family = "wasm")]
fn free_of(_: &Path) -> Option<u64> {
    None
}

#[cfg(target_family = "wasm")]
fn drive_of(_: &Path) -> Option<u64> {
    None
}

#[cfg(windows)]
fn free_of(dir: &Path) -> Option<u64> {
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let w = oskit::wide(dir);
    let mut free = 0u64;
    // SAFETY: `w` is a NUL-terminated wide path and `free` a u64 the call writes, both living
    // for the whole call; the two totals may be null.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            w.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(free)
}

/// The root folder of the drive that `dir` is on, `\\` at its end.
#[cfg(windows)]
pub(crate) fn drive_of(dir: &Path) -> Option<Vec<u16>> {
    use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;
    let w = oskit::wide(dir);
    let mut out = vec![0u16; w.len().max(260)];
    // SAFETY: `w` is a NUL-terminated wide path; the call writes at most `out.len()` units,
    // its length as passed, into `out`. Both live for the whole call.
    let ok = unsafe { GetVolumePathNameW(w.as_ptr(), out.as_mut_ptr(), out.len() as u32) };
    if ok == 0 {
        return None;
    }
    out.truncate(out.iter().position(|&c| c == 0).unwrap_or(out.len()));
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn a_share_in_a_place_is_remote_and_the_place_is_not() {
        let net = crate::net::NetMounts::parse(
            "22 1 8:2 / / rw - ext4 /dev/sda2 rw\n\
             29 22 0:50 / /home/u/nas rw - cifs //nas/share rw\n\
             30 22 0:51 / /mnt/far rw - nfs4 far:/ rw\n",
        );
        let places = ["/home/u", "/mnt/far/films", "/srv"].map(PathBuf::from);
        let want = ["/home/u/nas", "/mnt/far/films"].map(PathBuf::from);
        assert_eq!(remote_by(&net, &places), want);
    }

    /// A link is judged by where it leads, not by its own path.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_reached_through_a_link_is_judged_where_it_is() {
        let d = testkit::TempDir::new();
        std::fs::create_dir_all(d.join("real")).unwrap();
        std::os::unix::fs::symlink(d.join("real"), d.join("link")).unwrap();
        let there = crate::path::normalise_lenient(&d.join("link/not-yet"));
        assert_eq!(
            there,
            std::fs::canonicalize(d.join("real"))
                .unwrap()
                .join("not-yet")
        );
        assert!(!on_network(&d.join("link/not-yet")));
    }

    #[test]
    fn a_folder_not_made_yet_answers_as_the_one_above_it() {
        let t = std::env::temp_dir();
        let missing = t.join("dizzy-no-such-folder/deeper");
        assert!(free_space(&t).is_some_and(|b| b > 0));
        assert!(free_space(&missing).is_some_and(|b| b > 0));
        assert!(same_drive(&t, &missing));
    }
}
