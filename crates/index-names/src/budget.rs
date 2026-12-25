//! One memory budget for the index: every large holder of memory takes a tagged charge, and
//! the readout is the sum of the charges by tag.
//!
//! A `Budget` is a limit (or none) and a byte count per `Tag`. A `Charge` is a claim on it
//! that gives its bytes back when dropped, so a holder cannot forget to return them. A charge
//! is taken even when it does not fit: the budget never refuses memory that is already held,
//! it only tells the holders that can give memory back (the page cache, `Pager`) how much room
//! is left, through `room`.
//!
//! The limit can be lowered at any time (operating-system memory pressure, a new setting), and
//! raised only by `set_limit`, the owner's setting; `shrink` may only lower it.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// What a charge holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Tag {
    /// Index sections kept in RAM: names, folder tables, resident columns.
    Resident = 0,
    /// Pages read from disk and kept for the next read.
    Cache = 1,
    /// Working memory of one query.
    Scratch = 2,
    /// Changes since the last merge.
    Delta = 3,
    /// Grants to a build, a merge or a rewrite while it runs.
    Build = 4,
    /// Read buffers.
    Io = 5,
}

impl Tag {
    /// Every tag, in readout order.
    pub const ALL: [Tag; 6] = [
        Tag::Resident,
        Tag::Cache,
        Tag::Scratch,
        Tag::Delta,
        Tag::Build,
        Tag::Io,
    ];

    /// A short name, for reports.
    pub fn name(self) -> &'static str {
        match self {
            Tag::Resident => "resident",
            Tag::Cache => "cache",
            Tag::Scratch => "scratch",
            Tag::Delta => "delta",
            Tag::Build => "build",
            Tag::Io => "io",
        }
    }
}

const NONE: u64 = u64::MAX;

#[derive(Debug)]
struct Inner {
    limit: AtomicU64,
    used: [AtomicU64; 6],
}

/// The least page cache an index with its rows on disk is laid out to leave under its limit
/// (`StoreOptions::pack_to_fit`, and the engine's choice of the tiny profile under Auto). The
/// pager keeps 1 MiB whatever the budget, but at that size prefetched pages evict pages a
/// query still needs: on a SATA SSD at 20M, a 450 MiB limit left 1 MB of cache and
/// `size:>10mb` read 5,384 pages (21 MiB) with read-ahead off and twice that with it on, 3-9x
/// slower. 32 MiB holds the heaviest of those
/// first screens' pages.
pub const MIN_CACHE: u64 = 32 << 20;

/// Whether an index holding `resident` bytes in RAM fits under `limit`: with room for
/// `MIN_CACHE` of page cache when its rows are on disk, and as it is when nothing of it is read
/// from disk.
pub fn fits(resident: u64, rows_on_disk: bool, limit: u64) -> bool {
    let cache = if rows_on_disk { MIN_CACHE } else { 0 };
    resident.saturating_add(cache) <= limit
}

/// The least `Budget::build_grant` gives: below it a build spills so often that it is slow.
pub const MIN_BUILD_GRANT: u64 = 64 << 20;

/// A memory limit and what is charged against it. Clones share one budget.
#[derive(Clone, Debug)]
pub struct Budget(Arc<Inner>);

impl Default for Budget {
    fn default() -> Budget {
        Budget::new(None)
    }
}

impl Budget {
    /// A budget of `limit` bytes, or with no limit.
    pub fn new(limit: Option<u64>) -> Budget {
        Budget(Arc::new(Inner {
            limit: AtomicU64::new(limit.unwrap_or(NONE)),
            used: Default::default(),
        }))
    }

    /// The limit, if any.
    pub fn limit(&self) -> Option<u64> {
        Some(self.0.limit.load(Ordering::Relaxed)).filter(|&l| l != NONE)
    }

    /// What a build may hold in RAM of the entries it has gathered before it moves them to a
    /// spill file (`Tag::Build`): a quarter of the limit, at least `MIN_BUILD_GRANT`. `None`
    /// with no limit. A quarter, because the rest of a first build's peak comes on top: its
    /// sorting scratch and the base it outputs (about 26 and 29 bytes an entry, thread L).
    pub fn build_grant(&self) -> Option<u64> {
        self.limit().map(|l| (l / 4).max(MIN_BUILD_GRANT))
    }

    /// Set the limit (the owner's setting): it may rise or fall.
    pub fn set_limit(&self, limit: Option<u64>) {
        self.0.limit.store(limit.unwrap_or(NONE), Ordering::Relaxed);
    }

    /// Lower the limit to `limit` if that is below it (operating-system pressure). Never
    /// raises it.
    pub fn shrink(&self, limit: u64) {
        self.0.limit.fetch_min(limit, Ordering::Relaxed);
    }

    /// Bytes charged under `tag`.
    pub fn used(&self, tag: Tag) -> u64 {
        self.0.used[tag as usize].load(Ordering::Relaxed)
    }

    /// Bytes charged under every tag.
    pub fn total(&self) -> u64 {
        Tag::ALL.iter().map(|&t| self.used(t)).sum()
    }

    /// Bytes left under the limit, or `u64::MAX` with no limit.
    pub fn room(&self) -> u64 {
        match self.limit() {
            Some(l) => l.saturating_sub(self.total()),
            None => u64::MAX,
        }
    }

    /// Bytes the limit leaves for `tag` given what every other tag holds: what a holder that
    /// can shrink (the page cache) may grow to. `u64::MAX` with no limit. The other tags are
    /// summed on their own, not taken from `total`: `tag` read twice while other threads
    /// charge it could exceed its share of the total.
    pub fn room_for(&self, tag: Tag) -> u64 {
        match self.limit() {
            Some(l) => l.saturating_sub(
                Tag::ALL
                    .iter()
                    .filter(|&&t| t != tag)
                    .map(|&t| self.used(t))
                    .sum(),
            ),
            None => u64::MAX,
        }
    }

    /// Charge `bytes` under `tag` until the charge is dropped. Always succeeds: memory already
    /// held is never refused; see `room`.
    pub fn charge(&self, tag: Tag, bytes: u64) -> Charge {
        self.0.used[tag as usize].fetch_add(bytes, Ordering::Relaxed);
        Charge {
            budget: self.clone(),
            tag,
            bytes,
        }
    }
}

/// Bytes charged against a budget; given back when dropped.
#[derive(Debug)]
pub struct Charge {
    budget: Budget,
    tag: Tag,
    bytes: u64,
}

impl Charge {
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub fn tag(&self) -> Tag {
        self.tag
    }

    /// Change the charge to `bytes` (the holder grew or shrank).
    pub fn set(&mut self, bytes: u64) {
        let used = &self.budget.0.used[self.tag as usize];
        if bytes >= self.bytes {
            used.fetch_add(bytes - self.bytes, Ordering::Relaxed);
        } else {
            used.fetch_sub(self.bytes - bytes, Ordering::Relaxed);
        }
        self.bytes = bytes;
    }
}

impl Drop for Charge {
    fn drop(&mut self) {
        self.budget.0.used[self.tag as usize].fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charges_add_up_and_are_given_back() {
        let b = Budget::new(Some(100));
        let a = b.charge(Tag::Resident, 60);
        let mut c = b.charge(Tag::Cache, 30);
        assert_eq!((b.total(), b.room()), (90, 10));
        assert_eq!(b.room_for(Tag::Cache), 40);
        let s = b.charge(Tag::Scratch, 10);
        assert_eq!(b.room(), 0);
        c.set(5);
        assert_eq!(b.used(Tag::Cache), 5);
        drop((a, s));
        assert_eq!(b.total(), 5);
        drop(c);
        assert_eq!(b.total(), 0);
    }

    #[test]
    fn a_build_gets_a_quarter_of_the_limit_with_a_floor() {
        assert_eq!(Budget::new(None).build_grant(), None);
        assert_eq!(Budget::new(Some(1 << 30)).build_grant(), Some(256 << 20));
        assert_eq!(
            Budget::new(Some(100 << 20)).build_grant(),
            Some(MIN_BUILD_GRANT)
        );
    }

    #[test]
    fn pressure_only_lowers_the_limit() {
        let b = Budget::new(Some(100));
        b.shrink(200);
        assert_eq!(b.limit(), Some(100));
        b.shrink(50);
        assert_eq!(b.limit(), Some(50));
        b.set_limit(None);
        assert_eq!((b.limit(), b.room()), (None, u64::MAX));
        let _over = b.charge(Tag::Build, u64::MAX / 2);
        b.set_limit(Some(10));
        assert_eq!(
            b.room(),
            0,
            "charges over the limit leave no room, never refused"
        );
    }
}
