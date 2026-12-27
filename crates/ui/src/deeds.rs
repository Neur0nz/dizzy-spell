//! What the actions do to an entry, off the window's thread.

use crate::*;

/// Open one of the program's own folders in the file manager. The settings folder gets its
/// `advanced.conf` first, if it is not there.
pub(crate) fn open_own_folder(folder: settings::Folder) -> Result<(), String> {
    let none = || "there is no such folder on this computer".to_string();
    let dir = match folder {
        settings::Folder::Settings => {
            let _ = advanced::write_template();
            store::default_dir().ok_or_else(none)?
        }
        settings::Folder::Logs => {
            let index = engine::default_index_dir().ok_or_else(none)?;
            index.parent().ok_or_else(none)?.to_path_buf()
        }
    };
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    system::open(&dir).map_err(|e| format!("{}: {e}", dir.display()))
}

/// Hand the file at `path` to the app that waits for the pick `id`. Blocks: run it off the
/// interface thread.
pub(crate) fn choose(id: i32, path: PathBuf) -> Acted {
    match system::choose(id, &path) {
        Ok(()) => Acted::Opened(path),
        Err(e) => Acted::Notice(Some(e)),
    }
}

/// The question before a file is deleted for good, in the menu that asked it: the no as well
/// as the yes, so a finger that came for the first entry finds a choice either way, and Enter
/// (on the no) keeps the file. Over the yes stands what goes, and why no bin takes it.
pub(crate) fn delete_entries(of: &Doomed) -> Vec<Entry> {
    let Doomed { row, why } = of;
    let what = match row.is_dir {
        true => format!("{} and all in it", row.name),
        false => row.name.clone(),
    };
    let about = match why {
        Some(why) => format!("{}. Delete {what} for good?", capital(why)),
        None => format!("Delete {what} for good? There is no way to get it back."),
    };
    vec![
        Entry::new(
            Group::DeleteForGood,
            "Delete for good",
            Message::Delete(Box::new(row.clone())),
        )
        .about(about)
        .with(Glyph::Trash),
        Entry::new(Group::DeleteForGood, "Cancel", Message::CloseMenu)
            .keys("Esc")
            .with(Glyph::Cancel),
    ]
}

/// `s` with its first letter a capital.
fn capital(s: &str) -> String {
    let mut rest = s.chars();
    let first = rest.next().map(char::to_uppercase);
    first.into_iter().flatten().chain(rest).collect()
}

/// Start the app a launcher is for: a `.desktop` file, which a file opener shows as text, or a
/// Windows app with no file.
pub(crate) fn start_app(path: &Path, name: &str) -> Acted {
    match engine::apps::launch(path) {
        Ok(()) => Acted::Opened(path.to_path_buf()),
        Err(e) => Acted::Notice(Some(format!("Could not start {name}: {e}"))),
    }
}

pub(crate) fn open_file(path: PathBuf) -> Acted {
    match system::open(&path) {
        Ok(()) => Acted::Opened(path),
        Err(e) => Acted::Notice(Some(format!("Could not open: {e}"))),
    }
}

fn run_as_admin(path: &Path, name: &str) -> Acted {
    if !system::elevates(path) {
        return Acted::Notice(Some(format!(
            "{name} is not an app to run as administrator"
        )));
    }
    match system::run_as_admin(path) {
        Ok(true) => Acted::Opened(path.to_path_buf()),
        Ok(false) => Acted::Notice(None),
        Err(e) => Acted::Notice(Some(format!("Could not run {name} as administrator: {e}"))),
    }
}

/// Check the entry still exists (the engine's check), then carry out `action`. Blocks: run it
/// off the interface thread.
pub(crate) fn act(action: Action, row: &Row) -> Acted {
    // No file is behind a page of Windows' Settings.
    if engine::pages::is_link(&row.path) {
        return match action {
            Action::Open => start_app(&row.path, &row.name),
            Action::CopyName => Acted::Copy("name", row.name.clone()),
            _ => Acted::Notice(Some(format!("{} is a page of the settings", row.name))),
        };
    }
    // An app may have no file (Windows).
    if engine::apps::is_launcher(&row.path) {
        let shell = row
            .path
            .to_string_lossy()
            .starts_with(engine::apps::SHELL_APPS);
        match action {
            Action::Open => return start_app(&row.path, &row.name),
            Action::RunAsAdmin if shell => return run_as_admin(&row.path, &row.name),
            Action::Reveal if shell => {
                return Acted::Notice(Some(format!("{} is an app with no file to show", row.name)))
            }
            _ => {}
        }
    }
    let path = match engine::act(row) {
        Ok(path) => path,
        Err(e) => return Acted::Notice(Some(e.to_string())),
    };
    match action {
        Action::Open => open_file(path),
        Action::RunAsAdmin => run_as_admin(&path, &row.name),
        Action::Reveal => match system::reveal(&path) {
            Ok(()) => Acted::Revealed,
            Err(e) => Acted::Notice(Some(format!("Could not show in folder: {e}"))),
        },
        Action::Copy => Acted::Copy("path", path.display().to_string()),
        Action::CopyName => Acted::Copy("name", row.name.clone()),
        Action::OpenWith => match system::open_with(&path) {
            Ok(()) => Acted::Notice(None),
            Err(e) => Acted::Notice(Some(e)),
        },
        Action::Share => match system::share(&path) {
            Ok(()) => Acted::Notice(None),
            Err(e) => Acted::Notice(Some(e)),
        },
        Action::CopyFile => match system::copy_file(&path) {
            Ok(()) => Acted::Flash(format!("Copied {}", row.name)),
            Err(e) => Acted::Notice(Some(e)),
        },
        Action::Terminal => {
            let dir = if row.is_dir { &path } else { &row.folder };
            match system::terminal(dir) {
                Ok(()) => Acted::Notice(None),
                Err(e) => Acted::Notice(Some(e)),
            }
        }
        Action::Properties => match system::properties(&path) {
            Ok(()) => Acted::Notice(None),
            Err(e) => Acted::Notice(Some(e)),
        },
        Action::MoreOptions => match system::more_options(&path) {
            Ok(()) => Acted::Notice(None),
            Err(e) => Acted::Notice(Some(e)),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;

    #[test]
    fn a_page_of_the_settings_has_a_name_and_no_file() {
        let page = row("ms-settings:display");
        assert!(matches!(act(Action::CopyName, &page), Acted::Copy("name", n) if n == page.name));
        for action in [Action::Copy, Action::Reveal, Action::Properties] {
            assert!(matches!(act(action, &page), Acted::Notice(Some(_))));
        }
    }

    #[test]
    fn actions_check_the_entry_first() {
        let dir = testkit::TempDir::new();
        let gone = row(&dir.join("gone.txt").display().to_string());
        let Acted::Notice(Some(n)) = act(Action::Reveal, &gone) else {
            panic!("a gone entry is reported");
        };
        assert!(n.contains("no longer exists"), "{n}");
        let here = dir.join("here.txt");
        std::fs::write(&here, b"").unwrap();
        assert_eq!(
            act(Action::Copy, &row(&here.display().to_string())),
            Acted::Copy("path", here.display().to_string())
        );
        // The key works on any row, so it says why nothing starts.
        let Acted::Notice(Some(n)) = act(Action::RunAsAdmin, &row(&here.display().to_string()))
        else {
            panic!("a text file does not run");
        };
        assert_eq!(n, "here.txt is not an app to run as administrator");
    }
}
