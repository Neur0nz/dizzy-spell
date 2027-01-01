//! The person's folders: home, settings, data and caches.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

type Var<'a> = &'a dyn Fn(&str) -> Option<OsString>;

const ENV: Var = &|k| std::env::var_os(k);

/// The person's home folder: `HOME`, else `USERPROFILE`. On Windows too, where a shell such
/// as Git Bash sets `HOME`: the app has indexed that folder there since before places, and an
/// upgrade must find the index saved for it.
pub fn home() -> Option<PathBuf> {
    home_from(ENV)
}

/// Where programs keep the person's settings: `$XDG_CONFIG_HOME` or `~/.config`, on Windows
/// `%APPDATA%`.
pub fn config() -> Option<PathBuf> {
    match cfg!(windows) {
        true => std::env::var_os("APPDATA").map(PathBuf::from),
        false => xdg_config(),
    }
}

/// `$XDG_CONFIG_HOME` or `~/.config`, on Windows too: for the programs that look there on
/// every system.
pub fn xdg_config() -> Option<PathBuf> {
    xdg(ENV, "XDG_CONFIG_HOME", ".config")
}

/// Where programs keep the person's data: `$XDG_DATA_HOME` or `~/.local/share`, on Windows
/// `%LOCALAPPDATA%`.
pub fn data() -> Option<PathBuf> {
    match cfg!(windows) {
        true => std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
        false => xdg(ENV, "XDG_DATA_HOME", ".local/share"),
    }
}

/// Every folder a freedesktop system keeps programs' data in, the person's own (`data`) first.
pub fn all_data() -> Vec<PathBuf> {
    let dirs = std::env::var_os("XDG_DATA_DIRS").filter(|v| !v.is_empty());
    let dirs = dirs.unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    let dirs = std::env::split_paths(&dirs).filter(|d| d.is_absolute());
    data().into_iter().chain(dirs).collect()
}

/// Where programs keep what they can make again on a freedesktop system: `$XDG_CACHE_HOME` or
/// `~/.cache`.
pub fn xdg_cache() -> Option<PathBuf> {
    xdg(ENV, "XDG_CACHE_HOME", ".cache")
}

/// The folder beside the program that makes it portable: with one there, the app keeps its
/// settings, index and history in it, and nothing in the person's own folders.
pub const PORTABLE: &str = "dizzy-spell-data";

/// Where the app keeps its settings: `dizzy-spell` in `config`, or the portable folder's.
pub fn app_settings() -> Option<PathBuf> {
    match portable() {
        Some(p) => Some(p.settings.clone()),
        None => Some(config()?.join("dizzy-spell")),
    }
}

/// Where the app keeps its index and history: `dizzy-spell` in `data`, or the portable
/// folder's for this computer.
pub fn app_data() -> Option<PathBuf> {
    match portable() {
        Some(p) => Some(p.data.clone()),
        None => Some(data()?.join("dizzy-spell")),
    }
}

/// The folders of a portable copy.
#[derive(Debug, PartialEq, Eq)]
pub struct Portable {
    /// The person's settings, the same on every computer.
    settings: PathBuf,
    /// What is this computer's alone: two of them may run one copy from a share, and the
    /// `C:\Users` of one is not that of the other.
    data: PathBuf,
}

/// The folders this copy keeps its files in when it is a portable one, looked for once.
pub fn portable() -> Option<&'static Portable> {
    static FOUND: OnceLock<Option<Portable>> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            if cfg!(target_os = "android") {
                return None;
            }
            let folder = portable_folder(&std::env::current_exe().ok()?)?;
            Some(portable_in(&folder, &user(), &computer()))
        })
        .as_ref()
}

/// The portable folder of the program `exe`. In the installer's layout the program is in
/// `current`, which every update replaces whole: there it is beside `current`.
fn portable_folder(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    let installed = dir
        .parent()
        .filter(|up| dir.ends_with("current") && up.join("Update.exe").is_file());
    let folder = installed.unwrap_or(dir).join(PORTABLE);
    folder.is_dir().then_some(folder)
}

fn portable_in(folder: &Path, user: &str, computer: &str) -> Portable {
    let own = folder.join(file_name(user));
    Portable {
        settings: own.join("settings"),
        data: own.join(file_name(&format!("on-{computer}"))),
    }
}

/// How the name of a folder with an index begins on a share, where others keep theirs too.
const SHARED_INDEX: &str = "dizzy-spell-index-";

/// The name of the folder of this person's index, from this computer, on a share.
pub fn index_folder_on_share() -> String {
    format!(
        "{SHARED_INDEX}{}",
        file_name(&format!("{}-{}", computer(), user()))
    )
}

/// Whether a folder of this name holds what a copy of the app keeps, here or on another
/// computer. None indexes those: two on one share would each save what the other's saving
/// changed, and never come to rest.
pub fn is_kept_by_a_copy(name: &[u8]) -> bool {
    let begins = name.get(..SHARED_INDEX.len());
    begins.is_some_and(|b| b.eq_ignore_ascii_case(SHARED_INDEX.as_bytes()))
        || name.eq_ignore_ascii_case(PORTABLE.as_bytes())
}

fn user() -> String {
    let named = ["USERNAME", "USER", "LOGNAME"].into_iter().find_map(ENV);
    named.map_or_else(|| "user".into(), |n| n.to_string_lossy().into_owned())
}

/// This computer's name. On Linux many are called `fedora` or `localhost`, and some are named by
/// the network they are on, so there it is the name set for it, with a number made from the
/// system's own ID (which is not to be shown as it is).
fn computer() -> String {
    if cfg!(windows) {
        let named = ENV("COMPUTERNAME").map(|n| n.to_string_lossy().into_owned());
        return named.unwrap_or_else(|| "computer".into());
    }
    let read = |f| std::fs::read_to_string(f).ok();
    let id = read("/etc/machine-id").or_else(|| read("/var/lib/dbus/machine-id"));
    let id = id.filter(|id| !id.trim().is_empty());
    let name = read("/etc/hostname")
        .or_else(|| read("/proc/sys/kernel/hostname").filter(|_| id.is_none()))
        .unwrap_or_else(|| "computer".into());
    match id {
        Some(id) => format!(
            "{}-{:08x}",
            name.trim(),
            crate::fnv1a(id.trim().bytes()) as u32
        ),
        None => name,
    }
}

/// `name` as the name of a file on any system: what one of them refuses becomes `_`.
fn file_name(name: &str) -> String {
    let refused = |c: char| c.is_control() || r#"\/:*?"<>|."#.contains(c);
    name.trim().replace(refused, "_")
}

fn home_from(var: Var) -> Option<PathBuf> {
    let mut found = ["HOME", "USERPROFILE"].into_iter().filter_map(var);
    found.find_map(absolute)
}

/// The folder `key` names, else `below` in the home folder.
fn xdg(var: Var, key: &str, below: &str) -> Option<PathBuf> {
    let set = var(key).and_then(absolute);
    set.or_else(|| Some(home_from(var)?.join(below)))
}

/// The XDG specification has a value that is not a whole path ignored.
fn absolute(v: OsString) -> Option<PathBuf> {
    Some(PathBuf::from(v)).filter(|p| p.is_absolute())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_come_from_whole_paths_only() {
        let at = |p: &str| match cfg!(windows) {
            true => format!("C:{p}"),
            false => p.to_string(),
        };
        let (me, other, set) = (&*at("/me"), &*at("/other"), &*at("/set"));
        // HOME, USERPROFILE, XDG_DATA_HOME; the home folder and the data folder below it.
        for (home, profile, xdg_data, want_home, want_data) in [
            (me, "", "", Some(me), Some(at("/me/share"))),
            (me, other, "", Some(me), Some(at("/me/share"))),
            ("", other, "", Some(other), Some(at("/other/share"))),
            ("me", other, "", Some(other), Some(at("/other/share"))),
            (me, "", set, Some(me), Some(set.to_string())),
            (me, "", "set", Some(me), Some(at("/me/share"))),
            ("", "", set, None, Some(set.to_string())),
            ("", "", "", None, None),
        ] {
            let var = |k: &str| {
                let v = match k {
                    "HOME" => home,
                    "USERPROFILE" => profile,
                    _ => xdg_data,
                };
                Some(OsString::from(v))
            };
            assert_eq!(home_from(&var), want_home.map(PathBuf::from));
            let data = xdg(&var, "XDG_DATA_HOME", "share");
            assert_eq!(data, want_data.map(PathBuf::from));
        }
        assert_eq!(home_from(&|_| None), None);
    }

    #[test]
    fn a_portable_copy_has_its_folder_beside_the_program() {
        let base = testkit::TempDir::new();
        let exe = base.join("dizzy-spell");
        assert_eq!(portable_folder(&exe), None);
        std::fs::create_dir(base.join(PORTABLE)).unwrap();
        assert_eq!(portable_folder(&exe), Some(base.join(PORTABLE)));
        // An update replaces `current`, so a folder in it does not count.
        let current = base.join("current");
        std::fs::create_dir_all(current.join(PORTABLE)).unwrap();
        let exe = current.join("dizzy-spell");
        assert_eq!(portable_folder(&exe), Some(current.join(PORTABLE)));
        std::fs::write(base.join("Update.exe"), b"").unwrap();
        assert_eq!(portable_folder(&exe), Some(base.join(PORTABLE)));
    }

    #[test]
    fn computers_share_settings_and_nothing_else() {
        let on = |user, computer| portable_in(Path::new("/p"), user, computer);
        let (a, b) = (on("me", "desk\n"), on("me", "laptop"));
        assert_eq!(a.settings, b.settings);
        assert_ne!(a.data, b.data);
        assert_ne!(a.settings, on("you", "desk").settings);
        // No name leads out of the folder, nor to the settings.
        assert_eq!(on("..", "../x").data, Path::new("/p/__/on-___x"));
        assert_ne!(on("me", "settings").data, a.settings);
        assert!(is_kept_by_a_copy(index_folder_on_share().as_bytes()));
        assert!(!is_kept_by_a_copy(b"dizzy-spell-index"));
    }
}
