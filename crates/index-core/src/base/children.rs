//! The children of every folder of a build, in name order.

use super::{BuildRows, NONE, NO_PARENT};

/// Every entry under its folder, each folder's children in name order.
///
/// Folders go by key: 0 is the root, and `k` the `k`-th folder entry counted from one. So all
/// but `list` are as long as the folders, not the entries, and stay near the cache.
pub(super) struct Children {
    /// The entries, folder after folder: those of key `k` are `list[start[k]..start[k + 1]]`.
    pub(super) list: Vec<u32>,
    pub(super) start: Vec<u32>,
    /// Each key's entry, `NONE` for the root.
    pub(super) entry_of: Vec<u32>,
    /// For each 64 entries, which are folders, and the key of the first folder from there on.
    is_dir: Vec<(u64, u32)>,
}

impl Children {
    /// The children in `entries`, whose name IDs are `name_of`; equal names in input order.
    ///
    /// Entries are put under their folder in input order and each folder's children are then
    /// sorted by name. A walk adds a folder's children one after another, so the first step
    /// copies runs, and the second sorts a few numbers at a time. Putting every entry in name
    /// order first, then under its folder, is linear too, but each step then misses the cache:
    /// it took four times as long at 10M entries.
    pub(super) fn of<R: BuildRows + ?Sized>(entries: &R, name_of: &[u32]) -> Children {
        let p = crate::phases::phase("build.children");
        let n = entries.len();
        let mut entry_of = vec![NONE];
        let mut is_dir = vec![(0u64, 0u32); n / 64 + 1];
        for i in 0..n {
            if i % 64 == 0 {
                is_dir[i / 64].1 = entry_of.len() as u32;
            }
            if entries.is_dir(i) {
                is_dir[i / 64].0 |= 1 << (i % 64);
                entry_of.push(i as u32);
            }
        }
        let folders = entry_of.len();
        let mut all = Children {
            list: vec![0; n],
            start: vec![0; folders + 1],
            entry_of,
            is_dir,
        };
        // Runs of entries with one parent: its key, and the first entry.
        let mut runs: Vec<(u32, u32)> = Vec::new();
        let mut last = None;
        for i in 0..n {
            let p = entries.parent(i);
            if last != Some(p) {
                last = Some(p);
                let key = match p {
                    NO_PARENT => 0,
                    p => all.key(p as usize),
                };
                runs.push((key, i as u32));
            }
        }
        let run = |r: usize| {
            let (key, from) = runs[r];
            let to = runs.get(r + 1).map_or(n as u32, |next| next.1);
            (key as usize, from..to)
        };
        for (key, of) in (0..runs.len()).map(run) {
            all.start[key + 1] += of.len() as u32;
        }
        for k in 1..all.start.len() {
            all.start[k] += all.start[k - 1];
        }
        let mut next = all.start[..folders].to_vec();
        for (key, of) in (0..runs.len()).map(run) {
            let at = next[key];
            next[key] += of.len() as u32;
            for e in of.clone() {
                all.list[(at + (e - of.start)) as usize] = e;
            }
        }
        drop((next, runs));
        drop(p);
        let _p = crate::phases::phase("build.children_sort");
        let threads = std::thread::available_parallelism().map_or(1, |t| t.get());
        let threads = threads.min(8).min(n / (1 << 16) + 1);
        sort_each(&mut all.list, &all.start, name_of, threads);
        all
    }

    /// The children of key `k`.
    #[inline]
    pub(super) fn of_key(&self, k: u32) -> &[u32] {
        &self.list[self.start[k as usize] as usize..self.start[k as usize + 1] as usize]
    }

    /// Whether entry `e` is a folder.
    #[inline]
    pub(super) fn is_dir(&self, e: usize) -> bool {
        self.is_dir[e / 64].0 >> (e % 64) & 1 == 1
    }

    /// The key of folder entry `e`.
    #[inline]
    pub(super) fn key(&self, e: usize) -> u32 {
        let (bits, first) = self.is_dir[e / 64];
        first + (bits & ((1 << (e % 64)) - 1)).count_ones()
    }
}

/// Sorts each stretch of `list`, cut at `start`, by name ID and then by entry, on up to about
/// `threads` threads.
fn sort_each(list: &mut [u32], start: &[u32], name_of: &[u32], threads: usize) {
    let stretches = start.len() - 1;
    let share = list.len().div_ceil(threads).max(1);
    let mut rest = list;
    let mut jobs = Vec::new();
    let mut from = 0;
    while from < stretches {
        // Whole stretches up to a thread's share, and at least one, since a share is not 0.
        let base = start[from] as usize;
        let to = start.partition_point(|&s| (s as usize) < base + share);
        let to = to.min(stretches);
        let (mine, after) = rest.split_at_mut(start[to] as usize - base);
        rest = after;
        let cuts = &start[from..=to];
        jobs.push(move || {
            let mut keyed: Vec<u64> = Vec::new();
            for w in cuts.windows(2) {
                let of = &mut mine[w[0] as usize - base..w[1] as usize - base];
                if of.len() < 2 {
                    continue;
                }
                keyed.clear();
                for &e in of.iter() {
                    keyed.push((name_of[e as usize] as u64) << 32 | e as u64);
                }
                keyed.sort_unstable();
                for (i, &k) in keyed.iter().enumerate() {
                    of[i] = k as u32;
                }
            }
        });
        from = to;
    }
    crate::par::run_all(jobs);
}

#[cfg(test)]
mod tests {
    use super::*;
    use testkit::Rng;

    /// Stretches of very different lengths, empty ones and one longer than a thread's share,
    /// are each sorted by name and then by entry, however many threads share them.
    #[test]
    fn each_stretch_is_sorted_by_name_then_entry() {
        let mut r = Rng(7);
        let mut start = vec![0u32];
        for k in 0..400 {
            let len = match k {
                0 | 399 => 0,
                200 => 5000,
                _ => r.below(12) as u32,
            };
            start.push(start[k] + len);
        }
        let n = *start.last().unwrap();
        let name_of: Vec<u32> = (0..n).map(|_| r.below(40) as u32).collect();
        let mut list: Vec<u32> = (0..n).collect();
        for i in (1..n as usize).rev() {
            list.swap(i, r.below(i as u64 + 1) as usize);
        }
        let mut plain = list.clone();
        for w in start.windows(2) {
            plain[w[0] as usize..w[1] as usize].sort_by_key(|&e| (name_of[e as usize], e));
        }
        for threads in [1, 2, 3, 8] {
            let mut sorted = list.clone();
            sort_each(&mut sorted, &start, &name_of, threads);
            assert!(sorted == plain, "{threads} threads");
        }
        sort_each(&mut [], &[0, 0], &[], 4);
    }
}
