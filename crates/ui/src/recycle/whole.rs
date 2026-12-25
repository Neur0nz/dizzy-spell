//! A large folder into the Recycle Bin in one move.
//!
//! The shell goes through every file in a folder it recycles: 10,000 small ones took it 2 s on
//! Windows 11, where the move itself takes 7 ms, whatever is in the folder. What the bin then
//! holds is documented by those who read it: the folder under a name of its own in the drive's
//! bin of this user, `$R` and six letters or digits, and beside it a record of the same name but
//! for `$I`, with the size, the time and the place it came from. So the folder is moved there
//! under that name with its record beside it, and Explorer lists, restores and empties it like
//! any other.
//!
//! Only where nothing about it is in doubt. Anything else is left to the shell, which knows of
//! more kinds of drive and folder than these: `move_folder` then says no and has changed nothing.

/// The record of what was at `path`, held `size` bytes and was deleted at `at`, in 100 ns from
/// 1601.
#[cfg(any(windows, test))]
fn record(path: &[u16], size: u64, at: u64) -> Vec<u8> {
    const VERSION: u64 = 2;
    // With the zero at its end.
    let len = path.len() as u32 + 1;
    let mut v = Vec::with_capacity(28 + 2 * len as usize);
    for n in [VERSION, size, at] {
        v.extend(n.to_le_bytes());
    }
    v.extend(len.to_le_bytes());
    v.extend(path.iter().chain(&[0]).flat_map(|c| c.to_le_bytes()));
    v
}

/// Six letters and digits made of `n`, as the names in a bin have.
#[cfg(any(windows, test))]
fn name(mut n: u64) -> String {
    const OF: &[u8; 36] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut next = || {
        let c = OF[(n % 36) as usize];
        n /= 36;
        char::from(c)
    };
    std::iter::repeat_with(&mut next).take(6).collect()
}

#[cfg(windows)]
pub use on_windows::move_folder;

#[cfg(windows)]
mod on_windows {
    use super::super::{Bin, Synced};
    use appcore::running;
    use oskit::path::below;
    use oskit::wide;
    use std::ffi::OsStr;
    use std::hash::{BuildHasher, Hasher};
    use std::io::Write;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::path::{Component, Path, PathBuf, Prefix};
    use std::time::SystemTime;
    use windows_sys::Win32::Storage::FileSystem::{
        GetVolumeInformationW, MoveFileExW, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, READ_CONTROL,
    };
    use windows_sys::Win32::UI::Shell::{
        SHChangeNotify, SHCNE_RMDIR, SHCNE_UPDATEDIR, SHCNF_FLUSHNOWAIT, SHCNF_PATHW,
    };

    /// With fewer files than this the shell takes about 100 ms, and is left to it.
    const LARGE: u64 = 500;
    /// The longest path Windows gives a folder that no program has to ask for specially.
    const LONGEST: usize = 247;

    /// Move the folder `path` to the bin of its drive. False, with nothing changed, where it is
    /// for the shell to do.
    pub fn move_folder(path: &Path) -> bool {
        moved(path).is_some()
    }

    fn moved(path: &Path) -> Option<()> {
        let letter = drive(path)?;
        let units: Vec<u16> = path.as_os_str().encode_wide().collect();
        if units.len() > LONGEST || super::super::imp::misread(path) || !plain(path)? {
            return None;
        }
        let root = PathBuf::from(format!(r"{letter}:\"));
        // Another drive can be mounted on a folder of this one.
        if super::super::imp::volume_of(path)? != root || !ntfs(&root) {
            return None;
        }
        if in_cloud(path, &super::super::synced()) {
            return None;
        }
        let size = size_of(path)?;
        // Room without the oldest things in it going, which is the shell's to choose.
        match super::super::bin(path) {
            Bin::Takes(Some(room)) if size <= room.left => {}
            _ => return None,
        }
        let bin = bin_of_user(&root)?;
        put(path, &units, size, &bin)?;
        told(path, &bin);
        Some(())
    }

    /// The letter of the drive in a path like `C:\a\b`; none for one written in another way.
    fn drive(path: &Path) -> Option<char> {
        let mut parts = path.components();
        let Component::Prefix(p) = parts.next()? else {
            return None;
        };
        let Prefix::Disk(letter) = p.kind() else {
            return None;
        };
        let rooted = parts.next() == Some(Component::RootDir);
        // Not the drive itself, and nothing to work out.
        let names = parts.clone().count() > 0 && parts.all(|c| matches!(c, Component::Normal(_)));
        (rooted && names).then(|| char::from(letter).to_ascii_uppercase())
    }

    /// Whether what is at `path` is a folder of its own: no link, no junction, and nothing that a
    /// cloud service or another filter stands behind.
    fn plain(path: &Path) -> Option<bool> {
        let m = std::fs::symlink_metadata(path).ok()?;
        let other = m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0;
        Some(m.is_dir() && !other && !super::super::online(&m))
    }

    fn ntfs(root: &Path) -> bool {
        let root = wide(root);
        let mut name = [0u16; 32];
        // SAFETY: a NUL-ended root with its last `\`, and a buffer as long as the call is told;
        // the rest is not asked for.
        let ok = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                name.as_mut_ptr(),
                name.len() as u32,
            )
        };
        ok != 0 && name.starts_with(&wide("NTFS"))
    }

    /// Whether `path` is a cloud service's folder, or in one, or has one in it: the service has a
    /// say in what is deleted there.
    fn in_cloud(path: &Path, synced: &[Synced]) -> bool {
        let real = super::super::real(path).unwrap_or_else(|_| path.to_path_buf());
        let mut folders = synced.iter().map(|s| &s.folder);
        folders.any(|f| below(&real, f) || below(f, &real))
    }

    /// The bytes in the folder. None where it holds few files, or something that is not all
    /// here: that cannot be read, or that only a cloud service has.
    fn size_of(path: &Path) -> Option<u64> {
        let (mut bytes, mut files) = (0, 0);
        let mut todo = vec![path.to_path_buf()];
        while let Some(dir) = todo.pop() {
            for e in std::fs::read_dir(&dir).ok()? {
                let e = e.ok()?;
                // As the listing has it: no file is opened.
                let m = e.metadata().ok()?;
                if super::super::online(&m) {
                    return None;
                }
                if m.is_dir() {
                    todo.push(e.path());
                } else {
                    bytes += m.len();
                    files += 1;
                }
            }
        }
        (files >= LARGE).then_some(bytes)
    }

    /// This user's bin on the drive at `root`, if Windows has made it and it is theirs: anyone
    /// may make a folder of that name on a drive where they have no bin yet, to read what is
    /// put there.
    fn bin_of_user(root: &Path) -> Option<PathBuf> {
        let me = running::user_sid()?;
        let all = root.join("$Recycle.Bin");
        let mine = all.join(me);
        if !plain(&all)? || !plain(&mine)? {
            return None;
        }
        let opened = std::fs::OpenOptions::new()
            .access_mode(READ_CONTROL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&mine)
            .ok()?;
        let owner = running::owner_of_file(&opened)?;
        /// The system, and the administrators: who else Windows makes a bin as.
        const SYSTEM: [&str; 2] = ["S-1-5-18", "S-1-5-32-544"];
        (owner == me || SYSTEM.contains(&owner.as_str())).then_some(mine)
    }

    /// Write the record, then move the folder. A record without its folder, should this end
    /// between the two, is nothing to Windows.
    fn put(path: &Path, units: &[u16], size: u64, bin: &Path) -> Option<()> {
        let since = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        /// From 1601 to 1970, in 100 ns.
        const EPOCH: u64 = 116_444_736_000_000_000;
        let at = EPOCH + (since.ok()?.as_nanos() / 100) as u64;
        let record = super::record(units, size, at);
        let ext = path.extension().unwrap_or(OsStr::new(""));
        for _ in 0..8 {
            // Seeded anew by the system each time.
            let random = std::hash::RandomState::new().build_hasher().finish();
            let mut id = std::ffi::OsString::from(super::name(random));
            if !ext.is_empty() {
                id.push(".");
                id.push(ext);
            }
            let named = |kind: &str| {
                let mut n = std::ffi::OsString::from(kind);
                n.push(&id);
                bin.join(n)
            };
            let (note, to) = (named("$I"), named("$R"));
            if std::fs::symlink_metadata(&to).is_ok() {
                continue;
            }
            let mut new = std::fs::OpenOptions::new();
            let mut f = match new.write(true).create_new(true).open(&note) {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(_) => return None,
            };
            let wrote = f.write_all(&record);
            drop(f);
            let (from, into) = (wide(path), wide(&to));
            // SAFETY: two NUL-ended paths. With no flag it neither copies to another drive nor
            // takes the place of what is there.
            if wrote.is_ok() && unsafe { MoveFileExW(from.as_ptr(), into.as_ptr(), 0) } != 0 {
                return Some(());
            }
            // Something in it is open, say.
            let _ = std::fs::remove_file(&note);
            return None;
        }
        None
    }

    /// Tell Explorer, whose windows and whose picture of the bin follow what it hears of.
    fn told(path: &Path, bin: &Path) {
        for (what, at) in [(SHCNE_RMDIR, path), (SHCNE_UPDATEDIR, bin)] {
            let at = wide(at);
            let flags = SHCNF_PATHW | SHCNF_FLUSHNOWAIT;
            // SAFETY: a NUL-ended path, as the flag says.
            unsafe { SHChangeNotify(what as _, flags, at.as_ptr().cast(), std::ptr::null()) };
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn only_a_folder_written_from_its_drive_s_letter_is_moved_whole() {
            for (path, letter) in [
                (r"c:\a\b", Some('C')),
                (r"D:\a", Some('D')),
                (r"C:\", None),
                (r"C:a", None),
                (r"C:\a\..\b", None),
                (r"\\nas\s\a", None),
                (r"\\?\C:\a", None),
            ] {
                assert_eq!(drive(Path::new(path)), letter, "{path}");
            }
        }

        #[test]
        fn a_small_folder_and_one_in_a_cloud_are_the_shells() {
            let d = testkit::TempDir::new();
            let folder = d.join("f/in");
            std::fs::create_dir_all(&folder).unwrap();
            for i in 0..LARGE - 1 {
                std::fs::write(folder.join(format!("{i}")), b"12").unwrap();
            }
            assert_eq!(size_of(&d.join("f")), None);
            std::fs::write(d.join("f/last"), b"123").unwrap();
            assert_eq!(size_of(&d.join("f")), Some(2 * (LARGE - 1) + 3));
            let real = super::super::super::real(&d).unwrap();
            let cloud = |p: &str| {
                [Synced {
                    folder: real.join(p),
                    service: "Cloud".into(),
                }]
            };
            for (at, there) in [("f", true), ("", true), ("f/in", true), ("other", false)] {
                assert_eq!(in_cloud(&d.join("f"), &cloud(at)), there, "{at}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_record_is_as_windows_writes_it() {
        let path: Vec<u16> = r"C:\a".encode_utf16().collect();
        let r = record(&path, 0x0102, 0x01DC_0000_0000_0003);
        let want = [
            &[2, 0, 0, 0, 0, 0, 0, 0][..],
            &[2, 1, 0, 0, 0, 0, 0, 0],
            &[3, 0, 0, 0, 0, 0, 0xDC, 1],
            // Four and the zero.
            &[5, 0, 0, 0],
            b"C\0:\0\\\0a\0\0\0",
        ];
        assert_eq!(r, want.concat());
    }

    #[test]
    fn a_name_in_the_bin_is_six_letters_and_digits() {
        assert_eq!(name(0), "AAAAAA");
        assert_eq!(name(35 + 36), "9BAAAA");
        let long = name(u64::MAX);
        assert_eq!(long.len(), 6);
        assert!(long
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()));
    }
}
