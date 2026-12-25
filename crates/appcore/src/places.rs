//! The Folders section's model: the places (folders marked Index or Leave out, the nearest one
//! deciding) and the network shares, which are left out until a place chooses them. Pure, so
//! the screen and its tests share it; the engine applies the same rule when it walks
//! (`ingest::list::Rules::scope`). The desktop chooses folders with the system's own folder
//! picker (`crates/ui/src/places.rs`).

use engine::{Place, Share};
use std::path::Path;

/// How much of a share is indexed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShareState {
    Off,
    Whole,
    /// Only this many folders inside it.
    Folders(usize),
}

/// Whether `path` is indexed: the nearest place at or above it says Index. A share with no
/// place of its own counts as one marked Leave out. Outside every place, nothing is.
pub fn indexed(places: &[Place], shares: &[Share], path: &Path) -> bool {
    for a in path.ancestors() {
        if let Some(p) = places.iter().rev().find(|p| p.path == a) {
            return p.index;
        }
        if shares.iter().any(|s| s.path == a) {
            return false;
        }
    }
    false
}

/// Index `path` if it is not, or leave it out if it is, with the fewest places: a place that
/// would say what the folder above it already says is dropped, and so are places below `path`
/// that the new choice makes say the same.
pub fn toggle(places: &mut Vec<Place>, shares: &[Share], path: &Path) {
    let now = indexed(places, shares, path);
    places.retain(|p| p.path != path);
    let above = path
        .parent()
        .is_some_and(|parent| indexed(places, shares, parent));
    let is_share = shares.iter().any(|s| s.path == path);
    // A share is left out by itself, whatever is above it.
    let inherited = if is_share { false } else { above };
    if inherited == now {
        places.push(Place {
            path: path.to_path_buf(),
            index: !now,
        });
    }
}

/// How much of `share` the places index.
pub fn share_state(places: &[Place], share: &Path) -> ShareState {
    if places.iter().any(|p| p.path == share && p.index) {
        return ShareState::Whole;
    }
    match places
        .iter()
        .filter(|p| p.index && p.path != share && p.path.starts_with(share))
        .count()
    {
        0 => ShareState::Off,
        n => ShareState::Folders(n),
    }
}

/// Index all of `share`: one place at it, in place of the folders chosen inside it.
pub fn index_share(places: &mut Vec<Place>, share: &Path) {
    places.retain(|p| !(p.index && p.path.starts_with(share)));
    places.push(Place::index(share));
}

/// Index nothing of `share`: every place at or inside it goes.
pub fn stop_share(places: &mut Vec<Place>, share: &Path) {
    places.retain(|p| !p.path.starts_with(share));
}

/// The places in the order the screen lists them, each with how many places hold it, for its
/// indent: sorted by path, so a place comes right after the one it is inside.
pub fn rows(places: &[Place]) -> Vec<(usize, usize)> {
    let mut order: Vec<usize> = (0..places.len()).collect();
    order.sort_by(|&a, &b| places[a].path.cmp(&places[b].path));
    order
        .into_iter()
        .map(|i| {
            let p = &places[i].path;
            let depth = places
                .iter()
                .filter(|q| q.path != *p && p.starts_with(&q.path))
                .count();
            (i, depth)
        })
        .collect()
}

/// Make `path` indexed or left out as `want` says, with the fewest places (`toggle`).
pub fn set(places: &mut Vec<Place>, shares: &[Share], path: &Path, want: bool) {
    if indexed(places, shares, path) != want {
        toggle(places, shares, path);
    }
}

/// The phone's shared storage, which apps see as one folder (Downloads, DCIM, Documents...)
/// and the phone's own Files app calls "Internal storage".
pub const SHARED_STORAGE: &str = "/storage/emulated/0";

/// `path` as the window shows it: on Android, the shared storage by the name the phone gives
/// it ("Internal storage", "Internal storage/Download") rather than its mount path.
pub fn path_words(path: &Path) -> String {
    path_words_on(path, cfg!(target_os = "android"))
}

fn path_words_on(path: &Path, android: bool) -> String {
    if android {
        if let Ok(rest) = path.strip_prefix(SHARED_STORAGE) {
            let rest = rest.display().to_string();
            return if rest.is_empty() {
                "Internal storage".to_string()
            } else {
                format!("Internal storage/{rest}")
            };
        }
    }
    path.display().to_string()
}

#[cfg(test)]
mod tests {

    #[test]
    fn shared_storage_is_called_internal_storage_on_android_only() {
        let p = |s: &str| std::path::PathBuf::from(s);
        assert_eq!(
            path_words_on(&p("/storage/emulated/0"), true),
            "Internal storage"
        );
        assert_eq!(
            path_words_on(&p("/storage/emulated/0/Download"), true),
            "Internal storage/Download"
        );
        assert_eq!(
            path_words_on(&p("/storage/emulated/01"), true),
            "/storage/emulated/01"
        );
        assert_eq!(
            path_words_on(&p("/storage/emulated/0"), false),
            "/storage/emulated/0"
        );
    }
    use super::*;
    use std::path::PathBuf;

    fn share(p: &str) -> Share {
        Share {
            path: PathBuf::from(p),
            drive: None,
        }
    }

    #[test]
    fn the_nearest_place_decides_and_shares_start_left_out() {
        let shares = [share("/h/nas")];
        let places = vec![
            Place::index("/h"),
            Place::leave_out("/h/dl"),
            Place::index("/h/dl/keep"),
        ];
        let at = |p: &str| indexed(&places, &shares, Path::new(p));
        assert!(at("/h/docs"));
        assert!(!at("/h/dl/x"));
        assert!(at("/h/dl/keep/y"));
        assert!(!at("/h/nas/x"));
        assert!(!at("/elsewhere"));
    }

    #[test]
    fn toggling_keeps_the_fewest_places() {
        let shares = [share("/h/nas")];
        let mut places = vec![Place::index("/h")];
        toggle(&mut places, &shares, Path::new("/h/dl"));
        assert_eq!(places, [Place::index("/h"), Place::leave_out("/h/dl")]);
        // Back again: the place goes, it would say what /h says.
        toggle(&mut places, &shares, Path::new("/h/dl"));
        assert_eq!(places, [Place::index("/h")]);
        // A folder of a share: an Index place, the share left out by itself.
        toggle(&mut places, &shares, Path::new("/h/nas/photos"));
        assert_eq!(
            share_state(&places, Path::new("/h/nas")),
            ShareState::Folders(1)
        );
        index_share(&mut places, Path::new("/h/nas"));
        assert_eq!(share_state(&places, Path::new("/h/nas")), ShareState::Whole);
        assert_eq!(places, [Place::index("/h"), Place::index("/h/nas")]);
        // Turning the share itself off drops its place: it is left out by itself.
        toggle(&mut places, &shares, Path::new("/h/nas"));
        assert_eq!(share_state(&places, Path::new("/h/nas")), ShareState::Off);
        assert_eq!(places, [Place::index("/h")]);
        stop_share(&mut places, Path::new("/h/nas"));
        // Picked folders: set as wanted, and nothing for one already so.
        set(&mut places, &shares, Path::new("/h/docs"), true);
        assert_eq!(places, [Place::index("/h")]);
        set(&mut places, &shares, Path::new("/h/tmp"), false);
        assert_eq!(places, [Place::index("/h"), Place::leave_out("/h/tmp")]);
    }

    #[test]
    fn rows_list_a_place_after_the_one_it_is_inside() {
        let places = vec![
            Place::index("/m/b"),
            Place::index("/h"),
            Place::leave_out("/h/dl"),
        ];
        assert_eq!(rows(&places), [(1, 0), (2, 1), (0, 0)]);
    }
}
