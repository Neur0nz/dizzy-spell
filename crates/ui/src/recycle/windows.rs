//! Windows: the Recycle Bin through `SHFileOperation`, its settings in the registry, and what
//! a handle says of a file.

use std::ffi::OsString;
use std::fs::{FileType, Metadata};
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Component, Path, PathBuf};

use windows_sys::Win32::Storage::FileSystem::{
    FileBasicInfo, FileIdInfo, FileStandardInfo, GetDriveTypeW, GetFileInformationByHandleEx,
    GetVolumeNameForVolumeMountPointW, GetVolumePathNameW, FILE_ATTRIBUTE_OFFLINE,
    FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_BASIC_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_READ_ATTRIBUTES,
    FILE_STANDARD_INFO,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegEnumValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER,
    HKEY_LOCAL_MACHINE, KEY_READ, RRF_RT_REG_DWORD,
};
use windows_sys::Win32::System::WindowsProgramming::DRIVE_FIXED;
use windows_sys::Win32::UI::Shell::{SHEmptyRecycleBinW, SHQueryRecycleBinW, SHQUERYRBINFO};

use super::{Bin, Room, Synced};
use crate::win;
use appcore::aside::{Reach, Stamp};
use oskit::wide;

fn text(buf: &[u16]) -> PathBuf {
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    PathBuf::from(OsString::from_wide(&buf[..n]))
}

/// To read what it is only: a file that is online stays there, and a link is not followed.
fn open(path: &Path) -> io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
}

pub fn came(path: &Path) -> io::Result<i64> {
    /// From 1601, in 100 ns, to Unix seconds.
    fn unix(t: i64) -> i64 {
        t / 10_000_000 - 11_644_473_600
    }
    let f = open(path)?;
    // SAFETY: plain numbers, for which zeros are a value.
    let mut info: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is open, and the buffer is as long as the call is told.
    let read = unsafe {
        GetFileInformationByHandleEx(
            f.as_raw_handle(),
            FileBasicInfo,
            (&raw mut info).cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        ) != 0
    };
    if !read {
        return Err(io::Error::last_os_error());
    }
    // A move changes the first of these and no other.
    Ok(unix(info.ChangeTime.max(info.CreationTime)))
}

pub fn stamp(path: &Path) -> io::Result<Stamp> {
    let f = open(path)?;
    let m = f.metadata()?;
    // SAFETY: each is plain numbers, for which zeros are a value.
    let (mut id, mut std_info): (FILE_ID_INFO, FILE_STANDARD_INFO) =
        unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
    let h = f.as_raw_handle();
    // SAFETY: the handle is open, and each buffer is as long as the call is told.
    let read = unsafe {
        GetFileInformationByHandleEx(
            h,
            FileIdInfo,
            (&raw mut id).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        ) != 0
            && GetFileInformationByHandleEx(
                h,
                FileStandardInfo,
                (&raw mut std_info).cast(),
                size_of::<FILE_STANDARD_INFO>() as u32,
            ) != 0
    };
    if !read {
        return Err(io::Error::last_os_error());
    }
    let kind = m.file_type();
    let is_dir = kind.is_dir();
    Ok(Stamp {
        id: (
            id.VolumeSerialNumber,
            u128::from_le_bytes(id.FileId.Identifier),
        ),
        is_dir,
        // Junctions count as links here too.
        link: kind.is_symlink(),
        size: if is_dir { 0 } else { m.file_size() },
        written: written(&m),
        names: if is_dir {
            1
        } else {
            u64::from(std_info.NumberOfLinks)
        },
        online: online(&m),
    })
}

pub fn written(m: &Metadata) -> i128 {
    i128::from(m.last_write_time())
}

/// Whether only its cloud service has it.
pub fn online(m: &Metadata) -> bool {
    const ONLINE: u32 = FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
        | FILE_ATTRIBUTE_RECALL_ON_OPEN;
    m.file_attributes() & ONLINE != 0
}

/// Whether Windows takes `path` for another one: it drops the dots and spaces a name ends in.
/// Linux and some programs make such names all the same.
pub fn misread(path: &Path) -> bool {
    path.components().any(|c| match c {
        Component::Normal(n) => {
            let last = n.encode_wide().last();
            last.is_some_and(|c| c == u16::from(b'.') || c == u16::from(b' '))
        }
        _ => false,
    })
}

/// Whether `real` is, or lies in, one of the folders and files Windows keeps at the top of each
/// drive.
pub fn is_system(real: &Path) -> bool {
    let mut parts = real.components();
    let top = parts.find_map(|c| match c {
        Component::Normal(n) => Some(n),
        _ => None,
    });
    let names = [
        "$Recycle.Bin",
        "System Volume Information",
        "Recovery",
        "pagefile.sys",
        "hiberfil.sys",
        "swapfile.sys",
    ];
    top.is_some_and(|t| names.iter().any(|n| t.eq_ignore_ascii_case(n)))
}

/// The real path of `path`, links followed, without the `\\?\` form where it can be dropped: a
/// place that could not be opened has it in the plain one.
pub fn real(path: &Path) -> io::Result<PathBuf> {
    let real = path.canonicalize()?;
    Ok(match real.to_str() {
        Some(p) => PathBuf::from(&*oskit::path::plain(p)),
        None => real,
    })
}

/// A drive mounted on a folder is a junction there: `stamp` takes it for a link, and a delete
/// does not go into it.
pub fn mounted(_: &Path) -> Option<PathBuf> {
    None
}

/// Every account's folder in `users`, and what its programs keep there.
fn accounts(users: &Path) -> Vec<(PathBuf, Reach)> {
    let all = std::fs::read_dir(users).into_iter().flatten().flatten();
    all.map(|e| e.path())
        .flat_map(|p| [(p.join("AppData"), Reach::Below), (p, Reach::Itself)])
        .collect()
}

pub fn kept() -> Vec<(PathBuf, Reach)> {
    let var = |k: &str| std::env::var_os(k).map(PathBuf::from);
    let mut v = Vec::new();
    for k in [
        "SystemRoot",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "ProgramData",
    ] {
        v.extend(var(k).map(|p| (p, Reach::Below)));
    }
    let homes = [var("USERPROFILE"), oskit::dirs::home()];
    for home in homes.into_iter().flatten() {
        // Every account's, not only this one's.
        v.extend(home.parent().map(accounts).unwrap_or_default());
        v.push((home.join("AppData"), Reach::Below));
        v.push((home, Reach::Itself));
    }
    for k in ["APPDATA", "LOCALAPPDATA"] {
        v.extend(var(k).map(|p| (p, Reach::Below)));
    }
    v
}

/// An open registry key.
struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: opened by `Key::open`, and closed once.
        unsafe { RegCloseKey(self.0) };
    }
}

impl Key {
    fn open(root: HKEY, path: &str) -> Option<Key> {
        let path = wide(path);
        let mut k: HKEY = std::ptr::null_mut();
        // SAFETY: a NUL-ended path, and room for one key.
        let e = unsafe { RegOpenKeyExW(root, path.as_ptr(), 0, KEY_READ, &mut k) };
        (e == 0).then_some(Key(k))
    }

    /// The names of the keys in it.
    fn keys(&self) -> Vec<String> {
        let mut v = Vec::new();
        loop {
            let (mut buf, mut n) = ([0u16; 256], 256u32);
            // SAFETY: `buf` holds `n` characters; a key's name has at most 255.
            let e = unsafe {
                RegEnumKeyExW(
                    self.0,
                    v.len() as u32,
                    buf.as_mut_ptr(),
                    &mut n,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if e != 0 {
                return v;
            }
            v.push(String::from_utf16_lossy(&buf[..n as usize]));
        }
    }

    /// The paths its values hold.
    fn paths(&self) -> Vec<PathBuf> {
        let mut v = Vec::new();
        for i in 0.. {
            let (mut name, mut n) = ([0u16; 256], 256u32);
            let mut data = [0u16; 1024];
            let mut len = size_of_val(&data) as u32;
            // SAFETY: both buffers are as long as the call is told, `len` in bytes.
            let e = unsafe {
                RegEnumValueW(
                    self.0,
                    i,
                    name.as_mut_ptr(),
                    &mut n,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    data.as_mut_ptr().cast(),
                    &mut len,
                )
            };
            if e != 0 {
                break;
            }
            v.push(text(&data[..len as usize / 2]));
        }
        v
    }
}

fn number(root: HKEY, key: &str, name: &str) -> Option<u32> {
    let v = win::reg::bytes(root, key, name, RRF_RT_REG_DWORD).ok()?;
    v.try_into().ok().map(u32::from_le_bytes)
}

/// The folders registered with Windows as synced (OneDrive, iCloud, newer Dropbox and Google
/// Drive), and those OneDrive names in the environment.
pub fn synced() -> Vec<Synced> {
    const ROOTS: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\SyncRootManager";
    let mut v = Vec::new();
    if let Some(all) = Key::open(HKEY_LOCAL_MACHINE, ROOTS) {
        for id in all.keys() {
            let users = format!(r"{ROOTS}\{id}\UserSyncRoots");
            // The name of a provider ends at the first `!`.
            let service = id.split('!').next().unwrap_or(&id).to_string();
            let folders = Key::open(HKEY_LOCAL_MACHINE, &users).map(|k| k.paths());
            for folder in folders.into_iter().flatten() {
                v.push(Synced {
                    folder,
                    service: service.clone(),
                });
            }
        }
    }
    for k in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
        if let Some(folder) = std::env::var_os(k).map(PathBuf::from) {
            if v.iter().all(|s| s.folder != folder) {
                v.push(Synced {
                    folder,
                    service: "OneDrive".into(),
                });
            }
        }
    }
    v.retain(|s| s.folder.is_absolute());
    v
}

/// The root of the drive `path` is on, NUL-ended.
fn volume(path: &Path) -> Option<Vec<u16>> {
    let p = wide(path);
    let mut root = vec![0u16; p.len().max(260)];
    // SAFETY: a NUL-ended path, and a buffer as long as the call is told.
    let ok = unsafe { GetVolumePathNameW(p.as_ptr(), root.as_mut_ptr(), root.len() as u32) };
    (ok != 0).then_some(root)
}

pub fn bin(path: &Path) -> Bin {
    const POLICY: &str = r"Software\Microsoft\Windows\CurrentVersion\Policies\Explorer";
    const BINS: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\BitBucket\Volume";
    let Some(root) = volume(path) else {
        return Bin::Refuses;
    };
    // SAFETY: a NUL-ended root.
    let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
    let never = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
        .iter()
        .any(|&k| number(k, POLICY, "NoRecycleFiles").is_some_and(|n| n != 0));
    // A stick and a share have none.
    if kind != DRIVE_FIXED || never {
        return Bin::Refuses;
    }
    let mut guid = [0u16; 64];
    // SAFETY: a NUL-ended root with its last `\`, and a buffer as long as the call is told.
    let ok = unsafe { GetVolumeNameForVolumeMountPointW(root.as_ptr(), guid.as_mut_ptr(), 64) };
    if ok == 0 {
        return Bin::Takes(None);
    }
    let name = text(&guid).to_string_lossy().into_owned();
    let id = name
        .trim_start_matches(r"\\?\Volume")
        .trim_end_matches('\\');
    let key = format!(r"{BINS}\{id}");
    if number(HKEY_CURRENT_USER, &key, "NukeOnDelete").is_some_and(|n| n != 0) {
        return Bin::Refuses;
    }
    // In MiB. Not there until the bin was first used: Windows picks one then.
    let most = number(HKEY_CURRENT_USER, &key, "MaxCapacity").map(|m| u64::from(m) << 20);
    let mut held = SHQUERYRBINFO {
        cbSize: size_of::<SHQUERYRBINFO>() as u32,
        i64Size: 0,
        i64NumItems: 0,
    };
    // SAFETY: a NUL-ended root, and the size of the struct in it.
    let asked = unsafe { SHQueryRecycleBinW(root.as_ptr(), &mut held) } >= 0;
    let used = held.i64Size;
    Bin::Takes(most.filter(|_| asked).map(|most| Room {
        most,
        left: most.saturating_sub(used.max(0) as u64),
    }))
}

pub fn empty() -> Result<(), String> {
    // SAFETY: no window and no path: every drive's, and Windows asks the person itself.
    let r = unsafe { SHEmptyRecycleBinW(std::ptr::null_mut(), std::ptr::null(), 0) };
    // Said no, or nothing in it: Windows answers both the same.
    const NOTHING: i32 = 0x8000_FFFF_u32 as i32;
    match r >= 0 || r == NOTHING || r == win::CANCELLED {
        true => Ok(()),
        false => Err(format!("The Recycle Bin was not emptied ({r:#010x})")),
    }
}

pub fn move_all(paths: &[PathBuf]) -> Result<(), String> {
    crate::system_windows::trash_all(paths)
}

pub fn delete_one(path: &Path, kind: FileType) -> io::Result<()> {
    // A junction, or a link to a folder.
    if kind.is_symlink_dir() {
        return std::fs::remove_dir(path);
    }
    std::fs::remove_file(path)
}

pub fn show() -> Result<(), String> {
    std::process::Command::new("explorer.exe")
        .arg("shell:RecycleBinFolder")
        .spawn()
        .map(drop)
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use appcore::aside::Kept;

    #[test]
    fn the_programs_of_every_account_are_kept() {
        let d = testkit::TempDir::new();
        for who in ["dana", "noa"] {
            std::fs::create_dir_all(d.join(who).join(r"AppData\Local\x")).unwrap();
            std::fs::create_dir_all(d.join(who).join("Videos")).unwrap();
        }
        let k = Kept::new(accounts(&d));
        for who in ["dana", "noa"] {
            let home = d.join(who);
            assert!(!k.offers(&home) && !k.offers(&home.join(r"AppData\Local\x")));
            assert!(k.offers(&home.join("Videos")));
        }
    }

    #[test]
    fn a_name_that_ends_in_a_dot_or_a_space_is_known() {
        for p in [r"C:\w\a.", r"C:\w\a \b", r"\\?\C:\w\a."] {
            assert!(misread(Path::new(p)), "{p}");
        }
        for p in [r"C:\w\.git", r"C:\w\a b.txt", r"\\?\C:\w\a"] {
            assert!(!misread(Path::new(p)), "{p}");
        }
    }
}
