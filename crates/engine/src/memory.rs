//! Memory accounting, observe only: what the index says it holds, and what the operating
//! system says the process holds, so the two can be compared.
//!
//! The index's own count (`IndexMemory`) is what a memory limit will later be charged
//! against. `ProcessMemory` is the check on it: private bytes are what Windows' Task Manager
//! calls a process's memory (commit charge), and on Linux the anonymous resident pages plus
//! swap, the nearest equivalent.

/// Heap bytes the current index holds, by part. Parts shared between the base and the
/// changes on top of it are counted once.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct IndexMemory {
    /// The names, with each name's start and entry count.
    pub names: u64,
    /// Rank table, signatures, count tables and the extension table.
    pub name_helpers: u64,
    /// The folder tables of the segments, the folder directory and the order map, when
    /// share folders were last listed (`Snapshot::listed`), and the folders' total sizes
    /// (`Snapshot::folder_size`, about 4 bytes a folder).
    pub folders: u64,
    /// The per-entry columns: name IDs, flags, size, modified time and the optional
    /// attributes.
    pub rows: u64,
    /// The name-to-entries lists.
    pub postings: u64,
    /// What the changes since the last merge hold: changed entries, new names and folders,
    /// and their counts.
    pub changes: u64,
    /// Living entries, to read the rest per entry.
    pub entries: u64,
    /// Allocated beyond `total`: capacity that no value fills yet. Windows counts it in
    /// private bytes (commit) and in a job's limit; Linux only once it is written.
    pub spare: u64,
}

impl IndexMemory {
    pub fn total(&self) -> u64 {
        self.names + self.name_helpers + self.folders + self.rows + self.postings + self.changes
    }

    pub(crate) fn of(s: &index_core::Snapshot) -> IndexMemory {
        let b = s.bytes();
        IndexMemory::parts(s, &b, &b.base)
    }

    /// As `of`, for the same index held plain: names raw, nothing packed, the row side in
    /// RAM (`Base::plain_bytes`). The same whatever form the index is in.
    pub(crate) fn plain_of(s: &index_core::Snapshot) -> IndexMemory {
        IndexMemory {
            spare: 0,
            ..IndexMemory::parts(s, &s.bytes(), &s.base().plain_bytes())
        }
    }

    fn parts(
        s: &index_core::Snapshot,
        b: &index_core::SnapshotBytes,
        base: &index_core::BaseBytes,
    ) -> IndexMemory {
        let n = |x: usize| x as u64;
        IndexMemory {
            names: n(base.dictionary),
            name_helpers: n(base.name_helpers),
            folders: n(base.folders + base.tree + b.listed + b.sizes),
            rows: n(base.name_ids + base.flags + base.size + base.modified + base.extra),
            postings: n(base.postings),
            changes: n(b.changes()),
            entries: s.rows(),
            spare: n(base.spare),
        }
    }
}

/// What the operating system says this process holds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct ProcessMemory {
    /// Memory only this process can use. Windows: private bytes (commit charge). Linux:
    /// anonymous resident pages plus swapped ones (`RssAnon` + `VmSwap`).
    pub private: u64,
    /// Resident pages: the working set on Windows, `VmRSS` on Linux.
    pub resident: u64,
    /// Of the resident pages, those no other process shares: what Windows' Task Manager shows
    /// (the private working set, or all of it where Windows is too old to tell), `RssAnon` on
    /// Linux.
    pub private_resident: u64,
    /// Bytes the allocator has handed out and not had back, where it can say (glibc);
    /// `None` elsewhere. Private bytes minus this is the allocator's slack, plus what is not
    /// heap (stacks, the program's own data).
    pub allocated: Option<u64>,
}

/// What the operating system says this process holds now. `None` where it cannot be read
/// (platforms other than Linux and Windows).
pub fn process_memory() -> Option<ProcessMemory> {
    os::process_memory().map(|mut p| {
        p.allocated = allocated();
        p
    })
}

/// `ProcessMemory::private_resident` alone, for a readout: the allocator is not asked, which
/// can take tens of milliseconds.
pub fn private_resident_memory() -> Option<u64> {
    os::process_memory().map(|p| p.private_resident)
}

/// Physical memory the system could hand out now without paging anything out: Linux's
/// `MemAvailable`, Windows' available physical memory. `None` where it cannot be read.
pub(crate) fn available_memory() -> Option<u64> {
    os::available_memory()
}

/// What this process could take now without being stopped or paged out: the memory
/// available (`available_memory`), or less when a limit is set on the process itself. Linux:
/// the room left under `memory.max` and `memory.high` of its cgroup v2 and every cgroup above
/// it, counting the cgroup's file pages as room since the kernel takes those back first.
/// Windows: the room left under its job object's commit limit, per process or per job. `None`
/// where the memory available cannot be read.
pub(crate) fn room_for_process() -> Option<u64> {
    let available = os::available_memory()?;
    Some(os::limited_room().map_or(available, |r| r.min(available)))
}

/// The memory this process could ever have: the machine's, or the limit set on the process
/// (`room_for_process`) with what it holds now. `None` where it cannot be read.
pub(crate) fn total_for_process() -> Option<u64> {
    let total = os::total_memory()?;
    Some(match os::limited_room() {
        Some(r) => total.min(r.saturating_add(os::process_memory().map_or(0, |p| p.private))),
        None => total,
    })
}

/// The room under one memory cgroup's limits (`caps`: cgroup v2's `memory.max` and
/// `memory.high`, or v1's `memory.limit_in_bytes` and the `hierarchical_memory_limit` of its
/// `memory.stat`; `None` for none), less what the cgroup holds (`current`: v2's
/// `memory.current`, v1's `memory.usage_in_bytes`) that the kernel cannot take back: all but
/// its file pages, and of those the shared memory (tmpfs) too, which without swap stays.
/// `None` with no limit.
#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
pub(crate) fn cgroup_room(caps: &[Option<u64>], current: u64, stat: &str) -> Option<u64> {
    let cap = caps
        .iter()
        .flatten()
        .copied()
        .filter(|&c| c < NO_CGROUP_LIMIT)
        .min()?;
    let get = |keys: &[&str]| keys.iter().find_map(|k| stat_value(stat, k)).unwrap_or(0);
    let reclaimable =
        get(&["file", "total_cache", "cache"]).saturating_sub(get(&["total_shmem", "shmem"]));
    Some(cap.saturating_sub(current.saturating_sub(reclaimable)))
}

/// cgroup v1 writes "no limit" as the largest page-aligned 64-bit count; anything this large
/// is taken as none.
const NO_CGROUP_LIMIT: u64 = 1 << 60;

/// A cgroup limit file's value: bytes, or `None` for v2's "max" or anything unreadable.
#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
pub(crate) fn cgroup_limit(text: &str) -> Option<u64> {
    text.trim().parse().ok()
}

/// The value of the `key value` line of a cgroup `memory.stat`.
#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
fn stat_value(stat: &str, key: &str) -> Option<u64> {
    stat.lines().find_map(|l| {
        let (k, v) = l.split_once(' ')?;
        (k == key).then(|| v.trim().parse().ok())?
    })
}

/// This process's memory cgroups from `/proc/self/cgroup`: the cgroup v2 path (the `0::`
/// line) and the v1 path of the hierarchy with the memory controller, each when there is one.
#[cfg_attr(not(any(target_os = "linux", target_os = "android")), allow(dead_code))]
pub(crate) fn cgroup_paths(proc_cgroup: &str) -> (Option<&str>, Option<&str>) {
    let mut v2 = None;
    let mut v1 = None;
    for l in proc_cgroup.lines() {
        let mut f = l.splitn(3, ':');
        let (Some(id), Some(controllers), Some(path)) = (f.next(), f.next(), f.next()) else {
            continue;
        };
        if id == "0" && controllers.is_empty() {
            v2 = Some(path);
        } else if controllers.split(',').any(|c| c == "memory") {
            v1 = Some(path);
        }
    }
    (v2, v1)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod os {
    use super::ProcessMemory;
    use std::path::Path;

    /// The least room under the memory limits of this process's cgroups
    /// (`super::cgroup_room`): with cgroup v2 its own and every one above it, with v1 the
    /// memory hierarchy's own, whose `hierarchical_memory_limit` covers those above. `None`
    /// with no limit or no cgroup file system at /sys/fs/cgroup.
    pub(super) fn limited_room() -> Option<u64> {
        let own = std::fs::read_to_string("/proc/self/cgroup").ok()?;
        let (v2, v1) = super::cgroup_paths(&own);
        let read = |d: &Path, f: &str| std::fs::read_to_string(d.join(f)).ok();
        let num = |d: &Path, f: &str| read(d, f).and_then(|s| super::cgroup_limit(&s));
        let least = |a: Option<u64>, b: Option<u64>| match (a, b) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let mut room = None;
        if let Some(p) = v1 {
            let d = Path::new("/sys/fs/cgroup/memory").join(p.trim_start_matches('/'));
            if let (Some(current), Some(stat)) =
                (num(&d, "memory.usage_in_bytes"), read(&d, "memory.stat"))
            {
                let hier = stat
                    .lines()
                    .find_map(|l| l.strip_prefix("hierarchical_memory_limit "))
                    .and_then(super::cgroup_limit);
                room = least(
                    room,
                    super::cgroup_room(&[num(&d, "memory.limit_in_bytes"), hier], current, &stat),
                );
            }
        }
        if let Some(p) = v2 {
            let top = Path::new("/sys/fs/cgroup");
            let mut d = top.join(p.trim_start_matches('/'));
            while d.starts_with(top) {
                if let (Some(current), Some(stat)) =
                    (num(&d, "memory.current"), read(&d, "memory.stat"))
                {
                    let caps = [num(&d, "memory.max"), num(&d, "memory.high")];
                    room = least(room, super::cgroup_room(&caps, current, &stat));
                }
                if !d.pop() {
                    break;
                }
            }
        }
        room
    }

    pub(super) fn available_memory() -> Option<u64> {
        meminfo("MemAvailable:")
    }

    pub(super) fn total_memory() -> Option<u64> {
        meminfo("MemTotal:")
    }

    fn meminfo(field: &str) -> Option<u64> {
        let s = std::fs::read_to_string("/proc/meminfo").ok()?;
        let kb: u64 = s
            .lines()
            .find(|l| l.starts_with(field))?
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()?;
        Some(kb * 1024)
    }

    pub(super) fn process_memory() -> Option<ProcessMemory> {
        let s = std::fs::read_to_string("/proc/self/status").ok()?;
        let kb = |field: &str| {
            s.lines()
                .find(|l| l.starts_with(field))
                .and_then(|l| l.split_whitespace().nth(1))
                .and_then(|v| v.parse::<u64>().ok())
                .map(|kb| kb * 1024)
        };
        let private_resident = kb("RssAnon:")?;
        Some(ProcessMemory {
            private: private_resident + kb("VmSwap:").unwrap_or(0),
            resident: kb("VmRSS:")?,
            private_resident,
            allocated: None,
        })
    }
}

#[cfg(windows)]
mod os {
    use super::ProcessMemory;
    use windows_sys::Win32::System::JobObjects::{
        JobObjectExtendedLimitInformation, QueryInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_JOB_MEMORY,
        JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX, PROCESS_MEMORY_COUNTERS_EX2,
    };
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    /// The room left under the commit limit of the job object this process is in, per
    /// process (less its private bytes) or per job (less the most the job has committed,
    /// since Windows gives no current figure); `None` outside a job or with no memory limit.
    pub(super) fn limited_room() -> Option<u64> {
        let mut j = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // SAFETY: a null job handle asks about the job of the calling process; the call
        // writes at most `length` bytes, the size of `j`, into `j`, which lives across the
        // call, and the returned-length pointer may be null.
        let ok = unsafe {
            QueryInformationJobObject(
                std::ptr::null_mut(),
                JobObjectExtendedLimitInformation,
                (&raw mut j).cast(),
                size_of_val(&j) as u32,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return None;
        }
        let flags = j.BasicLimitInformation.LimitFlags;
        let process = (flags & JOB_OBJECT_LIMIT_PROCESS_MEMORY != 0).then(|| {
            let used = process_memory().map_or(0, |p| p.private);
            (j.ProcessMemoryLimit as u64).saturating_sub(used)
        });
        let job = (flags & JOB_OBJECT_LIMIT_JOB_MEMORY != 0)
            .then(|| (j.JobMemoryLimit as u64).saturating_sub(j.PeakJobMemoryUsed as u64));
        match (process, job) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    pub(super) fn available_memory() -> Option<u64> {
        status().map(|s| s.ullAvailPhys)
    }

    pub(super) fn total_memory() -> Option<u64> {
        status().map(|s| s.ullTotalPhys)
    }

    fn status() -> Option<MEMORYSTATUSEX> {
        let mut s = MEMORYSTATUSEX {
            dwLength: size_of::<MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        // SAFETY: the call writes one MEMORYSTATUSEX, whose size `dwLength` states, into `s`,
        // which lives across the call.
        let ok = unsafe { GlobalMemoryStatusEx(&mut s) };
        (ok != 0).then_some(s)
    }

    pub(super) fn process_memory() -> Option<ProcessMemory> {
        // A Windows that does not know the longer struct may refuse its size.
        let sizes = [
            size_of::<PROCESS_MEMORY_COUNTERS_EX2>(),
            size_of::<PROCESS_MEMORY_COUNTERS_EX>(),
        ];
        sizes.into_iter().find_map(|size| {
            let mut c = PROCESS_MEMORY_COUNTERS_EX2 {
                cb: size as u32,
                ..Default::default()
            };
            // SAFETY: GetCurrentProcess returns a pseudo-handle that needs no closing, and the
            // call writes at most `cb` bytes into `c`, which is at least that large, starts
            // with the shorter structs' fields and lives across the call.
            let ok =
                unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) };
            (ok != 0).then_some(ProcessMemory {
                private: c.PrivateUsage as u64,
                resident: c.WorkingSetSize as u64,
                private_resident: match c.PrivateWorkingSetSize {
                    0 => c.WorkingSetSize as u64,
                    n => n as u64,
                },
                allocated: None,
            })
        })
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android", windows)))]
mod os {
    pub(super) fn available_memory() -> Option<u64> {
        None
    }

    pub(super) fn total_memory() -> Option<u64> {
        None
    }

    pub(super) fn limited_room() -> Option<u64> {
        None
    }

    pub(super) fn process_memory() -> Option<super::ProcessMemory> {
        None
    }
}

/// Give the allocator's freed memory back to the operating system now: glibc's
/// `malloc_trim(0)`, over every arena (7-45 ms at 20M entries, depending on the arenas). On
/// Android, Scudo's purge (`mallopt(M_PURGE_ALL)`, API 34, else `M_PURGE`, API 28): Scudo
/// keeps freed pages for a while, and they count against the app's memory limit (Android 17)
/// until it lets them go. Does nothing with other allocators and platforms. See
/// docs/perf/memory.md.
pub fn trim_allocator() {
    #[cfg(target_os = "android")]
    {
        extern "C" {
            fn mallopt(param: std::ffi::c_int, value: std::ffi::c_int) -> std::ffi::c_int;
        }
        /// bionic's malloc.h.
        const M_PURGE: std::ffi::c_int = -101;
        const M_PURGE_ALL: std::ffi::c_int = -104;
        // SAFETY: mallopt takes two integers; an option this Android does not know returns 0
        // and changes nothing.
        unsafe {
            if mallopt(M_PURGE_ALL, 0) == 0 {
                mallopt(M_PURGE, 0);
            }
        }
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        extern "C" {
            fn malloc_trim(pad: usize) -> std::ffi::c_int;
        }
        // SAFETY: malloc_trim takes a byte count and only returns free memory to the system,
        // under each arena's lock.
        unsafe {
            malloc_trim(0);
        }
    }
}

/// The process's private bytes, for the idle trim to see growth: read from
/// `/proc/self/status`, without walking the allocator's arenas. `None` where it cannot be
/// read.
pub(crate) fn private_now() -> Option<u64> {
    os::process_memory().map(|p| p.private)
}

/// Whether to trim now, with `held` private bytes now and `floor` held just after the last
/// trim: when `asked` (`crate::ask_for_trim`), else only once it grew by `over`, so that memory
/// a trim cannot return, or an index that grew, is not trimmed for again and again.
pub(crate) fn trim_due(held: u64, floor: u64, over: u64, asked: bool) -> bool {
    asked || held >= floor.saturating_add(over)
}

/// glibc's count of bytes in use: small blocks handed out plus blocks it mapped on its own.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn allocated() -> Option<u64> {
    /// `struct mallinfo2` of malloc.h (glibc 2.33 and later).
    #[repr(C)]
    #[allow(dead_code)] // laid out for the call; only two fields are read
    struct MallInfo2 {
        arena: usize,
        ordblks: usize,
        smblks: usize,
        hblks: usize,
        hblkhd: usize,
        usmblks: usize,
        fsmblks: usize,
        uordblks: usize,
        fordblks: usize,
        keepcost: usize,
    }
    extern "C" {
        fn mallinfo2() -> MallInfo2;
    }
    // SAFETY: mallinfo2 takes nothing and returns a plain struct by value; glibc reads its
    // arenas under their own locks.
    let m = unsafe { mallinfo2() };
    Some((m.uordblks + m.hblkhd) as u64)
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn allocated() -> Option<u64> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cgroup_room_is_the_lowest_limit_less_what_cannot_be_reclaimed() {
        let gib = 1u64 << 30;
        // cgroup v2: 1 GiB held, 600 MiB of it file pages, 100 MiB of those shared memory.
        let v2 = "anon 400000000\nfile 629145600\nshmem 104857600\n";
        assert_eq!(
            cgroup_room(&[Some(2 * gib), None], gib, v2),
            Some(2 * gib - (gib - (500 << 20)))
        );
        // memory.high lower than memory.max counts.
        assert_eq!(
            cgroup_room(&[Some(2 * gib), Some(gib + (1 << 20))], gib, v2),
            Some(gib + (1 << 20) - (gib - (500 << 20)))
        );
        // "max" on both, or cgroup v1's huge "no limit": no limit.
        assert_eq!(cgroup_room(&[None, None], gib, v2), None);
        assert_eq!(
            cgroup_room(&[Some(9_223_372_036_854_771_712)], gib, v2),
            None
        );
        // cgroup v1: `cache` and `shmem`, the hierarchy's limit lower than its own.
        let v1 = "cache 300\nrss 700\nshmem 100\nhierarchical_memory_limit 2000\n";
        assert_eq!(
            cgroup_room(&[Some(9_223_372_036_854_771_712), Some(2000)], 1000, v1),
            Some(2000 - 800)
        );
        // v1's usage counts the cgroups below it too, so their page cache and shared memory
        // (the `total_` lines) are what may be taken back from it.
        let v1 = "cache 100\nshmem 0\ntotal_cache 300\ntotal_shmem 100\n";
        assert_eq!(cgroup_room(&[Some(2000)], 1000, v1), Some(2000 - 800));
        // Over the limit: no room, not an underflow.
        assert_eq!(cgroup_room(&[Some(100)], 1000, ""), Some(0));
        assert_eq!(cgroup_limit("max\n"), None);
        assert_eq!(cgroup_limit("1073741824\n"), Some(gib));
    }

    #[test]
    fn cgroup_paths_finds_the_v2_and_the_v1_memory_cgroup() {
        let hybrid = "9:name=systemd:/\n4:memory:/a/b\n1:cpu:/\n0::/user.slice/x\n";
        assert_eq!(cgroup_paths(hybrid), (Some("/user.slice/x"), Some("/a/b")));
        assert_eq!(cgroup_paths("0::/\n"), (Some("/"), None));
        assert_eq!(cgroup_paths("5:cpu,memory:/c\n"), (None, Some("/c")));
    }

    #[test]
    fn room_for_process_is_at_most_the_memory_available() {
        if let (Some(room), Some(avail)) = (room_for_process(), available_memory()) {
            // Read a moment apart: allow for what changed meanwhile.
            assert!(room <= avail + (256 << 20), "{room} > {avail}");
        }
    }
}
