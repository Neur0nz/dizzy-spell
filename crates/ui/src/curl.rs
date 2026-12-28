//! The system's `curl`, which Windows and nearly every Linux desktop come with: so the app has no
//! network code of its own, and trusts the certificates the system does.

use std::io;
use std::process::{Command, Stdio};

/// `curl`, to be given what to fetch: over https only, silent but for why it failed.
pub fn command() -> Command {
    #[cfg(windows)]
    let mut curl = {
        use std::os::windows::process::CommandExt;
        // Windows' own, not another that the search for programs finds first.
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let mut c = Command::new(std::path::Path::new(&root).join(r"System32\curl.exe"));
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        c
    };
    #[cfg(not(windows))]
    let mut curl = Command::new("curl");
    curl.args(["--fail", "--silent", "--show-error", "--location"])
        .args(["--proto", "=https", "--connect-timeout", "20"]);
    curl
}

/// Why `curl` brought nothing.
#[derive(Debug, PartialEq)]
pub enum Failed {
    /// It is not installed, or does not start: a whole sentence.
    NotRun(String),
    /// What it said of the fetch.
    Said(String),
}

/// Run it: what it wrote.
pub fn run(mut curl: Command) -> Result<String, Failed> {
    let out = curl.stdin(Stdio::null()).output().map_err(|e| {
        Failed::NotRun(match e.kind() {
            io::ErrorKind::NotFound => "This needs the program curl, which is not installed".into(),
            _ => format!("curl does not start: {e}"),
        })
    })?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    Err(Failed::Said(why(&String::from_utf8_lossy(&out.stderr))))
}

/// The reason in what it said: "curl: (6) Could not resolve host: github.com".
fn why(said: &str) -> String {
    let why = said.lines().rfind(|l| !l.trim().is_empty());
    let why = why.map_or("no reason given", |l| l.strip_prefix("curl: ").unwrap_or(l));
    // Its number for it says nothing to a person.
    let words = why.strip_prefix('(').and_then(|w| w.split_once(") "));
    words.map_or(why, |(_, words)| words).trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reason_is_the_last_line_without_the_programs_name_and_number() {
        let said = "curl: (6) Could not resolve host: github.com\n\n";
        assert_eq!(why(said), "Could not resolve host: github.com");
        assert_eq!(why("\n"), "no reason given");
    }

    #[test]
    fn a_curl_that_is_not_there_is_said_to_be_missing() {
        let got = run(Command::new("no-such-curl"));
        assert!(matches!(got, Err(Failed::NotRun(w)) if w.contains("not installed")));
    }
}
