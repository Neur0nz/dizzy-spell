//! Start with the computer: the program starts in the tray (`--background`) when the user
//! signs in. The system keeps the choice, not the app's settings, so that an installer, the
//! system's own startup list and this switch all see one answer.
//!
//! - **Windows**: a value in the user's `Run` key (no admin). Task Manager's Startup page can
//!   turn it off without removing it, in `StartupApproved\Run`: that counts as off, and turning
//!   it on here clears it.
//! - **Linux**: a desktop entry in `$XDG_CONFIG_HOME/autostart`, which every desktop that
//!   follows the freedesktop autostart spec starts.
//! - Elsewhere (Android, macOS): not offered.

/// The flag a start at sign-in passes: into the tray, no window.
pub const FLAG: &str = "--background";

/// Whether the program starts at sign-in; `None` where it cannot be offered.
pub fn state() -> Option<bool> {
    imp::state()
}

/// Start at sign-in, or stop. `Err` says why it could not.
pub fn set(on: bool) -> Result<(), String> {
    imp::set(on)
}

/// What the switch is called here.
pub fn label() -> &'static str {
    if cfg!(windows) {
        "Start with Windows"
    } else {
        "Start when you sign in"
    }
}

#[cfg(windows)]
mod imp {
    use crate::win::{reg, ERROR_FILE_NOT_FOUND};
    use windows_sys::Win32::System::Registry::{
        RegDeleteKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_SZ,
    };

    const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const APPROVED: &str =
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    const NAME: &str = "Dizzy Spell";

    /// Take our value out of `key`, where it may not be.
    fn delete(key: &str) -> Result<(), u32> {
        let (key, name) = (oskit::wide(key), oskit::wide(NAME));
        // SAFETY: NUL-ended strings.
        match unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) } {
            0 | ERROR_FILE_NOT_FOUND => Ok(()),
            e => Err(e),
        }
    }

    pub fn state() -> Option<bool> {
        let read = |key, flags| reg::bytes(HKEY_CURRENT_USER, key, NAME, flags);
        let on = read(RUN, RRF_RT_REG_SZ).is_ok();
        // Task Manager writes 12 bytes; an odd first byte means turned off there.
        let off_there = read(APPROVED, RRF_RT_REG_BINARY)
            .ok()
            .and_then(|b| b.first().copied())
            .is_some_and(|b| b & 1 == 1);
        Some(on && !off_there)
    }

    pub fn set(on: bool) -> Result<(), String> {
        let err = |e: u32| std::io::Error::from_raw_os_error(e as i32).to_string();
        // A turn-off from Task Manager would keep a new value from running.
        delete(APPROVED).map_err(err)?;
        if !on {
            return delete(RUN).map_err(err);
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let line = format!("\"{}\" {}", exe.display(), super::FLAG);
        reg::set_text(HKEY_CURRENT_USER, RUN, NAME, REG_SZ, &line).map_err(err)
    }
}

#[cfg(all(unix, not(target_os = "android"), not(target_os = "macos")))]
mod imp {
    use std::path::PathBuf;

    fn file() -> Option<PathBuf> {
        let config = oskit::dirs::config()?;
        Some(config.join("autostart").join("dizzy-spell.desktop"))
    }

    pub fn state() -> Option<bool> {
        let f = file()?;
        let text = std::fs::read_to_string(f).unwrap_or_default();
        // A desktop entry marked Hidden is one the user turned off in the desktop's settings.
        Some(!text.is_empty() && !text.lines().any(|l| l.trim() == "Hidden=true"))
    }

    pub fn set(on: bool) -> Result<(), String> {
        let f = file().ok_or("no home folder")?;
        if !on {
            return match std::fs::remove_file(&f) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
                _ => Ok(()),
            };
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let text = super::entry(&exe.to_string_lossy());
        if let Some(dir) = f.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(&f, text).map_err(|e| e.to_string())
    }
}

#[cfg(not(any(
    windows,
    all(unix, not(target_os = "android"), not(target_os = "macos"))
)))]
mod imp {
    pub fn state() -> Option<bool> {
        None
    }

    pub fn set(_: bool) -> Result<(), String> {
        Err("not offered here".into())
    }
}

/// The autostart desktop entry that runs `exe` in the background.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn entry(exe: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Dizzy Spell\n\
         Comment=Find any file by name the moment you type it\n\
         Exec={} {FLAG}\nIcon=dizzy-spell\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
        exec_quoted(exe)
    )
}

/// A path as a desktop entry's `Exec` takes one argument: in double quotes, with `"`, `` ` ``,
/// `$` and `\` escaped, and `%` doubled (the field-code escape).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn exec_quoted(path: &str) -> String {
    let mut s = String::from('"');
    for c in path.chars() {
        match c {
            '"' | '`' | '$' | '\\' => {
                s.push('\\');
                s.push(c);
            }
            '%' => s.push_str("%%"),
            c => s.push(c),
        }
    }
    s.push('"');
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_desktop_entry_quotes_the_path_and_starts_in_the_background() {
        assert_eq!(exec_quoted("/opt/dizzy spell"), "\"/opt/dizzy spell\"");
        assert_eq!(exec_quoted(r#"/a"b$c`d\e%f"#), r#""/a\"b\$c\`d\\e%%f""#);
        let e = entry("/home/me/bin/dizzy-spell");
        assert!(e.starts_with("[Desktop Entry]\n"));
        assert!(e.contains("\nExec=\"/home/me/bin/dizzy-spell\" --background\n"));
    }
}
