//! What the commands share in reading their words.

use std::ffi::{OsStr, OsString};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

/// Why a command ends before it has done anything.
#[derive(Debug, PartialEq, Eq)]
pub enum Stop {
    /// Its help or the version was asked for: to standard output, and no failure.
    Say(String),
    /// It cannot do what was asked: to standard error.
    Refuse(String),
}

impl From<String> for Stop {
    fn from(why: String) -> Stop {
        Stop::Refuse(why)
    }
}

impl From<&str> for Stop {
    fn from(why: &str) -> Stop {
        Stop::Refuse(why.into())
    }
}

impl Stop {
    pub fn end(self) -> ExitCode {
        match self {
            Stop::Say(text) => {
                let _ = writeln!(io::stdout(), "{}", text.trim_end());
                ExitCode::SUCCESS
            }
            Stop::Refuse(why) => {
                eprintln!("dizzy: {why}");
                ExitCode::from(2)
            }
        }
    }
}

/// `word`, if it is one of the command's own words and not an option it does not have.
pub fn plain(word: &OsStr) -> Result<&OsStr, Stop> {
    let shown = word.to_string_lossy();
    if shown.starts_with('-') && shown != "-" {
        return Err(Stop::Refuse(format!(
            "no option {shown}; put -- before words that start with -"
        )));
    }
    Ok(word)
}

/// The words of a command that takes no options but `-h`, whose help is `help`.
pub fn words<'a>(args: &'a [OsString], help: &str) -> Result<Vec<&'a OsStr>, Stop> {
    let mut words = Vec::new();
    let mut it = args.iter();
    while let Some(w) = it.next() {
        match w.to_str() {
            Some("-h" | "--help") => return Err(Stop::Say(help.into())),
            Some("--") => words.extend(it.by_ref().map(OsString::as_os_str)),
            _ => words.push(plain(w)?),
        }
    }
    Ok(words)
}

/// The whole path of `p`, taken from the current folder.
pub fn absolute(p: &OsStr) -> PathBuf {
    // An absolute path replaces what it is joined to.
    std::env::current_dir().unwrap_or_default().join(p)
}

/// Print a path as another program can open it: on Unix its own bytes, whatever they are.
pub fn write_path(out: &mut impl Write, path: &Path) -> io::Result<()> {
    if cfg!(unix) {
        out.write_all(path.as_os_str().as_encoded_bytes())
    } else {
        write!(out, "{}", path.display())
    }
}
