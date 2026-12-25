//! The person's folders: home, settings, data and caches.

use std::ffi::OsString;
use std::path::PathBuf;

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
}
