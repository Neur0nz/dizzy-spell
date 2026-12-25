//! Compare ways of listing a tree on Linux, single-threaded, to price the syscalls and the
//! allocations per entry: `cargo run --release -p ingest --example listbench -- <dir> [rounds]`.
//!
//! - `std`: what `list::list` does: `read_dir`, `file_name()` twice, `metadata()` (statx at the
//!   folder's fd), the child's path joined for each folder.
//! - `raw`: `openat` on the parent's fd, `getdents64` into a 64 KiB buffer, `statx` at the
//!   folder's fd for each entry, names into one arena, no per-entry allocation.
//! - `raw-nostat`: `raw` without the stat, to show what the stat costs.
//!
//! On Windows:
//! - `std`: as above; the size and times come with the listing (`FindFirstFileExW`, basic info).
//! - `find-large`: `FindFirstFileExW` with `FIND_FIRST_EX_LARGE_FETCH`, each folder by full path.
//! - `nt-rel`: each folder opened with `NtCreateFile` relative to its parent's handle (no full
//!   path to parse and walk again), listed with `NtQueryDirectoryFile` into a 64 KiB buffer.
#[cfg(unix)]
use std::ffi::CStr;
#[cfg(unix)]
use std::os::fd::RawFd;
use std::path::PathBuf;
use std::time::Instant;

fn std_walk(root: PathBuf) -> (u64, u64) {
    let mut stack = vec![root];
    let (mut n, mut bytes) = (0u64, 0u64);
    let mut names: Vec<u8> = Vec::new();
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd {
            let Ok(e) = e else { continue };
            let _skip_check = e.file_name();
            let Ok(m) = e.metadata() else { continue };
            let ft = m.file_type();
            let name = e.file_name();
            names.extend_from_slice(name.as_encoded_bytes());
            n += 1;
            bytes += m.len() + m.modified().is_ok() as u64;
            if ft.is_dir() && !ft.is_symlink() {
                stack.push(dir.join(&name));
            }
        }
        names.clear();
    }
    (n, bytes)
}

#[cfg(unix)]
#[repr(C)]
struct Dirent64 {
    d_ino: u64,
    d_off: i64,
    d_reclen: u16,
    d_type: u8,
    // name follows
}

#[cfg(unix)]
fn raw_walk(root: PathBuf, stat: bool) -> (u64, u64) {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(root.as_os_str().as_bytes()).unwrap();
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    assert!(fd >= 0);
    // Folders to list: the parent's fd is not kept, so each folder is opened by its path
    // relative to... a kept fd would run out; reopen by full path joined into an arena.
    let mut stack: Vec<Vec<u8>> = vec![root.as_os_str().as_bytes().to_vec()];
    unsafe { libc::close(fd) };
    let mut buf = vec![0u8; 64 * 1024];
    let mut names: Vec<u8> = Vec::new();
    let (mut n, mut bytes) = (0u64, 0u64);
    let mut path = Vec::new();
    while let Some(dir) = stack.pop() {
        path.clear();
        path.extend_from_slice(&dir);
        path.push(0);
        let fd: RawFd = unsafe {
            libc::open(
                path.as_ptr().cast(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            continue;
        }
        loop {
            let got = unsafe {
                libc::syscall(libc::SYS_getdents64, fd, buf.as_mut_ptr(), buf.len()) as isize
            };
            if got <= 0 {
                break;
            }
            let mut at = 0usize;
            while at < got as usize {
                let d = unsafe { &*(buf.as_ptr().add(at) as *const Dirent64) };
                let name_ptr = unsafe { buf.as_ptr().add(at + 19) };
                let name = unsafe { CStr::from_ptr(name_ptr.cast()) };
                at += d.d_reclen as usize;
                let nb = name.to_bytes();
                if nb == b"." || nb == b".." {
                    continue;
                }
                let mut is_dir = d.d_type == libc::DT_DIR;
                if stat {
                    let mut sx: libc::statx = unsafe { std::mem::zeroed() };
                    let r = unsafe {
                        libc::statx(
                            fd,
                            name.as_ptr(),
                            libc::AT_SYMLINK_NOFOLLOW | libc::AT_STATX_SYNC_AS_STAT,
                            libc::STATX_TYPE | libc::STATX_SIZE | libc::STATX_MTIME,
                            &mut sx,
                        )
                    };
                    if r != 0 {
                        continue;
                    }
                    is_dir = (sx.stx_mode as u32 & libc::S_IFMT) == libc::S_IFDIR;
                    bytes += sx.stx_size + (sx.stx_mtime.tv_sec != 0) as u64;
                }
                names.extend_from_slice(nb);
                n += 1;
                if is_dir {
                    let mut p = dir.clone();
                    p.push(b'/');
                    p.extend_from_slice(nb);
                    stack.push(p);
                }
            }
        }
        unsafe { libc::close(fd) };
        names.clear();
    }
    (n, bytes)
}

#[cfg(windows)]
mod win {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::{
        FileDirectoryInformation, NtCreateFile, NtQueryDirectoryFile, FILE_DIRECTORY_FILE,
        FILE_DIRECTORY_INFORMATION, FILE_OPEN, FILE_OPEN_FOR_BACKUP_INTENT,
        FILE_SYNCHRONOUS_IO_NONALERT,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, HANDLE, INVALID_HANDLE_VALUE, UNICODE_STRING,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW,
        FindNextFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, FIND_FIRST_EX_LARGE_FETCH, OPEN_EXISTING, SYNCHRONIZE, WIN32_FIND_DATAW,
    };
    use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().chain([0]).collect()
    }

    pub fn find_large(root: PathBuf) -> (u64, u64) {
        let mut stack = vec![root];
        let (mut n, mut bytes) = (0u64, 0u64);
        let mut names: Vec<u16> = Vec::new();
        while let Some(dir) = stack.pop() {
            let pat = wide(&dir.join("*"));
            let mut fd: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
            let h = unsafe {
                FindFirstFileExW(
                    pat.as_ptr(),
                    FindExInfoBasic,
                    (&mut fd as *mut WIN32_FIND_DATAW).cast(),
                    FindExSearchNameMatch,
                    std::ptr::null(),
                    FIND_FIRST_EX_LARGE_FETCH,
                )
            };
            if h == INVALID_HANDLE_VALUE {
                continue;
            }
            loop {
                let len = fd.cFileName.iter().position(|&c| c == 0).unwrap_or(260);
                let name = &fd.cFileName[..len];
                if name != [b'.' as u16] && name != [b'.' as u16, b'.' as u16] {
                    names.extend_from_slice(name);
                    n += 1;
                    bytes += ((fd.nFileSizeHigh as u64) << 32 | fd.nFileSizeLow as u64)
                        + (fd.ftLastWriteTime.dwLowDateTime != 0) as u64;
                    let a = fd.dwFileAttributes;
                    if a & FILE_ATTRIBUTE_DIRECTORY != 0 && a & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
                        stack.push(dir.join(String::from_utf16_lossy(name)));
                    }
                }
                if unsafe { FindNextFileW(h, &mut fd) } == 0 {
                    break;
                }
            }
            unsafe { FindClose(h) };
            names.clear();
        }
        (n, bytes)
    }

    struct Walk {
        buf: Vec<u64>,
        names: Vec<u16>,
        n: u64,
        bytes: u64,
    }

    /// List the folder open at `h`, then each child folder opened relative to `h`.
    fn list_rel(w: &mut Walk, h: HANDLE) {
        let mut dirs: Vec<Vec<u16>> = Vec::new();
        let mut restart = true;
        loop {
            let mut io: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
            let st = unsafe {
                NtQueryDirectoryFile(
                    h,
                    std::ptr::null_mut(),
                    None,
                    std::ptr::null(),
                    &mut io,
                    w.buf.as_mut_ptr().cast(),
                    (w.buf.len() * 8) as u32,
                    FileDirectoryInformation,
                    false,
                    std::ptr::null(),
                    restart,
                )
            };
            restart = false;
            if st < 0 || st == 0x105 {
                // An error, STATUS_NO_MORE_FILES (negative) or STATUS_BUFFER_OVERFLOW.
                break;
            }
            let base = w.buf.as_ptr() as *const u8;
            let mut at = 0usize;
            loop {
                let e = unsafe { &*(base.add(at) as *const FILE_DIRECTORY_INFORMATION) };
                let name = unsafe {
                    std::slice::from_raw_parts(e.FileName.as_ptr(), e.FileNameLength as usize / 2)
                };
                if name != [b'.' as u16] && name != [b'.' as u16, b'.' as u16] {
                    w.names.extend_from_slice(name);
                    w.n += 1;
                    w.bytes += e.EndOfFile as u64 + (e.LastWriteTime != 0) as u64;
                    let a = e.FileAttributes;
                    if a & FILE_ATTRIBUTE_DIRECTORY != 0 && a & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
                        dirs.push(name.to_vec());
                    }
                }
                if e.NextEntryOffset == 0 {
                    break;
                }
                at += e.NextEntryOffset as usize;
            }
        }
        w.names.clear();
        for d in dirs {
            let us = UNICODE_STRING {
                Length: (d.len() * 2) as u16,
                MaximumLength: (d.len() * 2) as u16,
                Buffer: d.as_ptr() as *mut u16,
            };
            let oa = OBJECT_ATTRIBUTES {
                Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
                RootDirectory: h,
                ObjectName: &us,
                Attributes: 0x40, // OBJ_CASE_INSENSITIVE
                SecurityDescriptor: std::ptr::null(),
                SecurityQualityOfService: std::ptr::null(),
            };
            let mut child: HANDLE = std::ptr::null_mut();
            let mut io: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
            let st = unsafe {
                NtCreateFile(
                    &mut child,
                    FILE_LIST_DIRECTORY | SYNCHRONIZE,
                    &oa,
                    &mut io,
                    std::ptr::null(),
                    0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    FILE_OPEN,
                    FILE_DIRECTORY_FILE
                        | FILE_SYNCHRONOUS_IO_NONALERT
                        | FILE_OPEN_FOR_BACKUP_INTENT,
                    std::ptr::null(),
                    0,
                )
            };
            if st >= 0 {
                list_rel(w, child);
                unsafe { CloseHandle(child) };
            }
        }
    }

    pub fn nt_rel(root: PathBuf) -> (u64, u64) {
        let p = wide(&root);
        let h = unsafe {
            CreateFileW(
                p.as_ptr(),
                FILE_LIST_DIRECTORY | SYNCHRONIZE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS,
                std::ptr::null_mut(),
            )
        };
        assert!(h != INVALID_HANDLE_VALUE, "the root opens");
        let mut w = Walk {
            buf: vec![0u64; 8 * 1024],
            names: Vec::new(),
            n: 0,
            bytes: 0,
        };
        list_rel(&mut w, h);
        unsafe { CloseHandle(h) };
        (w.n, w.bytes)
    }
}

fn main() {
    let mut a = std::env::args().skip(1);
    let root: PathBuf = a.next().expect("a folder").into();
    let rounds: usize = a.next().map_or(3, |s| s.parse().unwrap());
    for _ in 0..rounds {
        for (label, f) in [
            ("std", &(|r| std_walk(r)) as &dyn Fn(PathBuf) -> (u64, u64)),
            #[cfg(unix)]
            ("raw", &|r| raw_walk(r, true)),
            #[cfg(unix)]
            ("raw-nostat", &|r| raw_walk(r, false)),
            #[cfg(windows)]
            ("find-large", &win::find_large),
            #[cfg(windows)]
            ("nt-rel", &win::nt_rel),
        ] {
            let t = Instant::now();
            let (n, _) = f(root.clone());
            let s = t.elapsed().as_secs_f64();
            println!(
                "{label:11} {n:9} entries {:8.1} ms  {:6.0} ns/entry",
                s * 1e3,
                s * 1e9 / n as f64
            );
        }
    }
}
