//! Which folders are walked, from the places (`IndexSettings::places`), and which network
//! shares there are to choose from.
//!
//! A place is a path marked Index or Leave out; the nearest place at or above an entry decides
//! whether it is indexed. The places marked Index that are not inside another are the walk's
//! roots. A place inside a root is applied while walking (`list::Rules::scope`), which also
//! leaves out each network share below a root until a place chooses it.

use crate::path::outermost_only;
use crate::settings::Place;
use std::path::{Path, PathBuf};

/// The folders to walk: `given` when there are any (folders named on the command line replace
/// the places marked Index for that run), else the places marked Index that are not inside
/// another one, else `home` (for settings that mark none, which the window never saves).
/// Sorted, without repeats, compared as written: the walk
/// normalises them.
pub fn walk_roots(places: &[Place], given: &[PathBuf], home: Option<&Path>) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = if given.is_empty() {
        places
            .iter()
            .filter(|p| p.index)
            .map(|p| p.path.clone())
            .collect()
    } else {
        given.to_vec()
    };
    if v.is_empty() {
        v.extend(home.map(Path::to_path_buf));
    }
    outermost_only(v)
}

/// How the index of some places differs from that of others (`diff`). Sorted, normalised.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Diff {
    /// Roots that are no longer.
    pub dropped: Vec<PathBuf>,
    /// Roots that are new.
    pub added: Vec<PathBuf>,
    /// What the index holds only for the roots dropped (`left_behind`).
    pub left_behind: Vec<PathBuf>,
    /// What may be indexed otherwise below the roots kept (`changed_places`).
    pub changed: Vec<PathBuf>,
}

/// What changes with the roots and the places in the settings, from `old` to `new`. `way`
/// tells the folders on a way to a re-included place, before or after (`Rules::way`).
pub(crate) fn diff(
    old: (&[PathBuf], &[Place]),
    new: (&[PathBuf], &[Place]),
    way: &dyn Fn(&Path) -> bool,
) -> Diff {
    let (kept, added): (Vec<_>, Vec<_>) = new.0.iter().cloned().partition(|r| old.0.contains(r));
    let dropped = old.0.iter().filter(|r| !new.0.contains(r)).cloned();
    Diff {
        dropped: dropped.collect(),
        added,
        left_behind: left_behind(old.0, new.0),
        changed: changed_places(old.1, new.1, &kept, way),
    }
}

/// What to remove from an index of `old` roots so that it holds no more than an index of
/// `new` roots, before the new ones not in `old` are walked: for each old root that is not a
/// new one and not inside one, the highest folder at or above it that holds no new root (the
/// folders above a root are in the index only on the way to it), or the root itself when a new
/// root lies inside it, which its walk puts back. Outermost only, sorted. All normalised.
fn left_behind(old: &[PathBuf], new: &[PathBuf]) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for r in old {
        if new.iter().any(|n| r.starts_with(n)) {
            continue;
        }
        let mut tops: Vec<&Path> = r.ancestors().collect();
        tops.reverse();
        let top = tops
            .into_iter()
            // Not `/`: the base's root is never an entry.
            .filter(|a| !crate::path::components(a).is_empty())
            .find(|a| *a == r.as_path() || !new.iter().any(|n| n.starts_with(a)))
            .unwrap_or(r);
        out.push(top.to_path_buf());
    }
    outermost_only(out)
}

/// The folders whose part of the index a change of places from `old` to `new` can change,
/// below the roots in `kept` (walked before and after; roots added or removed are handled
/// whole): each place whose mark changed, or, when it is on a way to a place re-included
/// inside a left-out one (`way`, before or after), the highest folder on that way below its
/// root, since such folders list only what leads there. Outermost only, sorted. Paths of
/// `kept` and `way` normalised.
fn changed_places(
    old: &[Place],
    new: &[Place],
    kept: &[PathBuf],
    way: &dyn Fn(&Path) -> bool,
) -> Vec<PathBuf> {
    let marks = |places: &[Place]| -> std::collections::BTreeMap<PathBuf, bool> {
        // A later line for the same path wins, as in `Rules::scope`.
        places
            .iter()
            .map(|p| (crate::path::normalise_lenient(&p.path), p.index))
            .collect()
    };
    let (a, b) = (marks(old), marks(new));
    let mut out: Vec<PathBuf> = Vec::new();
    for p in a.keys().chain(b.keys()) {
        if a.get(p) == b.get(p) {
            continue;
        }
        let Some(root) = kept.iter().find(|k| p != *k && p.starts_with(k)) else {
            continue;
        };
        let top = p
            .ancestors()
            .take_while(|q| q != root)
            .filter(|q| way(q))
            .last()
            .unwrap_or(p);
        out.push(top.to_path_buf());
    }
    outermost_only(out)
}

/// A network share this computer can reach now, for choosing which to index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Share {
    /// Where it is reached: a mount point (Linux) or `\\server\share` (Windows).
    pub path: PathBuf,
    /// The drive letter it is mapped to (Windows), such as `Z:`.
    pub drive: Option<String>,
}

/// The network shares there are now: network file systems mounted (Linux), or network drives
/// mapped to a letter (Windows, by their `\\server\share`). Sorted by path. A share reached
/// only by typing its path is not listed; a place can still name it.
pub fn shares() -> Vec<Share> {
    let mut out: Vec<Share> = Vec::new();
    #[cfg(windows)]
    for d in b'A'..=b'Z' {
        let letter = format!("{}:\\", d as char);
        let Some(unc) = crate::path::network_drive(&letter) else {
            continue;
        };
        out.push(Share {
            path: unc,
            drive: Some(format!("{}:", d as char)),
        });
    }
    #[cfg(not(windows))]
    {
        // A share mounted inside another is chosen with it.
        let all = outermost_only(crate::net::NetMounts::read().network_mounts());
        out.extend(all.into_iter().map(|path| Share { path, drive: None }));
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out.dedup_by(|a, b| a.path == b.path);
    out
}

/// Network file systems mounted at or below `p` now (Linux), outermost only, since one inside
/// another goes with it (`list::Rules::scope`): what a walk of `p` indexed before shares had
/// to be chosen. Empty elsewhere.
pub fn mounted_shares_under(p: &Path) -> Vec<PathBuf> {
    let net = crate::net::NetMounts::read();
    let p = crate::path::normalise_lenient(p);
    outermost_only(net.network_mounts().filter(|m| m.starts_with(&p)))
}

/// The places after an app from before places: for its settings
/// (`IndexSettings::before_places`), or for an index it saved without settings. `home` marked
/// Index, as it was walked, and each network share mounted below it now, which that walk
/// indexed too, so that an upgrade indexes what it did before. The file's Leave out places
/// (its old skipped folders) are kept.
pub fn upgraded(places: &[Place], home: &Path) -> Vec<Place> {
    let mut out = vec![Place::index(home)];
    out.extend(mounted_shares_under(home).into_iter().map(Place::index));
    out.extend(places.iter().cloned());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roots_are_the_outermost_places_marked_index() {
        let p = |s: &str| PathBuf::from(s);
        let places = vec![
            Place::index("/home/u"),
            Place::leave_out("/home/u/Downloads"),
            Place::index("/home/u/Downloads/keep"),
            Place::index("/mnt/nas/photos"),
            Place::leave_out("/mnt/nas/photos/raw"),
        ];
        assert_eq!(
            walk_roots(&places, &[], Some(Path::new("/home/x"))),
            vec![p("/home/u"), p("/mnt/nas/photos")]
        );
        // Folders named on the command line replace them.
        assert_eq!(walk_roots(&places, &[p("/srv")], None), vec![p("/srv")]);
        // No place marked Index: the home folder.
        let none = vec![Place::leave_out("/home/x/tmp")];
        assert_eq!(
            walk_roots(&none, &[], Some(Path::new("/home/x"))),
            vec![p("/home/x")]
        );
    }

    /// The difference of two choices of places. Each is the roots, then the places marked Leave
    /// out and Index; `way` holds the folders on a way, before or after.
    #[test]
    fn a_change_of_places_touches_only_what_is_different() {
        // Paths that nothing on the machine changes (a link such as /home in some images).
        let d = testkit::TempDir::new();
        let top = crate::path::normalise(d.path()).unwrap();
        let p = |s: &str| top.join(s);
        let all = |v: &[&str]| -> Vec<PathBuf> { v.iter().map(|s| p(s)).collect() };
        let check = |old: (&[&str], &[Place]), new: (&[&str], &[Place]), way: &[&str]| {
            let way = all(way);
            diff((&all(old.0), old.1), (&all(new.0), new.1), &|q| {
                way.iter().any(|w| w == q)
            })
        };
        let (index, out) = (|s| Place::index(p(s)), |s| Place::leave_out(p(s)));

        // Nothing changed.
        let same = (&["a"][..], &[out("a/x")][..]);
        assert_eq!(check(same, same, &[]), Diff::default());
        // One root for another beside it: the highest folder that led only to the old one goes.
        assert_eq!(
            check((&["a", "u/v/b"], &[]), (&["a", "c"], &[]), &[]),
            Diff {
                dropped: all(&["u/v/b"]),
                added: all(&["c"]),
                left_behind: all(&["u"]),
                changed: vec![],
            }
        );
        // A root that a new one holds is dropped, and nothing of it is left behind.
        let wider = check((&["a/b"], &[]), (&["a"], &[]), &[]);
        assert_eq!((wider.left_behind, wider.added), (vec![], all(&["a"])));
        // One that holds a new root goes itself, not the folders above it.
        let narrower = check((&["a"], &[]), (&["a/b"], &[]), &[]);
        assert_eq!(narrower.left_behind, all(&["a"]));
        // Marks changed below a kept root, the outermost only; those below a new root are
        // read with it, and a mark that is the same is not.
        let marked = check(
            (&["a"], &[out("a/same"), out("a/x")]),
            (
                &["a", "c"],
                &[out("a/same"), out("a/y"), out("a/y/z"), out("c/w")],
            ),
            &[],
        );
        assert_eq!(marked.changed, all(&["a/x", "a/y"]));
        // Inside a left-out folder, the highest folder on the way to it.
        let inside = check(
            (&["a"], &[out("a/x")]),
            (&["a"], &[out("a/x"), index("a/x/y/z")]),
            &["a", "a/x", "a/x/y"],
        );
        assert_eq!(inside.changed, all(&["a/x"]));
        // The last of two marks for one place counts.
        let twice = (&["a"][..], &[out("a/x"), index("a/x")][..]);
        let once = (&["a"][..], &[index("a/x")][..]);
        assert_eq!(check(twice, once, &[]), Diff::default());
    }

    #[test]
    fn an_upgrade_indexes_home_and_keeps_left_out_folders() {
        let old = vec![Place::leave_out("/home/x/tmp")];
        let up = upgraded(&old, Path::new("/home/x"));
        assert_eq!(up[0], Place::index("/home/x"));
        assert_eq!(up.last(), Some(&Place::leave_out("/home/x/tmp")));
    }
}
