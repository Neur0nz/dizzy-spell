//! Listing a folder on Linux through a descriptor of our own: opened by its name in its
//! parent's open folder (`openat`), read with `getdents64`, and each entry's metadata read
//! with `statx` at that descriptor, as std's `DirEntry::metadata` reads it. `fs::read_dir`
//! opens each folder by its whole path instead, so the kernel looks up every folder above it
//! again: at 15M entries in a cloud VM that was about one more dentry hash lookup per path
//! component, and the lookups were a sixth of the walk's CPU (docs/perf/floors.md).

use crate::list::{EntryMeta, ListEntry};
use std::ffi::{CStr, OsStr, OsString};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// An open folder: the listing's descriptor, which the folders listed in it are opened from
/// (`read_dir_in`) while any of them waits to be listed. Closed with its last reference.
#[derive(Debug)]
pub(crate) struct Dir(OwnedFd);

/// How many `Dir`s are open now.
static OPEN: AtomicUsize = AtomicUsize::new(0);

impl Dir {
    fn of(fd: OwnedFd) -> Dir {
        OPEN.fetch_add(1, Relaxed);
        Dir(fd)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        OPEN.fetch_sub(1, Relaxed);
    }
}

/// Whether a listed folder may stay open for its child folders: only while fewer folders
/// are open than a quarter of the descriptors the process may have (at most 4096), so that
/// the walk never runs out of them; past that, a child folder is opened by its path.
pub(crate) fn may_hold() -> bool {
    static MOST: OnceLock<usize> = OnceLock::new();
    let most = *MOST.get_or_init(|| {
        // SAFETY: `getrlimit` fills the struct it is given.
        let mut l: libc::rlimit = unsafe { std::mem::zeroed() };
        let soft = if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut l) } == 0 {
            l.rlim_cur as usize
        } else {
            1024
        };
        (soft / 4).clamp(16, 4096)
    });
    OPEN.load(Relaxed) < most
}

fn open_at(at: RawFd, name: &CStr, follow: bool) -> io::Result<OwnedFd> {
    let mut flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
    if !follow {
        flags |= libc::O_NOFOLLOW;
    }
    // SAFETY: `name` is NUL-terminated; the descriptor returned is ours alone.
    let fd = unsafe { libc::openat(at, name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a descriptor just opened, owned once.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// `bytes` with a NUL after it, on the stack when short.
fn with_nul<T>(bytes: &[u8], f: impl FnOnce(&CStr) -> io::Result<T>) -> io::Result<T> {
    let mut stack = [0u8; 256];
    if bytes.len() < stack.len() {
        stack[..bytes.len()].copy_from_slice(bytes);
        let c = CStr::from_bytes_with_nul(&stack[..=bytes.len()])
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        f(c)
    } else {
        let c = std::ffi::CString::new(bytes)
            .map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
        f(&c)
    }
}

/// The entries of `dir`, without `.` and `..`, as `fs::read_dir` gives them: it fails at once
/// if the folder cannot be opened (a link to a folder is followed, as there), or with an
/// entry's error if the listing breaks off.
pub(crate) fn read_dir(dir: &Path) -> io::Result<ReadDir> {
    let fd = with_nul(dir.as_os_str().as_bytes(), |p| {
        open_at(libc::AT_FDCWD, p, true)
    })?;
    Ok(ReadDir::of(Dir::of(fd), dir))
}

/// `read_dir` of the folder `name` in the open folder `parent`, whose path `dir` is: opened by
/// that name alone. A link is not followed (the walk goes into none), so one put in the
/// folder's place since it was listed fails to open.
pub(crate) fn read_dir_in(parent: &Dir, name: &OsStr, dir: &Path) -> io::Result<ReadDir> {
    let fd = with_nul(name.as_bytes(), |n| open_at(parent.0.as_raw_fd(), n, false))?;
    Ok(ReadDir::of(Dir::of(fd), dir))
}

/// The words of a listing's buffer.
const BUF_WORDS: usize = 4096;

thread_local! {
    /// The buffer of this thread's last listing, for its next one, rather than a new one
    /// made and zeroed for each folder.
    static SPARE: std::cell::Cell<Vec<u64>> = const { std::cell::Cell::new(Vec::new()) };
}

impl Drop for ReadDir {
    fn drop(&mut self) {
        SPARE.set(std::mem::take(&mut self.buf));
    }
}

pub(crate) struct ReadDir {
    dir: Arc<Dir>,
    path: Arc<Path>,
    buf: Vec<u64>,
    /// Bytes of `buf` filled by the last `getdents64`, and the next record's offset.
    filled: usize,
    at: usize,
    done: bool,
}

/// `getdents64`'s record: `d_name` follows at offset 19.
#[repr(C)]
struct Dirent64 {
    d_ino: u64,
    d_off: i64,
    d_reclen: u16,
    d_type: u8,
}

impl ReadDir {
    fn of(dir: Dir, path: &Path) -> ReadDir {
        ReadDir {
            dir: Arc::new(dir),
            path: Arc::from(path),
            // 32 KiB, as glibc's `readdir` asks for: this thread's last one when there is one.
            buf: {
                let b = SPARE.take();
                if b.len() == BUF_WORDS {
                    b
                } else {
                    vec![0u64; BUF_WORDS]
                }
            },
            filled: 0,
            at: 0,
            done: false,
        }
    }

    /// The open folder, for its child folders to be opened from.
    pub(crate) fn dir(&self) -> Arc<Dir> {
        self.dir.clone()
    }
}

impl Iterator for ReadDir {
    type Item = io::Result<Entry>;

    fn next(&mut self) -> Option<io::Result<Entry>> {
        loop {
            if self.done {
                return None;
            }
            if self.at >= self.filled {
                // SAFETY: the buffer is ours and as long as said.
                let got = unsafe {
                    libc::syscall(
                        libc::SYS_getdents64,
                        self.dir.0.as_raw_fd(),
                        self.buf.as_mut_ptr(),
                        self.buf.len() * 8,
                    )
                };
                if got <= 0 {
                    self.done = true;
                    return (got < 0).then(|| Err(io::Error::last_os_error()));
                }
                self.filled = got as usize;
                self.at = 0;
            }
            let base = self.buf.as_ptr() as *const u8;
            // SAFETY: the kernel wrote whole records up to `filled`; each starts 8-aligned
            // and its name is NUL-terminated within its record.
            let (reclen, kind, name) = unsafe {
                let d = &*(base.add(self.at) as *const Dirent64);
                (
                    d.d_reclen as usize,
                    d.d_type,
                    CStr::from_ptr(base.add(self.at + 19).cast()),
                )
            };
            self.at += reclen.max(1);
            let name = name.to_bytes();
            if name == b"." || name == b".." {
                continue;
            }
            return Some(Ok(Entry {
                name: OsString::from_vec(name.to_vec()),
                dir: self.dir.clone(),
                path: self.path.clone(),
                folder: (kind != libc::DT_UNKNOWN).then_some(kind == libc::DT_DIR),
            }));
        }
    }
}

pub(crate) struct Entry {
    name: OsString,
    dir: Arc<Dir>,
    path: Arc<Path>,
    /// As the listing says; `None` where the file system leaves that to `metadata`.
    folder: Option<bool>,
}

impl ListEntry for Entry {
    type Meta = StatxMeta;
    fn file_name(&self) -> OsString {
        self.name.clone()
    }
    fn path(&self) -> std::path::PathBuf {
        self.path.join(&self.name)
    }
    fn is_folder(&self) -> Option<bool> {
        self.folder
    }
    /// As std's `DirEntry::metadata` on Linux: `statx` at the folder's descriptor, not
    /// following a link, for the basic fields and the birth time (`fstatat`, without a birth
    /// time, where `statx` is not there).
    fn metadata(&self) -> io::Result<StatxMeta> {
        #[cfg(test)]
        crate::net::fault(&self.path())?;
        let fd = self.dir.0.as_raw_fd();
        with_nul(self.name.as_bytes(), |n| {
            // SAFETY: a zeroed statx is a valid value to fill.
            let mut sx: libc::statx = unsafe { std::mem::zeroed() };
            // SAFETY: `n` is NUL-terminated; `sx` outlives the call.
            let r = unsafe {
                libc::statx(
                    fd,
                    n.as_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW | libc::AT_STATX_SYNC_AS_STAT,
                    libc::STATX_BASIC_STATS | libc::STATX_BTIME,
                    &mut sx,
                )
            };
            if r == 0 {
                return Ok(StatxMeta::of(&sx));
            }
            let e = io::Error::last_os_error();
            if !matches!(e.raw_os_error(), Some(libc::ENOSYS) | Some(libc::EPERM)) {
                return Err(e);
            }
            // SAFETY: as above, for `fstatat`.
            let mut st: libc::stat64 = unsafe { std::mem::zeroed() };
            if unsafe { libc::fstatat64(fd, n.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(StatxMeta {
                mode: st.st_mode,
                uid: st.st_uid,
                size: st.st_size as u64,
                atime: (st.st_atime, st.st_atime_nsec as u32),
                mtime: (st.st_mtime, st.st_mtime_nsec as u32),
                btime: None,
                blocks: st.st_blocks as u64,
                links: st.st_nlink as u32,
                id: (st.st_dev, st.st_ino),
            })
        })
    }
}

/// What std's `fs::Metadata` gives on Linux, from `statx`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StatxMeta {
    mode: u32,
    uid: u32,
    size: u64,
    atime: (i64, u32),
    mtime: (i64, u32),
    btime: Option<(i64, u32)>,
    /// Of 512 bytes, whatever the file system's own are.
    blocks: u64,
    links: u32,
    /// The device and the inode.
    id: (u64, u64),
}

impl StatxMeta {
    fn of(sx: &libc::statx) -> StatxMeta {
        let t = |t: &libc::statx_timestamp| (t.tv_sec, t.tv_nsec);
        StatxMeta {
            mode: u32::from(sx.stx_mode),
            uid: sx.stx_uid,
            size: sx.stx_size,
            atime: t(&sx.stx_atime),
            mtime: t(&sx.stx_mtime),
            btime: (sx.stx_mask & libc::STATX_BTIME != 0).then(|| t(&sx.stx_btime)),
            blocks: sx.stx_blocks,
            links: sx.stx_nlink,
            id: (
                libc::makedev(sx.stx_dev_major, sx.stx_dev_minor),
                sx.stx_ino,
            ),
        }
    }
}

/// Seconds and nanoseconds from the Unix epoch as a `SystemTime`, as std makes one; one out of
/// range is the epoch rather than a panic.
fn time((sec, nsec): (i64, u32)) -> SystemTime {
    let nsec = Duration::new(0, nsec.min(999_999_999));
    if sec >= 0 {
        UNIX_EPOCH
            .checked_add(Duration::from_secs(sec as u64))
            .and_then(|t| t.checked_add(nsec))
    } else {
        UNIX_EPOCH
            .checked_sub(Duration::from_secs(sec.unsigned_abs()))
            .and_then(|t| t.checked_add(nsec))
    }
    .unwrap_or(UNIX_EPOCH)
}

impl EntryMeta for StatxMeta {
    fn is_dir(&self) -> bool {
        self.mode & libc::S_IFMT == libc::S_IFDIR
    }
    fn is_symlink(&self) -> bool {
        self.mode & libc::S_IFMT == libc::S_IFLNK
    }
    fn len(&self) -> u64 {
        self.size
    }
    fn modified(&self) -> io::Result<SystemTime> {
        Ok(time(self.mtime))
    }
    fn created(&self) -> io::Result<SystemTime> {
        self.btime.map(time).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::Unsupported,
                "creation time is not available for the filesystem",
            )
        })
    }
    fn accessed(&self) -> io::Result<SystemTime> {
        Ok(time(self.atime))
    }
    fn owner(&self) -> u32 {
        self.uid
    }
    fn flags(&self, name: &[u8]) -> u8 {
        crate::list::flags_of_mode(self.mode, name)
    }
    fn attributes(&self) -> u32 {
        0
    }
    fn allocated(&self) -> u64 {
        self.blocks * 512
    }
    fn linked(&self) -> Option<(u64, u64)> {
        (self.links > 1).then_some(self.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::list::meta_of;
    use index_core::AttrSet;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    fn all() -> AttrSet {
        AttrSet::CREATED
            .union(AttrSet::ACCESSED)
            .union(AttrSet::OWNER)
            .union(AttrSet::FLAGS)
    }

    /// Every entry std lists, with the same metadata as std reads (`meta_of` of each), opened
    /// both by path and by name in the parent.
    #[test]
    fn lists_what_std_lists_with_the_same_metadata() {
        let d = testkit::TempDir::new();
        let root = d.path().join("root");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("a.txt"), b"abc").unwrap();
        fs::write(root.join(".hidden"), b"").unwrap();
        let ro = root.join("ro");
        fs::write(&ro, b"x").unwrap();
        fs::set_permissions(&ro, fs::Permissions::from_mode(0o444)).unwrap();
        fs::create_dir(root.join("sub")).unwrap();
        std::os::unix::fs::symlink(root.join("sub"), root.join("link")).unwrap();
        std::os::unix::fs::symlink("nowhere", root.join("dangling")).unwrap();
        for i in 0..2000 {
            fs::write(
                root.join(format!("many-{i:04}-{}", "n".repeat(i % 200))),
                b"",
            )
            .unwrap();
        }
        let std_list = |p: &Path| {
            let mut v: Vec<_> = fs::read_dir(p)
                .unwrap()
                .map(|e| {
                    let e = e.unwrap();
                    let n = e.file_name();
                    let m = meta_of(&e.metadata().unwrap(), n.as_bytes(), all());
                    (n, m)
                })
                .collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        };
        let ours = |rd: ReadDir| {
            let mut v: Vec<_> = rd
                .map(|e| {
                    let e = e.unwrap();
                    let n = e.file_name();
                    let m = meta_of(&e.metadata().unwrap(), n.as_bytes(), all());
                    (n, m)
                })
                .collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        };
        let want = std_list(&root);
        assert_eq!(want.len(), 2006);
        assert_eq!(ours(read_dir(&root).unwrap()), want);
        let parent = read_dir(d.path()).unwrap();
        let by_name = read_dir_in(&parent.dir(), OsStr::new("root"), &root).unwrap();
        assert_eq!(ours(by_name), want);
        // A link is followed by path, as std does, and not by name.
        assert!(read_dir(&root.join("link")).is_ok());
        let r = read_dir(&root).unwrap().dir();
        assert!(read_dir_in(&r, OsStr::new("link"), &root.join("link")).is_err());
        assert!(read_dir_in(&r, OsStr::new("a.txt"), &root.join("a.txt")).is_err());
    }

    #[test]
    fn paths_join_the_folder_and_the_name() {
        let d = testkit::TempDir::new();
        fs::write(d.path().join("f"), b"").unwrap();
        let e = read_dir(d.path()).unwrap().next().unwrap().unwrap();
        assert_eq!(e.path(), d.path().join("f"));
    }

    #[test]
    fn times_before_the_epoch_are_kept() {
        assert_eq!(
            time((-2, 500_000_000)),
            UNIX_EPOCH - Duration::from_millis(1500)
        );
        assert_eq!(time((3, 0)), UNIX_EPOCH + Duration::from_secs(3));
    }
}
