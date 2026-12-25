//! The table of a real NTFS volume against its folders: `mkntfs` makes the volume, `ntfs-3g`
//! mounts it, and what listing its folders gives is what the table says.
//!
//! Needs `ntfs-3g` and the right to mount with FUSE, so it runs only when asked for:
//!     cargo test -p mft --test ntfs3g -- --ignored
#![cfg(target_os = "linux")]

use mft::{scan, Entry, Name, Progress, ReadAt, ScanOptions, Table, Want};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::Path;
use std::process::Command;

struct Image(File);

impl ReadAt for Image {
    fn read_at(&self, at: u64, buf: &mut [u8]) -> io::Result<()> {
        self.0.read_exact_at(buf, at)
    }
}

fn run(program: &str, args: &[&str]) {
    let out = Command::new(program).args(args).output();
    let out = out.unwrap_or_else(|e| panic!("{program}: {e}"));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{program} {args:?}: {err}");
}

struct Mounted<'a>(&'a Path);

impl<'a> Mounted<'a> {
    fn new(image: &str, at: &'a Path, more: &str) -> Mounted<'a> {
        let options = format!("streams_interface=none{more}");
        run("ntfs-3g", &["-o", &options, image, at.to_str().unwrap()]);
        Mounted(at)
    }
}

impl Drop for Mounted<'_> {
    fn drop(&mut self) {
        let _ = Command::new("umount").arg(self.0).status();
    }
}

/// Size (none for a folder) and when it was modified, by path.
type Tree = BTreeMap<String, (Option<u64>, i64)>;

fn listed(root: &Path) -> Tree {
    let mut out = Tree::new();
    let mut todo = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, at)) = todo.pop() {
        for e in fs::read_dir(&dir).unwrap() {
            let e = e.unwrap();
            let p = format!("{at}/{}", e.file_name().to_str().unwrap());
            let m = e.metadata().unwrap();
            out.insert(p.clone(), ((!m.is_dir()).then_some(m.len()), m.mtime()));
            if m.is_dir() {
                todo.push((e.path(), p));
            }
        }
    }
    out
}

/// What the files take on the disk, as the system says: by path, with the number of the file and
/// how many names it has.
fn taken(root: &Path) -> BTreeMap<String, (u64, u64, u64)> {
    let mut all = BTreeMap::new();
    for (p, (size, _)) in listed(root) {
        if size.is_some() {
            let m = fs::symlink_metadata(root.join(&p[1..])).unwrap();
            all.insert(p, (m.blocks() * 512, m.ino(), m.nlink()));
        }
    }
    all
}

fn read(image: &str, root: u64) -> Tree {
    let mut out = Tree::new();
    entries(image, root, Want::Listing, &mut |p, e| {
        let folder = e.attributes & 0x10 != 0;
        let seconds = (e.modified / 10_000_000) as i64 - 11_644_473_600;
        let was = out.insert(p.to_string(), ((!folder).then_some(e.size), seconds));
        assert!(was.is_none(), "{p} twice");
    });
    out
}

/// Each entry below the folder `root`, with its path.
fn entries(image: &str, root: u64, want: Want, each: &mut dyn FnMut(&str, &Entry)) {
    let opt = ScanOptions {
        readers: 4,
        want,
        limit: usize::MAX,
    };
    let v = scan(
        &Image(File::open(image).unwrap()),
        &opt,
        &Progress::default(),
    )
    .unwrap();
    let mut t = Table::default();
    v.send(&[root], &mut |_| Some(true), &mut |c| t.add(c))
        .unwrap();
    let mut todo = vec![(0, String::new())];
    while let Some((n, at)) = todo.pop() {
        for e in t.take(n).expect("sent") {
            let e = e.unwrap();
            assert!(!e.ask, "{e:?}");
            let Name::Text(name) = &e.name else {
                panic!("a name that is no text")
            };
            let p = format!("{at}/{name}");
            each(&p, &e);
            if let Some(f) = e.folder {
                todo.push((f, p));
            }
        }
    }
}

fn the_table_says_what_folders_list(cluster: &str) {
    let d = testkit::TempDir::new();
    let image = d.path().join("volume.img");
    let at = d.path().join("mounted");
    fs::create_dir(&at).unwrap();
    File::create(&image).unwrap().set_len(1 << 30).unwrap();
    let image = image.to_str().unwrap();
    run("mkntfs", &["-F", "-q", "-c", cluster, image]);
    let mut rng = testkit::Rng(cluster.len() as u64);
    {
        let _m = Mounted::new(image, &at, "");
        let mut dirs = vec![at.clone()];
        let words = [
            "report",
            "שלום",
            "データ",
            "notes and more",
            "x",
            "Ünï",
            "🦀 crab",
        ];
        for i in 0..6000 {
            let dir = rng.pick(&dirs).clone();
            let p = dir.join(format!("{} {i}", rng.pick(&words)));
            match rng.below(10) {
                0 | 1 => {
                    fs::create_dir(&p).unwrap();
                    dirs.push(p);
                }
                2 => fs::write(&p, vec![7; rng.below(200_000) as usize]).unwrap(),
                _ => fs::write(&p, vec![7; rng.below(900) as usize]).unwrap(),
            }
        }
        // Enough names that they take several records, long ones too.
        let many = at.join("many names");
        fs::write(&many, "x").unwrap();
        for i in 0..300 {
            let to = rng.pick(&dirs).join(format!("{i} {}", "l".repeat(200)));
            fs::hard_link(&many, to).unwrap();
        }
        // A file in so many pieces that its runs do as well.
        let (a, b) = (at.join("pieces"), at.join("others"));
        let (a, b) = (File::create(a).unwrap(), File::create(b).unwrap());
        for i in 0..3000 {
            a.write_all_at(&[1; 4096], i * 4096).unwrap();
            b.write_all_at(&[1; 4096], i * 4096).unwrap();
        }
        // One with a hole in it.
        let holes = File::create(at.join("holes")).unwrap();
        holes.set_len(30 << 20).unwrap();
        holes.write_all_at(&[1; 70_000], 20 << 20).unwrap();
        // Records used before, and files moved since they were made.
        for (i, d) in dirs.iter().enumerate().skip(1).step_by(9) {
            if d.exists() && i % 2 == 0 {
                fs::remove_dir_all(d).unwrap();
            } else if d.exists() {
                fs::rename(d, at.join(format!("moved {i}"))).unwrap();
            }
        }
        for i in 0..500 {
            fs::write(at.join(format!("later {i}")), "x").unwrap();
        }
    }
    let (want, takes) = {
        let _m = Mounted::new(image, &at, ",ro");
        (listed(&at), taken(&at))
    };
    assert!(want.len() > 3000, "{}", want.len());
    let got = read(image, mft::ROOT);
    for (p, w) in &want {
        assert_eq!(got.get(p), Some(w), "{p}, clusters of {cluster}");
    }
    assert_eq!(got.len(), want.len());

    let mut files = 0;
    entries(image, mft::ROOT, Want::Space, &mut |p, e| {
        let Some(&(bytes, number, names)) = takes.get(p) else {
            return;
        };
        files += 1;
        // Of one kept in its record the system says how long it is, in whole blocks.
        let same = e.size == bytes || e.size == 0 && bytes <= 1024;
        assert!(same, "{p}: {} of {bytes}, clusters of {cluster}", e.size);
        let file = e.file.map(|f| f & 0xffff_ffff_ffff);
        assert_eq!(file, (names > 1).then_some(number), "{p}");
    });
    assert_eq!(files, takes.len());
    assert!(takes["/holes"].0 < 1 << 20);
}

#[test]
#[ignore = "mounts a volume with ntfs-3g"]
fn a_volume_of_clusters_smaller_than_a_record() {
    the_table_says_what_folders_list("512");
}

#[test]
#[ignore = "mounts a volume with ntfs-3g"]
fn a_volume_of_the_usual_clusters() {
    the_table_says_what_folders_list("4096");
}

#[test]
#[ignore = "mounts a volume with ntfs-3g"]
fn a_volume_of_large_clusters() {
    the_table_says_what_folders_list("65536");
}
