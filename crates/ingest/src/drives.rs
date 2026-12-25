//! The drives of this computer and how full they are. Not shares: what a server holds is not
//! this computer's space.

#[cfg(target_os = "linux")]
use oskit::mounts::Mount;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drive {
    /// Its top folder: `C:\`, or where it is mounted.
    pub path: PathBuf,
    pub total: u64,
    /// Whatever the user's own quota is.
    pub free: u64,
    /// Tells it from another at the same place, such as a USB stick put in for it: the number
    /// its file system has, or its size where there is none.
    pub id: u64,
}

impl Drive {
    pub fn used(&self) -> u64 {
        self.total.saturating_sub(self.free)
    }

    /// The drive with its top folder at `path`; `None` when nothing is there.
    pub fn at(path: &Path) -> Option<Drive> {
        let (total, free, id) = room_of(path)?;
        (total > 0).then(|| Drive {
            path: path.to_path_buf(),
            total,
            free,
            id: if id == 0 { total } else { id },
        })
    }
}

/// The drives there are, by path. Asks each for its size: a sleeping disk can take seconds.
pub fn drives() -> Vec<Drive> {
    drives_after(&[], &[])
}

/// The drives there are now, where `known` were there before. Of those only the ones at `ask`
/// say their size again, so that no sleeping disk is woken for the others.
pub fn drives_after(known: &[Drive], ask: &[PathBuf]) -> Vec<Drive> {
    let as_before = |path: &PathBuf| {
        let known = known.iter().find(|d| d.path == *path);
        known.filter(|_| !ask.contains(path))
    };
    let tops = tops().into_iter();
    let mut v: Vec<Drive> = tops
        .filter_map(|path| as_before(&path).cloned().or_else(|| Drive::at(&path)))
        .collect();
    v.sort_by(|a, b| a.path.cmp(&b.path));
    v
}

#[cfg(target_os = "linux")]
fn tops() -> Vec<PathBuf> {
    on_disks(&oskit::mounts::read().unwrap_or_default())
}

/// Whether a disk's file system is mounted there, one that is a drive of its own.
#[cfg(target_os = "linux")]
pub(crate) fn is_disk(m: &Mount) -> bool {
    const DISKS: [&str; 17] = [
        "bcachefs", "btrfs", "exfat", "ext2", "ext3", "ext4", "f2fs", "fuseblk", "hfsplus", "jfs",
        "msdos", "ntfs", "ntfs3", "overlay", "vfat", "xfs", "zfs",
    ];
    // An overlay is a container's own system; those of others in it are not drives.
    DISKS.contains(&&*m.kind) && (m.kind != "overlay" || m.point == Path::new("/"))
}

/// Where each disk's file system was mounted first; one mounted again somewhere else is the
/// same space.
#[cfg(target_os = "linux")]
fn on_disks(all: &[Mount]) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for m in all.iter().filter(|m| is_disk(m)) {
        // The source is the device: one file system, also as two volumes of one btrfs.
        if m.point.starts_with("/boot") || !seen.insert(&m.source) {
            continue;
        }
        // A single file can be mounted on.
        if m.point == Path::new("/") || !m.point.is_file() {
            out.push(m.point.clone());
        }
    }
    out
}

#[cfg(windows)]
fn tops() -> Vec<PathBuf> {
    use windows_sys::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
    const REMOVABLE: u32 = 2;
    const FIXED: u32 = 3;
    // SAFETY: takes nothing.
    let bits = unsafe { GetLogicalDrives() };
    (0..26u8)
        .filter(|i| bits & (1 << i) != 0)
        .map(|i| format!("{}:\\", char::from(b'A' + i)))
        .filter(|top| {
            let w = oskit::wide(top);
            // SAFETY: a NUL-terminated string that outlives the call.
            matches!(unsafe { GetDriveTypeW(w.as_ptr()) }, REMOVABLE | FIXED)
        })
        .map(PathBuf::from)
        .collect()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn tops() -> Vec<PathBuf> {
    Vec::new()
}

/// All of the drive at `top`, what is free on it, and its number.
#[cfg(unix)]
fn room_of(top: &Path) -> Option<(u64, u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(top.as_os_str().as_bytes()).ok()?;
    // SAFETY: `c` is a NUL-terminated path and `st` a statvfs the call fills.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    // The fields' integer types differ between platforms.
    #[allow(clippy::unnecessary_cast)]
    let bytes = |blocks| (blocks as u64).saturating_mul(st.f_frsize as u64);
    #[allow(clippy::unnecessary_cast)]
    let id = st.f_fsid as u64;
    Some((bytes(st.f_blocks), bytes(st.f_bfree), id))
}

/// Asked of the volume itself: the calls for programs answer within the user's quota.
#[cfg(windows)]
fn room_of(top: &Path) -> Option<(u64, u64, u64)> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Wdk::Storage::FileSystem::{
        FileFsFullSizeInformation, NtQueryVolumeInformationFile,
    };
    use windows_sys::Wdk::System::SystemServices::FILE_FS_FULL_SIZE_INFORMATION;
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_READ_ATTRIBUTES,
    };
    let f = std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(top)
        .ok()?;
    // SAFETY: plain data, for which all zeros is a value.
    let (mut io, mut s): (_, FILE_FS_FULL_SIZE_INFORMATION) =
        unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
    // SAFETY: the handle is open, and the buffer is as long as the call is told.
    let status = unsafe {
        NtQueryVolumeInformationFile(
            f.as_raw_handle(),
            &mut io,
            (&raw mut s).cast(),
            size_of::<FILE_FS_FULL_SIZE_INFORMATION>() as u32,
            FileFsFullSizeInformation,
        )
    };
    // SAFETY: plain data, for which all zeros is a value.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is open, and `info` is what the call fills. On failure it stays 0.
    unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) };
    let unit = u64::from(s.SectorsPerAllocationUnit) * u64::from(s.BytesPerSector);
    let bytes = |units: i64| (units as u64).saturating_mul(unit);
    (status >= 0).then(|| {
        (
            bytes(s.TotalAllocationUnits),
            bytes(s.ActualAvailableAllocationUnits),
            info.dwVolumeSerialNumber.into(),
        )
    })
}

#[cfg(not(any(unix, windows)))]
fn room_of(_: &Path) -> Option<(u64, u64, u64)> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn each_disk_is_one_drive_and_what_is_no_disk_is_none() {
        let info = "\
22 1 8:2 / / rw shared:1 - ext4 /dev/sda2 rw
23 22 0:21 / /proc rw - proc proc rw
24 22 0:30 / /tmp rw - tmpfs tmpfs rw
25 22 8:1 / /boot/efi rw - vfat /dev/sda1 rw
26 22 0:40 /@home /home rw - btrfs /dev/sdb1 rw
27 22 0:40 /@snap /snapshots rw - btrfs /dev/sdb1 rw
28 22 8:33 / /media/My\\040Disk rw - exfat /dev/sdc1 rw
29 22 0:50 / /mnt/nas rw - cifs //nas/share rw
30 22 0:60 / /var/lib/docker/x rw - overlay overlay rw
";
        let want: Vec<PathBuf> = ["/", "/home", "/media/My Disk"].map(PathBuf::from).into();
        assert_eq!(on_disks(&oskit::mounts::parse(info.as_bytes())), want);
    }

    #[test]
    fn this_computer_has_a_drive_that_holds_something() {
        let all = drives();
        assert!(
            all.iter().any(|d| d.used() > 0 && d.free < d.total),
            "{all:?}"
        );
        // One that is gone goes, and only the one asked for says its size again.
        let known: Vec<Drive> = all
            .iter()
            .map(|d| Drive {
                path: d.path.clone(),
                total: 7,
                free: 7,
                id: 7,
            })
            .chain([Drive {
                path: "gone".into(),
                total: 7,
                free: 7,
                id: 7,
            }])
            .collect();
        let now = drives_after(&known, &[all[0].path.clone()]);
        assert_eq!(now.len(), all.len());
        assert_eq!((now[0].total, now[0].id), (all[0].total, all[0].id));
        assert!(now[1..].iter().all(|d| d.total == 7));
    }
}
