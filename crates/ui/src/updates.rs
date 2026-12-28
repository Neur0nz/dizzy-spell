//! New versions, from GitHub Releases, and the hooks of the Windows installer.
//!
//! Any copy on a computer can be asked whether there is a newer version ("Check for updates" in
//! Settings). One that was not installed by the Setup.exe looks only then, with `curl`, and
//! leaves the download to the person. The Android app has no internet permission, so that
//! whoever lets it read every file can be sure that none leaves the phone: its button opens the
//! newest release in the browser.
//!
//! The rest is for a copy installed by the Setup.exe (Velopack). A bare exe finds no install and
//! does none of it, and elsewhere it is not built in.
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
use std::sync::{Mutex, PoisonError};

/// This program's version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The release feed.
#[cfg_attr(not(windows), allow(dead_code))]
const REPO: &str = "https://github.com/Neur0nz/dizzy-spell";

/// The newest release's page, with its downloads.
pub const NEWEST: &str = "https://github.com/Neur0nz/dizzy-spell/releases/latest";

/// Where looking for a newer version is at.
#[derive(Debug, Clone, Default, PartialEq)]
#[cfg_attr(target_os = "android", allow(dead_code))]
pub enum Check {
    /// Nobody asked, and nothing is waiting.
    #[default]
    Quiet,
    Looking,
    /// This is the newest version.
    Newest,
    /// This version is out, and this copy does not update itself.
    Out(String),
    /// Only a copy that updates itself has these two: the version on its way, and the one
    /// waiting to be applied.
    #[cfg_attr(not(windows), allow(dead_code))]
    Downloading(String),
    #[cfg_attr(not(windows), allow(dead_code))]
    Ready(String),
    /// Why it could not be found out or fetched, as a whole sentence.
    Failed(String),
}

/// What the program's one check is at: the windows show it, whichever of them asked.
static CHECK: Checks = Checks(Mutex::new(At {
    now: Check::Quiet,
    asked: false,
}));

struct Checks(Mutex<At>);

#[derive(Default)]
struct At {
    now: Check,
    /// Somebody asked for the look that runs, and waits for its answer.
    asked: bool,
}

impl Checks {
    fn at(&self) -> std::sync::MutexGuard<'_, At> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> Check {
        self.at().now.clone()
    }

    /// Look with `find`, which is given where to say what it is at. Not once a version waits to
    /// be applied, nor while another look runs, whose answer is then this one's too. What only
    /// the daily look found out is kept to itself, unless there is something to do about it:
    /// that a computer was not online at the time says nothing now.
    fn look(&self, asked: bool, find: impl FnOnce(&dyn Fn(Check)) -> Result<Check, String>) {
        {
            let mut at = self.at();
            match at.now {
                Check::Ready(_) => return,
                Check::Looking | Check::Downloading(_) => {
                    at.asked |= asked;
                    return;
                }
                _ => {}
            }
            *at = At {
                now: Check::Looking,
                asked,
            };
        }
        let found = find(&|now| self.at().now = now).unwrap_or_else(Check::Failed);
        let mut at = self.at();
        at.now = match found {
            Check::Newest | Check::Failed(_) if !at.asked => Check::Quiet,
            found => found,
        };
    }

    /// Settings opens: an answer from an earlier visit may be out of date.
    fn opened(&self) {
        let mut at = self.at();
        if matches!(at.now, Check::Newest | Check::Failed(_)) {
            at.now = Check::Quiet;
        }
    }
}

/// Where looking for a newer version is at.
pub fn check() -> Check {
    CHECK.now()
}

/// Look for a newer version now, because the person asked, and download it where this copy
/// updates itself. Takes as long as that does.
pub fn look() {
    CHECK.look(true, find);
}

/// Settings opens, and shows no answer from its last visit.
pub fn opened() {
    CHECK.opened();
}

/// Whether there is a newer version, for a copy that does not update itself: the newest
/// release's address leads to the page of its tag.
#[cfg(not(target_os = "android"))]
fn find_out() -> Result<Check, String> {
    use crate::curl;
    let mut c = curl::command();
    c.args(["--head", "--max-time", "60"])
        .args(["--output", if cfg!(windows) { "NUL" } else { "/dev/null" }])
        .args(["--write-out", "%{url_effective}", NEWEST]);
    let page = curl::run(c).map_err(|e| match e {
        curl::Failed::NotRun(why) => format!("{why}."),
        curl::Failed::Said(why) => format!("GitHub could not be reached: {why}."),
    })?;
    compared(&page, VERSION).ok_or_else(|| "GitHub names no newest version.".to_string())
}

/// What the page of the newest release's tag (`.../releases/tag/v1.2.3`) means for this `own`
/// version; `None` where that is not a version's page.
#[cfg_attr(target_os = "android", allow(dead_code))]
fn compared(page: &str, own: &str) -> Option<Check> {
    let numbers = |v: &str| -> Option<[u64; 3]> {
        let parts: Result<Vec<u64>, _> = v.split('.').map(str::parse).collect();
        parts.ok()?.try_into().ok()
    };
    let newest = page.trim().rsplit_once("/releases/tag/v")?.1;
    Some(match numbers(newest)? > numbers(own)? {
        true => Check::Out(newest.to_string()),
        false => Check::Newest,
    })
}

/// Whether Velopack's updater started this process after applying an update. Then an update
/// still pending is not applied again at start: applying it failed, and trying again would
/// restart the program over and over.
#[cfg_attr(not(windows), allow(dead_code))]
static RESTARTED: AtomicBool = AtomicBool::new(false);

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
    use super::{path_read, path_with, path_without, Check, CHECK, REPO, RESTARTED};
    use std::sync::atomic::Ordering;
    use std::sync::mpsc::RecvTimeoutError;
    use std::sync::OnceLock;
    use std::time::Duration;
    use velopack::{sources::GithubSource, UpdateCheck, UpdateInfo, UpdateManager, VelopackApp};

    /// How long GitHub may take to say what the newest version is.
    const ANSWER: Duration = Duration::from_secs(60);
    /// How long a download may take from one word of its progress to the next: 5% of a whole
    /// version, or all of the changes since the last one (7 to 10 MB so far).
    const STEP: Duration = Duration::from_secs(30 * 60);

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
                CHECK.look(false, find);
                std::thread::sleep(Duration::from_secs(24 * 3600));
            });
    }

    /// Whether there is a newer version, downloaded by a copy that updates itself; `now` is told
    /// when that starts.
    pub fn find(now: &dyn Fn(Check)) -> Result<Check, String> {
        let Some(m) = manager() else {
            return super::find_out();
        };
        if let Some(waiting) = m.get_update_pending_restart() {
            return Ok(Check::Ready(waiting.Version));
        }
        match newest()? {
            UpdateCheck::NoUpdateAvailable => Ok(Check::Newest),
            UpdateCheck::RemoteIsEmpty => Err("GitHub names no newest version.".into()),
            UpdateCheck::UpdateAvailable(info) => {
                let version = info.TargetFullRelease.Version.clone();
                now(Check::Downloading(version.clone()));
                match download(info) {
                    Ok(()) => Ok(Check::Ready(version)),
                    Err(e) => Err(format!("Version {version} could not be downloaded: {e}.")),
                }
            }
        }
    }

    /// Fetch an update, on a thread that is left behind when nothing comes any more: Velopack
    /// waits without end for that too, and the daily look with it.
    fn download(info: Box<UpdateInfo>) -> Result<(), String> {
        let (step, steps) = std::sync::mpsc::channel();
        let fetch = oskit::spawn("update", move || {
            let m = manager().ok_or("not an installed copy")?;
            m.download_updates(&info, Some(step))
                .map_err(|e| e.to_string())
        });
        loop {
            match steps.recv_timeout(STEP) {
                Ok(_) => {}
                Err(RecvTimeoutError::Timeout) => return Err("nothing comes any more".into()),
                // It ended, and its end of the channel with it.
                Err(RecvTimeoutError::Disconnected) => {
                    return fetch.join().unwrap_or_else(|_| Err("it crashed".into()));
                }
            }
        }
    }

    /// Ask GitHub what the newest version is. Velopack waits without end for an answer, so it
    /// is asked on a thread that is left behind.
    fn newest() -> Result<UpdateCheck, String> {
        let (tell, told) = std::sync::mpsc::channel();
        oskit::spawn("newest", move || {
            let _ = tell.send(manager().map(|m| m.check_for_updates()));
        });
        match told.recv_timeout(ANSWER) {
            Ok(Some(Ok(found))) => Ok(found),
            Ok(Some(Err(e))) => Err(format!("GitHub could not be reached: {e}.")),
            _ => Err("GitHub did not answer within a minute.".into()),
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
    #[cfg(not(target_os = "android"))]
    pub fn find(_: &dyn Fn(super::Check)) -> Result<super::Check, String> {
        super::find_out()
    }
    #[cfg(target_os = "android")]
    pub fn find(_: &dyn Fn(super::Check)) -> Result<super::Check, String> {
        Err("This app has no access to the internet.".into())
    }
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
    fn a_release_is_out_only_when_its_version_is_higher() {
        let page = |v: &str| format!("https://github.com/Neur0nz/dizzy-spell/releases/tag/{v}");
        let than = |v: &str, own| compared(&page(v), own);
        assert_eq!(than("v0.10.0", "0.9.1"), Some(Check::Out("0.10.0".into())));
        assert_eq!(than("v0.9.1", "0.9.1"), Some(Check::Newest));
        // Built from the source of a version still to come.
        assert_eq!(than("v0.9.1", "0.10.0"), Some(Check::Newest));
        for odd in ["0.9.1", "v0.9", "v1.0.0-rc.1", "v"] {
            assert_eq!(than(odd, "0.9.0"), None, "{odd}");
        }
        // No release at all: GitHub leads to the list of them.
        let list = "https://github.com/Neur0nz/dizzy-spell/releases";
        assert_eq!(compared(list, "0.9.0"), None);
        assert!(
            compared(&page("v0.0.1"), VERSION).is_some(),
            "its own version reads"
        );
    }

    #[test]
    fn an_answer_is_shown_to_whoever_asked_and_a_find_to_all() {
        let c = Checks(Mutex::default());
        let after = |asked, found: Result<Check, String>| {
            *c.at() = At::default();
            c.look(asked, |_| found);
            c.now()
        };
        let failed = || Err("no network.".to_string());
        assert_eq!(after(true, Ok(Check::Newest)), Check::Newest);
        assert_eq!(after(true, failed()), Check::Failed("no network.".into()));
        assert_eq!(after(false, Ok(Check::Newest)), Check::Quiet);
        assert_eq!(after(false, failed()), Check::Quiet);
        let ready = || Check::Ready("9.0.0".into());
        assert_eq!(after(false, Ok(ready())), ready());
        // What waits to be applied stays, and nothing looks again.
        c.look(true, |_| panic!("looked again"));
        c.opened();
        assert_eq!(c.now(), ready());
        // An old answer does not.
        assert_eq!(after(true, Ok(Check::Newest)), Check::Newest);
        c.opened();
        assert_eq!(c.now(), Check::Quiet);
    }

    #[test]
    fn one_look_at_a_time_which_says_what_it_is_at() {
        let c = Checks(Mutex::default());
        c.look(true, |now| {
            assert_eq!(c.now(), Check::Looking);
            c.look(true, |_| panic!("a second look"));
            now(Check::Downloading("9.0.0".into()));
            assert_eq!(c.now(), Check::Downloading("9.0.0".into()));
            c.look(false, |_| panic!("a second look"));
            Ok(Check::Ready("9.0.0".into()))
        });
        assert_eq!(c.now(), Check::Ready("9.0.0".into()));
    }

    #[test]
    fn whoever_asks_while_the_daily_look_runs_gets_its_answer() {
        let c = Checks(Mutex::default());
        c.look(false, |_| {
            c.look(true, |_| panic!("a second look"));
            Ok(Check::Newest)
        });
        assert_eq!(c.now(), Check::Newest);
        // The next daily look is nobody's again.
        c.look(false, |_| Err("no network.".into()));
        assert_eq!(c.now(), Check::Quiet);
    }

    /// `cargo test -p dizzy-ui --lib updates:: -- --ignored`.
    #[cfg(not(target_os = "android"))]
    #[test]
    #[ignore = "asks the network"]
    fn github_says_what_the_newest_version_is() {
        let found = find_out();
        assert!(
            matches!(found, Ok(Check::Newest | Check::Out(_))),
            "{found:?}"
        );
    }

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
