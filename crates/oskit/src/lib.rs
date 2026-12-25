//! What several crates ask of the operating system, each answered once.

pub mod conf;
pub mod dirs;
pub mod file;
#[cfg(target_os = "linux")]
pub mod mounts;
pub mod path;

use std::path::PathBuf;
use std::sync::{mpsc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// This machine's clock, in Unix seconds.
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// FNV-1a: the same number in every version of the app, so it may be kept in a file. Against
/// a file cut short or settings that changed, not against a person.
pub fn fnv1a(bytes: impl IntoIterator<Item = u8>) -> u64 {
    bytes.into_iter().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

/// The program a shell would run for `name`, given without `.exe`: the first in the folders of
/// `PATH`, or the file itself when `name` is absolute.
pub fn program(name: &str) -> Option<PathBuf> {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(&file))
        .find(|p| p.is_file())
}

/// `std::thread::spawn` with a name for the crash log, `dizzy-` and `name`. A crash in a driver
/// on a thread without one is taken for the driver's own. Linux shows the first 15 bytes.
pub fn spawn<T: Send + 'static>(
    name: &str,
    f: impl FnOnce() -> T + Send + 'static,
) -> JoinHandle<T> {
    let thread = std::thread::Builder::new().name(format!("dizzy-{name}"));
    thread.spawn(f).expect("the system starts a thread")
}

/// Run `f` on a thread of its own and wait for it, but no longer than `limit`: for what may wait
/// on a drive or a share that no longer answers. Whether it ended; if not, it is left behind.
pub fn done_within(limit: Duration, name: &str, f: impl FnOnce() + Send + 'static) -> bool {
    let (running, ended) = mpsc::channel::<()>();
    spawn(name, move || {
        // Dropped as `f` ends, however it does.
        let _running = running;
        f();
    });
    ended.recv_timeout(limit) == Err(mpsc::RecvTimeoutError::Disconnected)
}

/// `m` locked, also after a thread panicked while it held it. For what each holder leaves whole
/// at every step (a value replaced or read, a list added to), so that one thread's panic does
/// not take down every thread that looks after it.
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `s` as Windows calls take it: UTF-16, ended by a zero.
#[cfg(windows)]
pub fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.as_ref().encode_wide().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_thread_has_its_name() {
        let t = super::spawn("x", || std::thread::current().name().map(String::from));
        assert_eq!(t.join().unwrap().as_deref(), Some("dizzy-x"));
    }

    /// What does not end in time is left to end on its own, and what panics has ended.
    #[test]
    fn what_is_waited_for_has_a_limit() {
        use super::{done_within, mpsc, Duration};
        let (hold, held) = mpsc::channel::<()>();
        let stuck = move || {
            let _ = held.recv();
        };
        assert!(!done_within(Duration::from_millis(20), "test", stuck));
        drop(hold);
        let most = Duration::from_secs(20);
        assert!(done_within(most, "test", || ()));
        assert!(done_within(most, "test", || panic!("as a test")));
    }

    #[test]
    fn a_program_is_found_by_name_or_path() {
        let name = if cfg!(windows) { "cmd" } else { "sh" };
        let found = super::program(name).unwrap();
        assert!(found.is_absolute() && found.is_file());
        let path = found.with_extension("");
        assert_eq!(super::program(path.to_str().unwrap()), Some(found));
        assert_eq!(super::program("no such program"), None);
    }

    /// The published test values: saved files hold these numbers.
    #[test]
    fn fnv1a_is_the_published_one() {
        assert_eq!(super::fnv1a([]), 0xcbf2_9ce4_8422_2325);
        assert_eq!(super::fnv1a(*b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(super::fnv1a(*b"foobar"), 0x8594_4171_f739_67e8);
    }
}
