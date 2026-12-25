//! The operating-system calls this crate makes, each behind a safe function: a helper's own
//! limits, its peak memory, and Windows job objects. Every `unsafe` block
//! in the crate is here.

/// Zeroes bytes in a way the optimizer keeps.
pub fn wipe(b: &mut [u8]) {
    for x in b {
        // SAFETY: a plain write to a byte we hold a unique reference to; volatile so the
        // compiler does not drop it as a dead store.
        unsafe { std::ptr::write_volatile(x, 0) };
    }
}

/// Whether a file's bytes are not on this machine's disk, so that reading it fetches them first:
/// OneDrive's files on demand, and files moved to slow storage.
#[cfg(windows)]
pub fn is_elsewhere(meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS, FILE_ATTRIBUTE_RECALL_ON_OPEN,
    };
    let elsewhere = FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
        | FILE_ATTRIBUTE_RECALL_ON_OPEN;
    meta.file_attributes() & elsewhere != 0
}

/// Elsewhere such files look like any other, or are mounted from a server.
#[cfg(not(windows))]
pub fn is_elsewhere(_: &std::fs::Metadata) -> bool {
    false
}

/// Applies a helper process's own limits to itself: no crash dialogs, and at most `memory`
/// bytes of address space where the system enforces it (Linux; on Windows the parent's job
/// object holds the limit).
pub fn limit_self(memory: u64) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Diagnostics::Debug::{
            SetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX,
        };
        let _ = memory;
        // SAFETY: a plain flag setter on this process.
        unsafe {
            SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX)
        };
    }
    // Each thread of a helper that has several would get an arena of its own, which reserves
    // 64 MB of address space. With `memory` spent, malloc fell back to a system call for each
    // allocation, three times the CPU for the reading of 7,400 documents (2026-12-23).
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        const ARENAS: libc::c_int = 4;
        // SAFETY: mallopt takes no pointers and only changes a tuning parameter.
        unsafe { libc::mallopt(libc::M_ARENA_MAX, ARENAS) };
    }
    #[cfg(unix)]
    {
        if memory > 0 {
            let lim = libc::rlimit {
                rlim_cur: memory as libc::rlim_t,
                rlim_max: memory as libc::rlim_t,
            };
            // SAFETY: setrlimit reads the struct we pass and changes only this process's limit.
            unsafe { libc::setrlimit(libc::RLIMIT_AS, &lim) };
        }
    }
}

/// The most memory this process has held, in bytes: private bytes on Windows, resident set on
/// Linux and macOS. 0 where it cannot be read.
pub fn peak_memory() -> u64 {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::ProcessStatus::{
            K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
        };
        use windows_sys::Win32::System::Threading::GetCurrentProcess;
        // SAFETY: an all-zero PROCESS_MEMORY_COUNTERS is a valid value of the plain struct.
        let mut c: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        // SAFETY: the counters struct is ours and its size is passed with it.
        let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
        if ok != 0 {
            c.PeakPagefileUsage as u64
        } else {
            0
        }
    }
    #[cfg(target_os = "linux")]
    {
        let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        s.lines()
            .find_map(|l| l.strip_prefix("VmHWM:"))
            .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
            .map_or(0, |kb| kb << 10)
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        // SAFETY: getrusage fills the struct we pass.
        let mut u: libc::rusage = unsafe { std::mem::zeroed() };
        if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut u) } == 0 {
            // Bytes on macOS.
            u.ru_maxrss as u64
        } else {
            0
        }
    }
}

/// A Windows job object that holds one helper: its memory limit, and the helper killed when
/// the job closes, so a helper never outlives its pool, even when the app is killed.
#[cfg(windows)]
pub struct Job(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
// SAFETY: a job handle may be used and closed from any thread.
unsafe impl Send for Job {}

#[cfg(windows)]
// SAFETY: a shared `Job` has nothing to call; only its drop uses the handle.
unsafe impl Sync for Job {}

#[cfg(windows)]
impl Job {
    pub fn hold(child: &std::process::Child, memory: u64) -> std::io::Result<Job> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOB_OBJECT_LIMIT_PROCESS_MEMORY,
        };
        // SAFETY: CreateJobObjectW with null attributes and name makes an unnamed job; the
        // handle is closed by Drop.
        let h = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if h.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let job = Job(h);
        // SAFETY: an all-zero JOBOBJECT_EXTENDED_LIMIT_INFORMATION is a valid "no limits".
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        if memory > 0 {
            info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_PROCESS_MEMORY;
            info.ProcessMemoryLimit = memory as usize;
        }
        // SAFETY: the struct and its size match the information class; both handles are live.
        let ok = unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const std::ffi::c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            ) != 0
                && AssignProcessToJobObject(job.0, child.as_raw_handle() as _) != 0
        };
        if !ok {
            return Err(std::io::Error::last_os_error());
        }
        Ok(job)
    }
}

#[cfg(windows)]
impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateJobObjectW and is closed once.
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.0) };
    }
}

/// Seals bytes so that only this Windows user on this machine can unseal them (DPAPI).
#[cfg(windows)]
pub fn protect(plain: &[u8]) -> std::io::Result<Vec<u8>> {
    dpapi(plain, true)
}

#[cfg(windows)]
pub fn unprotect(sealed: &[u8]) -> std::io::Result<Vec<u8>> {
    dpapi(sealed, false)
}

#[cfg(windows)]
fn dpapi(input: &[u8], seal: bool) -> std::io::Result<Vec<u8>> {
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let inb = CRYPT_INTEGER_BLOB {
        cbData: input.len() as u32,
        pbData: input.as_ptr() as *mut u8,
    };
    let mut outb = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: DPAPI reads `inb` (our slice, not written through) and allocates `outb` with
    // LocalAlloc, which is copied out and freed below.
    let ok = unsafe {
        if seal {
            CryptProtectData(
                &inb,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut outb,
            )
        } else {
            CryptUnprotectData(
                &inb,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut outb,
            )
        }
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: on success outb points at cbData bytes that we own until LocalFree.
    let v = unsafe { std::slice::from_raw_parts(outb.pbData, outb.cbData as usize).to_vec() };
    unsafe { LocalFree(outb.pbData as _) };
    Ok(v)
}
