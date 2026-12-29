//! When the client last listed a folder itself, kept by folder ID beside the folder table.
//!
//! Ingest skips share folders that did not change since it listed them: a leaf folder whose
//! modified time is still the one it had when its own listing ran holds what that listing
//! found. That needs the time per folder, and keeping it by folder ID costs 4 bytes a folder
//! where a map keyed by path cost 170 to 230. Keeping it by ID also makes forgetting
//! structural: a folder that leaves the index takes its time with it, and a folder that comes
//! back is a new ID with none.
//!
//! The times are the client's and never read by queries. They are saved with the state they
//! belong to (`store::parts`, the delta file's `D_LISTED`), so that the catch-up after a restart
//! can skip what did not change, as rescans do. Beside them is the client's record of the last
//! listing that went through every share folder (`FullListing`): skipping trusts a time only
//! for so long, and a full listing now and then is what refreshes the sizes and dates of files
//! changed in place.
//!
//! Chunks of 1,024 IDs are made only where a time is set, so an index with no share holds
//! nothing here. A share's folders take IDs in runs (a walk numbers a tree's folders together),
//! so its times fill whole chunks; a share leaf among local folders made later costs at most its
//! chunk's 4 KiB, in memory and on disk.

use crate::tree::FolderId;
use std::sync::Arc;

/// Folder IDs per chunk.
const CHUNK: usize = 1024;

/// The last listing of every share folder, as the client records it: when it began, and a key of
/// the settings it listed under. Recorded once it is done (`Writer::set_full_listing`), or as it
/// begins, when every time kept is forgotten (`Writer::restart_full_listing`): either way each
/// folder that has a time was listed since. Saved with the listed times; never read by the index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FullListing {
    /// When the listing began, in Unix seconds by the client's clock.
    pub began: i64,
    /// The client's key of the settings the listing ran under: a listing under other settings
    /// may have kept what these leave out, and the other way round.
    pub settings: u64,
}

/// Folder ID -> a time in Unix seconds, 0 for none. A copy shares every chunk; a write copies
/// only the chunk it lands in.
#[derive(Clone, Debug, Default)]
pub(crate) struct ListedTimes {
    chunks: Vec<Option<Arc<[u32; CHUNK]>>>,
    /// See `FullListing`.
    pub(crate) full: Option<FullListing>,
}

impl ListedTimes {
    /// The time kept for `folder`, if any.
    #[inline]
    pub(crate) fn get(&self, folder: FolderId) -> Option<i64> {
        let i = folder as usize;
        let c = self.chunks.get(i / CHUNK)?.as_ref()?;
        match c[i % CHUNK] {
            0 => None,
            t => Some(i64::from(t)),
        }
    }

    /// Keep `time` for `folder`, or forget its time. A time outside 1..=u32::MAX seconds
    /// (before 1970, at the epoch itself, or after 2106) cannot be kept and is forgotten
    /// instead: forgetting is always safe. Whether that changed what was kept.
    pub(crate) fn set(&mut self, folder: FolderId, time: Option<i64>) -> bool {
        let i = folder as usize;
        let t = time
            .and_then(|t| u32::try_from(t).ok())
            .filter(|&t| t != 0)
            .unwrap_or(0);
        let k = i / CHUNK;
        if t == 0 {
            if let Some(Some(c)) = self.chunks.get_mut(k) {
                if c[i % CHUNK] != 0 {
                    Arc::make_mut(c)[i % CHUNK] = 0;
                    return true;
                }
            }
            return false;
        }
        if self.chunks.len() <= k {
            self.chunks.resize(k + 1, None);
        }
        let c = self.chunks[k].get_or_insert_with(|| Arc::new([0; CHUNK]));
        if c[i % CHUNK] == t {
            return false;
        }
        Arc::make_mut(c)[i % CHUNK] = t;
        true
    }

    /// Let go of the chunks with no time left: those of folders that went, whose IDs are never
    /// given again.
    pub(crate) fn drop_empty(&mut self) {
        for at in &mut self.chunks {
            if at.as_ref().is_some_and(|c| c.iter().all(|&t| t == 0)) {
                *at = None;
            }
        }
    }

    /// The folders with a time.
    pub(crate) fn folders(&self) -> impl Iterator<Item = FolderId> + '_ {
        let made = self.chunks.iter().enumerate();
        made.filter_map(|(k, c)| Some((k, c.as_ref()?)))
            .flat_map(|(k, c)| {
                let set = (0..CHUNK).filter(|&i| c[i] != 0);
                set.map(move |i| (k * CHUNK + i) as FolderId)
            })
    }

    /// The saved form, as u32 words: a version (1), whether there is a full listing, its time
    /// and settings key as two words each (low first), the number of chunks made, their
    /// indices in order, then each chunk's 1,024 times. Empty when there is nothing to keep,
    /// so that an index with no share saves nothing.
    pub(crate) fn to_words(&self) -> Vec<u32> {
        let made: Vec<usize> = (0..self.chunks.len())
            .filter(|&k| {
                self.chunks[k]
                    .as_ref()
                    .is_some_and(|c| c.iter().any(|&t| t != 0))
            })
            .collect();
        if made.is_empty() && self.full.is_none() {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(7 + made.len() * (CHUNK + 1));
        let (began, settings) = self.full.map_or((0, 0), |f| (f.began as u64, f.settings));
        out.extend([
            1,
            u32::from(self.full.is_some()),
            began as u32,
            (began >> 32) as u32,
            settings as u32,
            (settings >> 32) as u32,
            made.len() as u32,
        ]);
        out.extend(made.iter().map(|&k| k as u32));
        for &k in &made {
            out.extend_from_slice(&self.chunks[k].as_ref().expect("a chunk made")[..]);
        }
        out
    }

    /// Read back what `to_words` wrote, keeping a time only for a folder `alive` says lives:
    /// a time for any other is forgotten, which is always safe. Err for words that do not
    /// have that shape. `ids` bounds the chunks, so a small file cannot make many.
    pub(crate) fn from_words(
        w: &[u32],
        ids: u32,
        alive: impl Fn(FolderId) -> bool,
    ) -> Result<ListedTimes, String> {
        let bad = |why: &str| Err(format!("the listed times {why}"));
        if w.is_empty() {
            return Ok(ListedTimes::default());
        }
        let Some(&[version, full, b0, b1, s0, s1, n]) = w.first_chunk::<7>() else {
            return bad("have a short header");
        };
        if version != 1 || full > 1 {
            return bad("are of an unknown form");
        }
        let n = n as usize;
        if w.len() != 7 + n * (CHUNK + 1) {
            return bad("have the wrong length");
        }
        let at = &w[7..7 + n];
        let limit = (ids as usize).div_ceil(CHUNK);
        if at.windows(2).any(|p| p[0] >= p[1]) || at.iter().any(|&k| k as usize >= limit) {
            return bad("name chunks out of order or past the directory");
        }
        let mut out = ListedTimes {
            chunks: Vec::new(),
            full: (full == 1).then(|| FullListing {
                began: (u64::from(b0) | u64::from(b1) << 32) as i64,
                settings: u64::from(s0) | u64::from(s1) << 32,
            }),
        };
        for (j, &k) in at.iter().enumerate() {
            let times = &w[7 + n + j * CHUNK..7 + n + (j + 1) * CHUNK];
            let first = k as usize * CHUNK;
            for (i, &t) in times.iter().enumerate() {
                let id = (first + i) as FolderId;
                if t != 0 && alive(id) {
                    out.set(id, Some(i64::from(t)));
                }
            }
        }
        Ok(out)
    }

    /// Heap bytes, counting shared chunks in full.
    pub(crate) fn bytes(&self) -> usize {
        let made = self.chunks.iter().filter(|c| c.is_some()).count();
        self.chunks.capacity() * std::mem::size_of::<Option<Arc<[u32; CHUNK]>>>()
            + made * (CHUNK * 4 + 2 * std::mem::size_of::<usize>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_kept_by_folder_and_forgotten() {
        let mut l = ListedTimes::default();
        assert_eq!(l.get(5), None);
        assert_eq!(l.bytes(), 0, "nothing set, nothing held");
        l.set(5, None);
        assert_eq!(l.bytes(), 0, "forgetting makes no chunk");
        l.set(5, Some(1_700_000_000));
        l.set(3000, Some(7));
        assert_eq!(l.get(5), Some(1_700_000_000));
        assert_eq!(l.get(3000), Some(7));
        assert_eq!(l.get(6), None);
        assert_eq!(l.get(1024), None, "a chunk not made");
        assert_eq!(l.get(u32::MAX - 1), None);
        l.set(5, None);
        assert_eq!(l.get(5), None);
        // Times that do not fit are forgotten, not wrapped.
        for t in [0, -1, i64::from(u32::MAX) + 1, i64::MIN] {
            l.set(3000, Some(t));
            assert_eq!(l.get(3000), None, "{t}");
        }
        l.set(3000, Some(i64::from(u32::MAX)));
        assert_eq!(l.get(3000), Some(i64::from(u32::MAX)));
    }

    #[test]
    fn times_are_saved_and_read_back() {
        let mut l = ListedTimes::default();
        assert!(l.to_words().is_empty(), "nothing kept, nothing saved");
        let back = ListedTimes::from_words(&[], 10, |_| true).unwrap();
        assert_eq!((back.get(1), back.full), (None, None));
        l.full = Some(FullListing {
            began: -5,
            settings: u64::MAX - 1,
        });
        assert_eq!(l.to_words().len(), 7, "a full listing alone");
        l.set(3, Some(1_700_000_000));
        l.set(2048 + 7, Some(u32::MAX as i64));
        l.set(1030, Some(9));
        l.set(1030, None); // a chunk made, then emptied: not saved
        let w = l.to_words();
        assert_eq!(w.len(), 7 + 2 * (CHUNK + 1));
        let back = ListedTimes::from_words(&w, 4096, |_| true).unwrap();
        assert_eq!(back.full, l.full);
        assert_eq!(back.get(3), Some(1_700_000_000));
        assert_eq!(back.get(2055), Some(u32::MAX as i64));
        assert_eq!(back.get(1030), None);
        assert_eq!(back.to_words(), w);
        // A time for a folder that does not live is dropped.
        let some = ListedTimes::from_words(&w, 4096, |f| f != 3).unwrap();
        assert_eq!((some.get(3), some.get(2055)), (None, Some(u32::MAX as i64)));
        // Damage is refused, never panics.
        assert!(
            ListedTimes::from_words(&w, 2048, |_| true).is_err(),
            "past the directory"
        );
        assert!(ListedTimes::from_words(&w[..w.len() - 1], 4096, |_| true).is_err());
        assert!(ListedTimes::from_words(&w[..3], 4096, |_| true).is_err());
        for (k, v) in [(0, 2), (1, 2), (6, 9), (6, u32::MAX)] {
            let mut x = w.clone();
            x[k] = v;
            assert!(ListedTimes::from_words(&x, 4096, |_| true).is_err(), "{k}");
        }
        let mut x = w.clone();
        x.swap(7, 8);
        assert!(
            ListedTimes::from_words(&x, 4096, |_| true).is_err(),
            "chunks out of order"
        );
    }

    #[test]
    fn a_copy_shares_chunks_until_written() {
        let mut a = ListedTimes::default();
        a.set(1, Some(10));
        let b = a.clone();
        a.set(1, Some(11));
        a.set(2, Some(12));
        assert_eq!((b.get(1), b.get(2)), (Some(10), None));
        assert_eq!((a.get(1), a.get(2)), (Some(11), Some(12)));
    }
}
