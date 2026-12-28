//! The note a clean shutdown leaves beside the saved index of how the shares were followed
//! until then, so that a start soon after need not check them, and any start lists what this
//! run had heard of and not listed (`ingest::LeftOff`).

use crate::{path_of, Engine};
use index_core::TinyLive;
use ingest::LeftOff;
use oskit::lock;
use std::path::Path;
use std::time::Duration;

/// The file beside the saved index with the note. Read and removed as the index is opened: it is
/// true of the index as that run left it, once.
pub(crate) const LEFT_OFF: &str = "left-off";

const MAGIC: &[u8] = b"DZL1";

/// The saved state the note is of. One that could not be saved, or was changed since, is not it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Saved {
    /// The store, at this version (`Snapshot::version`).
    Store(u64),
    /// The tiny file with this nonce (`Tiny::nonce`).
    Tiny(u64),
}

/// How the last run left the shares, and when it stopped (Unix seconds).
pub(crate) struct Left {
    left: LeftOff,
    at: i64,
}

impl Left {
    pub(crate) fn now(left: LeftOff) -> Left {
        Left {
            left,
            at: oskit::now(),
        }
    }

    /// For the watcher of the next start: with how long ago it was, taken to be long when the
    /// clock was set back since.
    pub(crate) fn take(self) -> (LeftOff, Duration) {
        let ago = oskit::now().checked_sub(self.at);
        let ago = ago.and_then(|s| u64::try_from(s).ok());
        (self.left, ago.map_or(Duration::MAX, Duration::from_secs))
    }

    /// The live layer over the tiny file is dropped as the program ends: what it holds of the
    /// shares is not in the file.
    pub(crate) fn drops_layer(&mut self, live: &TinyLive) {
        let tops: Vec<_> = self.left.shares().map(crate::components).collect();
        let changed = live.changed_under(&tops, MOST_CHANGED);
        self.left.lacks(changed.map(|folders| {
            let path = |c: &Vec<Vec<u8>>| path_of(&c.iter().map(Vec::as_slice).collect::<Vec<_>>());
            folders.iter().map(path).collect()
        }));
    }

    fn encode(&self, of: Saved) -> Vec<u8> {
        let (kind, n) = match of {
            Saved::Store(v) => (0, v),
            Saved::Tiny(n) => (1, n),
        };
        let mut out = MAGIC.to_vec();
        out.push(kind);
        out.extend_from_slice(&n.to_le_bytes());
        out.extend_from_slice(&self.at.to_le_bytes());
        out.extend_from_slice(&self.left.encode());
        out
    }

    fn decode(bytes: &[u8]) -> Option<(Saved, Left)> {
        let (&[kind], rest) = bytes.strip_prefix(MAGIC)?.split_first_chunk::<1>()?;
        let (n, rest) = rest.split_first_chunk::<8>()?;
        let (at, rest) = rest.split_first_chunk::<8>()?;
        let n = u64::from_le_bytes(*n);
        let of = match kind {
            0 => Saved::Store(n),
            1 => Saved::Tiny(n),
            _ => return None,
        };
        let left = LeftOff::decode(rest)?;
        let at = i64::from_le_bytes(*at);
        Some((of, Left { left, at }))
    }
}

/// The most changed folders of the tiny profile's layer worth naming: with more, the shares are
/// checked at the next start.
const MOST_CHANGED: usize = 4000;

impl Engine {
    /// Take the note out of `dir`, whose index was opened as `opened`, or is about to be built
    /// (`None`), for the catch-up that follows. With the folder held, as whoever leaves a note
    /// holds it.
    pub(crate) fn take_left_off(&self, dir: &Path, opened: Option<Saved>) {
        let file = dir.join(LEFT_OFF);
        let Ok(bytes) = std::fs::read(&file) else {
            return;
        };
        // One that stays would be believed again after this run changed the index.
        if std::fs::remove_file(&file).is_err() {
            return;
        }
        let left = Left::decode(&bytes).filter(|(of, _)| Some(*of) == opened);
        *lock(&self.shared.left_off) = left.map(|(_, left)| left);
    }

    /// Leave the note for the index as it is saved now. Called as the engine stops, when its
    /// writers have ended.
    pub(crate) fn leave_off(&self, mut left: Left) {
        let Some(dir) = self.shared.store_dir() else {
            return;
        };
        if lock(&self.shared.run).unsaved.is_some() {
            return;
        }
        let layer = lock(&self.shared.tiny_layer).take();
        let of = match &layer {
            Some(live) => {
                left.drops_layer(live);
                Saved::Tiny(live.view().tiny().nonce())
            }
            // The layer ended with changes it never took in.
            None if self.tiny().is_some() => return,
            None => match self.pin() {
                Some(s) => Saved::Store(s.version()),
                None => return,
            },
        };
        // The tiny profile holds its folder still; a store let go of it with its writer. Another
        // engine that took it since has read no note, and this one would outlive what it changes.
        let held = matches!(of, Saved::Store(_)).then(|| index_core::lock_folder(&dir));
        if matches!(held, Some(Err(_))) {
            return;
        }
        if left.left.shares().next().is_some() {
            // Without it the shares are checked.
            let _ = oskit::file::replace_unsynced(&dir.join(LEFT_OFF), &left.encode(of));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MemorySettings, Profile, Status};
    use index_core::Store;
    use std::path::PathBuf;

    /// How a watcher left one share, in `LeftOff::encode`'s form.
    fn left(share: &Path) -> LeftOff {
        let path = share.as_os_str().as_encoded_bytes();
        let mut b = 7u64.to_le_bytes().to_vec();
        b.extend_from_slice(&(path.len() as u32).to_le_bytes());
        b.extend_from_slice(path);
        b.extend_from_slice(&60u64.to_le_bytes());
        b.push(0);
        b.extend_from_slice(&0u32.to_le_bytes());
        LeftOff::decode(&b).unwrap()
    }

    struct Place {
        _dir: testkit::TempDir,
        root: PathBuf,
        store: PathBuf,
        profile: Profile,
    }

    impl Place {
        fn new(profile: Profile) -> Place {
            let dir = testkit::TempDir::new();
            let (root, store) = (dir.join("root"), dir.join("store"));
            std::fs::create_dir_all(root.join("a")).unwrap();
            std::fs::write(root.join("a").join("first.txt"), b"1").unwrap();
            Place {
                _dir: dir,
                root,
                store,
                profile,
            }
        }

        fn run(&self) -> Engine {
            let e = Engine::saved(vec![self.root.clone()], self.store.clone());
            e.set_memory_settings(MemorySettings {
                profile: self.profile,
                ..e.memory_settings()
            })
            .unwrap();
            e.index_now();
            assert!(matches!(e.status(), Status::Ready { .. }));
            e
        }

        /// Shut `e` down as if the root were a share.
        fn close(&self, e: &Engine) {
            *lock(&e.shared.pretend_left) = Some(left(&self.root));
            e.shutdown();
        }

        fn note(&self) -> PathBuf {
            self.store.join(LEFT_OFF)
        }

        fn read(&self) -> (Saved, Left) {
            Left::decode(&std::fs::read(self.note()).unwrap()).unwrap()
        }
    }

    #[test]
    fn the_note_is_of_the_store_as_it_is_opened_next() {
        let p = Place::new(Profile::Full);
        let e = p.run();
        e.shutdown();
        assert!(!p.note().exists(), "there is no share");
        drop(e);
        let e = p.run();
        // What the last run left to save counts as well.
        std::fs::write(p.root.join("a").join("second.txt"), b"2").unwrap();
        p.close(&e);
        let (of, l) = p.read();
        assert_eq!(l.left, left(&p.root));
        drop(e);

        let id = crate::identity::identity(
            std::slice::from_ref(&p.root),
            ingest::Attributes::default().set(),
        );
        let snap = Store::open_read(&p.store, &id).unwrap();
        assert_eq!(of, Saved::Store(snap.version()));
        drop(snap);

        // Read as it is opened, and gone with that.
        let e = p.run();
        assert!(!p.note().exists());
        assert!(lock(&e.shared.left_off).is_none(), "the catch-up took it");
        e.shutdown();
    }

    /// An engine that let go of its folder leaves nothing beside the index of the next one.
    #[test]
    fn no_note_is_left_in_a_folder_another_engine_holds() {
        let p = Place::new(Profile::Full);
        let e = p.run();
        e.shutdown();
        let next = p.run();
        e.leave_off(Left::now(left(&p.root)));
        assert!(!p.note().exists());
        next.shutdown();
        e.leave_off(Left::now(left(&p.root)));
        assert!(p.note().exists());
    }

    #[test]
    fn a_note_of_another_index_is_dropped() {
        let p = Place::new(Profile::Full);
        let e = p.run();
        p.close(&e);
        let (Saved::Store(v), _) = p.read() else {
            panic!("a store");
        };
        for (opened, taken) in [
            (Some(Saved::Store(v + 1)), false),
            (Some(Saved::Tiny(v)), false),
            (None, false),
            (Some(Saved::Store(v)), true),
        ] {
            e.leave_off(Left::now(left(&p.root)));
            e.take_left_off(&p.store, opened);
            assert_eq!(lock(&e.shared.left_off).is_some(), taken, "{opened:?}");
            assert!(!p.note().exists());
        }
        std::fs::write(p.note(), b"DZL1 cut").unwrap();
        e.take_left_off(&p.store, Some(Saved::Store(v)));
        assert!(lock(&e.shared.left_off).is_none() && !p.note().exists());
    }

    /// The tiny file lacks what changed over it, which the note names.
    #[test]
    fn the_note_of_a_tiny_file_names_what_the_file_lacks() {
        let p = Place::new(Profile::Tiny);
        p.run().shutdown();
        let e = p.run();
        assert!(e.tiny().is_some());
        std::fs::write(p.root.join("a").join("second.txt"), b"2").unwrap();
        let began = std::time::Instant::now();
        while e.search("second", Default::default()).unwrap().count() == 0 {
            assert!(began.elapsed() < Duration::from_secs(20), "never followed");
            std::thread::sleep(Duration::from_millis(20));
        }
        let nonce = e.tiny().unwrap().tiny().nonce();
        p.close(&e);
        let (of, l) = p.read();
        assert_eq!(of, Saved::Tiny(nonce));
        let mut wanted = left(&p.root);
        // The root as well, which leads there.
        wanted.lacks(Some(vec![p.root.clone(), p.root.join("a")]));
        assert_eq!(l.left, wanted);
        assert!(lock(&e.shared.tiny_layer).is_none());
        drop(e);
        let e = p.run();
        assert!(!p.note().exists());
        e.shutdown();
    }

    #[test]
    fn a_clock_set_back_makes_a_long_break() {
        let at = |at| Left {
            left: left(Path::new("/nas")),
            at,
        };
        assert_eq!(at(oskit::now() + 1000).take().1, Duration::MAX);
        let (_, ago) = at(oskit::now() - 100).take();
        assert!((100..110).contains(&ago.as_secs()), "{ago:?}");
    }
}
