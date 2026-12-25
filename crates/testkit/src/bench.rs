//! What the benchmark examples ask the operating system, on Linux and Windows alike: the
//! process's memory, dropping a file from the file cache before a cold read, and the names of
//! the process's threads. See `docs/perf/benches.md`.
//!
//! Each call returns zeros or an `Unsupported` error where the platform has no answer, so a
//! benchmark still runs and its missing lines read as zero rather than as a crash.

use std::io;
use std::path::Path;

/// What the operating system says this process holds, in bytes; 0 where it cannot say.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mem {
    /// Resident pages: `VmRSS` on Linux, the working set on Windows.
    pub resident: u64,
    /// The highest `resident` so far: `VmHWM` (since the last `reset_peak`) on Linux, the
    /// peak working set on Windows (since the process started; it cannot be reset).
    pub peak: u64,
    /// Resident pages only this process uses: `RssAnon` on Linux, the private working set on
    /// Windows. Windows versions that do not report it (before `PROCESS_MEMORY_COUNTERS_EX2`)
    /// give the whole working set here instead.
    pub anon: u64,
    /// Memory the process has asked for, touched or not: `VmData` on Linux, private bytes
    /// (commit charge) on Windows.
    pub commit: u64,
    /// The highest `commit` so far: the peak commit charge (`PeakPagefileUsage`) on Windows.
    /// 0 on Linux, which keeps no peak of `VmData`: sample `commit` instead.
    pub commit_peak: u64,
    /// Page faults so far, soft and hard: `minflt + majflt` on Linux, the page fault count on
    /// Windows.
    pub faults: u64,
}

/// This process's memory now.
pub fn mem() -> Mem {
    os::mem()
}

/// The CPU time this process has used so far, user and system, in seconds; 0 where the
/// platform cannot say.
pub fn cpu_secs() -> f64 {
    os::cpu_secs()
}

/// Start `Mem::peak` again from the current resident size. Linux 4.0 and later; returns
/// false elsewhere (Windows keeps one peak for the process's life).
pub fn reset_peak() -> bool {
    os::reset_peak()
}

/// Drop `path` (a file, or every file directly in a folder) from the operating system's file
/// cache, so that the next read of it goes to the disk.
///
/// - Linux: `fdatasync`, then `posix_fadvise(DONTNEED)`. Pages another process has mapped
///   stay.
/// - Windows: open each file unbuffered (`FILE_FLAG_NO_BUFFERING`) and close it, which makes
///   NTFS purge the file's cached pages. Measured on a SATA SSD: a 512 MiB file read at
///   2-4 GB/s from the cache, then at 410-450 MB/s right after. It purges nothing while any
///   other handle to the file is open, this process's own included, so call it before
///   opening the store. The pager's reads are unbuffered on Windows anyway.
pub fn drop_file_cache(path: &Path) -> io::Result<()> {
    if path.is_dir() {
        for e in std::fs::read_dir(path)? {
            let e = e?;
            if e.file_type()?.is_file() {
                os::drop_file(&e.path())?;
            }
        }
        Ok(())
    } else {
        os::drop_file(path)
    }
}

/// The names of this process's threads (`std::thread::Builder::name`), for a benchmark to
/// wait until a named background thread has ended. Unnamed threads are left out.
pub fn thread_names() -> Vec<String> {
    os::thread_names()
}

/// What the allocator behind Rust's heap says about it, in bytes; 0 where it cannot say.
/// The gap between `Mem::anon` (or Windows' private bytes) and what the program holds is
/// mostly `free`: memory the program freed and the allocator kept. See `docs/perf/memory.md`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Heap {
    /// `"glibc"`, `"windows"` (the process heap), `"mimalloc"`, or `""` where nothing is read.
    pub allocator: &'static str,
    /// Bytes handed out and not freed, with the allocator's own headers: glibc's
    /// `uordblks + hblkhd`, Windows' allocated bytes. mimalloc does not count it in a release
    /// build: 0.
    pub in_use: u64,
    /// Freed memory the allocator keeps, ready for reuse, and that the process still pays
    /// for: glibc's `fordblks` (every arena), Windows' committed minus allocated. mimalloc:
    /// committed minus what the process's resident pages say, not read: 0.
    pub free: u64,
    /// What the allocator holds from the operating system: glibc's arenas plus its own
    /// mappings (`arena + hblkhd`), Windows' committed bytes, mimalloc's committed bytes.
    pub from_os: u64,
    /// Address space set aside and not committed: Windows' and mimalloc's reserve. 0 on glibc.
    pub reserved: u64,
    /// glibc: arenas (the main one and one per set of threads that met contention);
    /// Windows: heaps in the process; mimalloc: 0.
    pub arenas: u64,
    /// glibc: free bytes in the main arena only (`malloc_info`); `free` minus this is held by
    /// the threads' arenas. 0 elsewhere.
    pub free_main: u64,
    /// glibc: free memory at the top of the main arena, which a trim certainly returns
    /// (`keepcost`). 0 elsewhere.
    pub releasable: u64,
}

/// The heap now. Under an allocator feature, that allocator's view (the feature's binaries
/// make it the global allocator); otherwise the system allocator's.
pub fn heap() -> Heap {
    #[cfg(all(feature = "mimalloc", not(miri)))]
    return mi::heap();
    #[cfg(all(feature = "jemalloc", not(miri)))]
    return je::heap();
    #[allow(unreachable_code)]
    os::heap()
}

/// Give the allocator's free memory back to the operating system now: glibc's
/// `malloc_trim(0)` (every arena), Windows' `HeapCompact` of the process heap, and under the
/// `mimalloc` feature `mi_collect(true)` too (which also purges what its delay still keeps),
/// under `jemalloc` a purge of every arena (`arena.<all>.purge`).
/// What resident memory drops by is what the allocator was keeping.
pub fn trim() {
    #[cfg(all(feature = "mimalloc", not(miri)))]
    mi::collect();
    #[cfg(all(feature = "jemalloc", not(miri)))]
    je::purge();
    os::trim();
}

/// glibc's `M_MMAP_THRESHOLD` as the app sets it (`engine::tune_allocator`, called by the
/// window's and the command line's `main`): a block of this size or more is mapped on its own
/// and goes back to the system when it is freed.
pub const APP_MMAP_THRESHOLD: usize = 1 << 20;

/// glibc's `M_ARENA_MAX` as the app sets it (`engine::ARENA_MAX`): four arenas instead of up
/// to eight per core, so memory freed by one thread is found again by the others.
pub const APP_ARENA_MAX: i32 = 4;

/// Whether a bench runs with the app's allocator settings: yes unless `BENCH_MALLOC=default`
/// asks for the allocator's own defaults (to compare, or to reproduce numbers measured before
/// the benches applied them).
pub fn malloc_as_app() -> bool {
    std::env::var("BENCH_MALLOC").map_or(true, |v| v != "default")
}

/// The app's allocator settings, for a bench in a crate that cannot call
/// `engine::tune_allocator` (index-core's): `APP_MMAP_THRESHOLD` and `APP_ARENA_MAX` with
/// glibc (each unless `GLIBC_TUNABLES` sets it, as the app does), nothing
/// elsewhere (Windows' heap already gives a large block back to the system when it is freed).
/// Without them, glibc's moving threshold keeps blocks of up to 32 MiB in its heap once freed,
/// and a build's peak counts them: 638 MB against 435 MB for `nas_store ... save` at 20M
/// (docs/perf/build-memory.md). Skipped with `BENCH_MALLOC=default`; returns whether applied.
pub fn tune_like_app() -> bool {
    if !malloc_as_app() {
        return false;
    }
    let tunables = std::env::var("GLIBC_TUNABLES").unwrap_or_default();
    if !tunables.contains("glibc.malloc.mmap_threshold") {
        os::mmap_threshold(APP_MMAP_THRESHOLD);
    }
    if !tunables.contains("glibc.malloc.arena_max") {
        os::arena_max(APP_ARENA_MAX);
    }
    true
}

/// `trim()` when the environment asks for it with `MALLOC_TRIM=1`, so that a bench's memory
/// lines show what is held rather than what was held once; whether it trimmed.
pub fn trim_if_asked() -> bool {
    let asked = std::env::var("MALLOC_TRIM").is_ok_and(|v| v == "1");
    if asked {
        trim();
    }
    asked
}

/// The memory lines of the benches, as `name<TAB>value<TAB>unit` (the shape
/// `scripts/perf_report.py` and `scripts/bench_runs.py` read), each name starting with
/// `prefix`: the process (`rss`, `rss_anon`, `commit`) and the heap.
pub fn memory_lines(prefix: &str) -> Vec<String> {
    let m = mem();
    let h = heap();
    let mb = |name: &str, b: u64| format!("{prefix}.{name}\t{:.1}\tMB", b as f64 / 1e6);
    let mut out = vec![
        mb("rss", m.resident),
        mb("rss_anon", m.anon),
        mb("commit", m.commit),
    ];
    if h.allocator.is_empty() {
        return out;
    }
    out.push(format!(
        "{prefix}.heap.arenas\t{}\t{} arenas",
        h.arenas, h.allocator
    ));
    out.push(mb("heap.in_use", h.in_use));
    out.push(mb("heap.free", h.free));
    out.push(mb("heap.from_os", h.from_os));
    if h.reserved > 0 {
        out.push(mb("heap.reserved", h.reserved));
    }
    if h.allocator == "glibc" {
        out.push(mb("heap.free_main", h.free_main));
        out.push(mb("heap.releasable", h.releasable));
    }
    out
}

/// glibc's `malloc_info` report: XML, one `<heap>` per arena. Empty elsewhere.
pub fn malloc_info() -> String {
    os::malloc_info()
}

#[cfg(all(feature = "mimalloc", feature = "jemalloc"))]
compile_error!("the allocator features (mimalloc, jemalloc) go one at a time");

/// The allocator that the allocator feature asks for (`global_allocator`).
#[cfg(all(feature = "mimalloc", not(miri)))]
pub use mimalloc::MiMalloc as Alloc;
#[cfg(all(feature = "jemalloc", not(miri)))]
pub use tikv_jemallocator::Jemalloc as Alloc;

/// Makes mimalloc or jemalloc the global allocator of a bench built with `--features mimalloc`
/// or `jemalloc` (docs/perf/memory.md). Without one, nothing: the system allocator stays.
#[cfg(all(any(feature = "mimalloc", feature = "jemalloc"), not(miri)))]
#[macro_export]
macro_rules! global_allocator {
    () => {
        #[global_allocator]
        static GLOBAL: $crate::bench::Alloc = $crate::bench::Alloc;
    };
}
/// Makes mimalloc or jemalloc the global allocator of a bench built with `--features mimalloc`
/// or `jemalloc` (docs/perf/memory.md). Without one, nothing: the system allocator stays.
#[cfg(not(all(any(feature = "mimalloc", feature = "jemalloc"), not(miri))))]
#[macro_export]
macro_rules! global_allocator {
    () => {};
}

/// jemalloc's view of the heap, from its statistics (`stats.*` after an `epoch` refresh), and
/// its purge. Tuned with `_RJEM_MALLOC_CONF` (the symbols are prefixed), e.g.
/// `narenas:2,dirty_decay_ms:1000,muzzy_decay_ms:0,background_thread:true`.
#[cfg(all(feature = "jemalloc", not(miri)))]
mod je {
    use super::Heap;
    use tikv_jemalloc_ctl::{arenas, epoch, stats};

    pub(super) fn heap() -> Heap {
        let _ = epoch::advance();
        let allocated = stats::allocated::read().unwrap_or(0) as u64;
        let resident = stats::resident::read().unwrap_or(0) as u64;
        Heap {
            allocator: "jemalloc",
            in_use: allocated,
            // Resident and not handed out: dirty pages awaiting decay, the free space of
            // active pages, and jemalloc's metadata.
            free: resident.saturating_sub(allocated),
            from_os: stats::mapped::read().unwrap_or(0) as u64,
            // Address space kept mapped but returned (`retain`), not resident.
            reserved: stats::retained::read().unwrap_or(0) as u64,
            arenas: arenas::narenas::read().unwrap_or(0) as u64,
            ..Heap::default()
        }
    }

    /// Purge every arena's unused dirty and muzzy pages now (`arena.<MALLCTL_ARENAS_ALL>`).
    pub(super) fn purge() {
        // 4096 is MALLCTL_ARENAS_ALL in jemalloc 5.
        let name = b"arena.4096.purge\0";
        // SAFETY: a void control: no old or new value, both pointers null; the name is a
        // NUL-terminated byte string.
        unsafe {
            tikv_jemalloc_sys::mallctl(
                name.as_ptr().cast(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
            );
        }
    }
}

#[cfg(all(feature = "mimalloc", not(miri)))]
mod mi {
    use super::Heap;
    use libmimalloc_sys as sys;

    pub(super) fn heap() -> Heap {
        let (mut rss, mut peak_rss, mut commit, mut peak_commit, mut faults) = (0, 0, 0, 0, 0);
        // SAFETY: every out-parameter is a live usize or null; the call only writes them.
        unsafe {
            sys::mi_process_info(
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut rss,
                &mut peak_rss,
                &mut commit,
                &mut peak_commit,
                &mut faults,
            );
        }
        Heap {
            allocator: "mimalloc",
            from_os: commit as u64,
            // Its statistic counts the committed part too; this field is the rest.
            reserved: reserved().saturating_sub(commit as u64),
            ..Heap::default()
        }
    }

    /// Reserved bytes, from mimalloc's statistics in JSON (`"reserved": {"current": N`).
    fn reserved() -> u64 {
        // SAFETY: with a null buffer mimalloc allocates the string with its own allocator,
        // which `mi_free` releases; it is NUL-terminated.
        unsafe {
            let p = sys::mi_stats_get_json(0, std::ptr::null_mut());
            if p.is_null() {
                return 0;
            }
            let json = std::ffi::CStr::from_ptr(p).to_string_lossy().into_owned();
            sys::mi_free(p.cast());
            field(&json, "reserved").unwrap_or(0)
        }
    }

    /// The `current` of a top-level statistic in mimalloc's JSON.
    pub(super) fn field(json: &str, name: &str) -> Option<u64> {
        let at = json.find(&format!("\"{name}\""))?;
        let rest = &json[at..];
        let cur = rest.find("\"current\"")?;
        let digits: String = rest[cur + 9..]
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(|c| c.is_ascii_digit())
            .collect();
        digits.parse().ok()
    }

    pub(super) fn collect() {
        // SAFETY: takes a flag, and only frees and purges memory no one holds.
        unsafe { sys::mi_collect(true) }
    }
}

#[cfg(target_os = "linux")]
mod os {
    use super::Mem;
    use std::io;
    use std::os::fd::AsRawFd;
    use std::path::Path;

    extern "C" {
        // off_t is 64 bits on every 64-bit Linux target this workspace builds for.
        fn posix_fadvise(fd: i32, offset: i64, len: i64, advice: i32) -> i32;
    }
    const POSIX_FADV_DONTNEED: i32 = 4;

    pub(super) fn cpu_secs() -> f64 {
        // /proc/self/stat: utime and stime are the 14th and 15th fields, in clock ticks
        // (100 a second on Linux).
        let s = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
        let f: Vec<&str> = s
            .rsplit(')')
            .next()
            .unwrap_or("")
            .split_whitespace()
            .collect();
        let tick = |i: usize| f.get(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0);
        (tick(11) + tick(12)) / 100.0
    }

    pub(super) fn mem() -> Mem {
        let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let kb = |field: &str| {
            s.lines()
                .find(|l| l.starts_with(field))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|v| v.parse::<u64>().ok())
                .map_or(0, |kb| kb * 1024)
        };
        // /proc/self/stat: fields after the command's closing parenthesis; minflt is the
        // 10th field of the line and majflt the 12th.
        let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
        let f: Vec<u64> = stat
            .rsplit_once(") ")
            .map(|(_, rest)| {
                rest.split_whitespace()
                    .map(|x| x.parse().unwrap_or(0))
                    .collect()
            })
            .unwrap_or_default();
        Mem {
            resident: kb("VmRSS:"),
            peak: kb("VmHWM:"),
            anon: kb("RssAnon:"),
            commit: kb("VmData:"),
            commit_peak: 0,
            faults: f.get(7).copied().unwrap_or(0) + f.get(9).copied().unwrap_or(0),
        }
    }

    pub(super) fn reset_peak() -> bool {
        std::fs::write("/proc/self/clear_refs", "5").is_ok()
    }

    pub(super) fn drop_file(path: &Path) -> io::Result<()> {
        let f = std::fs::File::open(path)?;
        // Dirty pages are not dropped: write them first.
        f.sync_data()?;
        // SAFETY: the descriptor is open for the whole call; the call only advises the kernel.
        let r = unsafe { posix_fadvise(f.as_raw_fd(), 0, 0, POSIX_FADV_DONTNEED) };
        if r == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(r))
        }
    }

    #[cfg(target_env = "gnu")]
    mod glibc {
        use std::ffi::{c_char, c_void};

        /// `struct mallinfo2` of malloc.h (glibc 2.33 and later).
        #[repr(C)]
        #[allow(dead_code)] // laid out for the call
        pub(super) struct MallInfo2 {
            pub arena: usize,
            pub ordblks: usize,
            pub smblks: usize,
            pub hblks: usize,
            pub hblkhd: usize,
            pub usmblks: usize,
            pub fsmblks: usize,
            pub uordblks: usize,
            pub fordblks: usize,
            pub keepcost: usize,
        }

        extern "C" {
            pub(super) fn mallinfo2() -> MallInfo2;
            pub(super) fn malloc_trim(pad: usize) -> i32;
            pub(super) fn mallopt(param: i32, value: i32) -> i32;
            fn malloc_info(options: i32, stream: *mut c_void) -> i32;
            fn open_memstream(ptr: *mut *mut c_char, size: *mut usize) -> *mut c_void;
            fn fclose(stream: *mut c_void) -> i32;
            fn free(ptr: *mut c_void);
        }

        pub(super) fn info() -> String {
            let mut buf: *mut c_char = std::ptr::null_mut();
            let mut len = 0usize;
            // SAFETY: open_memstream writes the buffer pointer and length into the two
            // locals, which outlive the stream; fclose makes them final, and the buffer is
            // glibc's to free with free(). malloc_info only writes to the stream.
            unsafe {
                let f = open_memstream(&mut buf, &mut len);
                if f.is_null() {
                    return String::new();
                }
                malloc_info(0, f);
                fclose(f);
                if buf.is_null() {
                    return String::new();
                }
                let s = String::from_utf8_lossy(std::slice::from_raw_parts(buf.cast(), len))
                    .into_owned();
                free(buf.cast());
                s
            }
        }
    }

    #[cfg(target_env = "gnu")]
    #[cfg_attr(any(feature = "mimalloc", feature = "jemalloc"), allow(dead_code))] // the allocator features read their own
    pub(super) fn heap() -> super::Heap {
        // SAFETY: mallinfo2 takes nothing and returns a plain struct; glibc reads each arena
        // under its lock.
        let m = unsafe { glibc::mallinfo2() };
        let xml = glibc::info();
        let (arenas, free_main) = super::arenas_of(&xml);
        super::Heap {
            allocator: "glibc",
            in_use: (m.uordblks + m.hblkhd) as u64,
            free: m.fordblks as u64,
            from_os: (m.arena + m.hblkhd) as u64,
            reserved: 0,
            arenas,
            free_main,
            releasable: m.keepcost as u64,
        }
    }

    #[cfg(not(target_env = "gnu"))]
    #[cfg_attr(any(feature = "mimalloc", feature = "jemalloc"), allow(dead_code))] // the allocator features read their own
    pub(super) fn heap() -> super::Heap {
        super::Heap::default()
    }

    pub(super) fn trim() {
        // SAFETY: malloc_trim takes a byte count and only returns free memory to the system.
        #[cfg(target_env = "gnu")]
        unsafe {
            glibc::malloc_trim(0);
        }
    }

    pub(super) fn mmap_threshold(bytes: usize) {
        #[cfg(target_env = "gnu")]
        {
            /// `M_MMAP_THRESHOLD` in glibc's malloc.h.
            const M_MMAP_THRESHOLD: i32 = -3;
            // SAFETY: mallopt takes no pointers and only changes a tuning parameter, under
            // glibc's own lock; a value out of range fails and leaves the default.
            unsafe {
                glibc::mallopt(M_MMAP_THRESHOLD, bytes as i32);
            }
        }
        #[cfg(not(target_env = "gnu"))]
        let _ = bytes;
    }

    pub(super) fn arena_max(arenas: i32) {
        #[cfg(target_env = "gnu")]
        {
            /// `M_ARENA_MAX` in glibc's malloc.h.
            const M_ARENA_MAX: i32 = -8;
            // SAFETY: as in `mmap_threshold`.
            unsafe {
                glibc::mallopt(M_ARENA_MAX, arenas);
            }
        }
        #[cfg(not(target_env = "gnu"))]
        let _ = arenas;
    }

    pub(super) fn malloc_info() -> String {
        #[cfg(target_env = "gnu")]
        return glibc::info();
        #[cfg(not(target_env = "gnu"))]
        String::new()
    }

    pub(super) fn thread_names() -> Vec<String> {
        let Ok(dir) = std::fs::read_dir("/proc/self/task") else {
            return Vec::new();
        };
        dir.flatten()
            .filter_map(|e| std::fs::read_to_string(e.path().join("comm")).ok())
            .map(|n| n.trim().to_string())
            .collect()
    }
}

#[cfg(windows)]
mod os {
    use super::Mem;
    use std::io;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::Path;

    pub(super) fn cpu_secs() -> f64 {
        let (mut c, mut e, mut k, mut u) = (0u64, 0u64, 0u64, 0u64);
        // SAFETY: four u64s for the four FILETIMEs (two u32s each, the low one first).
        let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u) };
        if ok == 0 {
            return 0.0;
        }
        // 100 ns units.
        (k + u) as f64 / 1e7
    }

    /// `PROCESS_MEMORY_COUNTERS_EX2` of psapi.h; the first 11 fields are
    /// `PROCESS_MEMORY_COUNTERS_EX`.
    #[repr(C)]
    #[derive(Default)]
    #[allow(dead_code)] // laid out for the call
    struct Counters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
        private_working_set_size: usize,
        shared_commit_usage: u64,
    }

    /// `THREADENTRY32` of tlhelp32.h.
    #[repr(C)]
    #[derive(Default)]
    #[allow(dead_code)] // laid out for the call
    struct ThreadEntry {
        size: u32,
        usage: u32,
        thread_id: u32,
        owner_process_id: u32,
        base_priority: i32,
        delta_priority: i32,
        flags: u32,
    }

    const TH32CS_SNAPTHREAD: u32 = 0x4;
    const THREAD_QUERY_LIMITED_INFORMATION: u32 = 0x0800;
    const INVALID_HANDLE_VALUE: isize = -1;
    const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn GetProcessTimes(
            process: isize,
            creation: *mut u64,
            exit: *mut u64,
            kernel: *mut u64,
            user: *mut u64,
        ) -> i32;
        fn GetCurrentProcessId() -> u32;
        fn K32GetProcessMemoryInfo(process: isize, counters: *mut Counters, cb: u32) -> i32;
        fn CreateToolhelp32Snapshot(flags: u32, process_id: u32) -> isize;
        fn Thread32First(snapshot: isize, entry: *mut ThreadEntry) -> i32;
        fn Thread32Next(snapshot: isize, entry: *mut ThreadEntry) -> i32;
        fn OpenThread(access: u32, inherit: i32, thread_id: u32) -> isize;
        fn GetThreadDescription(thread: isize, description: *mut *mut u16) -> i32;
        fn LocalFree(mem: *mut core::ffi::c_void) -> *mut core::ffi::c_void;
        fn CloseHandle(handle: isize) -> i32;
    }

    pub(super) fn mem() -> Mem {
        let full = std::mem::size_of::<Counters>() as u32;
        // A Windows without EX2 may refuse its size: then ask for the EX part only.
        for cb in [full, full - 16] {
            let mut c = Counters {
                cb,
                ..Counters::default()
            };
            // SAFETY: the pseudo-handle needs no closing, and the call writes at most `cb`
            // bytes into `c`, which is at least that large and lives across the call.
            if unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, cb) } != 0 {
                return Mem {
                    resident: c.working_set_size as u64,
                    peak: c.peak_working_set_size as u64,
                    anon: match c.private_working_set_size {
                        0 => c.working_set_size,
                        n => n,
                    } as u64,
                    commit: c.private_usage as u64,
                    commit_peak: c.peak_pagefile_usage as u64,
                    faults: c.page_fault_count as u64,
                };
            }
        }
        Mem::default()
    }

    pub(super) fn reset_peak() -> bool {
        false
    }

    pub(super) fn drop_file(path: &Path) -> io::Result<()> {
        // Opening the file noncached makes NTFS purge its cached pages; nothing is read.
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_NO_BUFFERING)
            .open(path)
            .map(drop)
    }

    /// `HEAP_SUMMARY` of heapapi.h.
    #[repr(C)]
    #[derive(Default)]
    #[allow(dead_code)] // laid out for the call
    struct HeapSummary {
        cb: u32,
        allocated: usize,
        committed: usize,
        reserved: usize,
        max_reserve: usize,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetProcessHeap() -> isize;
        fn GetProcessHeaps(count: u32, heaps: *mut isize) -> u32;
        #[link_name = "HeapSummary"]
        fn heap_summary(heap: isize, flags: u32, summary: *mut HeapSummary) -> i32;
        fn HeapCompact(heap: isize, flags: u32) -> usize;
    }

    /// The process heap, which Rust's `System` allocator uses on Windows.
    #[cfg_attr(any(feature = "mimalloc", feature = "jemalloc"), allow(dead_code))] // the allocator features read their own
    pub(super) fn heap() -> super::Heap {
        let mut s = HeapSummary {
            cb: std::mem::size_of::<HeapSummary>() as u32,
            ..HeapSummary::default()
        };
        // SAFETY: the process heap's handle is never closed; the call writes one
        // HEAP_SUMMARY, whose size `cb` states, into `s`, which lives across the call.
        // GetProcessHeaps with a count of 0 writes nothing and returns how many there are.
        let (ok, heaps) = unsafe {
            (
                heap_summary(GetProcessHeap(), 0, &mut s) != 0,
                GetProcessHeaps(0, std::ptr::null_mut()),
            )
        };
        if !ok {
            return super::Heap::default();
        }
        super::Heap {
            allocator: "windows",
            in_use: s.allocated as u64,
            free: s.committed.saturating_sub(s.allocated) as u64,
            from_os: s.committed as u64,
            reserved: s.reserved.saturating_sub(s.committed) as u64,
            arenas: heaps as u64,
            free_main: 0,
            releasable: 0,
        }
    }

    pub(super) fn trim() {
        // SAFETY: the process heap's handle is valid for the process's life; HeapCompact
        // only coalesces and decommits free blocks.
        unsafe {
            HeapCompact(GetProcessHeap(), 0);
        }
    }

    pub(super) fn mmap_threshold(_bytes: usize) {}

    pub(super) fn arena_max(_arenas: i32) {}

    pub(super) fn malloc_info() -> String {
        String::new()
    }

    pub(super) fn thread_names() -> Vec<String> {
        let mut names = Vec::new();
        // SAFETY: each handle opened here is closed here; `e` and `p` live across the calls
        // that write them, and the description is freed with LocalFree as documented.
        unsafe {
            let snap = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
            if snap == INVALID_HANDLE_VALUE {
                return names;
            }
            let me = GetCurrentProcessId();
            let mut e = ThreadEntry {
                size: std::mem::size_of::<ThreadEntry>() as u32,
                ..ThreadEntry::default()
            };
            let mut more = Thread32First(snap, &mut e) != 0;
            while more {
                if e.owner_process_id == me {
                    let t = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, e.thread_id);
                    if t != 0 {
                        let mut p: *mut u16 = std::ptr::null_mut();
                        if GetThreadDescription(t, &mut p) >= 0 && !p.is_null() {
                            let n = (0..).take_while(|&i| *p.add(i) != 0).count();
                            let name = String::from_utf16_lossy(std::slice::from_raw_parts(p, n));
                            if !name.is_empty() {
                                names.push(name);
                            }
                            LocalFree(p.cast());
                        }
                        CloseHandle(t);
                    }
                }
                more = Thread32Next(snap, &mut e) != 0;
            }
            CloseHandle(snap);
        }
        names
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod os {
    use super::Mem;
    use std::io;
    use std::path::Path;

    pub(super) fn cpu_secs() -> f64 {
        0.0
    }

    pub(super) fn mem() -> Mem {
        Mem::default()
    }

    pub(super) fn reset_peak() -> bool {
        false
    }

    pub(super) fn drop_file(_: &Path) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    #[cfg_attr(any(feature = "mimalloc", feature = "jemalloc"), allow(dead_code))] // the allocator features read their own
    pub(super) fn heap() -> super::Heap {
        super::Heap::default()
    }

    pub(super) fn trim() {}

    pub(super) fn mmap_threshold(_bytes: usize) {}

    pub(super) fn arena_max(_arenas: i32) {}

    pub(super) fn malloc_info() -> String {
        String::new()
    }

    pub(super) fn thread_names() -> Vec<String> {
        Vec::new()
    }
}

/// From glibc's `malloc_info` XML: how many arenas there are, and the free bytes of the first
/// (the main arena): its `<total type="fast">` and `<total type="rest">` sizes.
#[cfg_attr(
    any(
        feature = "mimalloc",
        feature = "jemalloc",
        not(all(target_os = "linux", target_env = "gnu"))
    ),
    allow(dead_code)
)]
fn arenas_of(xml: &str) -> (u64, u64) {
    let mut heaps = xml.split("<heap nr=").skip(1);
    let n = xml.matches("<heap nr=").count() as u64;
    let free = heaps.next().map_or(0, |h| {
        let h = h.split("</heap>").next().unwrap_or("");
        ["<total type=\"fast\"", "<total type=\"rest\""]
            .iter()
            .filter_map(|tag| {
                let t = &h[h.find(tag)?..];
                let t = &t[t.find("size=\"")? + 6..];
                t[..t.find('"')?].parse::<u64>().ok()
            })
            .sum()
    });
    (n, free)
}

#[cfg(all(test, any(target_os = "linux", windows)))]
mod tests {
    use super::*;

    /// Held by the tests that measure the whole process's memory, which another test's
    /// allocation moves: on Windows the 64 MiB one below is on the heap the trim test reads.
    static WHOLE_PROCESS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn memory_is_read_and_grows_with_a_touched_allocation() {
        let _alone = WHOLE_PROCESS.lock().unwrap_or_else(|e| e.into_inner());
        let before = mem();
        assert!(before.resident > 0 && before.peak >= before.resident && before.commit > 0);
        let v = vec![1u8; 64 << 20];
        let after = mem();
        assert!(
            after.resident >= before.resident + (32 << 20),
            "{before:?} {after:?}"
        );
        assert!(after.faults > before.faults);
        drop(std::hint::black_box(v));
    }

    #[test]
    fn a_file_and_a_folder_drop_from_the_cache() {
        let dir = crate::TempDir::new();
        let f = dir.join("a");
        std::fs::write(&f, vec![7u8; 1 << 20]).unwrap();
        drop_file_cache(&f).unwrap();
        drop_file_cache(&dir).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), vec![7u8; 1 << 20]);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(drop_file_cache(&dir).is_err());
    }

    #[test]
    fn a_named_thread_is_listed_while_it_runs() {
        let listed = || thread_names().iter().any(|n| n == "testkit-probe");
        let (started_tx, started) = std::sync::mpsc::channel::<()>();
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        let t = std::thread::Builder::new()
            .name("testkit-probe".into())
            .spawn(move || {
                started_tx.send(()).unwrap();
                rx.recv()
            })
            .unwrap();
        // The new thread names itself as it starts (on Linux), so `spawn` can return before
        // the name is set: a Linux run on 2026-12-05 failed one time in three here without
        // this wait.
        started.recv().unwrap();
        // Linux truncates names to 15 bytes; this one fits.
        assert!(listed());
        tx.send(()).unwrap();
        t.join().unwrap().unwrap();
        // A joined thread can stay listed for a moment while the kernel finishes its exit.
        let t0 = std::time::Instant::now();
        while listed() && t0.elapsed() < std::time::Duration::from_secs(5) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(!listed());
    }

    // Under an allocator feature `heap` reads that allocator, which this binary does not use.
    #[cfg(not(any(feature = "mimalloc", feature = "jemalloc")))]
    #[test]
    fn the_heap_is_read_and_a_trim_returns_freed_memory() {
        let _alone = WHOLE_PROCESS.lock().unwrap_or_else(|e| e.into_inner());
        let before = heap();
        if cfg!(all(target_os = "linux", target_env = "gnu")) {
            assert_eq!(before.allocator, "glibc");
            assert!(
                before.arenas >= 1 && before.from_os >= before.in_use,
                "{before:?}"
            );
            assert!(malloc_info().contains("<heap nr=\"0\">"));
        }
        if cfg!(windows) {
            assert_eq!(before.allocator, "windows");
            assert!(
                before.from_os >= before.in_use && before.arenas >= 1,
                "{before:?}"
            );
        }
        // Many small blocks below the mmap threshold, then freed: kept by the allocator.
        let blocks: Vec<Vec<u8>> = (0..20_000).map(|i| vec![i as u8; 1000]).collect();
        let held = heap();
        assert!(
            held.in_use >= before.in_use + 15_000_000,
            "{before:?} {held:?}"
        );
        drop(std::hint::black_box(blocks));
        let freed = heap();
        assert!(
            freed.in_use + 15_000_000 <= held.in_use,
            "{held:?} {freed:?}"
        );
        trim();
        let lines = memory_lines("t");
        assert!(lines.iter().any(|l| l.starts_with("t.rss\t")), "{lines:?}");
        assert!(
            lines.iter().any(|l| l.starts_with("t.heap.free\t")),
            "{lines:?}"
        );
    }

    #[test]
    fn malloc_info_is_read_per_arena() {
        let xml = r#"<malloc version="1">
<heap nr="0">
<sizes>
</sizes>
<total type="fast" count="2" size="96"/>
<total type="rest" count="3" size="4000"/>
<system type="current" size="135168"/>
</heap>
<heap nr="1">
<total type="fast" count="0" size="0"/>
<total type="rest" count="1" size="70000"/>
</heap>
<total type="fast" count="2" size="96"/>
<total type="rest" count="4" size="74000"/>
</malloc>"#;
        assert_eq!(arenas_of(xml), (2, 4096));
        assert_eq!(arenas_of(""), (0, 0));
    }
}
