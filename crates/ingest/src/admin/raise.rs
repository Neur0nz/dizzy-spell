//! Raising the user's limit on watched folders (Linux). `pkexec` asks the person, and runs a few
//! lines of shell with administrator rights: not this program, which may lie in a folder where
//! any other program of theirs could have replaced it.

use super::NotDone;
use std::path::Path;
use std::process::{Command, Stdio};

/// Writes the limit `$1` to the file `$2`, which every start of the computer reads, and has the
/// kernel go by it from now on (`$3`): both, or neither.
const SCRIPT: &str = r#"set -e; umask 022; mkdir -p "${2%/*}"
printf '# Set by Dizzy Spell, on a button in its Settings. Delete this file to go back.\nfs.inotify.max_user_watches = %s\n' "$1" > "$2"
printf '%s\n' "$1" > "$3" || { rm -f "$2"; exit 1; }"#;
/// The files are read by name and the last word counts: Ubuntu reads `/etc/sysctl.conf`, where
/// many set a limit of their own, as `99-sysctl.conf`.
const KEPT: &str = "/etc/sysctl.d/zz-dizzy-spell.conf";
const NOW: &str = "/proc/sys/fs/inotify/max_user_watches";

pub(super) fn raise(limit: u64) -> Result<(), NotDone> {
    let mut ask = Command::new("pkexec");
    // Without a desktop that asks, it would ask in the terminal that the app was started from,
    // if any, and wait there unseen.
    ask.arg("--disable-internal-agent");
    run(ask, limit, KEPT.as_ref(), NOW.as_ref())
}

fn run(mut ask: Command, limit: u64, kept: &Path, now: &Path) -> Result<(), NotDone> {
    ask.args(["/bin/sh", "-c", SCRIPT, "sh", &limit.to_string()])
        .args([kept, now])
        .stdin(Stdio::null());
    let out = ask.output().map_err(|e| {
        NotDone::Failed(match e.kind() {
            std::io::ErrorKind::NotFound => {
                "pkexec, which asks for the password, is not installed".into()
            }
            _ => e.to_string(),
        })
    })?;
    match out.status.code() {
        Some(0) => Ok(()),
        // What pkexec says when the person closes its window.
        Some(126) => Err(NotDone::Declined),
        code => {
            let said = String::from_utf8_lossy(&out.stderr);
            let said = said.lines().map(str::trim).find(|l| !l.is_empty());
            let why = said.map_or_else(
                || format!("it ended with {}", code.unwrap_or(-1)),
                |l| {
                    let l = l.strip_prefix("Error executing command as another user: ");
                    l.or(said).unwrap_or_default().trim_end_matches('.').into()
                },
            );
            Err(NotDone::Failed(why))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// Runs what it is given, as pkexec does after a yes.
    fn yes() -> Command {
        Command::new("env")
    }

    #[test]
    fn a_limit_is_set_now_and_for_later() {
        let d = testkit::TempDir::new();
        let (kept, now) = (d.join("sysctl.d/90 a.conf"), d.join("now"));
        fs::write(&now, "8192\n").unwrap();
        assert_eq!(run(yes(), 524_288, &kept, &now), Ok(()));
        assert_eq!(fs::read_to_string(&now).unwrap(), "524288\n");
        let text = fs::read_to_string(&kept).unwrap();
        let set: Vec<&str> = text.lines().filter(|l| !l.starts_with('#')).collect();
        assert_eq!(set, ["fs.inotify.max_user_watches = 524288"]);

        // It cannot be kept: then it is not set either, and mkdir says why, in words that differ
        // between systems (Ubuntu 26.04's names no path).
        fs::write(d.join("file"), "").unwrap();
        let no = run(yes(), 1 << 20, &d.join("file/x.conf"), &now).unwrap_err();
        assert!(
            matches!(&no, NotDone::Failed(why) if why.starts_with("mkdir")),
            "{no:?}"
        );
        assert_eq!(fs::read_to_string(&now).unwrap(), "524288\n");
        // Nor kept where the kernel does not take it.
        let no = run(yes(), 1 << 20, &kept, d.path());
        assert!(matches!(no, Err(NotDone::Failed(_))));
        assert!(!kept.exists());
    }

    #[test]
    fn a_no_is_told_from_a_failure() {
        let answer = |script: &str| {
            let mut c = Command::new("sh");
            c.args(["-c", script]);
            let nowhere = Path::new("/nowhere/at/all");
            run(c, 1, nowhere, nowhere).unwrap_err()
        };
        assert_eq!(answer("exit 126"), NotDone::Declined);
        let said = "Error executing command as another user: No authentication agent found.";
        let why = answer(&format!("echo '{said}' >&2; exit 127"));
        assert_eq!(why, NotDone::Failed("No authentication agent found".into()));
        assert_eq!(answer("exit 3"), NotDone::Failed("it ended with 3".into()));
        let none = Command::new("/nowhere/pkexec");
        let no = run(none, 1, Path::new("/a"), Path::new("/b")).unwrap_err();
        assert!(matches!(no, NotDone::Failed(why) if why.contains("not installed")));
    }
}
