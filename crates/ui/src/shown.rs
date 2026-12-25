//! The names the system shows for its own folders, for `in:` (`Engine::set_shown_names`).
//!
//! Windows keeps its folders under English names on disk and shows them in the language of
//! its display, from each folder's desktop.ini: on a Hebrew Windows, Explorer shows
//! `C:\Users\me\Downloads` as "הורדות" and `C:\Users` as "משתמשים". A person types what they
//! see, so `in:הורדות` should find what is in Downloads. Elsewhere the folders are named on
//! disk in the person's language already (the XDG user folders on Linux), and there is
//! nothing to add.

/// Each of the system's own folders whose shown name differs from its name on disk, as
/// (the name shown, the name on disk).
pub fn names() -> Vec<(String, Vec<u8>)> {
    #[cfg(windows)]
    {
        windows::names()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// The person's own folders for files they make and get: Documents, Desktop and Downloads,
/// those that are there.
#[cfg(not(target_os = "android"))]
pub fn own_folders() -> Vec<std::path::PathBuf> {
    #[cfg(windows)]
    let folders = windows::own_folders();
    #[cfg(not(windows))]
    let folders = {
        let home = oskit::dirs::home().unwrap_or_default();
        let config = oskit::dirs::xdg_config().unwrap_or_else(|| home.join(".config"));
        let dirs = std::fs::read_to_string(config.join("user-dirs.dirs")).unwrap_or_default();
        folders_in(&dirs, &home)
    };
    folders.into_iter().filter(|f| f.is_dir()).collect()
}

/// The folders that `user-dirs.dirs` names, a line each: `XDG_DESKTOP_DIR="$HOME/Desktop"`.
/// One it does not name has its English name, and one set to the home folder is not there.
#[cfg(not(any(windows, target_os = "android")))]
fn folders_in(dirs: &str, home: &std::path::Path) -> Vec<std::path::PathBuf> {
    let named = |key: &str| {
        let line = |l: &str| {
            l.trim()
                .strip_prefix(key)?
                .strip_prefix('=')
                .map(String::from)
        };
        let value = dirs.lines().find_map(line)?;
        let value = value.trim_matches('"');
        Some(match value.strip_prefix("$HOME") {
            Some(rest) => home.join(rest.trim_start_matches('/')),
            None => value.into(),
        })
    };
    [
        ("XDG_DOCUMENTS_DIR", "Documents"),
        ("XDG_DESKTOP_DIR", "Desktop"),
        ("XDG_DOWNLOAD_DIR", "Downloads"),
    ]
    .into_iter()
    .map(|(key, name)| named(key).unwrap_or_else(|| home.join(name)))
    .filter(|f| f != home)
    .collect()
}

#[cfg(windows)]
mod windows {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use std::path::{Path, PathBuf};

    use windows_sys::core::{GUID, PWSTR};
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::UI::Shell::{
        FOLDERID_CameraRoll, FOLDERID_Contacts, FOLDERID_Desktop, FOLDERID_Documents,
        FOLDERID_Downloads, FOLDERID_Favorites, FOLDERID_Links, FOLDERID_Music, FOLDERID_Objects3D,
        FOLDERID_Pictures, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86, FOLDERID_Public,
        FOLDERID_PublicDesktop, FOLDERID_PublicDocuments, FOLDERID_PublicDownloads,
        FOLDERID_PublicMusic, FOLDERID_PublicPictures, FOLDERID_PublicVideos, FOLDERID_SavedGames,
        FOLDERID_SavedPictures, FOLDERID_SavedSearches, FOLDERID_Screenshots,
        FOLDERID_UserProfiles, FOLDERID_Videos, SHGetFileInfoW, SHGetKnownFolderPath,
        KF_FLAG_DEFAULT, SHFILEINFOW, SHGFI_DISPLAYNAME,
    };

    /// The folders Windows names in the display's language.
    const FOLDERS: [GUID; 25] = [
        FOLDERID_Desktop,
        FOLDERID_Documents,
        FOLDERID_Downloads,
        FOLDERID_Music,
        FOLDERID_Pictures,
        FOLDERID_Videos,
        FOLDERID_Favorites,
        FOLDERID_Contacts,
        FOLDERID_Links,
        FOLDERID_SavedGames,
        FOLDERID_SavedSearches,
        FOLDERID_Objects3D,
        FOLDERID_CameraRoll,
        FOLDERID_SavedPictures,
        FOLDERID_Screenshots,
        FOLDERID_UserProfiles,
        FOLDERID_Public,
        FOLDERID_PublicDesktop,
        FOLDERID_PublicDocuments,
        FOLDERID_PublicDownloads,
        FOLDERID_PublicMusic,
        FOLDERID_PublicPictures,
        FOLDERID_PublicVideos,
        FOLDERID_ProgramFiles,
        FOLDERID_ProgramFilesX86,
    ];

    pub fn names() -> Vec<(String, Vec<u8>)> {
        let _com = crate::winshell::Com::init();
        let mut out: Vec<(String, Vec<u8>)> = Vec::new();
        for id in &FOLDERS {
            let Some(path) = known(id) else { continue };
            let (Some(disk), Some(shown)) = (path.file_name(), shown(&path)) else {
                continue;
            };
            let Some(disk) = disk.to_str() else { continue };
            if shown.is_empty() || shown == disk {
                continue;
            }
            let pair = (shown, disk.as_bytes().to_vec());
            if !out.contains(&pair) {
                out.push(pair);
            }
        }
        out
    }

    pub fn own_folders() -> Vec<PathBuf> {
        let own = [&FOLDERID_Documents, &FOLDERID_Desktop, &FOLDERID_Downloads];
        own.into_iter().filter_map(known).collect()
    }

    /// Where a known folder is, if it has a place on this machine.
    fn known(id: &GUID) -> Option<PathBuf> {
        let mut p: PWSTR = std::ptr::null_mut();
        // SAFETY: `id` is a valid GUID; on return `p` is a NUL-terminated string the shell
        // allocated (also on failure, maybe null), which is freed below.
        let hr = unsafe {
            SHGetKnownFolderPath(id, KF_FLAG_DEFAULT as u32, std::ptr::null_mut(), &mut p)
        };
        let path = (hr >= 0 && !p.is_null()).then(|| {
            // SAFETY: `p` is NUL-terminated.
            let len = (0..).take_while(|&i| unsafe { *p.add(i) } != 0).count();
            // SAFETY: `len` units were just read.
            let wide = unsafe { std::slice::from_raw_parts(p, len) };
            PathBuf::from(OsString::from_wide(wide))
        });
        // SAFETY: the shell allocated `p` with the COM allocator; null is allowed.
        unsafe { CoTaskMemFree(p as *const _) };
        path
    }

    /// The name Explorer shows for `path`.
    fn shown(path: &Path) -> Option<String> {
        let wide = oskit::wide(path);
        // SAFETY: SHFILEINFOW is plain data; all zeros is a valid value.
        let mut info: SHFILEINFOW = unsafe { std::mem::zeroed() };
        // SAFETY: `wide` is a NUL-terminated path and `info` is as large as told.
        let ok = unsafe {
            SHGetFileInfoW(
                wide.as_ptr(),
                0,
                &mut info,
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_DISPLAYNAME,
            )
        };
        if ok == 0 {
            return None;
        }
        let name = &info.szDisplayName;
        let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        String::from_utf16(&name[..len]).ok()
    }
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    fn the_shown_names_differ_from_the_names_on_disk() {
        for (shown, disk) in super::names() {
            assert!(!shown.is_empty() && !disk.is_empty());
            assert_ne!(shown.as_bytes(), disk.as_slice());
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn own_folders_are_where_the_desktop_says() {
        let dirs = "# made by xdg-user-dirs\nXDG_DESKTOP_DIR=\"$HOME/\"\n\
                    XDG_DOCUMENTS_DIR=\"$HOME/Dokumente\"\nXDG_DOWNLOAD_DIR=\"/big/in\"\n";
        let home = std::path::Path::new("/home/me");
        let of = |dirs| super::folders_in(dirs, home);
        assert_eq!(of(dirs), [home.join("Dokumente"), "/big/in".into()]);
        assert_eq!(of("").len(), 3);
        assert_eq!(of("")[2], home.join("Downloads"));
    }
}
