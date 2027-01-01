//! What a saved index is of: its folders and attributes, and whether a walk or a save is whole
//! enough to be it.

use crate::{components, path_of, tiny, AttrSet};
use index_core::{Snapshot, Store, StoreOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Whether an index was saved in `dir`, the big profile's or the tiny one's: an app ran
/// there before, even if it never saved settings. A client that must never walk the whole
/// disk (Android's background job) checks it before it opens the save.
pub fn indexed_before(dir: &Path) -> bool {
    // The tiny profile writes its two files in turn and deletes the older: either may be
    // the one there.
    Store::saved_identity(dir).is_ok()
        || dir.join(tiny::FILE).exists()
        || dir.join(tiny::FILE_B).exists()
}

/// The file beside the saved index with the folders it lacks the contents of
/// (`Engine::save_failures`).
pub(crate) const FAILED: &str = "failed";

/// Where the usage history is kept for an index saved in `index_dir`: beside it, as
/// `usage.tsv`. It is per user and never part of a shared index.
pub fn usage_path(index_dir: &Path) -> PathBuf {
    index_dir.with_file_name("usage.tsv")
}

/// Where the index is saved by default: `$XDG_DATA_HOME` or `~/.local/share` on Linux,
/// `%LOCALAPPDATA%` on Windows, then `dizzy-spell/index`; in its own folder for a portable copy
/// (`oskit::dirs::portable`).
pub fn default_index_dir() -> Option<PathBuf> {
    Some(oskit::dirs::app_data()?.join("index"))
}

/// What a saved index is for: its roots, sorted and without repeats, each as its number of
/// components and then each component as its length and bytes (lengths as u64, little-endian),
/// so that no name can make two sets of roots look alike; then, only when the index keeps
/// optional attributes, their set as one byte. A saved index for other roots or other
/// attributes is not opened, so changing the attributes builds the index again, and a save
/// without attributes has the identity it had before attributes existed.
pub(crate) fn identity(roots: &[PathBuf], attrs: AttrSet) -> Vec<u8> {
    let mut r: Vec<Vec<Vec<u8>>> = roots.iter().map(|p| components(p)).collect();
    r.sort();
    r.dedup();
    let mut out = Vec::new();
    let len = |out: &mut Vec<u8>, n: usize| out.extend_from_slice(&(n as u64).to_le_bytes());
    len(&mut out, r.len());
    for root in &r {
        len(&mut out, root.len());
        for c in root {
            len(&mut out, c.len());
            out.extend_from_slice(c);
        }
    }
    if !attrs.is_empty() {
        out.push(attrs.bits());
    }
    out
}

/// The attributes an `identity` names; `None` for bytes that are not one.
pub(crate) fn identity_attrs(id: &[u8]) -> Option<AttrSet> {
    let mut at = 0usize;
    let len = |at: &mut usize| -> Option<usize> {
        let b = id.get(*at..at.checked_add(8)?)?;
        *at += 8;
        usize::try_from(u64::from_le_bytes(b.try_into().ok()?)).ok()
    };
    for _ in 0..len(&mut at)? {
        for _ in 0..len(&mut at)? {
            let n = len(&mut at)?;
            at = at.checked_add(n)?;
        }
    }
    match id.get(at..)? {
        [] => Some(AttrSet::EMPTY),
        [b] => AttrSet::from_bits(*b).filter(|a| !a.is_empty()),
        _ => None,
    }
}

/// What `snap` holds outside `roots`: the highest entries that are neither a root, inside
/// one, nor a folder on the way to one. Only the folders on the way are looked into.
pub(crate) fn outside_roots(snap: &Snapshot, roots: &[PathBuf]) -> Vec<PathBuf> {
    let roots: Vec<Vec<Vec<u8>>> = roots.iter().map(|r| components(r)).collect();
    if roots.iter().any(Vec::is_empty) {
        // `/`: everything is inside it.
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut stack: Vec<(index_core::FolderId, Vec<Vec<u8>>)> = vec![(index_core::ROOT, Vec::new())];
    while let Some((f, at)) = stack.pop() {
        for hit in snap.children(f).unwrap_or_default() {
            let Some(name) = snap.path(hit).and_then(|p| p.last().map(|n| n.to_vec())) else {
                continue;
            };
            let mut p = at.clone();
            p.push(name);
            let refs: Vec<&[u8]> = p.iter().map(Vec::as_slice).collect();
            if roots.iter().any(|r| r.starts_with(&p) && r.len() > p.len()) {
                if let Some(g) = snap.folder_by_path(&refs) {
                    stack.push((g, p));
                }
            } else if !roots.iter().any(|r| p.starts_with(r)) {
                out.push(path_of(&refs));
            }
        }
    }
    out.sort();
    out
}

/// Err saying why, when `walked` is too far from a whole picture of its roots to build an
/// index from alone: a root could not be reached (a share offline), or many folders could not
/// be listed for another reason than permission (a share dropped mid-listing), or the walk
/// found less than half of what the index it replaces holds (`held`) while some could not.
/// An index built from it would lose what the one it replaces holds there; sent as changes,
/// the walk leaves that in place.
///
/// A few folders cut short among many do not stop the build: one folder of a NAS that timed
/// out must not keep millions of others, and new settings, from being used. Their entries are
/// built, without what is inside them, until the watcher lists them again (`Failures::due`);
/// `Engine::failed_folders` names them meanwhile. A few is at most one in `CUT_SHORT_RATIO` of
/// the folders the walk met.
///
/// Share folders a walk skipped as unchanged (`Walked::skipped_unchanged`) are missing the
/// same way. `rebuild` walks with a new watcher's `walk`, which never skips, so this only
/// guards against that changing.
pub(crate) fn whole(walked: &ingest::Walked, held: Option<u64>) -> Result<(), String> {
    if let Some(root) = walked.unreachable_roots().first() {
        return Err(format!("{} cannot be reached", root.display()));
    }
    if walked.skipped_unchanged() > 0 {
        return Err("the walk skipped folders it did not list".into());
    }
    let cut = walked.cut_short();
    if cut == 0 {
        return Ok(());
    }
    if few_cut_short(cut, walked.folders() as u64, walked.entries() as u64, held) {
        return Ok(());
    }
    Err(match cut {
        1 => "a folder could not be listed in full".into(),
        n => format!("{n} folders could not be listed in full"),
    })
}

/// Whether `cut` folders cut short, of the `folders` a walk met that found `entries`, are few
/// enough to build from it (`whole`): at most one in `CUT_SHORT_RATIO`, and the walk found at
/// least half of what the index it replaces holds (`held`).
pub(crate) fn few_cut_short(cut: u64, folders: u64, entries: u64, held: Option<u64>) -> bool {
    cut.saturating_mul(CUT_SHORT_RATIO) <= folders
        && held.is_none_or(|h| entries.saturating_mul(2) >= h)
}

/// See `whole`: past one folder cut short in this many, a walk is taken for a share that
/// dropped, not for a few folders that failed.
const CUT_SHORT_RATIO: u64 = 50;

/// Open the save in `dir` of `roots` keeping attributes other than `attrs`, if there is one:
/// its manifest names one of the identities these roots have with another set.
pub(crate) fn open_other_attributes(
    dir: &Path,
    roots: &[PathBuf],
    attrs: AttrSet,
    places: bool,
    opt: StoreOptions,
) -> Option<(Store, Arc<Snapshot>)> {
    let saved = Store::saved_identity(dir).ok()?;
    // With roots from the places, a save of other roots too (`Engine::saved_for_places`):
    // the rebuild replaces it whole.
    let other_roots = places && identity_attrs(&saved).is_some_and(|a| a != attrs);
    (other_roots
        || (0..=u8::MAX)
            .filter_map(AttrSet::from_bits)
            .any(|other| other != attrs && identity(roots, other) == saved))
    .then(|| Store::open(dir, &saved, opt).ok())
    .flatten()
}

/// What the index saved in `dir` keeps, the tiny file's if one is there, when that is `wanted`
/// without `lag` (`Engine::lags`).
pub(crate) fn saved_before(dir: &Path, wanted: AttrSet, lag: AttrSet) -> Option<AttrSet> {
    let before = wanted.without(lag);
    if before == wanted {
        return None;
    }
    let kept = match tiny::newest(dir) {
        Some(file) => tiny::keeps(&dir.join(file))?,
        None => identity_attrs(&Store::saved_identity(dir).ok()?)?,
    };
    (kept == before).then_some(before)
}

/// Settings attributes that ask for exactly `attrs`.
pub(crate) fn attributes_of(attrs: AttrSet) -> ingest::Attributes {
    ingest::Attributes {
        created: attrs.contains(AttrSet::CREATED),
        accessed: attrs.contains(AttrSet::ACCESSED),
        flags: attrs.contains(AttrSet::FLAGS),
        owner: attrs.contains(AttrSet::OWNER),
    }
}
