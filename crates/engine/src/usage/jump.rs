//! Jumping to a folder from the shell (`dizzy z`), the way zoxide does, ranked from the same
//! history as the window.
//!
//! A folder's score counts its own uses (jumps into it, opens of it) and half of the uses of
//! what is directly in it, short- and long-term, weighed as the window weighs them. The
//! keywords match zoxide's rule: case and accents ignored, each keyword found in the path
//! after the one before it, and the last one ending in the last component.

use super::{is_sep, Model, WEIGHTS};
use crate::Engine;
use index_core::{fold_name, Fold};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// A folder to jump to.
#[derive(Clone, Debug, PartialEq)]
pub struct Jump {
    pub path: PathBuf,
    pub score: f64,
}

/// Where `needle` is first in `hay`, a separator matching any other.
fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    let same = |(&a, &b): (&u8, &u8)| a == b || (is_sep(a) && is_sep(b));
    hay.windows(needle.len())
        .position(|w| w.iter().zip(needle).all(same))
}

/// Whether `path` matches the keywords by zoxide's rule. Both are folded already.
pub(crate) fn keywords_match(path: &[u8], words: &[Vec<u8>]) -> bool {
    let Some((last, rest)) = words.split_last() else {
        return true;
    };
    let trimmed = match path {
        [head @ .., b] if is_sep(*b) && !head.is_empty() => head,
        p => p,
    };
    let mut at = 0;
    for w in rest {
        match find(&trimmed[at..], w) {
            Some(i) => at += i + w.len(),
            None => return false,
        }
    }
    // The last one ends in the last component; `src/app` starts in one before it.
    let name_at = trimmed
        .iter()
        .rposition(|&b| is_sep(b))
        .map_or(0, |i| i + 1);
    let from = at.max(name_at.saturating_sub(last.len()));
    find(&trimmed[from..], last).is_some()
}

/// Whether `path` matches keywords folded by `fold_keywords`, by zoxide's rule.
pub fn jump_matches(path: &Path, words: &[Vec<u8>]) -> bool {
    keywords_match(
        &fold_name(path.as_os_str().as_encoded_bytes(), Fold::Bare),
        words,
    )
}

/// The keywords as they are compared: folded, empty ones dropped.
pub fn fold_keywords(words: &[String]) -> Vec<Vec<u8>> {
    words
        .iter()
        .map(|w| fold_name(w.as_bytes(), Fold::Bare))
        .filter(|w| !w.is_empty())
        .collect()
}

/// Every folder the history knows of, with its jump score.
fn folder_scores(m: &Model, now: f64) -> HashMap<Vec<u8>, (f64, f64)> {
    let mut acc: HashMap<Vec<u8>, (f64, f64)> = HashMap::new();
    for it in &m.items {
        if it.lowered {
            continue;
        }
        let (s, l) = (m.short(it, now), m.long(it, now));
        if s <= 0.0 && l <= 0.0 {
            continue;
        }
        let own = acc.entry(it.path.clone()).or_default();
        own.0 += s;
        own.1 += l;
        let parent = it.parent();
        if !parent.is_empty() {
            let p = acc.entry(parent.to_vec()).or_default();
            p.0 += 0.5 * s;
            p.1 += 0.5 * l;
        }
    }
    for it in m.items.iter().filter(|it| it.lowered) {
        acc.remove(&it.path);
    }
    acc
}

impl Engine {
    /// Folders the history ranks for these keywords, best first: only folders that exist,
    /// and never `exclude` (the folder the shell is in).
    pub fn jump_candidates(&self, words: &[String], exclude: Option<&Path>) -> Vec<Jump> {
        let words = fold_keywords(words);
        let exclude = exclude.map(super::rank::canonical);
        let mut g = self.usage();
        let h = &mut g.history;
        h.refresh();
        let now = crate::now() as f64;
        let mut v: Vec<Jump> = folder_scores(&h.model, now)
            .into_iter()
            .filter(|(p, _)| Some(p) != exclude.as_ref())
            .filter(|(p, _)| keywords_match(&fold_name(p, Fold::Bare), &words))
            .map(|(p, (s, l))| Jump {
                path: PathBuf::from(crate::os(&p)),
                score: WEIGHTS.short * s.ln_1p() + WEIGHTS.long * l.ln_1p(),
            })
            .collect();
        drop(g);
        v.retain(|j| j.path.is_dir());
        v.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.path.cmp(&b.path))
        });
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Use;

    fn kw(words: &[&str]) -> Vec<Vec<u8>> {
        fold_keywords(&words.iter().map(|w| w.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn keywords_follow_zoxides_rule() {
        let p = b"/home/dana/projects/dizzy-spell";
        assert!(keywords_match(p, &kw(&["dizzy"])));
        assert!(keywords_match(p, &kw(&["proj", "spell"])));
        assert!(keywords_match(p, &kw(&[])));
        // The last keyword must be in the last component.
        assert!(!keywords_match(p, &kw(&["projects"])));
        // In order.
        assert!(!keywords_match(p, &kw(&["spell", "dizzy"])));
        // A trailing separator is not a component.
        assert!(keywords_match(b"/home/dana/projects/", &kw(&["proj"])));
        // Case and accents are ignored once folded.
        assert!(keywords_match(
            &fold_name("/home/Dana/Résumés".as_bytes(), Fold::Bare),
            &kw(&["RESUM"])
        ));
    }

    /// Words with separators, as zoxide takes them.
    #[test]
    fn a_keyword_may_name_a_folder_and_the_one_it_is_in() {
        let p = b"/home/me/src/my-app";
        for (words, want) in [
            (&["src/my"][..], true),
            (&["me", "c/m"], true),
            (&["/my"], true),
            (&["src/"], true),
            (&["/app"], false),
            (&["me/src"], false),
            (&["me/"], false),
            (&["src", "src/my"], false),
        ] {
            assert_eq!(keywords_match(p, &kw(words)), want, "{words:?}");
        }
        let backslashes = keywords_match(br"C:\src\app", &kw(&["src/app"]));
        assert_eq!(backslashes, cfg!(windows));
    }

    /// Against the rule written out: some place for each keyword, in order, none over another,
    /// with no separator after the last.
    #[test]
    fn keywords_match_as_the_rule_says() {
        fn rule(path: &[u8], words: &[Vec<u8>]) -> bool {
            let Some((first, rest)) = words.split_first() else {
                return true;
            };
            (0..path.len()).any(|i| {
                let Some(after) = path[i..].strip_prefix(&first[..]) else {
                    return false;
                };
                match rest {
                    [] => !after.contains(&b'/'),
                    _ => rule(after, rest),
                }
            })
        }
        let mut r = testkit::Rng(11);
        let text = |r: &mut testkit::Rng, most: u64| -> Vec<u8> {
            (0..1 + r.below(most)).map(|_| *r.pick(b"ab/")).collect()
        };
        for _ in 0..testkit::scaled(100_000) {
            let mut path = text(&mut r, 9);
            path.extend_from_slice(b"/a");
            let words: Vec<_> = (0..r.below(4)).map(|_| text(&mut r, 3)).collect();
            assert_eq!(
                keywords_match(&path, &words),
                rule(&path, &words),
                "{:?} {:?}",
                String::from_utf8_lossy(&path),
                words
                    .iter()
                    .map(|w| String::from_utf8_lossy(w))
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn a_folder_counts_its_own_jumps_and_half_the_uses_inside_it() {
        let root = testkit::TempDir::new();
        let (a, b) = (root.join("alpha-notes"), root.join("beta-notes"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let e = Engine::new(Vec::new());
        e.record_use(&a, Use::Jump, "");
        for _ in 0..3 {
            e.record_use(&b.join("todo.txt"), Use::Open, "");
        }
        let words = vec!["notes".to_string()];
        let got = e.jump_candidates(&words, None);
        let paths: Vec<&Path> = got.iter().map(|j| j.path.as_path()).collect();
        // Three opens inside count for more than one jump; the file itself is no folder.
        assert_eq!(paths, [b.as_path(), a.as_path()]);
        // Not the folder the shell is in.
        let got = e.jump_candidates(&words, Some(&b));
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].path, a);
        // A lowered folder is never a jump.
        e.lower(&a, true);
        assert!(e.jump_candidates(&words, Some(&b)).is_empty());
        // A folder that went is none either.
        std::fs::remove_dir_all(&root).unwrap();
        assert!(e.jump_candidates(&words, None).is_empty());
    }
}
