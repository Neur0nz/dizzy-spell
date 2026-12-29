//! What went from a tree while a long walk reads it, to be taken out again after the walk.

use super::run::Run;
use super::Watcher;
use crate::apply::Sink;
use crate::flight::side_by_side;
use crate::path::take_under;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Paths that went, each once and none beneath another: a long walk can take an hour, in which
/// a program may make and delete one file again and again, or a whole tree go file by file.
#[derive(Default)]
pub(super) struct Gone(BTreeSet<PathBuf>);

impl Gone {
    pub(super) fn insert(&mut self, p: &Path) {
        if p.ancestors().any(|a| self.0.contains(a)) {
            return;
        }
        take_under(&mut self.0, p);
        self.0.insert(p.to_path_buf());
    }
}

impl Watcher {
    /// Whether folder `p` is one a walk goes into.
    pub(super) fn may_walk(&self, p: &Path) -> bool {
        let walled_off = cfg!(target_os = "android") && crate::list::walled_off(p);
        !walled_off && !self.rules.no_descend.contains(p)
    }

    /// Which of `paths` are folders, asked side by side when they are on a share. All are of one
    /// tree.
    fn folders_of(&self, paths: &[PathBuf]) -> Vec<bool> {
        let is = |p: &PathBuf| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
        match paths.first() {
            Some(p) if self.rules.net.is_remote(p) => {
                let flight = self.polls_in_flight.get(&self.rules.net.server_of(p));
                side_by_side(paths.len(), &flight, self.opt.walk.remote_threads, |i| {
                    (!flight.is_down() && is(&paths[i]), None)
                })
            }
            _ => paths.iter().map(is).collect(),
        }
    }
}

impl<S: Sink + Send + Sync + 'static> Run<S> {
    /// The long walk is over, and may have put back what `gone` says went meanwhile: the folders
    /// that held it are listed again, however lately they were. A folder that is there after all
    /// is a new one in the place of the old (`touched`), and is walked.
    pub(super) fn gone_again(&mut self, gone: Gone) {
        let gone: Vec<PathBuf> = gone.0.into_iter().collect();
        let there = self.w.folders_of(&gone);
        for (p, there) in gone.into_iter().zip(there) {
            self.lists.extend(p.parent().map(Path::to_path_buf));
            self.w.forget(&p);
            if there && self.w.may_walk(&p) {
                self.trees.insert(p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_went_is_kept_once_and_with_what_held_it() {
        let mut g = Gone::default();
        for _ in 0..1000 {
            g.insert(Path::new("/s/tmp"));
        }
        for i in 0..1000 {
            g.insert(&PathBuf::from(format!("/s/tree/d{}/f{i}", i % 7)));
        }
        assert_eq!(g.0.len(), 1001);
        g.insert(Path::new("/s/tree"));
        g.insert(Path::new("/s/tree/late"));
        g.insert(Path::new("/s/tree.x"));
        let left: Vec<&str> = g.0.iter().map(|p| p.to_str().unwrap()).collect();
        assert_eq!(left, ["/s/tmp", "/s/tree", "/s/tree.x"]);
    }
}
