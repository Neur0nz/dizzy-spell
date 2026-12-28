//! When two paths are the same place, and when one lies in another: what guards deletions.
//!
//! Windows takes names for the same whatever their case, of every alphabet, and reaches one
//! folder as `C:\x` and `\\?\C:\x`, one share as `\\nas\x` and `\\?\UNC\nas\x`. Everywhere
//! else names are compared as they are. No link is resolved and no `..` is followed: callers
//! that delete refuse a path with one, or ask for the real path first.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

/// Whether `path` is `folder` or lies in it.
pub fn below(path: &Path, folder: &Path) -> bool {
    if cfg!(windows) {
        let (path, folder) = (path.as_os_str(), folder.as_os_str());
        return windows_below(path.as_encoded_bytes(), folder.as_encoded_bytes());
    }
    path.starts_with(folder)
}

/// `path` as it is compared, for a table of paths: those with one key are one place. Of a path
/// that is not valid Unicode only the ASCII letters lose their case, so guards use `below`.
pub fn key(path: &Path) -> Cow<'_, Path> {
    if !cfg!(windows) {
        return Cow::Borrowed(path);
    }
    let key = match path.to_str() {
        Some(s) => plain(s).chars().map(fold).collect::<String>().into(),
        None => path.as_os_str().to_ascii_lowercase(),
    };
    Cow::Owned(key.into())
}

/// A Windows path without the `\\?\` that `canonicalize` puts before it, as people write it.
/// One with no other form, such as `\\?\Volume{...}`, stays as it is.
pub fn plain(path: &str) -> Cow<'_, str> {
    let Some(rest) = path.strip_prefix(r"\\?\") else {
        return Cow::Borrowed(path);
    };
    match (rest.as_bytes(), rest.get(4..)) {
        ([_, b':', b'\\', ..], _) => Cow::Borrowed(rest),
        ([u, n, c, b'\\', ..], Some(share)) if is_unc([*u, *n, *c]) => {
            Cow::Owned(format!(r"\\{share}"))
        }
        _ => Cow::Borrowed(path),
    }
}

/// A path as bytes that keep all of it, for a file or a pipe this system reads back: the name's
/// own bytes, on Windows its UTF-16 units, low byte first.
pub fn to_bytes(path: &Path) -> Vec<u8> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        let units = path.as_os_str().encode_wide();
        units.flat_map(u16::to_le_bytes).collect()
    }
    #[cfg(not(windows))]
    path.as_os_str().as_encoded_bytes().to_vec()
}

/// The path `to_bytes` wrote; nothing for half a unit on Windows.
pub fn from_bytes(bytes: &[u8]) -> Option<PathBuf> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        let (units, []) = bytes.as_chunks::<2>() else {
            return None;
        };
        let units: Vec<u16> = units.iter().map(|u| u16::from_le_bytes(*u)).collect();
        Some(std::ffi::OsString::from_wide(&units).into())
    }
    #[cfg(any(unix, target_os = "wasi"))]
    {
        #[cfg(unix)]
        use std::os::unix::ffi::OsStrExt;
        #[cfg(target_os = "wasi")]
        use std::os::wasi::ffi::OsStrExt;
        Some(std::ffi::OsStr::from_bytes(bytes).into())
    }
}

fn is_unc(name: [u8; 3]) -> bool {
    name.eq_ignore_ascii_case(b"UNC")
}

/// `below` as Windows has it, on the bytes of the paths, so that it is tested everywhere.
fn windows_below(path: &[u8], folder: &[u8]) -> bool {
    let ((lead, mut names), (top_lead, mut top)) = (windows_names(path), windows_names(folder));
    lead == top_lead && top.all(|t| names.next().is_some_and(|n| same_name(n, t)))
}

/// How many separators a Windows path starts with (two before a share, none before a drive),
/// then its names, the server and the share, or the drive, among them.
fn windows_names(path: &[u8]) -> (usize, impl Iterator<Item = &[u8]>) {
    let sep = |b: &u8| matches!(b, b'\\' | b'/');
    let (lead, rest) = match path {
        [a, b, b'?' | b'.', c, rest @ ..] if sep(a) && sep(b) && sep(c) => match rest {
            [_, b':', ..] => (0, rest),
            [u, n, c, s, share @ ..] if is_unc([*u, *n, *c]) && sep(s) => (2, share),
            _ => (2, path),
        },
        _ => (path.iter().take(2).take_while(|b| sep(b)).count(), path),
    };
    let names = rest.split(sep).filter(|n| !n.is_empty() && *n != b".");
    (lead, names)
}

/// Whether Windows takes two names for the same.
fn same_name(a: &[u8], b: &[u8]) -> bool {
    // What is not valid Unicode (half a surrogate pair) has no case.
    fn folded(name: &[u8]) -> impl Iterator<Item = Result<char, u8>> + '_ {
        name.utf8_chunks().flat_map(|c| {
            let odd = c.invalid().iter().copied().map(Err);
            c.valid().chars().map(fold).map(Ok).chain(odd)
        })
    }
    a == b || folded(a).eq(folded(b))
}

/// A letter as file names are compared on Windows: one letter for one, so `ß` is not `SS`, and
/// none beyond ASCII for one of ASCII, so `ı` is not `I`.
fn fold(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(u), None) if !u.is_ascii() => u,
        _ => c,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_paths_below_one_another() {
        for (path, folder) in [
            (r"C:\a", r"C:\a"),
            (r"C:\a\b", r"C:\a"),
            (r"C:\a\b", r"C:\a\"),
            (r"C:\a\", r"C:\a"),
            (r"C:\a\\b", r"C:/a"),
            (r"C:\a\.\b", r"C:\a\b"),
            (r"C:\a", r"C:\"),
            (r"C:\a", "C:"),
            (r"c:\HOME\x", r"C:\home"),
            (r"C:\ÜBUNG\É", r"C:\Übung\é"),
            (r"C:\ΣΑΣ", r"C:\σας"),
            (r"C:\Привет\x", r"C:\привет"),
            (r"C:\שלום\x", r"C:\שלום"),
            (r"\\?\C:\Windows\x", r"C:\Windows"),
            (r"C:\Windows\x", r"\\?\c:\windows"),
            (r"\\.\C:\Windows\x", r"C:\Windows"),
            (r"\\nas\media\x", r"\\NAS\Media"),
            (r"\\nas\media\x", r"\\nas\media\"),
            (r"\\?\UNC\nas\media\x", r"\\nas\media"),
            (r"\\nas\media\x", r"\\?\unc\nas\media"),
            (r"\\nas\media", r"\\nas"),
            (r"\\?\Volume{1}\x", r"\\?\volume{1}\"),
        ] {
            let below = |a: &str, b: &str| windows_below(a.as_bytes(), b.as_bytes());
            assert!(below(path, folder), "{path} in {folder}");
        }
        for (path, folder) in [
            (r"C:\ab", r"C:\a"),
            (r"C:\a", r"C:\ab"),
            (r"C:\a", r"C:\a\b"),
            (r"C:\", r"C:\a"),
            (r"C:\a", r"D:\a"),
            (r"C:\a", r"a"),
            (r"\a", r"C:\"),
            (r"\a", "a"),
            (r"C:\strasse", r"C:\straße"),
            (r"C:\ı", r"C:\I"),
            ("C:\\\u{212a}", r"C:\k"),
            (r"\\nas\media2", r"\\nas\media"),
            (r"\\nas\media", r"\\nas2\media"),
            (r"\\nas\media", r"\nas\media"),
            (r"\\nas\C$\x", r"C:\x"),
            (r"\\?\Volume{1}\x", r"\\?\Volume{2}\"),
            (r"\\?\UNC\nas\media", r"UNC\nas"),
        ] {
            let below = |a: &str, b: &str| windows_below(a.as_bytes(), b.as_bytes());
            assert!(!below(path, folder), "{path} not in {folder}");
        }
        // Half of a surrogate pair, as Windows allows in a name: another half is another name.
        let (a, b) = (b"C:\\\xed\xa0\x80", b"C:\\\xed\xa0\x81");
        assert!(windows_below(a, a) && !windows_below(a, b));
        assert!(windows_below(
            b"C:\\\xc3\x89\\\xed\xa0\x80",
            "c:\\é".as_bytes()
        ));
    }

    #[cfg(not(windows))]
    #[test]
    fn unix_paths_are_compared_as_they_are() {
        let below = |a: &str, b: &str| below(Path::new(a), Path::new(b));
        assert!(below("/a/b", "/a") && below("/a", "/a/") && below("/a", "/"));
        assert!(!below("/ab", "/a") && !below("/A/b", "/a") && !below("/a", "/a/b"));
        assert!(!below("/a\\b", "/a") && !below("a", "/"));
        assert_eq!(key(Path::new("/A/É")), Path::new("/A/É"));
    }

    #[test]
    fn a_path_comes_back_from_its_bytes() {
        let mut names = vec![PathBuf::new(), "/a/שלום".into()];
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            names.push(std::ffi::OsStr::from_bytes(b"caf\xe9").into());
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            names.push(std::ffi::OsString::from_wide(&[0x41, 0xd800]).into());
            assert_eq!(from_bytes(b"abc"), None);
        }
        for name in names {
            assert_eq!(from_bytes(&to_bytes(&name)), Some(name));
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_key_is_one_for_each_place() {
        let key = |p: &str| key(Path::new(p)).into_owned();
        assert_eq!(key(r"C:\Home\É"), key(r"\\?\c:\home\é"));
        assert_eq!(key(r"\\?\UNC\nas\x"), key(r"\\NAS\X"));
        assert_ne!(key(r"C:\ab"), key(r"C:\a"));
        assert!(below(Path::new(r"C:\ÜBUNG\x"), Path::new(r"\\?\C:\übung")));
    }

    #[test]
    fn a_plain_path_is_as_people_write_it() {
        for (path, want) in [
            (r"\\?\C:\a", r"C:\a"),
            (r"\\?\UNC\nas\a", r"\\nas\a"),
            (r"\\?\Volume{1}\a", r"\\?\Volume{1}\a"),
            (r"\\nas\a", r"\\nas\a"),
            (r"C:\a", r"C:\a"),
            (r"\\?\éa", r"\\?\éa"),
            // `C:` alone is a folder on the drive, whichever was used last.
            (r"\\?\C:", r"\\?\C:"),
            ("/a", "/a"),
        ] {
            assert_eq!(plain(path), want);
        }
    }
}
