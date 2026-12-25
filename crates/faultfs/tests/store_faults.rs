//! A saved index read through faultfs: a read that fails, comes back short, ends early, comes
//! back with flipped bytes or from a file replaced while open. Every query must finish, and the
//! pager must be marked damaged exactly when what it read cannot be trusted.

#![cfg(target_os = "linux")]

mod common;

use common::*;
use faultfs::{mount_for_test, Fault, Options, Rule};
use std::path::{Path, PathBuf};

const ROWS: usize = 40_000;

struct Fixture {
    mount: faultfs::Mount,
    /// The answers read straight from the source, no mount.
    clean: Vec<String>,
    /// Holds what is mounted, so it goes last.
    base: testkit::TempDir,
}

fn fixture() -> Option<Fixture> {
    let base = testkit::TempDir::new();
    let src = base.join("src");
    save_store(&src, 7, ROWS);
    let clean = {
        let (store, snap) = open_disk(&src);
        let e = engine_on(&snap);
        let a = answers(&e, store.pager());
        assert!(!store.pager().damaged());
        a
    };
    let mount = mount_for_test(&src, Options::default())?;
    Some(Fixture { mount, clean, base })
}

/// Open the index through the mount, trace the pages the queries read, then run them again
/// under `rules` built from that trace. Returns (answers under the rules, damaged, faults).
fn under(
    f: &Fixture,
    rules: impl FnOnce(&[(PathBuf, u64, u32)]) -> Vec<Rule>,
) -> (Vec<String>, bool, u64) {
    let (store, snap) = open_disk(f.mount.path());
    let e = engine_on(&snap);
    let pager = store.pager().clone();
    f.mount.trace(true);
    let a = answers(&e, &pager);
    let trace = f.mount.trace(false);
    assert_eq!(a, f.clean, "through the mount, no faults");
    assert!(!pager.damaged());
    f.mount.set_rules(rules(&trace));
    let before = f.mount.stats().faults;
    let p = pager.clone();
    let got = within(120, move || answers(&e, &p));
    let faults = f.mount.stats().faults - before;
    f.mount.set_rules(Vec::new());
    let damaged = pager.damaged();
    drop(snap);
    drop(store);
    (got, damaged, faults)
}

/// A rule on the page of the middle paged read of a segment file.
fn middle_page(trace: &[(PathBuf, u64, u32)], fault: Fault) -> Vec<Rule> {
    let reads = reads_of(trace, "seg-");
    assert!(
        reads.len() >= 10,
        "the queries read few segment pages: {}",
        reads.len()
    );
    let (p, at, _) = &reads[reads.len() / 2];
    let name = p.file_name().unwrap().to_string_lossy().into_owned();
    vec![Rule::new(&name, fault).range(*at, *at + 4096)]
}

#[test]
fn eio_on_one_page_marks_the_pager_damaged() {
    let Some(f) = fixture() else { return };
    let (_, damaged, faults) = under(&f, |t| middle_page(t, Fault::Eio));
    assert!(faults > 0, "the rule never fired");
    assert!(damaged, "a failed read must mark the pager damaged");
}

#[test]
fn a_flipped_page_fails_its_checksum() {
    let Some(f) = fixture() else { return };
    let (_, damaged, faults) = under(&f, |t| middle_page(t, Fault::Flip(0x5a)));
    assert!(faults > 0, "the rule never fired");
    assert!(
        damaged,
        "a page with flipped bytes must mark the pager damaged"
    );
}

#[test]
fn short_reads_are_read_again_and_change_nothing() {
    let Some(f) = fixture() else { return };
    // Every read of every segment page returns at most 1000 bytes: the pager's read_exact
    // asks again for the rest.
    let (got, damaged, faults) = under(&f, |_| {
        vec![Rule::new("seg-*", Fault::Short(1000)).range(4096, u64::MAX)]
    });
    assert!(faults > 0, "the rule never fired");
    assert!(!damaged, "short reads that complete are not damage");
    assert_eq!(got, f.clean);
}

#[test]
fn a_file_that_ends_early_marks_the_pager_damaged() {
    let Some(f) = fixture() else { return };
    let (_, damaged, faults) = under(&f, |t| {
        let mut r = middle_page(t, Fault::Eof);
        r[0].end = u64::MAX;
        r
    });
    assert!(faults > 0, "the rule never fired");
    assert!(
        damaged,
        "a read past where the file seems to end must mark the pager damaged"
    );
}

/// The files of the store whose names start with `seg-`.
fn segments(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("seg-"))
        .collect();
    v.sort();
    v
}

#[test]
fn a_segment_replaced_while_open_by_another_index_is_damage() {
    let Some(f) = fixture() else {
        return;
    };
    // Another index of the same shape, from another tree: same file names, other contents.
    let other = f.base.join("other");
    save_store(&other, 99, ROWS);
    let names = segments(&f.base.join("src"));
    assert_eq!(names, segments(&other));
    let (_, damaged, _) = under(&f, |_| {
        for n in &names {
            f.mount.replace(Path::new(n), &other.join(n)).unwrap();
        }
        Vec::new()
    });
    assert!(
        damaged,
        "pages of another file must fail their checks (nonce and sums)"
    );
}

#[test]
fn a_segment_replaced_while_open_by_the_same_bytes_is_not_damage() {
    let Some(f) = fixture() else {
        return;
    };
    let copy = f.base.join("copy");
    std::fs::create_dir_all(&copy).unwrap();
    let names = segments(&f.base.join("src"));
    for n in &names {
        std::fs::copy(f.base.join("src").join(n), copy.join(n)).unwrap();
    }
    let (got, damaged, _) = under(&f, |_| {
        for n in &names {
            f.mount.replace(Path::new(n), &copy.join(n)).unwrap();
        }
        Vec::new()
    });
    assert!(
        !damaged,
        "an equal file (same nonce, same sums) reads as before"
    );
    assert_eq!(got, f.clean);
}

#[test]
fn a_replace_rule_fires_mid_query() {
    let Some(f) = fixture() else {
        return;
    };
    let other = f.base.join("other");
    save_store(&other, 99, ROWS);
    let (_, damaged, faults) = under(&f, |t| {
        let reads = reads_of(t, "seg-");
        let (p, _, _) = &reads[reads.len() / 2];
        let name = p.file_name().unwrap().to_string_lossy().into_owned();
        // The fifth paged read of that segment swaps it for the other index's.
        vec![Rule::new(&name, Fault::Replace(other.join(&name)))
            .range(4096, u64::MAX)
            .after(4)]
    });
    assert!(faults > 0, "the rule never fired");
    assert!(damaged);
}

/// A fresh index saved over the store while it is open, by renaming new files over the old
/// names (through the mount, as a second app or a rebuild would): the handles already open go
/// on reading the old files, and the answers stay the old index's, undamaged. On Linux the
/// pager reads through the handle it opened (`Source::reopen`), so this checks that nothing
/// reads by name again; the nonce check in `PagedFile::fresh_handle` matters only
/// where a handle is opened anew by name (Windows), which FUSE cannot reach.
#[test]
fn a_fresh_index_renamed_over_the_open_store_is_not_read() {
    let Some(f) = fixture() else {
        return;
    };
    let other = f.base.join("other");
    save_store(&other, 99, ROWS);
    let names = segments(&f.base.join("src"));
    assert_eq!(names, segments(&other));
    // Opened before the rename, with no page read yet.
    let (store, snap) = open_disk(f.mount.path());
    for n in &names {
        let tmp = f.mount.path().join(format!("{n}.new"));
        std::fs::copy(other.join(n), &tmp).unwrap();
        std::fs::rename(&tmp, f.mount.path().join(n)).unwrap();
    }
    let e = engine_on(&snap);
    let pager = store.pager().clone();
    let got = within(120, move || answers(&e, &pager));
    assert!(
        !store.pager().damaged(),
        "the old handles read the old files"
    );
    assert_eq!(got, f.clean);
}
