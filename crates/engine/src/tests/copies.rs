//! Showing equal copies as one row.

use super::support::*;
use crate::*;

#[test]
fn merging_copies_gives_one_row_per_name_and_size_in_every_order() {
    let es = tree_with_copies(7);
    let engine = engine_of(&es);
    for text in [
        "",
        "a",
        "b.rs",
        "a type:doc",
        "type:folder",
        "type:image",
        "type:app",
    ] {
        for (by, descending) in [
            (SortBy::Name, false),
            (SortBy::Name, true),
            (SortBy::Path, false),
            (SortBy::Size, true),
            (SortBy::Modified, false),
            (SortBy::Type, true),
        ] {
            let sort = Sort { by, descending };
            let plain = engine.search(text, sort).unwrap();
            let want = copies_by_hand(&plain.rows(0, 100_000));
            let mut untyped = plain.query().clone();
            untyped.file_type = None;
            let all = copies_by_hand(&engine.search_query(untyped, sort).rows(0, 100_000));
            let h = engine.search(text, sort).unwrap().merging(true);
            let at = format!("{text:?} {sort:?}");
            assert!(h.merges(), "{at}");
            // Nothing is built before it is asked for: the count is only bounded.
            assert!(h.copies_at(0, 10).is_empty(), "{at}");
            assert!(!h.is_kept(), "{at}");
            // From the full index that bound is a count of its own.
            assert!(!h.bounds_count() && !plain.bounds_count(), "{at}");
            assert!(h.is_small() && plain.is_small(), "{at}");
            match h.quick_count() {
                Count::AtMost(n) => assert!(n >= want.len() as u64, "{at}"),
                Count::Exact(n) => panic!("exact {n} before the groups: {at}"),
            }
            let rows = h.rows(0, 100_000);
            let firsts: Vec<PathBuf> = want.iter().map(|g| g[0].clone()).collect();
            let got: Vec<PathBuf> = rows.iter().map(|r| r.path.clone()).collect();
            assert_eq!(got, firsts, "{at}");
            assert_eq!(h.count(), want.len() as u64, "{at}");
            assert!(matches!(h.quick_count(), Count::Exact(n) if n == want.len() as u64));
            assert!(h.keep() && h.is_kept() && h.kept_in_memory(), "{at}");
            let sizes: Vec<u32> = want.iter().map(|g| g.len() as u32).collect();
            assert_eq!(h.copies_at(0, 100_000), sizes, "{at}");
            assert_eq!(
                h.copies_at(3, 2),
                sizes[3.min(sizes.len())..5.min(sizes.len())]
            );
            assert_eq!(h.rows_kept(2, 3).unwrap(), h.rows(2, 3), "{at}");
            for (i, g) in want.iter().enumerate() {
                let copies: Vec<PathBuf> = h.copies(i).into_iter().map(|r| r.path).collect();
                assert_eq!(&copies, g, "{at} group {i}");
            }
            assert!(h.copies(want.len()).is_empty());
            // Every tab counts groups, as the list shows them.
            let tc = h.type_counts();
            match h.query().file_type {
                // Not a tab: the tabs count its matches, and it counts its groups.
                Some(FileType::Apps) => assert_eq!(tc.apps, want.len() as u64, "{at}"),
                own => {
                    assert_eq!(tc.all, all.len() as u64, "{at}");
                    if let Some(t) = own {
                        assert_eq!(tc.get(t), want.len() as u64, "{at}");
                    }
                }
            }
        }
    }
    let merged = engine.search("", Sort::default()).unwrap().merging(true);
    merged.count();
    assert!(
        merged.copies_at(0, 100_000).iter().any(|&n| n > 1),
        "the tree has copies"
    );
}

#[test]
fn without_merging_a_row_is_its_own_only_copy() {
    let es = tree_with_copies(9);
    let engine = engine_of(&es);
    let h = engine.search("a", Sort::default()).unwrap();
    assert!(!h.merges(), "off by default");
    let rows = h.rows(0, 100_000);
    assert_eq!(h.count(), rows.len() as u64);
    assert!(h.copies_at(0, 10).is_empty());
    assert_eq!(h.copies(1), h.rows(1, 1));
}

#[test]
fn a_search_inside_files_never_merges() {
    let es = tree_with_copies(11);
    let engine = engine_of(&es);
    let h = engine
        .search("content:x", Sort::default())
        .unwrap()
        .merging(true);
    assert!(!h.merges());
    assert!(h.merged().is_none());
}

#[test]
fn the_tiny_profile_merges_copies_too() {
    let base = testkit::TempDir::new();
    let store = base.join("index");
    let root = base.join("root");
    for d in ["a", "b", "c"] {
        let dir = root.join(d);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Same.txt"), b"xy").unwrap();
        std::fs::write(dir.join(format!("only-{d}.txt")), b"x").unwrap();
    }
    std::fs::write(root.join("c").join("SAME.TXT2"), b"xy").unwrap();
    std::fs::write(root.join("b").join("same.txt"), b"xy").ok();
    let e = Engine::saved(vec![root.clone()], store.clone());
    e.set_memory_settings(MemorySettings {
        limit: MemoryLimit::Auto,
        profile: Profile::Tiny,
    })
    .unwrap();
    e.index_now();
    wait_tiny(&e);
    for by in [SortBy::Name, SortBy::Path, SortBy::Size, SortBy::Type] {
        let sort = Sort {
            by,
            descending: false,
        };
        let want = copies_by_hand(&e.search("txt", sort).unwrap().rows(0, 1000));
        let h = e.search("txt", sort).unwrap().merging(true);
        let got: Vec<Vec<PathBuf>> = (0..h.count() as usize)
            .map(|i| h.copies(i).into_iter().map(|r| r.path).collect())
            .collect();
        assert_eq!(got, want, "{sort:?}");
        assert!(want.iter().any(|g| g.len() >= 3), "{want:?}");
        assert!(h.kept_in_memory());
    }
    e.shutdown();
}
