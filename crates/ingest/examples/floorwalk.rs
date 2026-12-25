//! The floor of a walk: the fewest system calls that give every entry's name, size and dates,
//! on as many threads as asked, and nothing else (no tree is built and no name is kept).
//! A walk of dizzy is measured against this, on the same tree, warm:
//!
//!   cargo run --profile gate -p ingest --example floorwalk -- <root> <variant> [threads...]
//!
//! Variants:
//! - Linux `raw`: each folder opened with `openat` relative to its parent's descriptor,
//!   listed with `getdents64` into 64 KiB, each entry `statx`ed at the folder's descriptor.
//!   `raw-watch` adds an `inotify_add_watch` per folder, as the app's watcher does;
//!   `raw-nostat` leaves out the stat (names only, what a walk could not do).
//! - Windows `find`: `FindFirstFileExW` with `FindExInfoBasic` by full path, as std's
//!   `read_dir` does (size and dates come with the listing); `find-large` adds
//!   `FIND_FIRST_EX_LARGE_FETCH`. `nt-rel`: each folder opened with `NtCreateFile` relative
//!   to its parent's handle (no full path to parse again), listed with `NtQueryDirectoryFile`
//!   into 64 KiB of `FileDirectoryInformation`. `nt-id` opens by file ID instead; `-1q` skips
//!   the last "no more files" call.
//!
//! Work is shared through one stack: a thread keeps one child folder of what it listed for
//! itself and hands the others on, so that the lock is taken about once per folder with
//! children. Prints `variant threads secs entries folders` as TSV, one line per thread count
//! (default 1, 4, 8, 16), each the best of `ROUNDS` (default 3).

use std::sync::{Condvar, Mutex};
use std::time::Instant;

#[derive(Default, Clone, Copy)]
struct Count {
    entries: u64,
    dirs: u64,
    /// Sizes and dates summed, so that nothing read can be left out by the compiler.
    check: u64,
}

impl Count {
    fn add(&mut self, o: Count) {
        self.entries += o.entries;
        self.dirs += o.dirs;
        self.check = self.check.wrapping_add(o.check);
    }
}

/// Runs `work` on every job from `root` on `threads` threads; `work` lists one folder and
/// pushes its child folders' jobs.
fn run<J: Send>(
    threads: usize,
    root: J,
    work: &(impl Fn(J, &mut Vec<J>, &mut Count) + Sync),
) -> Count {
    // The shared stack and the number of threads listing now.
    let q: Mutex<(Vec<J>, usize)> = Mutex::new((vec![root], 0));
    let cv = Condvar::new();
    let total = Mutex::new(Count::default());
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| {
                let mut c = Count::default();
                let mut kids: Vec<J> = Vec::new();
                let mut mine: Option<J> = None;
                loop {
                    let job = match mine.take() {
                        Some(j) => j,
                        None => {
                            let mut g = q.lock().unwrap();
                            loop {
                                if let Some(j) = g.0.pop() {
                                    g.1 += 1;
                                    break j;
                                }
                                if g.1 == 0 {
                                    cv.notify_all();
                                    drop(g);
                                    total.lock().unwrap().add(c);
                                    return;
                                }
                                g = cv.wait(g).unwrap();
                            }
                        }
                    };
                    work(job, &mut kids, &mut c);
                    mine = kids.pop();
                    if !kids.is_empty() || mine.is_none() {
                        let mut g = q.lock().unwrap();
                        let n = kids.len();
                        g.0.append(&mut kids);
                        if mine.is_none() {
                            g.1 -= 1;
                        }
                        let idle = g.1 == 0 && g.0.is_empty();
                        drop(g);
                        if idle {
                            cv.notify_all();
                        } else {
                            for _ in 0..n {
                                cv.notify_one();
                            }
                        }
                    }
                }
            });
        }
    });
    total.into_inner().unwrap()
}

#[cfg(target_os = "linux")]
mod os {
    use super::Count;
    use std::ffi::{CStr, CString};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::Arc;

    /// `bound`: the lower bound of a walk (docs/perf/floors.md), from a uniform sample of the
    /// tree's folders (see `bound`); prints its own lines.
    /// `-path` (`raw-path`, `raw-watch-path`): each folder opened by its whole path instead of
    /// by its name in its parent's descriptor.
    pub const VARIANTS: &[&str] = &[
        "raw",
        "raw-watch",
        "raw-nostat",
        "raw-path",
        "raw-watch-path",
        "bound",
    ];

    pub struct Job {
        parent: Option<Arc<OwnedFd>>,
        name: CString,
    }

    #[repr(C)]
    struct Dirent64 {
        d_ino: u64,
        d_off: i64,
        d_reclen: u16,
        d_type: u8,
    }

    pub fn walk(root: &Path, variant: &str, threads: usize) -> Count {
        // Queued folders hold their parent's descriptor open: allow as many as the system does.
        unsafe {
            let mut l: libc::rlimit = std::mem::zeroed();
            libc::getrlimit(libc::RLIMIT_NOFILE, &mut l);
            l.rlim_cur = l.rlim_max;
            libc::setrlimit(libc::RLIMIT_NOFILE, &l);
        }
        if variant == "bound" {
            bound(root, threads);
            return Count::default();
        }
        let stat = variant != "raw-nostat";
        let by_path = variant.ends_with("-path");
        let ino = if variant.starts_with("raw-watch") {
            unsafe { libc::inotify_init1(libc::IN_CLOEXEC) }
        } else {
            -1
        };
        let root = Job {
            parent: None,
            name: CString::new(root.as_os_str().as_bytes()).unwrap(),
        };
        let c = super::run(
            threads,
            root,
            &|job: Job, kids: &mut Vec<Job>, c: &mut Count| list(job, kids, c, stat, ino, by_path),
        );
        if ino >= 0 {
            unsafe { libc::close(ino) };
        }
        c
    }

    fn list(job: Job, kids: &mut Vec<Job>, c: &mut Count, stat: bool, ino: i32, by_path: bool) {
        let at = job
            .parent
            .as_ref()
            .map_or(libc::AT_FDCWD, |p| p.as_raw_fd());
        let fd = unsafe {
            libc::openat(
                at,
                job.name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return;
        }
        if ino >= 0 {
            // inotify takes a path; /proc/self/fd/<fd> names this folder without one.
            let p = CString::new(format!("/proc/self/fd/{fd}")).unwrap();
            unsafe {
                libc::inotify_add_watch(
                    ino,
                    p.as_ptr(),
                    libc::IN_CREATE
                        | libc::IN_DELETE
                        | libc::IN_MOVE
                        | libc::IN_MODIFY
                        | libc::IN_ATTRIB
                        | libc::IN_CLOSE_WRITE
                        | libc::IN_ONLYDIR,
                )
            };
        }
        let fd = Arc::new(unsafe { OwnedFd::from_raw_fd(fd) });
        c.dirs += 1;
        // Each thread's 64 KiB, made once: zeroing a fresh one for every folder is a cost
        // no walk has to pay.
        let mut buf = BUF.take();
        if buf.is_empty() {
            buf = vec![0u64; 8 * 1024];
        }
        loop {
            let got = unsafe {
                libc::syscall(
                    libc::SYS_getdents64,
                    fd.as_raw_fd(),
                    buf.as_mut_ptr(),
                    buf.len() * 8,
                )
            };
            if got <= 0 {
                break;
            }
            let base = buf.as_ptr() as *const u8;
            let mut at = 0usize;
            while at < got as usize {
                let d = unsafe { &*(base.add(at) as *const Dirent64) };
                let name = unsafe { CStr::from_ptr(base.add(at + 19).cast()) };
                at += d.d_reclen as usize;
                let nb = name.to_bytes();
                if nb == b"." || nb == b".." {
                    continue;
                }
                c.entries += 1;
                let mut is_dir = d.d_type == libc::DT_DIR;
                if stat {
                    let mut sx: libc::statx = unsafe { std::mem::zeroed() };
                    let r = unsafe {
                        libc::statx(
                            fd.as_raw_fd(),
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
                    c.check = c
                        .check
                        .wrapping_add(sx.stx_size)
                        .wrapping_add(sx.stx_mtime.tv_sec as u64);
                }
                if is_dir {
                    kids.push(if by_path {
                        let mut p = job.name.as_bytes().to_vec();
                        p.push(b'/');
                        p.extend_from_slice(nb);
                        Job {
                            parent: None,
                            name: CString::new(p).unwrap(),
                        }
                    } else {
                        Job {
                            parent: Some(fd.clone()),
                            name: name.to_owned(),
                        }
                    });
                }
            }
        }
        BUF.set(buf);
    }

    thread_local! {
        static BUF: std::cell::Cell<Vec<u64>> = const { std::cell::Cell::new(Vec::new()) };
    }

    /// What a walk of the whole tree found, for `bound`: every folder and entry counted, the
    /// 4 KiB inode table blocks its entries' inodes sit in (`INODES_PER_BLOCK`, default 16:
    /// ext4's 256-byte inodes), the bytes its folders take on disk, and a uniform sample of
    /// its folders (each kept when a hash of its path falls in 1 of `SAMPLE_EVERY`, default
    /// 50) by full path.
    struct Tree {
        dirs: u64,
        entries: u64,
        inode_blocks: u64,
        dir_bytes: u64,
        sample: Vec<CString>,
    }

    static TREE: std::sync::OnceLock<Tree> = std::sync::OnceLock::new();

    fn hash(b: &[u8]) -> u64 {
        b.iter().fold(0xcbf29ce484222325u64, |h, &x| {
            (h ^ x as u64).wrapping_mul(0x100000001b3)
        })
    }

    fn collect(root: &Path, threads: usize) -> Tree {
        let every: u64 = std::env::var("SAMPLE_EVERY").map_or(50, |s| s.parse().unwrap());
        let per_block: u64 = std::env::var("INODES_PER_BLOCK").map_or(16, |s| s.parse().unwrap());
        let blocks = std::sync::Mutex::new(Vec::<u64>::new());
        let sample = std::sync::Mutex::new(Vec::<CString>::new());
        let dir_bytes = std::sync::atomic::AtomicU64::new(0);
        let root = CString::new(root.as_os_str().as_bytes()).unwrap();
        let c = super::run(
            threads,
            root,
            &|path: CString, kids: &mut Vec<CString>, c: &mut Count| {
                let fd = unsafe {
                    libc::open(
                        path.as_ptr(),
                        libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                    )
                };
                if fd < 0 {
                    return;
                }
                let fd = unsafe { OwnedFd::from_raw_fd(fd) };
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } == 0 {
                    dir_bytes.fetch_add(
                        st.st_blocks as u64 * 512,
                        std::sync::atomic::Ordering::Relaxed,
                    );
                }
                c.dirs += 1;
                if hash(path.as_bytes()).is_multiple_of(every) {
                    sample.lock().unwrap().push(path.clone());
                }
                let mut mine = Vec::new();
                let mut buf = vec![0u64; 8 * 1024];
                loop {
                    let got = unsafe {
                        libc::syscall(
                            libc::SYS_getdents64,
                            fd.as_raw_fd(),
                            buf.as_mut_ptr(),
                            buf.len() * 8,
                        )
                    };
                    if got <= 0 {
                        break;
                    }
                    let base = buf.as_ptr() as *const u8;
                    let mut at = 0usize;
                    while at < got as usize {
                        let d = unsafe { &*(base.add(at) as *const Dirent64) };
                        let name = unsafe { CStr::from_ptr(base.add(at + 19).cast()) };
                        at += d.d_reclen as usize;
                        let nb = name.to_bytes();
                        if nb == b"." || nb == b".." {
                            continue;
                        }
                        c.entries += 1;
                        mine.push((d.d_ino - 1) / per_block);
                        if d.d_type == libc::DT_DIR {
                            let mut p = path.as_bytes().to_vec();
                            p.push(b'/');
                            p.extend_from_slice(nb);
                            kids.push(CString::new(p).unwrap());
                        }
                    }
                }
                blocks.lock().unwrap().extend(mine);
            },
        );
        let mut b = blocks.into_inner().unwrap();
        b.sort_unstable();
        b.dedup();
        let mut sample = sample.into_inner().unwrap();
        sample.sort();
        Tree {
            dirs: c.dirs,
            entries: c.entries,
            inode_blocks: b.len() as u64,
            dir_bytes: dir_bytes.into_inner(),
            sample,
        }
    }

    /// The lower bound of a walk of `root` on `threads` threads (docs/perf/floors.md). A walk
    /// of the whole tree first (once for every thread count) counts it and samples its folders
    /// uniformly. Each sampled folder's parent is then opened, untimed, and the threads take
    /// disjoint shares of the sample (every `threads`-th folder): `openat` relative to the
    /// parent, `getdents64` until it returns 0, `statx` of each entry as `raw` asks, `close`,
    /// and, on a fresh inotify instance each round, `inotify_add_watch` through
    /// `/proc/self/fd`. A warm round, then `ROUNDS_BOUND` (default 5) timed ones; each
    /// folder's cost is its least over the rounds, so the sample is in memory and nothing
    /// waits. Prints, per folder of the sample in us at this many threads at once,
    /// `bound threads folders us_open us_list us_stat us_close us_watch us_folder
    /// entries_per_folder floor_s floor_watch_s`, where the floors are the tree's folders
    /// times the mean cost, over `threads` or the number of CPUs if that is fewer. Once,
    /// also `tree folders entries entries_per_folder inode_blocks dir_bytes disk_gib`: the
    /// least the file system has to read for a walk from a cold cache.
    fn bound(root: &Path, threads: usize) {
        let first = TREE.get().is_none();
        let tree = TREE.get_or_init(|| collect(root, threads.max(4)));
        if first {
            let disk = tree.inode_blocks * 4096 + tree.dir_bytes;
            println!(
                "tree\t{}\t{}\t{:.2}\t{}\t{}\t{:.2}",
                tree.dirs,
                tree.entries,
                tree.entries as f64 / tree.dirs as f64,
                tree.inode_blocks,
                tree.dir_bytes,
                disk as f64 / (1u64 << 30) as f64
            );
        }
        let rounds: usize = std::env::var("ROUNDS_BOUND").map_or(5, |s| s.parse().unwrap());
        // Each sampled folder as (its parent open, its name).
        let mut items: Vec<(OwnedFd, CString)> = Vec::new();
        for p in &tree.sample {
            let b = p.as_bytes();
            let Some(cut) = b.iter().rposition(|&x| x == b'/') else {
                continue;
            };
            let parent = CString::new(&b[..cut.max(1)]).unwrap();
            let fd = unsafe {
                libc::open(
                    parent.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
                )
            };
            if fd >= 0 {
                items.push((
                    unsafe { OwnedFd::from_raw_fd(fd) },
                    CString::new(&b[cut + 1..]).unwrap(),
                ));
            }
        }
        // [open, list, stat, close, watch, entries] summed over each thread's folders.
        let sums: Vec<[f64; 6]> = std::thread::scope(|s| {
            let hs: Vec<_> = (0..threads)
                .map(|t| {
                    let items = &items;
                    s.spawn(move || {
                        let mine: Vec<&(OwnedFd, CString)> =
                            items.iter().skip(t).step_by(threads).collect();
                        let mut best = vec![[f64::MAX; 6]; mine.len()];
                        let mut buf = vec![0u64; 8 * 1024];
                        for round in 0..=rounds {
                            let ino = unsafe { libc::inotify_init1(libc::IN_CLOEXEC) };
                            for (k, (parent, name)) in mine.iter().enumerate() {
                                let t0 = std::time::Instant::now();
                                let fd = unsafe {
                                    libc::openat(
                                        parent.as_raw_fd(),
                                        name.as_ptr(),
                                        libc::O_RDONLY
                                            | libc::O_DIRECTORY
                                            | libc::O_NOFOLLOW
                                            | libc::O_CLOEXEC,
                                    )
                                };
                                if fd < 0 {
                                    continue;
                                }
                                let t1 = std::time::Instant::now();
                                let mut names: Vec<CString> = Vec::new();
                                loop {
                                    let got = unsafe {
                                        libc::syscall(
                                            libc::SYS_getdents64,
                                            fd,
                                            buf.as_mut_ptr(),
                                            buf.len() * 8,
                                        )
                                    };
                                    if got <= 0 {
                                        break;
                                    }
                                    let base = buf.as_ptr() as *const u8;
                                    let mut at = 0usize;
                                    while at < got as usize {
                                        let d = unsafe { &*(base.add(at) as *const Dirent64) };
                                        let n = unsafe { CStr::from_ptr(base.add(at + 19).cast()) };
                                        at += d.d_reclen as usize;
                                        if n.to_bytes() != b"." && n.to_bytes() != b".." {
                                            names.push(n.to_owned());
                                        }
                                    }
                                }
                                let t2 = std::time::Instant::now();
                                for n in &names {
                                    let mut sx: libc::statx = unsafe { std::mem::zeroed() };
                                    unsafe {
                                        libc::statx(
                                            fd,
                                            n.as_ptr(),
                                            libc::AT_SYMLINK_NOFOLLOW | libc::AT_STATX_SYNC_AS_STAT,
                                            libc::STATX_TYPE | libc::STATX_SIZE | libc::STATX_MTIME,
                                            &mut sx,
                                        )
                                    };
                                }
                                let t3 = std::time::Instant::now();
                                let p = CString::new(format!("/proc/self/fd/{fd}")).unwrap();
                                let t4 = std::time::Instant::now();
                                unsafe {
                                    libc::inotify_add_watch(
                                        ino,
                                        p.as_ptr(),
                                        libc::IN_CREATE
                                            | libc::IN_DELETE
                                            | libc::IN_MOVE
                                            | libc::IN_MODIFY
                                            | libc::IN_ATTRIB
                                            | libc::IN_CLOSE_WRITE
                                            | libc::IN_ONLYDIR,
                                    )
                                };
                                let t5 = std::time::Instant::now();
                                unsafe { libc::close(fd) };
                                let t6 = std::time::Instant::now();
                                if round == 0 {
                                    continue;
                                }
                                let us = |a: std::time::Instant, b: std::time::Instant| {
                                    (b - a).as_secs_f64() * 1e6
                                };
                                let now = [
                                    us(t0, t1),
                                    us(t1, t2),
                                    us(t2, t3),
                                    us(t5, t6),
                                    us(t4, t5),
                                    names.len() as f64,
                                ];
                                let total = |x: &[f64; 6]| x[0] + x[1] + x[2] + x[3];
                                if total(&now) < total(&best[k]) {
                                    best[k] = now;
                                }
                            }
                            unsafe { libc::close(ino) };
                        }
                        let mut sum = [0f64; 6];
                        for b in best.iter().filter(|b| b[0] != f64::MAX) {
                            for i in 0..6 {
                                sum[i] += b[i];
                            }
                        }
                        (sum, best.iter().filter(|b| b[0] != f64::MAX).count())
                    })
                })
                .collect();
            let mut out = Vec::new();
            let mut n = 0;
            for h in hs {
                let (sum, k) = h.join().unwrap();
                out.push(sum);
                n += k;
            }
            out.push([n as f64, 0.0, 0.0, 0.0, 0.0, 0.0]);
            out
        });
        let n = sums.last().unwrap()[0];
        let mut m = [0f64; 6];
        for s in &sums[..sums.len() - 1] {
            for i in 0..6 {
                m[i] += s[i] / n;
            }
        }
        let folder = m[0] + m[1] + m[2] + m[3];
        let f = tree.dirs as f64;
        // No more calls run at once than there are CPUs to run them: past that, a thread's
        // least cost over the rounds is one it paid while not waiting for a CPU.
        let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
        let at_once = threads.min(cpus) as f64;
        println!(
            "bound\t{threads}\t{n}\t{:.2}\t{:.2}\t{:.2}\t{:.2}\t{:.2}\t{:.2}\t{:.2}\t{:.2}\t{:.2}",
            m[0],
            m[1],
            m[2],
            m[3],
            m[4],
            folder,
            m[5],
            f * folder / at_once / 1e6,
            f * (folder + m[4]) / at_once / 1e6
        );
    }
}

#[cfg(windows)]
mod os {
    use super::Count;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use std::sync::Arc;
    use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
    use windows_sys::Wdk::Storage::FileSystem::{
        FileDirectoryInformation, FileIdFullDirectoryInformation, NtCreateFile,
        NtQueryDirectoryFile, FILE_DIRECTORY_FILE, FILE_DIRECTORY_INFORMATION,
        FILE_ID_FULL_DIR_INFORMATION, FILE_OPEN, FILE_OPEN_BY_FILE_ID, FILE_OPEN_FOR_BACKUP_INTENT,
        FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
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

    /// `nt-id`: each folder opened by its file ID (from its parent's listing, which then
    /// asks for `FileIdFullDirectoryInformation`) rather than by name, which skips looking the
    /// name up in the parent's index. `-1q` (either): a query whose answer left room for more
    /// ends the folder, without the call that would say "no more files" (NTFS fills the
    /// buffer as far as the folder goes; Windows itself always asks once more).
    pub const VARIANTS: &[&str] = &[
        "find",
        "find-large",
        "nt-rel",
        "nt-id",
        "nt-rel-1q",
        "nt-id-1q",
    ];

    /// A folder's handle, closed when the last child folder queued under it was opened.
    pub struct Handle(HANDLE);
    // SAFETY: a handle is a number the kernel looks up; any thread may use or close it.
    unsafe impl Send for Handle {}
    unsafe impl Sync for Handle {}
    impl Drop for Handle {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    /// How a folder is opened from its parent.
    #[derive(Clone)]
    pub enum Key {
        Name(Vec<u16>),
        Id(i64),
    }

    pub enum Job {
        Path(Vec<u16>),
        /// A folder by its name or ID in its parent's folder, or the root by its full path.
        Rel(Option<Arc<Handle>>, Key),
    }

    fn wide(p: &Path) -> Vec<u16> {
        p.as_os_str().encode_wide().collect()
    }

    thread_local! {
        /// Each thread's listing buffer, 64 KiB, made once (zeroing a fresh one for every
        /// folder cost the earlier version of this walker some 3 us a folder).
        static BUF: std::cell::RefCell<Vec<u64>> = std::cell::RefCell::new(vec![0u64; 8 * 1024]);
    }

    pub fn walk(root: &Path, variant: &str, threads: usize) -> Count {
        match variant {
            "find" | "find-large" => {
                let flags = if variant == "find" {
                    0
                } else {
                    FIND_FIRST_EX_LARGE_FETCH
                };
                super::run(
                    threads,
                    Job::Path(wide(root)),
                    &|j: Job, k: &mut Vec<Job>, c: &mut Count| {
                        let Job::Path(p) = j else { unreachable!() };
                        find(p, flags, k, c)
                    },
                )
            }
            _ => {
                let by_id = variant.starts_with("nt-id");
                let one_query = variant.ends_with("-1q");
                super::run(
                    threads,
                    Job::Rel(None, Key::Name(wide(root))),
                    &|j: Job, k: &mut Vec<Job>, c: &mut Count| {
                        let Job::Rel(parent, key) = j else {
                            unreachable!()
                        };
                        let h = match (&parent, &key) {
                            (Some(p), key) => open_rel(p, key),
                            (None, Key::Name(n)) => open_path(n),
                            (None, Key::Id(_)) => None,
                        };
                        drop(parent);
                        if let Some(h) = h {
                            let h = Arc::new(h);
                            BUF.with(|b| {
                                list_rel(
                                    &h,
                                    &mut b.borrow_mut(),
                                    by_id,
                                    one_query,
                                    &mut |key| k.push(Job::Rel(Some(h.clone()), key)),
                                    c,
                                )
                            });
                        }
                    },
                )
            }
        }
    }

    fn open_path(p: &[u16]) -> Option<Handle> {
        let mut p = p.to_vec();
        p.push(0);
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
        (h != INVALID_HANDLE_VALUE).then_some(Handle(h))
    }

    fn find(mut dir: Vec<u16>, flags: u32, kids: &mut Vec<Job>, c: &mut Count) {
        let base = dir.len();
        dir.extend_from_slice(&[b'\\' as u16, b'*' as u16, 0]);
        let mut fd: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
        let h = unsafe {
            FindFirstFileExW(
                dir.as_ptr(),
                FindExInfoBasic,
                (&mut fd as *mut WIN32_FIND_DATAW).cast(),
                FindExSearchNameMatch,
                std::ptr::null(),
                flags,
            )
        };
        if h == INVALID_HANDLE_VALUE {
            return;
        }
        dir.truncate(base);
        c.dirs += 1;
        loop {
            let len = fd.cFileName.iter().position(|&x| x == 0).unwrap_or(260);
            let name = &fd.cFileName[..len];
            if name != [b'.' as u16] && name != [b'.' as u16, b'.' as u16] {
                c.entries += 1;
                c.check = c
                    .check
                    .wrapping_add((fd.nFileSizeHigh as u64) << 32 | fd.nFileSizeLow as u64)
                    .wrapping_add(fd.ftLastWriteTime.dwLowDateTime as u64);
                let a = fd.dwFileAttributes;
                if a & FILE_ATTRIBUTE_DIRECTORY != 0 && a & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
                    let mut p = Vec::with_capacity(base + 1 + len);
                    p.extend_from_slice(&dir);
                    p.push(b'\\' as u16);
                    p.extend_from_slice(name);
                    kids.push(Job::Path(p));
                }
            }
            if unsafe { FindNextFileW(h, &mut fd) } == 0 {
                break;
            }
        }
        unsafe { FindClose(h) };
    }

    fn open_rel(parent: &Handle, key: &Key) -> Option<Handle> {
        let (buf, bytes, extra) = match key {
            Key::Name(n) => (n.as_ptr(), n.len() * 2, 0),
            Key::Id(id) => ((id as *const i64).cast::<u16>(), 8, FILE_OPEN_BY_FILE_ID),
        };
        let us = UNICODE_STRING {
            Length: bytes as u16,
            MaximumLength: bytes as u16,
            Buffer: buf as *mut u16,
        };
        let oa = OBJECT_ATTRIBUTES {
            Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
            RootDirectory: parent.0,
            ObjectName: &us,
            Attributes: 0x40, // OBJ_CASE_INSENSITIVE
            SecurityDescriptor: std::ptr::null(),
            SecurityQualityOfService: std::ptr::null(),
        };
        let mut h: HANDLE = std::ptr::null_mut();
        let mut io: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
        let st = unsafe {
            NtCreateFile(
                &mut h,
                FILE_LIST_DIRECTORY | SYNCHRONIZE,
                &oa,
                &mut io,
                std::ptr::null(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                FILE_OPEN,
                FILE_DIRECTORY_FILE
                    | FILE_SYNCHRONOUS_IO_NONALERT
                    | FILE_OPEN_FOR_BACKUP_INTENT
                    | FILE_OPEN_REPARSE_POINT
                    | extra,
                std::ptr::null(),
                0,
            )
        };
        (st >= 0).then_some(Handle(h))
    }

    /// The most bytes one entry takes: the fixed part and a 255-unit name, aligned.
    const BIGGEST: usize = std::mem::size_of::<FILE_ID_FULL_DIR_INFORMATION>() + 512 + 8;

    /// List the open folder `h` into `buf`, handing each child folder's key to `kid`.
    /// Returns the number of query calls made.
    fn list_rel(
        h: &Handle,
        buf: &mut [u64],
        by_id: bool,
        one_query: bool,
        kid: &mut dyn FnMut(Key),
        c: &mut Count,
    ) -> u32 {
        c.dirs += 1;
        let mut restart = true;
        let mut calls = 0;
        loop {
            let mut io: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
            calls += 1;
            let st = unsafe {
                NtQueryDirectoryFile(
                    h.0,
                    std::ptr::null_mut(),
                    None,
                    std::ptr::null(),
                    &mut io,
                    buf.as_mut_ptr().cast(),
                    (buf.len() * 8) as u32,
                    if by_id {
                        FileIdFullDirectoryInformation
                    } else {
                        FileDirectoryInformation
                    },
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
            let base = buf.as_ptr() as *const u8;
            let mut at = 0usize;
            let mut used;
            loop {
                let (next, name, size, time, attrs, id) = unsafe {
                    if by_id {
                        let e = &*(base.add(at) as *const FILE_ID_FULL_DIR_INFORMATION);
                        let name = std::slice::from_raw_parts(
                            e.FileName.as_ptr(),
                            e.FileNameLength as usize / 2,
                        );
                        (
                            e.NextEntryOffset,
                            name,
                            e.EndOfFile,
                            e.LastWriteTime,
                            e.FileAttributes,
                            e.FileId,
                        )
                    } else {
                        let e = &*(base.add(at) as *const FILE_DIRECTORY_INFORMATION);
                        let name = std::slice::from_raw_parts(
                            e.FileName.as_ptr(),
                            e.FileNameLength as usize / 2,
                        );
                        (
                            e.NextEntryOffset,
                            name,
                            e.EndOfFile,
                            e.LastWriteTime,
                            e.FileAttributes,
                            0,
                        )
                    }
                };
                used = at + 104 + name.len() * 2;
                if name != [b'.' as u16] && name != [b'.' as u16, b'.' as u16] {
                    c.entries += 1;
                    c.check = c.check.wrapping_add(size as u64).wrapping_add(time as u64);
                    if attrs & FILE_ATTRIBUTE_DIRECTORY != 0
                        && attrs & FILE_ATTRIBUTE_REPARSE_POINT == 0
                    {
                        kid(if by_id {
                            Key::Id(id)
                        } else {
                            Key::Name(name.to_vec())
                        });
                    }
                }
                if next == 0 {
                    break;
                }
                at += next as usize;
            }
            if one_query && used + BIGGEST < buf.len() * 8 {
                break;
            }
        }
        calls
    }
}

fn main() {
    let mut a = std::env::args().skip(1);
    let root: std::path::PathBuf = a.next().expect("a folder").into();
    let variant = a.next().unwrap_or_else(|| os::VARIANTS[0].to_string());
    assert!(
        os::VARIANTS.contains(&variant.as_str()),
        "variant: one of {:?}",
        os::VARIANTS
    );
    let mut counts: Vec<usize> = a.map(|s| s.parse().expect("thread counts")).collect();
    if counts.is_empty() {
        counts = vec![1, 4, 8, 16];
    }
    let rounds: usize = if variant == "bound" {
        1
    } else {
        std::env::var("ROUNDS").map_or(3, |s| s.parse().unwrap())
    };
    for threads in counts {
        let mut best = f64::MAX;
        let mut c = Count::default();
        for _ in 0..rounds {
            let t = Instant::now();
            c = os::walk(&root, &variant, threads);
            best = best.min(t.elapsed().as_secs_f64());
        }
        if variant != "bound" {
            println!("{variant}\t{threads}\t{best:.3}\t{}\t{}", c.entries, c.dirs);
        }
    }
}
