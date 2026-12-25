//! The app's engine with its save folder on faultfs: a page that fails its check while a
//! search reads it marks the index damaged, and the next search starts a rebuild that saves
//! the index anew through the mount.

#![cfg(target_os = "linux")]

use engine::{Engine, MemoryLimit, MemorySettings, Profile, Sort, Status};
use faultfs::{mount_for_test, Fault, Options, Rule};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

/// `dirs` folders of `files` files each under `root`, named `fr-<d>-<f>.txt`.
fn fill(root: &Path, dirs: usize, files: usize) {
    for d in 0..dirs {
        let dir = root.join(format!("dir{d}"));
        std::fs::create_dir_all(&dir).unwrap();
        for f in 0..files {
            std::fs::write(dir.join(format!("fr-{d}-{f}.txt")), b"x").unwrap();
        }
    }
}

/// The inode of each file of the save folder, as the source holds them (not through the
/// mount, which numbers by path): a file saved anew is a new file renamed into place.
fn inodes(dir: &Path) -> BTreeMap<String, u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::read_dir(dir)
        .unwrap()
        .filter_map(Result::ok)
        .filter_map(|e| {
            Some((
                e.file_name().to_string_lossy().into_owned(),
                e.metadata().ok()?.ino(),
            ))
        })
        .collect()
}

/// The inodes of the segment files: only a new base (a rebuild) writes them again; the log
/// and the manifest change on every save.
fn segment_inodes(dir: &Path) -> Vec<u64> {
    inodes(dir)
        .into_iter()
        .filter(|(n, _)| n.starts_with("seg-"))
        .map(|(_, i)| i)
        .collect()
}

#[test]
fn a_damaged_page_at_search_start_rebuilds_the_index_through_the_mount() {
    let base = testkit::TempDir::new();
    let (root, src) = (base.join("root"), base.join("src"));
    let (dirs, files) = (20, 150);
    let all = (dirs * files) as u64;
    fill(&root, dirs, files);
    std::fs::create_dir_all(&src).unwrap();
    let Some(m) = mount_for_test(&src, Options::default()) else {
        return;
    };
    let store = m.path().join("store");

    // First run: build, then keep the rows on disk, which saves them paged.
    let app = Engine::saved(vec![root.clone()], store.clone());
    app.index_now();
    app.set_memory_settings(MemorySettings {
        limit: MemoryLimit::Bytes(64 << 20),
        profile: Profile::RowsOnDisk,
    })
    .unwrap();
    assert_eq!(app.search("fr-", Sort::default()).unwrap().count(), all);
    app.shutdown();
    drop(app);

    // Second run: open the save through the mount.
    let app = Engine::saved(vec![root.clone()], store.clone());
    app.index_now();
    let pager = app.pager().expect("opened from the save");
    assert!(!pager.damaged());
    let saved_dir = src.join("store");
    let before = segment_inodes(&saved_dir);
    assert!(
        !before.is_empty(),
        "no segment files in {:?}",
        inodes(&saved_dir)
    );

    // Every segment page comes back with flipped bytes, read cold.
    m.set_rules(vec![
        Rule::new("seg-*", Fault::Flip(0xff)).range(4096, u64::MAX)
    ]);
    pager.clear();
    let shown = app
        .search("fr-", Sort::default())
        .unwrap()
        .rows(0, 100)
        .len();
    assert!(pager.damaged(), "{:?} {:?}", pager.stats(), m.stats());
    assert!(m.stats().faults > 0);
    eprintln!(
        "damaged after a first screen of {shown} rows; faults {}",
        m.stats().faults
    );
    // The disk heals; the next search sees the damage as it starts and asks for a rebuild.
    m.set_rules(Vec::new());
    let writes = m.stats().writes;
    let t = Instant::now();
    let _ = app.search("fr-", Sort::default()).unwrap().count();
    let end = t + Duration::from_secs(60);
    loop {
        let saved = segment_inodes(&saved_dir) != before && m.stats().writes > writes;
        let ready = matches!(app.status(), Status::Ready { .. });
        if saved && ready && app.search("fr-", Sort::default()).unwrap().count() == all {
            break;
        }
        assert!(
            Instant::now() < end,
            "never saved anew: {:?}, writes {} -> {}",
            app.status(),
            writes,
            m.stats().writes
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    eprintln!(
        "rebuilt and saved anew through the mount in {:.2} s ({} writes)",
        t.elapsed().as_secs_f64(),
        m.stats().writes - writes
    );
    if let Some(p) = app.pager() {
        assert!(!p.damaged(), "the rebuilt index reads clean");
    }
    app.shutdown();
    drop(app);

    // Third run: the new save opens through the mount, undamaged, and finds everything.
    let app = Engine::saved(vec![root.clone()], store.clone());
    app.index_now();
    assert_eq!(app.search("fr-", Sort::default()).unwrap().count(), all);
    let p = app.pager().expect("opened from the save");
    p.clear();
    let _ = app.search("fr-", Sort::default()).unwrap().rows(0, 100);
    assert!(!p.damaged());
    app.shutdown();
    drop(app);
}
