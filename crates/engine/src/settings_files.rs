//! Where the settings files are. Those of the person's own index are in the app's settings
//! folder, with its other settings. An index saved anywhere else has them beside it.

use crate::default_index_dir;
use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};

const INDEXING: &str = "indexing.conf";
const MEMORY: &str = "memory.conf";

/// The app's settings folder: `dizzy-spell` in the one all programs keep theirs in, or a
/// portable copy's.
pub fn settings_dir() -> Option<PathBuf> {
    oskit::dirs::app_settings()
}

/// Where the indexing settings are kept for an index saved in `index_dir`: `indexing.conf`.
pub fn settings_path(index_dir: &Path) -> PathBuf {
    SettingsFile::new(index_dir, INDEXING).path
}

/// Where the memory settings are kept for an index saved in `index_dir`: `memory.conf`.
pub fn memory_settings_path(index_dir: &Path) -> PathBuf {
    SettingsFile::new(index_dir, MEMORY).path
}

pub(crate) struct SettingsFile {
    /// Where it is written.
    pub(crate) path: PathBuf,
    /// Its place beside the index, where versions up to 0.4 keep it for every index.
    pub(crate) beside: PathBuf,
}

impl SettingsFile {
    pub(crate) fn indexing(index_dir: &Path) -> SettingsFile {
        SettingsFile::new(index_dir, INDEXING)
    }

    pub(crate) fn memory(index_dir: &Path) -> SettingsFile {
        SettingsFile::new(index_dir, MEMORY)
    }

    fn new(index_dir: &Path, name: &str) -> SettingsFile {
        let beside = index_dir.with_file_name(name);
        let own = default_index_dir().as_deref() == Some(index_dir);
        // Another computer has other folders and other memory: a portable copy keeps both beside
        // the index, which is one computer's.
        let apart = own && oskit::dirs::portable().is_none();
        let path = match settings_dir().filter(|_| apart) {
            Some(dir) => dir.join(name),
            None => beside.clone(),
        };
        SettingsFile { path, beside }
    }

    /// The file to read the settings from. The first time that is a copy of the one beside
    /// the index, which stays as it is for an older version to go back to. When it cannot be
    /// copied it is read where it is, so that nothing the person set is lost.
    pub(crate) fn to_read(&self) -> &Path {
        // A file that cannot be looked at is taken to be there: reading it says why not.
        let missing = |p: &Path| {
            let no = |e: Error| matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory);
            std::fs::metadata(p).is_err_and(no)
        };
        if self.path == self.beside || !missing(&self.path) || missing(&self.beside) {
            return &self.path;
        }
        let copied = std::fs::read(&self.beside).and_then(|text| {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            oskit::file::replace(&self.path, &text)?;
            // Others may not be allowed to read it. Not every file system can say so.
            let _ = std::fs::metadata(&self.beside)
                .and_then(|m| std::fs::set_permissions(&self.path, m.permissions()));
            Ok(())
        });
        match copied {
            Ok(()) => &self.path,
            Err(_) => &self.beside,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn only_the_persons_own_index_has_its_settings_in_the_settings_folder() {
        let index = default_index_dir().expect("a home folder");
        let file = SettingsFile::indexing(&index);
        assert_eq!(file.path, settings_dir().unwrap().join("indexing.conf"));
        // What a saved index is known by, among others (`Engine::own_files`).
        assert_eq!(file.beside, index.parent().unwrap().join("indexing.conf"));

        let other = SettingsFile::memory(Path::new("/other/index"));
        assert_eq!(other.path, Path::new("/other/memory.conf"));
        assert_eq!(other.beside, other.path);
    }

    #[test]
    fn the_file_beside_the_index_is_taken_over_once_and_left_as_it_was() {
        let base = testkit::TempDir::new();
        let file = SettingsFile {
            path: base.join("config/dizzy-spell/indexing.conf"),
            beside: base.join("data/indexing.conf"),
        };
        // A first run: nothing in either place, and nothing is made.
        assert_eq!(file.to_read(), file.path);
        assert!(!base.join("config").exists());

        let old = "skip_name = *.log\nof_a_later_version = 7\n";
        fs::create_dir_all(base.join("data")).unwrap();
        fs::write(&file.beside, old).unwrap();
        assert_eq!(file.to_read(), file.path);
        assert_eq!(fs::read_to_string(&file.path).unwrap(), old);
        assert_eq!(fs::read_to_string(&file.beside).unwrap(), old);

        // From then on the new one counts, whatever an older version writes.
        fs::write(&file.path, "skip_name = new\n").unwrap();
        fs::write(&file.beside, "skip_name = old\n").unwrap();
        assert_eq!(file.to_read(), file.path);
        assert_eq!(fs::read_to_string(&file.path).unwrap(), "skip_name = new\n");
    }

    #[test]
    fn a_file_that_cannot_be_copied_is_read_where_it_is() {
        let base = testkit::TempDir::new();
        fs::write(base.join("config"), "a file where the folder should be").unwrap();
        fs::write(base.join("indexing.conf"), "skip_name = *.log\n").unwrap();
        let file = SettingsFile {
            path: base.join("config/dizzy-spell/indexing.conf"),
            beside: base.join("indexing.conf"),
        };
        assert_eq!(file.to_read(), file.beside);
    }
}
