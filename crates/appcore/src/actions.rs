//! What can be done to an entry, what came of it, and what the history keeps about it.

use std::path::{Path, PathBuf};

use engine::{Engine, Use};

/// What a row action does once the engine confirmed the entry still exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Open,
    /// Start it with administrator rights, which Windows asks for.
    RunAsAdmin,
    Reveal,
    Copy,
    CopyName,
    /// Choose the program to open it with.
    OpenWith,
    /// Send it to another app (the phone's share sheet).
    Share,
    /// The file itself on the clipboard, to paste in the file manager.
    CopyFile,
    /// A terminal in the folder, or in the file's folder.
    Terminal,
    /// The system's properties window.
    Properties,
    /// The system file manager's own menu for it (Explorer's, with what programs add).
    MoreOptions,
}

/// What the system calls the place deleted files go.
pub const TRASH: &str = if cfg!(windows) {
    "Recycle Bin"
} else {
    "Trash"
};

/// Why an entry was not taken away: it is still where it was, whole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stays {
    /// There is no bin that takes it, and why: it can only be deleted for good.
    NoBin(String),
    /// Something else, in words that follow a colon.
    Trouble(String),
}

/// The outcome of a row action, reported back to the interface thread.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Acted {
    /// What the status line says; nothing when the action needs no word.
    Notice(Option<String>),
    /// What to put on the clipboard: which of the two it is ("path", "name"), and its text.
    Copy(&'static str, String),
    /// The entry at this path was opened.
    Opened(PathBuf),
    /// The entry was shown in its folder.
    Revealed,
    /// Done, with a word that shows a moment and goes (`Moved to the Recycle Bin`).
    Flash(String),
}

/// A change to what the history keeps about the selected entry, from the actions menu.
#[derive(Debug, Clone, PartialEq)]
pub enum Remember {
    /// Always the first top hit for these words, or stop.
    PinText(String, bool),
    /// Pin to the first view, or stop.
    Home(bool),
    /// Never suggest it, or allow it again.
    Lower(bool),
    /// Delete its history.
    Forget,
}

/// Record a done action in the usage history, with the text typed when it was picked.
pub fn record(engine: &Engine, path: &Path, acted: &Acted, typed: &str) {
    let how = match acted {
        Acted::Opened(_) => Use::Open,
        Acted::Revealed => Use::Reveal,
        Acted::Copy(..) => Use::Copy,
        Acted::Notice(_) | Acted::Flash(_) => return,
    };
    engine.record_use(path, how, typed);
}

/// Change what the history keeps about `path`, and what to say of it. Blocks: it writes the
/// history file.
pub fn remember(engine: &Engine, path: &Path, r: Remember) -> String {
    let done = match r {
        Remember::PinText(text, on) => {
            engine.pin_for_text(path, &text, on);
            if on {
                format!("First for \u{201c}{text}\u{201d} from now on")
            } else {
                format!("No longer pinned for \u{201c}{text}\u{201d}")
            }
        }
        Remember::Home(on) => {
            engine.pin_home(path, on);
            if on {
                "Pinned to the first view".into()
            } else {
                "Unpinned from the first view".into()
            }
        }
        Remember::Lower(on) => {
            engine.lower(path, on);
            if on {
                "Not suggested any more".into()
            } else {
                "Suggested again".into()
            }
        }
        Remember::Forget => match engine.forget(path) {
            Ok(_) => "Its history is deleted".into(),
            Err(e) => return format!("Could not delete its history: {e}"),
        },
    };
    match engine.history_error() {
        Some(e) => format!("Could not save this: {e}"),
        None => done,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_are_recorded_with_the_words_and_remembered_marks_are_kept() {
        let engine = Engine::new(Vec::new());
        let p = Path::new("/r/report.txt");
        record(&engine, p, &Acted::Copy("path", "x".into()), "rep");
        record(&engine, p, &Acted::Notice(None), "rep");
        let u = engine.used_item(p).expect("recorded");
        assert_eq!(u.uses, 1);
        let _ = remember(&engine, p, Remember::PinText("rep".into(), true));
        assert_eq!(
            remember(&engine, p, Remember::Home(true)),
            "Pinned to the first view"
        );
        let u = engine.used_item(p).unwrap();
        assert_eq!(u.pins, ["rep"]);
        assert!(u.home && !u.lowered);
        let _ = remember(&engine, p, Remember::Forget);
        assert!(engine.used_item(p).is_none());
        // A mark that is lost with the program is not called kept.
        let dir = testkit::TempDir::new();
        std::fs::write(dir.join("file"), "").unwrap();
        engine.attach_history(dir.join("file/usage"));
        let said = remember(&engine, p, Remember::Home(true));
        assert!(said.starts_with("Could not save this"), "{said}");
    }
}
