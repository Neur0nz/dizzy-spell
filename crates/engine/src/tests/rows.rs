//! What a result row shows and does.

use super::support::*;
use crate::*;
use index_core::{Attrs, Writer, NO_PARENT};
use std::collections::BTreeSet;

#[test]
fn walks_a_real_folder_and_acts() {
    let dir = testkit::TempDir::new();
    std::fs::create_dir_all(dir.join("Sub Dir")).unwrap();
    std::fs::write(dir.join("Sub Dir").join("Notes.md"), b"hello").unwrap();
    std::fs::write(dir.join("other.txt"), b"").unwrap();
    let engine = Engine::new(vec![dir.to_path_buf()]);
    engine.index_now();
    assert!(
        matches!(engine.status(), Status::Ready { .. }),
        "{:?}",
        engine.status()
    );
    let h = engine.search("notes ext:md", Sort::default()).unwrap();
    let rows = h.rows(0, 10);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].path, dir.join("Sub Dir").join("Notes.md"));
    assert_eq!(rows[0].size, 5);
    assert_eq!(rows[0].ext, "md");
    assert_eq!(act(&rows[0]).unwrap(), rows[0].path);
    let h = engine
        .search(
            &format!("in:\"{}\" o", dir.join("Sub Dir").display()),
            Sort::default(),
        )
        .unwrap();
    assert_eq!(h.count(), 1);
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(matches!(act(&rows[0]), Err(ActError::Gone(_))));
}

/// The status panel's facts: entries counted per place, the layout in use, and no walk
/// once the index is ready.
#[test]
fn overview_counts_places_and_says_how_the_index_is_held() {
    let dir = testkit::TempDir::new();
    std::fs::create_dir_all(dir.join("a").join("deep")).unwrap();
    std::fs::create_dir_all(dir.join("b")).unwrap();
    std::fs::write(dir.join("a").join("deep").join("x.txt"), b"x").unwrap();
    std::fs::write(dir.join("a").join("y.txt"), b"y").unwrap();
    std::fs::write(dir.join("b").join("z.txt"), b"z").unwrap();
    let engine = Engine::new(vec![dir.to_path_buf()]);
    engine.index_now();
    let count = |places: &[PathBuf]| {
        let c = engine.place_counts(places).unwrap();
        let n: Vec<u64> = c.places.iter().map(|(_, n)| *n).collect();
        let Status::Ready { entries, .. } = engine.status() else {
            panic!("{:?}", engine.status());
        };
        assert_eq!(c.total, entries, "the whole is what the status says");
        n
    };
    // A place counts itself; dir, which holds the others, also what leads to it: all there is.
    let way = components(&dir).len() as u64;
    let all = [dir.to_path_buf(), dir.join("a"), dir.join("b")];
    assert_eq!(count(&all), [6 + way, 4, 2]);
    assert_eq!(count(&all[..1]), [6 + way]);
    let o = engine.overview();
    assert!(o.walk.is_none(), "{:?}", o.walk);
    assert!(!o.storage.tiny);
    assert!(o.memory.is_some_and(|m| m > 0));
}

/// A random name of 1-8 bytes that no file system path splits: on Unix any bytes but `/`
/// and NUL, invalid UTF-8 included; on Windows UTF-8 with now and then an unpaired surrogate
/// in WTF-8 (ED A0-BF 80-BF), never `\\`, `/` or `:`.
fn odd_name(g: &mut Gen) -> Vec<u8> {
    let len = 1 + g.below(8) as usize;
    let mut name = Vec::new();
    while name.len() < len {
        match g.below(8) {
            0 if cfg!(windows) => {
                name.extend_from_slice(&[0xED, 0xA0 + g.below(32) as u8, 0x80 + g.below(64) as u8])
            }
            0 => name.push(0x80 + g.below(128) as u8),
            1 => name.extend_from_slice("é".as_bytes()),
            2 => name.extend_from_slice("日本".as_bytes()),
            _ => {
                let b = 1 + g.below(126) as u8;
                if b != b'/' && !(cfg!(windows) && (b == b'\\' || b == b':')) {
                    name.push(b);
                }
            }
        }
    }
    name
}

/// `row` writes each path in one buffer (`Snapshot::write_path`): the same path, folder and
/// name as joining `Snapshot::path`'s names with `path_of`, for random byte names.
#[test]
fn row_paths_match_path_of() {
    for seed in 0..testkit::scaled(40) as u64 {
        let mut g = Gen(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let mut es: Vec<E> = Vec::new();
        for c in components(Path::new("/r")) {
            es.push(E {
                parent: es.len().checked_sub(1).map_or(NO_PARENT, |p| p as u32),
                name: c,
                is_dir: true,
                size: 0,
                modified: 0,
            });
        }
        let mut dirs = vec![es.len() as u32 - 1];
        let mut taken: BTreeSet<(u32, Vec<u8>)> = BTreeSet::new();
        while es.len() < 200 {
            let parent = dirs[g.below(dirs.len() as u64) as usize];
            let name = odd_name(&mut g);
            if !taken.insert((parent, name.clone())) {
                continue;
            }
            let is_dir = g.below(3) == 0;
            if is_dir {
                dirs.push(es.len() as u32);
            }
            es.push(E {
                parent,
                name,
                is_dir,
                size: 1,
                modified: 0,
            });
        }
        let snap = Snapshot::new(Arc::new(base_of(&es)));
        let mut seen = 0;
        let mut todo = vec![index_core::ROOT];
        while let Some(f) = todo.pop() {
            for h in snap.children(f).unwrap() {
                let comps = snap.path(h).unwrap();
                let want = path_of(&comps.iter().map(|c| &c[..]).collect::<Vec<&[u8]>>());
                let r = row(&snap, h).unwrap();
                assert_eq!(r.path, want, "seed {seed}");
                // A drive (`C:\`, the first row on Windows) has no folder, as `row` gives it.
                assert_eq!(
                    r.folder,
                    want.parent().map(Path::to_path_buf).unwrap_or_default(),
                    "seed {seed}"
                );
                assert_eq!(
                    r.path,
                    path_in(&es, comps_index(&es, &comps)),
                    "seed {seed}"
                );
                if let Some(d) = snap.entry(h).unwrap().folder {
                    todo.push(d);
                }
                seen += 1;
            }
        }
        assert_eq!(seen, es.len(), "seed {seed}: every entry visited");
    }
}

/// The index in `es` of the entry these names reach.
fn comps_index(es: &[E], comps: &[index_core::Name<'_>]) -> usize {
    let mut at = NO_PARENT;
    for c in comps {
        at = (0..es.len())
            .find(|&i| es[i].parent == at && es[i].name[..] == c[..])
            .expect("an entry of the tree") as u32;
    }
    at as usize
}

#[test]
fn paths_round_trip() {
    for p in ["/home/u/a b", "/x"] {
        if cfg!(unix) {
            let c = components(Path::new(p));
            let refs: Vec<&[u8]> = c.iter().map(|v| v.as_slice()).collect();
            assert_eq!(path_of(&refs), PathBuf::from(p));
        }
    }
}

#[test]
fn rows_leave_out_the_attributes_the_index_does_not_keep() {
    let es = tree(6, 120);
    let engine = engine_of(&es);
    let rows = engine.search("", Sort::default()).unwrap().rows(0, 1000);
    assert_eq!(rows.len(), es.len());
    for r in rows {
        assert_eq!(
            (r.created, r.accessed, &r.owner, r.flags),
            (None, None, &None, None),
            "{}",
            r.path.display()
        );
    }
}

/// Rows carry the values of the attributes the index keeps, and only those; an unknown time
/// is `None`, and the owner is shown by name where one is known.
#[test]
fn rows_carry_the_attributes_the_index_keeps() {
    let es = tree(6, 120);
    for attrs in [
        all_attrs(),
        AttrSet::CREATED,
        AttrSet::OWNER.union(AttrSet::FLAGS),
    ] {
        let engine = engine_kept(&es, attrs);
        let rows = engine.search("", Sort::default()).unwrap().rows(0, 1000);
        assert_eq!(rows.len(), es.len());
        let by_path: std::collections::HashMap<PathBuf, usize> =
            (0..es.len()).map(|i| (path_in(&es, i), i)).collect();
        for r in rows {
            let x = extra_of(by_path[&r.path]);
            let kept = |a: AttrSet| attrs.contains(a);
            let created = (x.created != Attrs::UNKNOWN_TIME).then_some(x.created);
            assert_eq!(
                (r.created, r.accessed, r.owner.clone(), r.flags),
                (
                    created.filter(|_| kept(AttrSet::CREATED)),
                    kept(AttrSet::ACCESSED).then_some(x.accessed),
                    kept(AttrSet::OWNER).then(|| users::name_of(x.owner)),
                    kept(AttrSet::FLAGS).then_some(x.flags),
                ),
                "{} {attrs:?}",
                r.path.display()
            );
        }
    }
}

#[test]
fn folder_rows_show_their_totals_and_sort_by_them() {
    // /r/big/{a.bin 900, deep/b.bin 300}, /r/small/c.bin 1000, /r/empty, /r/d.bin 1100.
    let entries: Vec<E> = {
        let mut es: Vec<E> = Vec::new();
        for c in components(Path::new("/r")) {
            es.push(E {
                parent: es.len().checked_sub(1).map_or(NO_PARENT, |p| p as u32),
                name: c,
                is_dir: true,
                size: 0,
                modified: 0,
            });
        }
        let r = es.len() as u32 - 1;
        let mut add = |parent: u32, name: &str, is_dir: bool, size: u64| {
            es.push(E {
                parent,
                name: name.as_bytes().to_vec(),
                is_dir,
                size,
                modified: 0,
            });
            es.len() as u32 - 1
        };
        let big = add(r, "big", true, 0);
        add(big, "a.bin", false, 900);
        let deep = add(big, "deep", true, 0);
        add(deep, "b.bin", false, 300);
        let small = add(r, "small", true, 0);
        add(small, "c.bin", false, 1000);
        add(r, "empty", true, 0);
        add(r, "d.bin", false, 1100);
        es
    };
    let engine = Engine::new(vec![PathBuf::from("/r")]);
    let feed = engine.install(base_of(&entries));
    let sort = Sort {
        by: SortBy::Size,
        descending: true,
    };
    let names = |h: &Handle| -> Vec<(String, u64, bool)> {
        h.rows(0, 100)
            .into_iter()
            .map(|r| (r.name, r.size, r.folder_total))
            .collect()
    };
    let h = engine.search("", sort).unwrap();
    let got = names(&h);
    assert_eq!(h.count(), got.len() as u64);
    // Leave out the drive above /r on Windows (`C:`), which holds the same total as /r.
    let got: Vec<_> = got.into_iter().filter(|r| !r.0.ends_with(':')).collect();
    assert_eq!(
        &got[..2],
        &[("r".into(), 3300, true), ("big".into(), 1200, true)]
    );
    let h = engine.search("b", sort).unwrap();
    let want: Vec<(String, u64, bool)> = vec![
        ("big".into(), 1200, true),
        ("d.bin".into(), 1100, false),
        ("c.bin".into(), 1000, false),
        ("a.bin".into(), 900, false),
        ("b.bin".into(), 300, false),
    ];
    assert_eq!(names(&h), want);
    // A change below a folder reaches its total and every folder above it.
    let deep = under_r(&[b"big", b"deep"]);
    feed.send(Box::new(move |w: &mut Writer| {
        let deep: Vec<&[u8]> = deep.iter().map(Vec::as_slice).collect();
        let deep = w.resolve(&deep).expect("the folder");
        w.put_file(deep, b"new.bin", 5000, 0).unwrap();
    }))
    .unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    loop {
        let h = engine.search("deep", Sort::default()).unwrap();
        if h.rows(0, 1).first().map(|r| r.size) == Some(5300) {
            break;
        }
        assert!(
            Instant::now() < end,
            "the change reaches the folder's total"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let h = engine.search("big", Sort::default()).unwrap();
    assert_eq!(h.rows(0, 1)[0].size, 6200);
}

/// However many places there are, empty ones and one that is not there among them, those that
/// lie in no other add up to what the status says the index holds.
#[test]
fn the_places_add_up_to_the_whole_index() {
    let dir = testkit::TempDir::new();
    for (place, files) in [("a", 3), ("b", 0), ("c/deep", 5)] {
        std::fs::create_dir_all(dir.join(place)).unwrap();
        for i in 0..files {
            std::fs::write(dir.join(place).join(format!("{i}.txt")), b"x").unwrap();
        }
    }
    let roots: Vec<PathBuf> = ["a", "b", "c/deep"].map(|p| dir.join(p)).into();
    let engine = Engine::new(roots.clone());
    assert_eq!(engine.place_counts(&roots), None, "no index yet");
    engine.index_now();
    let gone = [roots.clone(), vec![dir.join("gone")]].concat();
    for places in [&roots, &gone] {
        let c = engine.place_counts(places).unwrap();
        let sum: u64 = c.places.iter().map(|(_, n)| n).sum();
        let Status::Ready { entries, .. } = engine.status() else {
            panic!("{:?}", engine.status());
        };
        assert_eq!((sum, c.total), (entries, entries), "{c:?}");
        assert_eq!(c.places[2].1, 6, "{c:?}");
    }
    engine.shutdown();
}
