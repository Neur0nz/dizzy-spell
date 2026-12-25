//! The folders to jump to for keywords (`dizzy z`, the shell's `dz`). The running copy looks
//! here for the command (`running`), and the command itself when none runs.
//!
//! The usage history ranks the folders it knows. When it knows none that match, the index's
//! folders do, shortest path first, and when no folder matches, the folders of the files that do.

use engine::{fold_keywords, jump_matches, Engine, Sort};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// A folder to jump to, with the history's score where it has one.
pub type Found = (Option<f64>, PathBuf);

/// The most folders that are listed or asked about.
pub const LISTED: usize = 20;

/// The folders the history knows, best first, without `cwd`.
pub fn from_history(e: &Engine, words: &[String], cwd: &Path) -> Vec<Found> {
    let mut jumps = e.jump_candidates(words, Some(cwd));
    jumps.truncate(LISTED);
    jumps.into_iter().map(|j| (Some(j.score), j.path)).collect()
}

/// The index's folders, or else those of its files, without `cwd`.
pub fn from_index(e: &Engine, words: &[String], cwd: &Path) -> Result<Vec<Found>, String> {
    let mut found = matching(e, "folder:", words, |p| (p != cwd).then_some(p))?;
    if found.is_empty() {
        found = matching(e, "file:", words, |p| p.parent().filter(|d| *d != cwd))?;
    }
    Ok(found.into_iter().map(|p| (None, p)).collect())
}

/// The folders that `folder` gives for the paths of `kind` that match, each once: fewest
/// components in the path first, then by name.
fn matching(
    e: &Engine,
    kind: &str,
    words: &[String],
    folder: impl Fn(&Path) -> Option<&Path>,
) -> Result<Vec<PathBuf>, String> {
    const BLOCK: usize = 100_000;
    let last = words.last().map_or("", String::as_str);
    // The keywords are compared without accents, whatever the window's setting.
    let h = e
        .search(
            &format!("noaccents: {kind} {}", quoted(last)),
            Sort::default(),
        )
        .map_err(|err| err.to_string())?;
    let kw = fold_keywords(words);
    let mut best = Vec::new();
    for at in (0..).step_by(BLOCK) {
        let rows = h.try_rows(at, BLOCK).map_err(|err| err.to_string())?;
        let whole = rows.len() == BLOCK;
        let paths = rows.into_iter().map(|r| r.path);
        best.extend(paths.filter(|p| folder(p).is_some() && jump_matches(p, &kw)));
        keep_best(&mut best, &folder);
        if !whole {
            break;
        }
    }
    Ok(best
        .iter()
        .filter_map(|p| folder(p))
        .map(Path::to_path_buf)
        .collect())
}

/// Leave the first `LISTED` of `paths`, in order, whose folders differ. No path left out can
/// come back when more are added, as those before it stay before it.
fn keep_best(paths: &mut Vec<PathBuf>, folder: impl Fn(&Path) -> Option<&Path>) {
    paths.sort_by_cached_key(|p| (p.components().count(), p.clone()));
    let mut seen = HashSet::new();
    paths
        .retain(|p| seen.len() < LISTED && folder(p).is_some_and(|d| seen.insert(d.to_path_buf())));
}

/// A word as the query language reads it literally.
fn quoted(w: &str) -> String {
    format!("\"{}\"", w.replace('"', ""))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(e: &Engine, word: &str, cwd: &Path) -> Vec<PathBuf> {
        let found = from_index(e, &[word.into()], cwd).unwrap();
        assert!(found.iter().all(|(score, _)| score.is_none()));
        found.into_iter().map(|(_, p)| p).collect()
    }

    #[test]
    fn the_index_gives_folders_and_else_the_folders_of_files() {
        let dir = testkit::TempDir::new();
        let at = |p: &str| dir.join(p);
        for d in ["deep/er/plum", "plum", "caf\u{e9}", "p", "q", "here"] {
            std::fs::create_dir_all(at(d)).unwrap();
        }
        for f in ["p/pear1", "p/pear2", "q/pear3", "here/pear4", "p/plum.txt"] {
            std::fs::write(at(f), "x").unwrap();
        }
        let e = Engine::new(vec![dir.to_path_buf()]);
        e.index_once();
        // The shortest path first, and no file's folder while a folder matches.
        assert_eq!(
            found(&e, "plum", dir.path()),
            [at("plum"), at("deep/er/plum")]
        );
        assert_eq!(found(&e, "plum", &at("plum")), [at("deep/er/plum")]);
        // Each folder once, never the current one.
        assert_eq!(found(&e, "pear", &at("here")), [at("p"), at("q")]);
        // Whether or not accents count in the window.
        e.set_match_accents(true);
        assert_eq!(found(&e, "cafe", dir.path()), [at("caf\u{e9}")]);
    }

    #[test]
    fn the_best_are_the_same_whatever_the_blocks() {
        let mut rng = testkit::Rng(7);
        let files: Vec<PathBuf> = (0..600)
            .map(|i| {
                let up = "/x".repeat(rng.below(3) as usize);
                PathBuf::from(format!("{up}/{}/{i}", rng.below(60)))
            })
            .collect();
        let mut whole = files.clone();
        keep_best(&mut whole, Path::parent);
        assert_eq!(whole.len(), LISTED);
        let mut parts = Vec::new();
        for block in files.chunks(37) {
            parts.extend_from_slice(block);
            keep_best(&mut parts, Path::parent);
        }
        assert_eq!(parts, whole);
    }
}
