//! A copy installed by the Setup.exe (Velopack, Windows): the installer's hooks and updates
//! from GitHub Releases. A bare exe finds no install, so all of this does nothing there, and
//! nothing at all is built in elsewhere.
//!
//! - **Install**: starts with Windows (`autostart`) and puts its folder (`...\current`, the
//!   same through every update) on the user's PATH, so `dizzy` works in a new terminal.
//! - **Uninstall**: undoes both, and takes `dz` out of the shells' startup files.
//! - **Updates**: checked at start and then once a day, downloaded in the background, and
//!   applied when the program quits or next starts. "Restart now" in Settings quits as the
//!   tray menu does (the index is saved first), then the updater applies the update and starts
//!   the full window again.
//!
//! Applying at start waits until this copy knows it is the only one (`apply_at_start`, after
//! the single-instance check): a second launch, such as a Start menu click while the tray copy
//! runs, hands its request to that copy and must not apply an update under it. So Velopack's
//! own apply at start is off.

use std::sync::atomic::AtomicBool;
use std::sync::Mutex;

/// The release feed.
#[cfg_attr(not(windows), allow(dead_code))]
const REPO: &str = "https://github.com/Neur0nz/dizzy-spell";

/// The version downloaded and waiting to be applied.
static READY: Mutex<Option<String>> = Mutex::new(None);

/// Whether Velopack's updater started this process after applying an update. Then an update
/// still pending is not applied again at start: applying it failed, and trying again would
/// restart the program over and over.
#[cfg_attr(not(windows), allow(dead_code))]
static RESTARTED: AtomicBool = AtomicBool::new(false);

/// The version waiting to be applied, if one is.
pub fn ready() -> Option<String> {
    READY.lock().ok()?.clone()
}

/// At quit: hand a waiting update to the updater, which applies it once this process is gone,
/// without a window, and then starts the program again if `restart`. Whether it took one:
/// nothing waiting is the usual answer, and at quit there is no one left to tell why not.
pub fn apply_on_quit(restart: bool) -> bool {
    installed() && hand_over(restart).is_ok()
}

/// The user's PATH as `read` has it, empty when there is none yet (`ERROR_FILE_NOT_FOUND`). Any
/// other failure stops the change, since writing then would replace a PATH that could not be
/// read with our folder alone.
#[cfg_attr(not(windows), allow(dead_code))]
fn path_read(read: Result<String, u32>) -> Result<String, String> {
    const ERROR_FILE_NOT_FOUND: u32 = 2;
    match read {
        Err(ERROR_FILE_NOT_FOUND) => Ok(String::new()),
        read => read.map_err(|e| format!("reading PATH: error {e}")),
    }
}

/// `path` (a `;`-separated PATH value) with `dir` at its end, or `None` when it is there.
#[cfg_attr(not(windows), allow(dead_code))]
fn path_with(path: &str, dir: &str) -> Option<String> {
    if path.split(';').any(|p| same_dir(p, dir)) {
        return None;
    }
    let path = path.trim_end_matches(';');
    Some(if path.is_empty() {
        dir.to_string()
    } else {
        format!("{path};{dir}")
    })
}

/// `path` without `dir`, or `None` when it was not there.
#[cfg_attr(not(windows), allow(dead_code))]
fn path_without(path: &str, dir: &str) -> Option<String> {
    let kept: Vec<&str> = path.split(';').filter(|p| !same_dir(p, dir)).collect();
    if kept.len() == path.split(';').count() {
        return None;
    }
    Some(kept.join(";"))
}

/// Windows paths compare without case, and with or without a last `\`.
fn same_dir(a: &str, b: &str) -> bool {
    let t = |s: &str| s.trim().trim_end_matches(['\\', '/']).to_lowercase();
    !a.trim().is_empty() && t(a) == t(b)
}

#[cfg(windows)]
pub use imp::*;

#[cfg(windows)]
mod imp {
    use super::{path_read, path_with, path_without, READY, REPO, RESTARTED};
    use std::sync::atomic::Ordering;
    use std::sync::OnceLock;
    use std::time::Duration;
    use velopack::{sources::GithubSource, UpdateCheck, UpdateManager, VelopackApp};

    /// Run first in `main`: an installer's hook runs here and the process exits. An update
    /// downloaded earlier is not applied here, before the single-instance check, but by
    /// `apply_at_start` after it.
    pub fn startup() {
        // Read before `run`, which clears it.
        RESTARTED.store(
            std::env::var_os("VELOPACK_RESTART").is_some(),
            Ordering::Relaxed,
        );
        VelopackApp::build()
            .set_auto_apply_on_startup(false)
            .on_after_install_fast_callback(|_| {
                let _ = crate::autostart::set(true);
                if let Some(dir) = own_dir() {
                    let _ = user_path(|p| path_with(p, &dir));
                }
            })
            .on_before_uninstall_fast_callback(|_| {
                let _ = crate::autostart::set(false);
                if let Some(dir) = own_dir() {
                    let _ = user_path(|p| path_without(p, &dir));
                }
                shells_off();
            })
            .run();
    }

    /// Whether this copy was installed by the Setup.exe (and so updates itself). Found once:
    /// Settings asks on every view.
    pub fn installed() -> bool {
        static INSTALLED: OnceLock<bool> = OnceLock::new();
        *INSTALLED.get_or_init(|| manager().is_some())
    }

    fn manager() -> Option<UpdateManager> {
        UpdateManager::new(GithubSource::new(REPO, None, false), None, None).ok()
    }

    /// Look for an update now and then once a day, on a thread of its own, and download it.
    pub fn spawn_checks() {
        if !installed() {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("dizzy-updates".into())
            .spawn(|| loop {
                check_once();
                std::thread::sleep(Duration::from_secs(24 * 3600));
            });
    }

    fn check_once() {
        let Some(m) = manager() else { return };
        if let Some(waiting) = m.get_update_pending_restart() {
            *READY.lock().unwrap() = Some(waiting.Version.clone());
            return;
        }
        // Errors (offline, the feed's rate limit) only mean trying again tomorrow.
        if let Ok(UpdateCheck::UpdateAvailable(info)) = m.check_for_updates() {
            if m.download_updates(&info, None).is_ok() {
                *READY.lock().unwrap() = Some(info.TargetFullRelease.Version.clone());
            }
        }
    }

    /// Run once this copy knows it is the only one, before anything of the window starts:
    /// apply an update downloaded earlier and start again with the same arguments (into the
    /// tray when it was started into the tray). Returns when there is none, or it cannot.
    ///
    /// A copy that was stopping as this one started handed its update over itself; the
    /// updater applies one update at a time.
    pub fn apply_at_start() {
        if !installed() || RESTARTED.load(Ordering::Relaxed) {
            return;
        }
        let Some(m) = manager() else { return };
        let Some(asset) = m.get_update_pending_restart() else {
            return;
        };
        let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
        if m.wait_exit_then_apply_updates(&asset, true, true, args)
            .is_ok()
        {
            // A copy started meanwhile waits for this one to go, instead of handing it a
            // request that would be lost.
            crate::desk::stopping();
            // Nothing to save yet: the engine has not started.
            std::process::exit(0);
        }
    }

    /// Hand the waiting update to the updater, which applies it once this process is gone,
    /// without a window; with `restart` it then starts the program again, with its full
    /// window. The caller quits as usual (`Shell::quit`), within the updater's minute. Starts
    /// another program: call it off the interface thread.
    pub fn hand_over(restart: bool) -> Result<(), String> {
        let m = manager().ok_or("not an installed copy")?;
        let asset = m
            .get_update_pending_restart()
            .ok_or("no update is waiting")?;
        m.wait_exit_then_apply_updates(&asset, true, restart, Vec::<String>::new())
            .map_err(|e| e.to_string())
    }

    fn own_dir() -> Option<String> {
        let exe = std::env::current_exe().ok()?;
        Some(exe.parent()?.to_string_lossy().into_owned())
    }

    /// Take `dz` out of the shells, with the `dizzy` beside this program.
    fn shells_off() {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let Some(dizzy) = std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(|d| d.join("dizzy.exe")))
            .filter(|d| d.is_file())
        else {
            return;
        };
        let _ = std::process::Command::new(dizzy)
            .args(["init", "--uninstall"])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }

    /// Change the user's PATH (`HKCU\Environment`, kept unexpanded) with `edit`, which says
    /// `None` for no change, and tell running programs the environment changed.
    fn user_path(edit: impl FnOnce(&str) -> Option<String>) -> Result<(), String> {
        use crate::win::reg;
        use windows_sys::Win32::Foundation::{LPARAM, WPARAM};
        use windows_sys::Win32::System::Registry::{
            HKEY_CURRENT_USER, REG_EXPAND_SZ, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            SendMessageTimeoutW, HWND_BROADCAST, SMTO_ABORTIFHUNG, WM_SETTINGCHANGE,
        };
        const KEY: &str = "Environment";
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
        let old = path_read(reg::text(HKEY_CURRENT_USER, KEY, "Path", flags))?;
        let Some(new) = edit(&old) else {
            return Ok(());
        };
        reg::set_text(HKEY_CURRENT_USER, KEY, "Path", REG_EXPAND_SZ, &new)
            .map_err(|e| format!("writing PATH: error {e}"))?;
        let changed = oskit::wide(KEY);
        let mut result = 0usize;
        // SAFETY: `changed` outlives the call; a hung window is skipped after 2 s.
        unsafe {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                0 as WPARAM,
                changed.as_ptr() as LPARAM,
                SMTO_ABORTIFHUNG,
                2000,
                &mut result,
            );
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn startup() {}
    pub fn installed() -> bool {
        false
    }
    pub fn spawn_checks() {}
    pub fn apply_at_start() {}
    pub fn hand_over(_restart: bool) -> Result<(), String> {
        Err("updates come with the installer, on Windows".into())
    }
}

#[cfg(not(windows))]
pub use imp::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folder_joins_the_path_once() {
        let d = r"C:\Users\me\AppData\Local\DizzySpell\current";
        assert_eq!(path_with("", d).as_deref(), Some(d));
        assert_eq!(
            path_with(r"C:\a;%USERPROFILE%\b;", d),
            Some(format!(r"C:\a;%USERPROFILE%\b;{d}"))
        );
        let up = r"c:\users\ME\appdata\local\dizzyspell\current\";
        assert_eq!(path_with(&format!(r"C:\a;{up}"), d), None);
    }

    #[test]
    fn only_a_missing_path_reads_as_empty() {
        assert_eq!(path_read(Ok("a;b".into())), Ok("a;b".into()));
        assert_eq!(path_read(Err(2)), Ok(String::new()));
        // Access denied, an unexpected type, more data: never "no PATH", which would be
        // replaced by our folder alone.
        for e in [5, 1630, 234] {
            assert!(path_read(Err(e)).is_err(), "{e}");
        }
    }

    #[test]
    fn the_folder_leaves_the_path_and_nothing_else_does() {
        let d = r"C:\x\current";
        assert_eq!(
            path_without(r"C:\a;C:\X\Current\;%B%", d).as_deref(),
            Some(r"C:\a;%B%")
        );
        assert_eq!(path_without(r"C:\a;%B%", d), None);
        assert_eq!(path_without(d, d).as_deref(), Some(""));
    }
}
