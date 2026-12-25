//! What the tests of the watcher's parts share: sinks that collect or apply, and pretend shares.
// Some of the tests that use these are only for Linux.
#![cfg_attr(not(target_os = "linux"), allow(dead_code, unused_imports))]

use super::run::Run;
use super::Watcher;
use crate::apply::Sink;
use crate::path::components;
use crate::walk::Walked;
use index_core::{BuildOptions, Change as Item, SendError, Writer, WriterOptions};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

pub struct Collect(pub Arc<Mutex<Vec<Item>>>);

impl Sink for Collect {
    fn send(&self, item: Item) -> Result<(), SendError> {
        self.0.lock().unwrap().push(item);
        Ok(())
    }
}

pub fn find(w: &Writer, p: &Path) -> Option<index_core::Found> {
    let c = components(p);
    let (name, above) = c.split_last()?;
    let refs: Vec<&[u8]> = above.iter().map(|v| v.as_slice()).collect();
    w.find(w.resolve(&refs)?, name)
}

/// A watcher on MediaStore (a fake standing in for Android's): `root` and every file and
/// folder under it as rows, before anything changes.
#[cfg(unix)]
pub fn media_of(root: &Path) -> Arc<crate::media::tests::FakeStore> {
    let f = crate::media::tests::FakeStore::new(root);
    let mut all: Vec<PathBuf> = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                stack.push(p.clone());
            }
            all.push(p);
        }
    }
    all.sort();
    for p in all {
        f.put(&p, p.is_dir());
    }
    f
}

#[cfg(unix)]
pub fn with_media(w: &mut Watcher, f: &Arc<crate::media::tests::FakeStore>, settings: u64) {
    let m = crate::media::Media::new(f.clone(), settings, &w.roots);
    w.journal = Some(Box::new(m));
    w.start_mark = w.journal.as_ref().unwrap().sample().map(|(_, m)| m);
}

/// Make the watcher take `nas` for a CIFS mount, mounted now.
#[cfg(target_os = "linux")]
pub fn mount_nas(watcher: &mut Watcher, nas: &Path) {
    let net = Arc::new(crate::net::NetMounts::parse(&format!(
        "24 1 8:1 / / rw - ext4 /dev/sda1 rw\n30 24 0:40 / {} rw - cifs //nas/s rw\n",
        nas.display()
    )));
    watcher.rules.net = net.clone();
    watcher.watches.lock().unwrap().net = net;
    crate::net::MOUNTED.lock().unwrap().push(nas.to_path_buf());
}

pub fn run_for(watcher: Watcher, items: &Arc<Mutex<Vec<Item>>>) -> Run<Collect> {
    Run::new(watcher, Collect(items.clone()))
}

/// An index that applies each item at once: what share rescans ask about unchanged
/// folders (`walk::Seen`).
pub struct Live(pub Arc<Mutex<Writer>>);

impl Sink for Live {
    fn send(&self, item: Item) -> Result<(), SendError> {
        item(&mut *self.0.lock().unwrap());
        Ok(())
    }
}

/// A writer on the first snapshot of `walked`, behind a `Live` index.
pub fn live(walked: &Walked) -> Live {
    let first = walked.snapshot(&BuildOptions::default()).unwrap();
    Live(Arc::new(Mutex::new(Writer::new(
        &first,
        WriterOptions::default(),
    ))))
}

impl Live {
    pub fn find(&self, p: &Path) -> Option<index_core::Found> {
        find(&self.0.lock().unwrap(), p)
    }

    /// The time the index keeps as when the folder at `p` was last listed.
    pub fn kept(&self, p: &Path) -> Option<i64> {
        let w = self.0.lock().unwrap();
        let c = components(p);
        let refs: Vec<&[u8]> = c.iter().map(|v| v.as_slice()).collect();
        w.listed(w.resolve(&refs)?)
    }
}

pub fn apply(items: &Arc<Mutex<Vec<Item>>>, w: &mut Writer) {
    for item in items.lock().unwrap().drain(..) {
        item(w);
    }
}

/// Set a folder's modified time to a fixed one in the past, plus `later` seconds. Fixed,
/// so that setting it again gives the same time, whatever the clock did between.
#[cfg(target_os = "linux")]
pub fn age(p: &Path, later: u64) {
    let t = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + later);
    std::fs::File::open(p).unwrap().set_modified(t).unwrap();
}

/// Every entry of the writer at or below `base`, with what a search shows of it.
pub fn dump_under(w: &Writer, base: &Path) -> Vec<(PathBuf, bool, u64, i64)> {
    let mut out = Vec::new();
    let mut stack: Vec<(index_core::FolderId, PathBuf)> =
        vec![(index_core::ROOT, PathBuf::from("/"))];
    while let Some((f, at)) = stack.pop() {
        for (name, found) in w.children(f).expect("a living folder") {
            let p = at.join(String::from_utf8(name).unwrap());
            if p.starts_with(base) {
                out.push((p.clone(), found.is_dir, found.size, found.modified));
            }
            if let Some(c) = found.folder {
                stack.push((c, p));
            }
        }
    }
    out.sort();
    out
}
