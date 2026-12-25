//! The passthrough keeps a real file system's rules for open files: a handle reads the file it
//! opened after the name is removed or another file is renamed over it.

#![cfg(target_os = "linux")]

use faultfs::{mount_for_test, DeviceSpec, Options};
use std::io::Read;
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};

#[test]
fn an_open_file_outlives_its_name() {
    let base = testkit::TempDir::new();
    let src = base.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("a"), b"old a").unwrap();
    std::fs::write(src.join("b"), b"old b").unwrap();
    let Some(m) = mount_for_test(&src, Options::default()) else {
        return;
    };
    let (a, b) = (m.path().join("a"), m.path().join("b"));
    let old_a = std::fs::File::open(&a).unwrap();
    let old_b = std::fs::File::open(&b).unwrap();

    // Another file renamed over `a`.
    std::fs::write(m.path().join("a.new"), b"new a!").unwrap();
    std::fs::rename(m.path().join("a.new"), &a).unwrap();
    let mut buf = [0u8; 5];
    old_a.read_exact_at(&mut buf, 0).unwrap();
    assert_eq!(&buf, b"old a", "the handle reads the file it opened");
    assert_eq!(old_a.metadata().unwrap().len(), 5);
    let mut now = String::new();
    std::fs::File::open(&a)
        .unwrap()
        .read_to_string(&mut now)
        .unwrap();
    assert_eq!(now, "new a!", "the name opens the new file");

    // `b` removed.
    std::fs::remove_file(&b).unwrap();
    old_b.read_exact_at(&mut buf, 0).unwrap();
    assert_eq!(&buf, b"old b");
    assert_eq!(old_b.metadata().unwrap().len(), 5);
    assert!(!b.exists());

    drop((old_a, old_b));
}

/// The device's wait is real time under the mount, even from a spec that counts virtual time
/// for a pager: the reader is another process.
#[test]
fn a_slow_disk_holds_up_the_reader() {
    let base = testkit::TempDir::new();
    std::fs::write(base.join("a"), [0u8; 4 * 4096]).unwrap();
    let device = DeviceSpec::parse("qd=1,lat_us=5000,virtual").unwrap();
    let Some(m) = mount_for_test(
        &base,
        Options {
            device: Some(device),
            ..Options::default()
        },
    ) else {
        return;
    };
    let f = std::fs::File::open(m.path().join("a")).unwrap();
    let mut buf = [0u8; 4096];
    let start = Instant::now();
    for page in 0..4 {
        f.read_exact_at(&mut buf, page * 4096).unwrap();
    }
    assert!(start.elapsed() >= Duration::from_millis(20));
    assert!(m.stats().device_wait >= Duration::from_millis(20));
    drop(f);
}
