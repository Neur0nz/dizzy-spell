//! What the keys do to an entry, outside the interface.

use crate::args::{write_path, Stop};
use appcore::actions::{Acted, TRASH};
use std::ffi::OsString;
use std::path::Path;
use std::process::{Command, ExitCode};

/// Whether `path` is still there; an app of Windows' menu has no file to look at.
pub fn there(path: &Path) -> Result<(), String> {
    if engine::apps::is_launcher(path) || std::fs::symlink_metadata(path).is_ok() {
        return Ok(());
    }
    Err(format!("{} no longer exists", path.display()))
}

/// Open `path` with the program the system picks for it. Blocks.
pub fn open(path: &Path) -> Acted {
    let done = if engine::apps::is_launcher(path) {
        engine::apps::launch(path).map_err(|e| e.to_string())
    } else {
        opener::open(path).map_err(|e| e.to_string())
    };
    match done {
        Ok(()) => Acted::Opened(path.to_path_buf()),
        Err(e) => Acted::Notice(Some(format!("Could not open: {e}"))),
    }
}

/// Show `path` in the file manager. Blocks.
pub fn reveal(path: &Path) -> Acted {
    match opener::reveal(path) {
        Ok(()) => Acted::Revealed,
        Err(e) => Acted::Notice(Some(format!("Could not show in folder: {e}"))),
    }
}

/// Move `path` to the trash; what no trash can hold stays where it is. Blocks.
pub fn trash(path: &Path) -> Acted {
    match trash::delete(path) {
        Ok(()) => {
            let name = path.file_name().unwrap_or(path.as_os_str());
            let name = name.to_string_lossy();
            Acted::Flash(format!("Moved {name} to the {}", TRASH))
        }
        Err(e) => Acted::Notice(Some(format!("Could not move it to the trash: {e}"))),
    }
}

/// Leave `dir` for the shell to go to before its next prompt, in `file`: what the code of
/// `dizzy init` set `DIZZY_GO` to.
pub fn go(dir: &Path, file: Option<OsString>) -> Result<(), String> {
    let Some(file) = file.filter(|f| !f.is_empty()) else {
        let how =
            "Alt+G needs the shell's help: run dizzy init --install, then open a new terminal";
        return Err(how.into());
    };
    if !dir.is_dir() {
        return Err(format!("{} no longer exists", dir.display()));
    }
    let mut path = Vec::new();
    write_path(&mut path, dir)
        .and_then(|()| std::fs::create_dir_all(Path::new(&file).parent().unwrap_or(dir)))
        .and_then(|()| std::fs::write(&file, path))
        .map_err(|e| format!("Could not tell the shell: {e}"))
}

/// Run the person's editor on `path` and wait for it. `taken`: the output is the shell's to read,
/// as in `$(dizzy)`, and what shows goes to standard error.
pub fn edit(path: &Path, taken: bool) -> Result<(), String> {
    let set = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    let editor = set("VISUAL").or_else(|| set("EDITOR"));
    let mut run = editor_command(editor, path);
    if taken {
        run.stdout(std::io::stderr());
    }
    let name = run.get_program().to_string_lossy().into_owned();
    match run.status() {
        // The shell's own words for a command it cannot run.
        Ok(s) if matches!(s.code(), Some(126 | 127)) => {
            Err("Could not run the editor that $VISUAL or $EDITOR names".into())
        }
        Ok(_) => Ok(()),
        Err(e) => Err(format!("Could not run {name}: {e}")),
    }
}

/// `editor`, which may hold options (`code --wait`), on `path`.
fn editor_command(editor: Option<OsString>, path: &Path) -> Command {
    #[cfg(unix)]
    {
        let mut line = editor.unwrap_or_else(|| "vi".into());
        line.push(" \"$@\"");
        let mut c = Command::new("sh");
        c.arg("-c").arg(line).arg("sh").arg(path);
        c
    }
    #[cfg(not(unix))]
    {
        let editor = editor.unwrap_or_else(|| "notepad".into());
        // A whole path may have spaces in it; anything else is a program and its options.
        let mut words = match Path::new(&editor).is_file() {
            true => vec![editor.to_string_lossy().into_owned()],
            false => words(&editor.to_string_lossy()),
        }
        .into_iter();
        let program = words.next().unwrap_or_default();
        let ends = std::env::var("PATHEXT").unwrap_or_else(|_| ".EXE;.CMD;.BAT".into());
        let folders = std::env::var_os("PATH").unwrap_or_default();
        let found = script(&program, &ends, std::env::split_paths(&folders));
        let mut c = Command::new(found.unwrap_or_else(|| program.into()));
        c.args(words).arg(path);
        c
    }
}

/// The words of a Windows command line; quotes hold one with spaces together.
#[cfg(any(windows, test))]
fn words(line: &str) -> Vec<String> {
    let mut quoted = false;
    let ends = |c: char| {
        quoted ^= c == '"';
        c.is_whitespace() && !quoted
    };
    let words = line.split(ends).map(|w| w.replace('"', ""));
    words.filter(|w| !w.is_empty()).collect()
}

/// The file that Windows' shell runs for `program`, looked for in `folders` with each of the
/// `ends` that a program may leave out: `Command` finds `code.exe` alone, and `code` is a
/// `code.cmd`.
#[cfg(any(windows, test))]
fn script(
    program: &str,
    ends: &str,
    mut folders: impl Iterator<Item = std::path::PathBuf>,
) -> Option<std::path::PathBuf> {
    folders.find_map(|dir| {
        let mut files = ends.split(';').map(|e| dir.join(format!("{program}{e}")));
        files.find(|f| f.is_file())
    })
}

/// Whether this runs on another computer than the terminal's, whose clipboard is not the
/// person's.
pub fn remote() -> bool {
    ["SSH_CONNECTION", "SSH_TTY"]
        .iter()
        .any(|v| std::env::var_os(v).is_some())
}

/// Set in the process that keeps what was copied on Linux, where the clipboard asks the program
/// that copied for the text each time someone pastes, also after `dizzy` has ended.
#[cfg(target_os = "linux")]
const HOLDS: &str = "DIZZY_HOLDS_CLIPBOARD";

/// Put `text` on this computer's clipboard.
#[cfg(target_os = "linux")]
pub fn copy(text: &str) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    if std::env::var_os("DISPLAY").is_none() && std::env::var_os("WAYLAND_DISPLAY").is_none() {
        return Err("there is no desktop".into());
    }
    let mut holder = std::env::current_exe()
        .map(Command::new)
        .and_then(|mut c| {
            c.env(HOLDS, "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                // Closing the terminal ends what runs in its group.
                .process_group(0)
                .spawn()
        })
        .map_err(|e| e.to_string())?;
    if let Some(mut to) = holder.stdin.take() {
        to.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    }
    // It ends at once where there is no clipboard, and stays where there is one.
    let since = Instant::now();
    while since.elapsed() < Duration::from_millis(150) {
        if let Ok(Some(end)) = holder.try_wait() {
            return end.success().then_some(()).ok_or("no clipboard".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // Reap it when something else is copied.
    oskit::spawn("clipboard", move || holder.wait());
    Ok(())
}

#[cfg(not(target_os = "linux"))]
pub fn copy(text: &str) -> Result<(), String> {
    arboard::Clipboard::new()
        .and_then(|mut c| c.set_text(text))
        .map_err(|e| e.to_string())
}

/// In the process `copy` started: hold the clipboard until something else is copied.
pub fn hold_clipboard() -> Option<Result<ExitCode, Stop>> {
    #[cfg(target_os = "linux")]
    if std::env::var_os(HOLDS).is_some() {
        use arboard::SetExtLinux;
        let held = std::io::read_to_string(std::io::stdin())
            .map_err(|e| e.to_string())
            .and_then(|text| {
                let mut c = arboard::Clipboard::new().map_err(|e| e.to_string())?;
                c.set().wait().text(text).map_err(|e| e.to_string())
            });
        return Some(held.map(|()| ExitCode::SUCCESS).map_err(Stop::from));
    }
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_folder_to_go_to_is_left_in_the_shells_file() {
        let dir = testkit::TempDir::new();
        let file = dir.path().join("new/go.7");
        let to = dir.path().join("it's דוחות");
        assert!(go(&to, Some(file.clone().into())).is_err() && !file.exists());
        std::fs::create_dir(&to).unwrap();
        go(&to, Some(file.clone().into())).unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            to.to_str().unwrap()
        );
        assert!(go(&to, None).unwrap_err().contains("dizzy init --install"));
    }

    #[test]
    fn an_editor_keeps_its_options_and_the_path_its_spaces() {
        let out = editor_command(Some("printf '%s|' -n".into()), Path::new("/a b/$c"))
            .output()
            .unwrap();
        assert_eq!(out.stdout, b"-n|/a b/$c|");
    }

    #[test]
    fn an_editor_on_windows_is_found_with_its_options() {
        let line = r#""C:\Program Files\X\x.exe" -n --title="a b""#;
        assert_eq!(
            words(line),
            [r"C:\Program Files\X\x.exe", "-n", "--title=a b"]
        );
        assert_eq!(words("code  --wait"), ["code", "--wait"]);
        let dirs = [testkit::TempDir::new(), testkit::TempDir::new()];
        for name in ["code", "code.CMD"] {
            std::fs::write(dirs[1].path().join(name), "").unwrap();
        }
        let found = |name| script(name, ".EXE;.CMD", dirs.iter().map(|d| d.path().into()));
        assert_eq!(found("code"), Some(dirs[1].path().join("code.CMD")));
        assert_eq!(found("vim"), None);
    }
}
