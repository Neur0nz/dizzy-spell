//! Walk etiquette: walks that can take their time make way for what the person is doing.
//!
//! A first index has nothing to search until it is done, so it walks at full speed. Every
//! other walk (catching up after a restart, walking again for new settings, folders that
//! appeared, share rescans) runs behind a searchable index, so it can yield:
//!
//! - Its threads run at below-normal CPU priority and the lowest best-effort I/O priority
//!   (`lower_this_thread`); on Windows also in efficiency mode (EcoQoS) and at low memory
//!   priority, as Arke's index service does (github.com/Koimsurai/Arke, crates/indexd/src/power.rs). On an idle machine that costs nothing; on a busy one the walk
//!   waits instead of the person.
//! - On a hard drive (`spinning`) it walks with one thread, in Windows' background mode, so
//!   the head reads one folder after another instead of seeking between several, and anything
//!   else on that disk goes first.
//! - At a restart, roots on a hard drive are not walked until the PC has been idle a while
//!   (`Idle`); the saved index answers meanwhile. A walk reads every folder on the disk:
//!   minutes of seeking that can be heard.
//!
//! Prior art: Rustyfiles (github.com/gelenmedya/rustyfiles, crates/rf-win/src/indexer.rs and
//! nameindex.rs) does the same after reports of loud hard drives and fans at full speed.

use std::path::Path;
#[cfg(target_os = "linux")]
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Lower the calling thread's priority for a walk that can wait. `spinning`: the walk reads a
/// hard drive, so its I/O should yield to everything else there. Best effort: a call the
/// system refuses changes nothing. A thread cannot raise its priority again without rights,
/// so call this only on threads that end with the walk.
pub fn lower_this_thread(spinning: bool) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadInformation, SetThreadPriority, ThreadMemoryPriority,
            ThreadPowerThrottling, MEMORY_PRIORITY_INFORMATION, MEMORY_PRIORITY_LOW,
            THREAD_MODE_BACKGROUND_BEGIN, THREAD_POWER_THROTTLING_CURRENT_VERSION,
            THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE,
            THREAD_PRIORITY_BELOW_NORMAL,
        };
        // Efficiency mode (EcoQoS): Windows runs the thread on efficiency cores and at lower
        // clocks where it can. Windows before 10 1709 refuses the call, which changes nothing.
        let eco = THREAD_POWER_THROTTLING_STATE {
            Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        };
        // Low memory priority: the pages the thread touches (folder listings, index pages it
        // reads) are the first to leave memory, before the person's.
        let memory = MEMORY_PRIORITY_INFORMATION {
            MemoryPriority: MEMORY_PRIORITY_LOW,
        };
        // SAFETY: GetCurrentThread returns a pseudo handle that needs no closing;
        // SetThreadPriority only reads its arguments, and SetThreadInformation reads exactly
        // the size given from a live local of the type its class names.
        unsafe {
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            SetThreadInformation(
                GetCurrentThread(),
                ThreadPowerThrottling,
                (&raw const eco).cast(),
                size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
            );
            SetThreadInformation(
                GetCurrentThread(),
                ThreadMemoryPriority,
                (&raw const memory).cast(),
                size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
            );
            if spinning {
                // Very low I/O priority and low memory priority as well.
                SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
            }
        }
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let _ = spinning;
        // SAFETY: plain system calls on this thread's own id; they take no pointers.
        unsafe {
            let tid = libc::gettid();
            // Linux keeps a nice value per thread. Only ever lower: a thread already nicer than 10
            // keeps its value, and raising one back would need rights.
            let now = libc::getpriority(libc::PRIO_PROCESS, tid as libc::id_t);
            if now < 10 {
                libc::setpriority(libc::PRIO_PROCESS, tid as libc::id_t, 10);
            }
            // Best effort, level 7: the lowest that is never starved. (The idle class could
            // hold a walk, and the watcher thread that waits on it, behind a busy disk for
            // as long as it stays busy.) Schedulers without priorities ignore it.
            const IOPRIO_WHO_PROCESS: libc::c_long = 1;
            const IOPRIO_CLASS_BE: libc::c_long = 2;
            const IOPRIO_CLASS_SHIFT: libc::c_long = 13;
            libc::syscall(
                libc::SYS_ioprio_set,
                IOPRIO_WHO_PROCESS,
                tid as libc::c_long,
                (IOPRIO_CLASS_BE << IOPRIO_CLASS_SHIFT) | 7,
            );
        }
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "android")))]
    {
        let _ = spinning;
    }
}

/// Undo `lower_this_thread(spinning)` as far as the system lets this thread, for a walk the
/// person sped up while it ran (`pace::Speed::Fast`). On Windows every part comes back. On
/// Linux the nice value stays at 10: raising it needs rights (`RLIMIT_NICE`) that a desktop
/// session rarely has, and the refused call changes nothing. On an idle CPU a nice value costs
/// nothing; it matters only against other busy programs. The I/O priority leaves the lowest
/// level for class "none", which follows the nice value: level 6 of 7 while it stays at 10.
/// Also called on a walk worker's first batch on Linux, which may have started at the priority
/// of a lowered thread: a thread at another priority than `lower_this_thread`'s keeps it.
pub(crate) fn raise_this_thread(spinning: bool) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Threading::{
            GetCurrentThread, SetThreadInformation, SetThreadPriority, ThreadMemoryPriority,
            ThreadPowerThrottling, MEMORY_PRIORITY_INFORMATION, MEMORY_PRIORITY_NORMAL,
            THREAD_MODE_BACKGROUND_END, THREAD_POWER_THROTTLING_CURRENT_VERSION,
            THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY_NORMAL,
        };
        // No control mask: Windows decides about efficiency mode again, as for any thread.
        let eco = THREAD_POWER_THROTTLING_STATE {
            Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: 0,
            StateMask: 0,
        };
        let memory = MEMORY_PRIORITY_INFORMATION {
            MemoryPriority: MEMORY_PRIORITY_NORMAL,
        };
        // SAFETY: as in `lower_this_thread`: a pseudo handle, and live locals of the sizes
        // given.
        unsafe {
            if spinning {
                SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END);
            }
            SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_NORMAL);
            SetThreadInformation(
                GetCurrentThread(),
                ThreadPowerThrottling,
                (&raw const eco).cast(),
                size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
            );
            SetThreadInformation(
                GetCurrentThread(),
                ThreadMemoryPriority,
                (&raw const memory).cast(),
                size_of::<MEMORY_PRIORITY_INFORMATION>() as u32,
            );
        }
    }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let _ = spinning;
        // SAFETY: plain system calls on this thread's own id; they take no pointers.
        unsafe {
            let tid = libc::gettid();
            // Refused without rights, which leaves the nice value as it is.
            libc::setpriority(libc::PRIO_PROCESS, tid as libc::id_t, 0);
            // Class "none": the I/O priority follows the nice value again, as for any thread.
            // Only from the one `lower_this_thread` sets: one the person chose for the app
            // (`ionice`) stays.
            const IOPRIO_WHO_PROCESS: libc::c_long = 1;
            const OURS: libc::c_long = (2 << 13) | 7;
            let now = libc::syscall(
                libc::SYS_ioprio_get,
                IOPRIO_WHO_PROCESS,
                tid as libc::c_long,
            );
            if now == OURS {
                libc::syscall(
                    libc::SYS_ioprio_set,
                    IOPRIO_WHO_PROCESS,
                    tid as libc::c_long,
                    0,
                );
            }
        }
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "android")))]
    {
        let _ = spinning;
    }
}

/// Whether `p` is on a disk with a seek penalty (a hard drive). `None` when that cannot be
/// told: a network share, a virtual or unusual device, another platform.
pub(crate) fn spinning(p: &Path) -> Option<bool> {
    // Tests decide which disks turn; the machine running them may well have one.
    #[cfg(test)]
    return test_spinning(p);
    #[cfg(all(not(test), target_os = "linux"))]
    {
        let dev = linux::device_of(&oskit::mounts::read().ok()?, p)?;
        linux::rotational(Path::new("/sys"), &dev)
    }
    #[cfg(all(not(test), windows))]
    {
        windows::seek_penalty(p)
    }
    #[cfg(all(not(test), not(any(windows, target_os = "linux"))))]
    {
        let _ = p;
        None
    }
}

/// Whether the folder `p` is on a file system held in memory (Linux's tmpfs or ramfs, as
/// /tmp is on Fedora, Arch and Debian 13): a file written there stays in RAM, and without swap
/// the kernel cannot take it back. False where that cannot be told, and on other platforms.
pub fn in_memory_fs(p: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        let Ok(c) = std::ffi::CString::new(p.as_os_str().as_bytes()) else {
            return false;
        };
        // SAFETY: `c` is a NUL-terminated path and `st` a statfs the call fills; both live
        // for the whole call.
        let mut st: libc::statfs = unsafe { std::mem::zeroed() };
        if unsafe { libc::statfs(c.as_ptr(), &mut st) } != 0 {
            return false;
        }
        /// ramfs's magic number (linux/magic.h), which the libc crate does not name.
        const RAMFS_MAGIC: u32 = 0x8584_58f6;
        // f_type's integer type, and the constant's, differ between C libraries and
        // architectures; the magic numbers are 32 bits, which a signed 32-bit f_type holds
        // as a negative number (ramfs's), so compare the low 32 bits.
        #[allow(clippy::unnecessary_cast)]
        let (kind, tmpfs) = (st.f_type as u32, libc::TMPFS_MAGIC as u32);
        kind == tmpfs || kind == RAMFS_MAGIC
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = p;
        false
    }
}

/// Whether the folder `p` is on a hard drive: `spinning` for callers outside this crate (the
/// engine chooses where the saved index lives by it).
pub fn on_spinning_disk(p: &Path) -> Option<bool> {
    spinning(p)
}

/// Whether every one of `roots` is on a hard drive.
pub(crate) fn all_spinning(roots: &[impl AsRef<Path>]) -> bool {
    !roots.is_empty() && roots.iter().all(|r| spinning(r.as_ref()) == Some(true))
}

/// Tells how long the PC has been idle. On Windows: since the last keyboard or mouse input
/// in this session. On Linux, where no one source covers X11, Wayland and the console: since
/// the disks of the given roots last did more than a trickle of I/O, which is what a walk
/// would compete with. Elsewhere: always idle.
pub(crate) struct Idle {
    #[cfg(target_os = "linux")]
    disks: Vec<String>,
    #[cfg(target_os = "linux")]
    last: Option<(u64, Instant)>,
    quiet_since: Instant,
    #[cfg(test)]
    fake: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

/// I/Os per second on a disk below which it counts as quiet (Linux). The watcher and the
/// system's own housekeeping do a few.
#[cfg(target_os = "linux")]
const QUIET_IOS_PER_SEC: u64 = 20;

impl Idle {
    /// For roots on these paths.
    pub fn new(roots: &[impl AsRef<Path>]) -> Idle {
        #[cfg(not(target_os = "linux"))]
        let _ = roots;
        Idle {
            #[cfg(target_os = "linux")]
            disks: {
                let mounts = oskit::mounts::read().unwrap_or_default();
                let mut d: Vec<String> = roots
                    .iter()
                    .filter_map(|r| linux::device_of(&mounts, r.as_ref()))
                    .filter_map(|dev| linux::disk_of(Path::new("/sys"), &dev))
                    .collect();
                d.sort();
                d.dedup();
                d
            },
            #[cfg(target_os = "linux")]
            last: None,
            quiet_since: Instant::now(),
            #[cfg(test)]
            fake: None,
        }
    }

    /// How long the PC has been idle. Call it every few seconds: on Linux each call is a
    /// sample, and a burst between two calls counts as activity at the later one.
    pub fn idle_for(&mut self) -> Duration {
        let now = Instant::now();
        #[cfg(test)]
        if let Some(f) = &self.fake {
            return if f.load(std::sync::atomic::Ordering::Relaxed) {
                Duration::MAX
            } else {
                Duration::ZERO
            };
        }
        #[cfg(windows)]
        {
            let _ = (now, self.quiet_since);
            windows::since_input().unwrap_or(Duration::MAX)
        }
        #[cfg(target_os = "linux")]
        {
            let Ok(stats) = std::fs::read_to_string("/proc/diskstats") else {
                return Duration::MAX;
            };
            let ios = linux::ios(&stats, &self.disks);
            if let Some((was, at)) = self.last {
                let secs = now.duration_since(at).as_secs().max(1);
                if ios.saturating_sub(was) > QUIET_IOS_PER_SEC * secs {
                    self.quiet_since = now;
                }
            }
            self.last = Some((ios, now));
            now.duration_since(self.quiet_since)
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            let _ = (now, self.quiet_since);
            Duration::MAX
        }
    }

    /// An idle source a test controls: idle forever while the flag is set, busy otherwise.
    #[cfg(test)]
    pub fn fake(flag: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Idle {
        let mut i = Idle::new(&[] as &[&Path]);
        i.fake = Some(flag);
        i
    }
}

#[cfg(test)]
static TEST_SPINNING: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

/// Make `spinning` report every path under `p` as on a hard drive (tests).
#[cfg(test)]
pub(crate) fn pretend_spinning(p: &Path) {
    TEST_SPINNING.lock().unwrap().push(p.to_path_buf());
}

#[cfg(test)]
fn test_spinning(p: &Path) -> Option<bool> {
    TEST_SPINNING
        .lock()
        .unwrap()
        .iter()
        .any(|s| p.starts_with(s))
        .then_some(true)
        .or(Some(false))
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use oskit::mounts::Mount;

    /// The block device the file system holding `p` is mounted from, as a name under
    /// `/sys/class/block` (`sda1`, `dm-0`, `nvme0n1p2`) or a `major:minor` under
    /// `/sys/dev/block`.
    pub fn device_of(mounts: &[Mount], p: &Path) -> Option<String> {
        // Of two over the same point the last is taken, the later one, which hides the other.
        let on = mounts.iter().filter(|m| p.starts_with(&m.point));
        let on = on.max_by_key(|m| m.point.as_os_str().len())?;
        if let Some(dev) = on.source.strip_prefix("/dev/") {
            // `/dev/mapper/x` and `/dev/disk/by-...` are links to the kernel's name.
            let real = std::fs::canonicalize(Path::new("/dev").join(dev))
                .unwrap_or_else(|_| Path::new("/dev").join(dev));
            if let Some(name) = real.file_name().and_then(|n| n.to_str()) {
                return Some(name.to_string());
            }
        }
        // Btrfs and others give an anonymous device number with no block device behind it;
        // the lookup below then finds nothing.
        Some(on.device.clone())
    }

    /// The sysfs folder of a block device.
    fn dir_of(sys: &Path, dev: &str) -> Option<PathBuf> {
        let link = if dev.contains(':') {
            sys.join("dev/block").join(dev)
        } else {
            sys.join("class/block").join(dev)
        };
        std::fs::canonicalize(link).ok()
    }

    /// The whole disk (or device-mapper device) a device is a partition of.
    fn whole(dir: PathBuf) -> PathBuf {
        if dir.join("partition").exists() {
            if let Some(parent) = dir.parent() {
                return parent.to_path_buf();
            }
        }
        dir
    }

    /// Whether a block device turns: from `queue/rotational`, asking the disks beneath a
    /// device-mapper or RAID device (any one turning counts). Loop devices say nothing about
    /// the disk their file is on, and virtual machines' virtio and Xen disks report turning
    /// whatever is behind them (a cloud VM's SSD volume included): `None` for those.
    pub fn rotational(sys: &Path, dev: &str) -> Option<bool> {
        rotational_dir(&whole(dir_of(sys, dev)?), 0)
    }

    fn rotational_dir(dir: &Path, depth: u32) -> Option<bool> {
        let name = dir.file_name()?.to_str()?;
        let virtual_disk = ["loop", "vd", "xvd"].iter().any(|p| name.starts_with(p));
        if virtual_disk || depth > 4 {
            return None;
        }
        let below: Vec<PathBuf> = std::fs::read_dir(dir.join("slaves"))
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .filter_map(|e| std::fs::canonicalize(e.path()).ok())
                    .collect()
            })
            .unwrap_or_default();
        if !below.is_empty() {
            let mut any = None;
            for b in below {
                match rotational_dir(&whole(b), depth + 1) {
                    Some(true) => return Some(true),
                    Some(false) => any = Some(false),
                    None => {}
                }
            }
            return any;
        }
        let r = std::fs::read_to_string(dir.join("queue/rotational")).ok()?;
        match r.trim() {
            "1" => Some(true),
            "0" => Some(false),
            _ => None,
        }
    }

    /// The name of the whole disk a device is on, for `/proc/diskstats`.
    pub fn disk_of(sys: &Path, dev: &str) -> Option<String> {
        let d = whole(dir_of(sys, dev)?);
        Some(d.file_name()?.to_str()?.to_string())
    }

    /// Reads and writes completed on `disks` so far, from `/proc/diskstats`.
    pub fn ios(diskstats: &str, disks: &[String]) -> u64 {
        let mut n = 0u64;
        for line in diskstats.lines() {
            // major minor name reads merged sectors ms writes ...
            let f: Vec<&str> = line.split_whitespace().collect();
            if f.len() < 8 || !disks.iter().any(|d| d == f[2]) {
                continue;
            }
            let num = |i: usize| f[i].parse::<u64>().unwrap_or(0);
            n += num(3) + num(7);
        }
        n
    }
}

/// The machine's CPU time so far, idle and in all, in its own ticks: what a walk on a local
/// disk compares between two moments to tell whether CPUs sat idle while folders waited
/// (`walk::grow`). `None` where it cannot be read.
pub(crate) fn cpu_ticks() -> Option<(u64, u64)> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        // "cpu  user nice system idle iowait irq softirq steal ...": idle counts iowait too.
        let stat = std::fs::read_to_string("/proc/stat").ok()?;
        let line = stat.lines().next()?.strip_prefix("cpu ")?;
        let v: Vec<u64> = line
            .split_whitespace()
            .take(8)
            .map(|x| x.parse().unwrap_or(0))
            .collect();
        if v.len() < 5 {
            return None;
        }
        Some((v[3] + v[4], v.iter().sum()))
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::Threading::GetSystemTimes;
        let z = || FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut idle, mut kernel, mut user) = (z(), z(), z());
        // SAFETY: three FILETIMEs to fill.
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return None;
        }
        let t = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
        // Kernel time includes idle time.
        Some((t(idle), t(kernel) + t(user)))
    }
    #[cfg(not(any(target_os = "linux", target_os = "android", windows)))]
    None
}

#[cfg(windows)]
pub(crate) mod windows {
    use super::*;

    /// Whether the volume of a drive-letter path incurs a seek penalty. Needs no rights: the
    /// volume is opened for no access, which a property query allows.
    #[cfg_attr(test, allow(dead_code))]
    pub fn seek_penalty(p: &Path) -> Option<bool> {
        use std::path::{Component, Prefix};
        let letter = match p.components().next()? {
            Component::Prefix(x) => match x.kind() {
                Prefix::Disk(l) | Prefix::VerbatimDisk(l) => l,
                _ => return None,
            },
            _ => return None,
        };
        seek_penalty_of(&format!(r"\\.\{}:", letter as char))
    }

    /// `seek_penalty` of the volume that Windows calls `dev`.
    pub fn seek_penalty_of(dev: &str) -> Option<bool> {
        use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Storage::FileSystem::{
            CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        };
        use windows_sys::Win32::System::Ioctl::{
            PropertyStandardQuery, StorageDeviceSeekPenaltyProperty,
            DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, STORAGE_PROPERTY_QUERY,
        };
        use windows_sys::Win32::System::IO::DeviceIoControl;
        let dev = oskit::wide(dev);
        // SAFETY: `dev` is NUL-terminated and outlives the call; the handle is closed below;
        // the query and the descriptor are plain structs of the sizes passed.
        unsafe {
            let h = CreateFileW(
                dev.as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            );
            if h == INVALID_HANDLE_VALUE {
                return None;
            }
            let q = STORAGE_PROPERTY_QUERY {
                PropertyId: StorageDeviceSeekPenaltyProperty,
                QueryType: PropertyStandardQuery,
                AdditionalParameters: [0],
            };
            let mut d: DEVICE_SEEK_PENALTY_DESCRIPTOR = std::mem::zeroed();
            let mut got = 0u32;
            let ok = DeviceIoControl(
                h,
                IOCTL_STORAGE_QUERY_PROPERTY,
                &q as *const _ as *const _,
                std::mem::size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                &mut d as *mut _ as *mut _,
                std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
                &mut got,
                std::ptr::null_mut(),
            );
            CloseHandle(h);
            if ok == 0 || (got as usize) < std::mem::size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() {
                return None;
            }
            Some(d.IncursSeekPenalty)
        }
    }

    /// Time since the last keyboard or mouse input in this session.
    pub fn since_input() -> Option<Duration> {
        use windows_sys::Win32::System::SystemInformation::GetTickCount;
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
        let mut li = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        // SAFETY: `li` is a valid LASTINPUTINFO with its size set, as the call requires.
        if unsafe { GetLastInputInfo(&mut li) } == 0 {
            return None;
        }
        // Both are milliseconds since boot, wrapping every 49.7 days.
        let now = unsafe { GetTickCount() };
        Some(Duration::from_millis(now.wrapping_sub(li.dwTime) as u64))
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::linux::*;
    use std::path::Path;

    const MOUNTINFO: &str = "\
22 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw
30 22 8:17 / /mnt/data rw,relatime shared:2 - ext4 /dev/sdb1 rw
31 22 0:45 / /home rw,relatime shared:3 - btrfs /dev/nvme0n1p3 rw
32 22 0:50 / /mnt/my\\040disk rw - ext4 /dev/sdc rw
33 22 0:51 / /proc rw - proc proc rw
";

    #[test]
    fn cpu_ticks_move_forward_with_idle_within_all() {
        let (i0, t0) = super::cpu_ticks().unwrap();
        // Busy for a while, so that some ticks pass.
        let end = std::time::Instant::now() + std::time::Duration::from_millis(50);
        let mut x = 0u64;
        while std::time::Instant::now() < end {
            x = x.wrapping_add(1);
        }
        assert!(x > 0);
        let (i1, t1) = super::cpu_ticks().unwrap();
        assert!(i0 <= t0 && i1 <= t1);
        assert!(t1 > t0 && i1 >= i0);
    }

    #[test]
    fn device_of_picks_the_longest_mount() {
        let d = |p: &str| device_of(&oskit::mounts::parse(MOUNTINFO.as_bytes()), Path::new(p));
        assert_eq!(d("/usr/bin").as_deref(), Some("sda2"));
        assert_eq!(d("/mnt/data/x").as_deref(), Some("sdb1"));
        assert_eq!(d("/mnt/database").as_deref(), Some("sda2"));
        assert_eq!(d("/home/u").as_deref(), Some("nvme0n1p3"));
        assert_eq!(d("/mnt/my disk/a").as_deref(), Some("sdc"));
        assert_eq!(d("/proc/1").as_deref(), Some("0:51"));
    }

    /// A fake /sys: sda (turning) with partition sda1, nvme0n1 (not), dm-0 over sda1 and
    /// nvme0n1p1, dm-1 over nvme0n1p1 only, and a loop device.
    fn fake_sys() -> testkit::TempDir {
        use std::fs;
        use std::os::unix::fs::symlink;
        let t = testkit::TempDir::new();
        let s = t.path();
        let devs = s.join("devices/virtual/block");
        let disk = |name: &str, rot: &str| {
            let d = devs.join(name);
            fs::create_dir_all(d.join("queue")).unwrap();
            fs::write(d.join("queue/rotational"), rot).unwrap();
            d
        };
        let part = |disk: &Path, name: &str| {
            let p = disk.join(name);
            fs::create_dir_all(&p).unwrap();
            fs::write(p.join("partition"), "1").unwrap();
            p
        };
        let sda = disk("sda", "1\n");
        let sda1 = part(&sda, "sda1");
        let nvme = disk("nvme0n1", "0\n");
        let nvme1 = part(&nvme, "nvme0n1p1");
        let dm0 = disk("dm-0", "0\n");
        fs::create_dir_all(dm0.join("slaves")).unwrap();
        symlink(&sda1, dm0.join("slaves/sda1")).unwrap();
        symlink(&nvme1, dm0.join("slaves/nvme0n1p1")).unwrap();
        let dm1 = disk("dm-1", "1\n");
        fs::create_dir_all(dm1.join("slaves")).unwrap();
        symlink(&nvme1, dm1.join("slaves/nvme0n1p1")).unwrap();
        disk("loop0", "1\n");
        disk("vda", "1\n");
        let class = s.join("class/block");
        fs::create_dir_all(&class).unwrap();
        fs::create_dir_all(s.join("dev/block")).unwrap();
        for (n, target) in [
            ("sda", sda.clone()),
            ("sda1", sda1.clone()),
            ("nvme0n1", nvme.clone()),
            ("nvme0n1p1", nvme1),
            ("dm-0", dm0),
            ("dm-1", dm1),
            ("loop0", devs.join("loop0")),
            ("vda", devs.join("vda")),
        ] {
            symlink(&target, class.join(n)).unwrap();
        }
        symlink(&sda1, s.join("dev/block/8:1")).unwrap();
        t
    }

    #[test]
    fn rotational_reads_the_whole_disk_and_what_is_beneath() {
        let t = fake_sys();
        let r = |d: &str| rotational(t.path(), d);
        assert_eq!(r("sda"), Some(true));
        assert_eq!(r("sda1"), Some(true));
        assert_eq!(r("8:1"), Some(true));
        assert_eq!(r("nvme0n1p1"), Some(false));
        // Device mapper: the disks beneath decide, not its own flag.
        assert_eq!(r("dm-0"), Some(true));
        assert_eq!(r("dm-1"), Some(false));
        assert_eq!(r("loop0"), None);
        assert_eq!(r("vda"), None);
        assert_eq!(r("0:45"), None);
        assert_eq!(r("sdz"), None);
        assert_eq!(disk_of(t.path(), "sda1").as_deref(), Some("sda"));
    }

    /// The calling thread only: nice 10 and best-effort I/O level 7; other threads keep theirs.
    #[test]
    fn lowering_changes_only_the_calling_thread() {
        let get = || unsafe {
            let tid = libc::gettid();
            let nice = libc::getpriority(libc::PRIO_PROCESS, tid as libc::id_t);
            let io = libc::syscall(libc::SYS_ioprio_get, 1 as libc::c_long, tid as libc::c_long);
            (nice, io)
        };
        let before = get();
        let after = std::thread::spawn(move || {
            super::lower_this_thread(false);
            get()
        })
        .join()
        .unwrap();
        assert_eq!(after.0, before.0.max(10));
        assert_eq!(after.1, (2 << 13) | 7);
        assert_eq!(get(), before);
    }

    #[test]
    fn ios_sums_reads_and_writes_of_the_named_disks() {
        let stats = "   8       0 sda 100 0 0 0 50 0 0 0 0 0 0
   8       1 sda1 90 0 0 0 40 0 0 0 0 0 0
 259       0 nvme0n1 7 0 0 0 3 0 0 0 0 0 0
";
        assert_eq!(ios(stats, &["sda".into()]), 150);
        assert_eq!(ios(stats, &["sda".into(), "nvme0n1".into()]), 160);
        assert_eq!(ios(stats, &[]), 0);
    }
}
