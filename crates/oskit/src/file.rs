//! Replacing a file whole.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// Make `bytes` all that the file at `path` holds. They are written beside it, synced to the
/// disk and renamed over it, so that a crash or a power cut leaves the old file or the new
/// one, whole. Each write has a file of its own beside `path`, so two at once never mix, and
/// it is removed when the write fails. A file that was there keeps its permissions. The
/// folder must exist.
pub fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    put(path, bytes, true)
}

/// As `replace`, without waiting for the disk: a power cut may leave the file empty or cut
/// short. For what is checked when it is read and can be made again.
pub fn replace_unsynced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    put(path, bytes, false)
}

fn put(path: &Path, bytes: &[u8], sync: bool) -> io::Result<()> {
    static WRITES: AtomicU64 = AtomicU64::new(0);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    let n = WRITES.fetch_add(1, Ordering::Relaxed);
    name.push(format!(".{}-{n}.tmp", std::process::id()));
    let aside = path.with_file_name(name);
    let done = write(&aside, path, bytes, sync).and_then(|()| fs::rename(&aside, path));
    if done.is_err() {
        let _ = fs::remove_file(&aside);
    }
    done
}

/// Write `bytes` to `aside`, with the permissions of the file at `old` if there is one.
fn write(aside: &Path, old: &Path, bytes: &[u8], sync: bool) -> io::Result<()> {
    let mut f = File::create(aside)?;
    if let Ok(old) = fs::metadata(old) {
        // Before the text goes in, which others may not be allowed to read. Not every file
        // system can set them, so only when they differ.
        if f.metadata()?.permissions() != old.permissions() {
            f.set_permissions(old.permissions())?;
        }
    }
    f.write_all(bytes)?;
    if sync {
        f.sync_all()?;
    }
    Ok(())
}

/// Remove the files that `replace` left beside `path` when a crash or a power cut ended it, once
/// they are `older` than that: a write under way, here or in another process, takes moments.
pub fn clear_unfinished(path: &Path, older: Duration) {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return;
    };
    let start = format!("{}.", name.to_string_lossy());
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let n = e.file_name();
        let ours = n.to_str().and_then(|n| {
            let (pid, write) = n
                .strip_prefix(&start)?
                .strip_suffix(".tmp")?
                .split_once('-')?;
            Some(pid.parse::<u32>().is_ok() && write.parse::<u64>().is_ok())
        });
        let old = || {
            let at = e.metadata().and_then(|m| m.modified()).ok()?;
            Some(at.elapsed().unwrap_or_default() >= older)
        };
        if ours == Some(true) && old() == Some(true) {
            let _ = fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(dir: &Path) -> Vec<String> {
        let all = fs::read_dir(dir).unwrap().flatten();
        all.map(|e| e.file_name().into_string().unwrap()).collect()
    }

    #[test]
    fn a_file_is_made_and_replaced_whole() {
        let d = testkit::TempDir::new();
        let p = d.path().join("a.conf");
        for put in [replace, replace_unsynced] {
            put(&p, b"a longer text").unwrap();
            put(&p, b"short").unwrap();
            assert_eq!(fs::read(&p).unwrap(), b"short");
            assert_eq!(names(d.path()), ["a.conf"]);
        }
        assert!(replace(&d.path().join("no/such/folder"), b"").is_err());
    }

    #[test]
    fn what_a_crash_left_is_removed_once_old() {
        let d = testkit::TempDir::new();
        let left = "a.conf.12-3.tmp";
        let others = [
            "a.conf",
            "a.conf.old-3.tmp",
            "a.conf.tmp",
            "b.conf.12-3.tmp",
        ];
        for n in others.iter().chain([&left]) {
            fs::write(d.path().join(n), b"").unwrap();
        }
        let p = d.path().join("a.conf");
        clear_unfinished(&p, Duration::from_secs(3600));
        assert!(d.path().join(left).exists(), "a write may be under way");
        clear_unfinished(&p, Duration::ZERO);
        let mut now = names(d.path());
        now.sort();
        assert_eq!(now, others);
    }

    #[test]
    fn a_failed_write_leaves_nothing_beside() {
        let d = testkit::TempDir::new();
        // A file cannot be renamed over a folder with something in it.
        fs::create_dir_all(d.path().join("taken/x")).unwrap();
        assert!(replace(&d.path().join("taken"), b"text").is_err());
        assert_eq!(names(d.path()), ["taken"]);
    }

    #[test]
    fn writers_at_once_each_leave_a_whole_file() {
        let d = testkit::TempDir::new();
        let p = d.path().join("a");
        std::thread::scope(|s| {
            for b in *b"xyz" {
                let p = &p;
                // On Windows a rename may find another one at work on the same name.
                s.spawn(move || {
                    let all = (0..20).map(|_| replace_unsynced(p, &[b; 9000]));
                    assert!(cfg!(windows) || all.fold(true, |ok, r| ok & r.is_ok()));
                });
            }
        });
        let text = fs::read(&p).unwrap();
        assert!(text.len() == 9000 && text.iter().all(|b| *b == text[0]));
        assert_eq!(names(d.path()), ["a"]);
    }

    #[cfg(unix)]
    #[test]
    fn permissions_are_kept() {
        use std::os::unix::fs::PermissionsExt;
        let d = testkit::TempDir::new();
        let p = d.path().join("a");
        let mode = || fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        for m in [0o600, 0o640, 0o400] {
            fs::write(&p, b"old").unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(m)).unwrap();
            replace(&p, b"new").unwrap();
            assert_eq!(mode(), m);
            assert_eq!(fs::read(&p).unwrap(), b"new");
            fs::remove_file(&p).unwrap();
        }
    }
}
