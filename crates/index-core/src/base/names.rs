//! Names put in order for a build: each distinct name once, with how many entries carry it.

use super::EntryInput;
use crate::fold::{cmp_folded, fold_byte};
use crate::par::run_all;

/// Each entry's name ID, and the distinct names with their weights.
/// The names are borrowed from the entries: the dictionary copies each once into its arena.
type NameOrder<'a> = (Vec<u32>, Vec<(&'a [u8], u32)>);

/// Each entry's name ID, and the distinct names in ID order with the number of entries carrying
/// each. The plain way: a stable comparison sort of all entries.
pub(super) fn names_by_sort<'a>(entries: &[EntryInput<'a>]) -> NameOrder<'a> {
    let n = entries.len();
    let mut by_name: Vec<u32> = (0..n as u32).collect();
    by_name.sort_by(|&a, &b| cmp_folded(entries[a as usize].name, entries[b as usize].name));
    let mut name_of = vec![0u32; n];
    let mut distinct: Vec<(&'a [u8], u32)> = Vec::new();
    for &i in &by_name {
        let name = entries[i as usize].name;
        match distinct.last_mut() {
            Some((last, weight)) if *last == name => *weight += 1,
            _ => distinct.push((name, 1)),
        }
        name_of[i as usize] = distinct.len() as u32 - 1;
    }
    (name_of, distinct)
}

/// As `names_by_sort`, sorting only the distinct names. Names repeat a lot on a real volume
/// (19.2 million entries, 1.38 million distinct names on one Windows PC), and a sort of
/// every entry reads names through an index, one cache miss per comparison. Here equal names
/// are grouped by hash, on several threads that each own a share of the hash values, and the
/// distinct names are sorted 8 folded bytes at a time (`sort_distinct`). Uses up to 8 threads,
/// fewer when there is little to do; see `names_by_hash_on`.
pub(crate) fn names_by_hash<'a>(entries: &[EntryInput<'a>]) -> NameOrder<'a> {
    let threads = std::thread::available_parallelism()
        .map_or(1, |t| t.get())
        .min(8)
        .min(entries.len().div_ceil(1 << 16).max(1));
    names_by_hash_on(entries, threads)
}

/// `names_by_hash` split `threads` ways. The answer does not depend on `threads`, nor on how
/// many of the threads the OS lets start: only the sort decides the order.
///
/// Memory, per entry: the hash and the name's number within its group live together only
/// until the grouping is done. The hashes are then dropped, before the distinct names are
/// sorted, and each entry's number within its group becomes its name ID in the same
/// allocation, which is returned as the entries' name IDs.
///
/// The names lie apart, so the map's keys hold them: `SealScratch`'s table, which goes through
/// the entry for each compare, took about 1.5 times as long here (2026-12-22, 1.5M entries).
fn names_by_hash_on<'a>(entries: &[EntryInput<'a>], threads: usize) -> NameOrder<'a> {
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    assert!(threads > 0, "at least one thread");
    let n = entries.len();
    // Each entry's hash, in `threads` ranges.
    let p = crate::phases::phase("build.names.hash");
    let mut hash = vec![0u32; n];
    let step = n.div_ceil(threads).max(1);
    let hash_part = |out: &mut [u32], part: &[EntryInput<'_>]| {
        for (h, e) in out.iter_mut().zip(part) {
            *h = name_hash(e.name);
        }
    };
    run_all(
        hash.chunks_mut(step)
            .zip(entries.chunks(step))
            .map(|(out, part)| move || hash_part(out, part)),
    );
    drop(p);
    let p = crate::phases::phase("build.names.group");
    // Each share of the hash values is grouped on its own: the distinct names found, as the
    // entry where each first appears and how many entries carry it, and for each of its
    // entries the name's number among them.
    let shard = |h: u32| ((h as u64 * threads as u64) >> 32) as usize;
    let local: Vec<AtomicU32> = (0..n).map(|_| AtomicU32::new(0)).collect();
    let group = |t: usize| -> (Vec<u32>, Vec<u32>) {
        let mut first: Vec<u32> = Vec::new();
        let mut weight: Vec<u32> = Vec::new();
        let mut map: std::collections::HashMap<
            Hashed<'_>,
            u32,
            std::hash::BuildHasherDefault<Spread>,
        > = Default::default();
        for (i, &h) in hash.iter().enumerate() {
            if shard(h) != t {
                continue;
            }
            let key = Hashed {
                hash: h,
                name: entries[i].name,
            };
            let d = *map.entry(key).or_insert_with(|| {
                first.push(i as u32);
                weight.push(0);
                first.len() as u32 - 1
            });
            weight[d as usize] += 1;
            local[i].store(d, Relaxed);
        }
        (first, weight)
    };
    let shards = {
        let group = &group;
        run_all((0..threads).map(|t| move || group(t)))
    };
    let mut offset = Vec::with_capacity(threads);
    let mut first: Vec<u32> = Vec::new();
    let mut weight: Vec<u32> = Vec::new();
    for (f, w) in shards {
        offset.push(first.len() as u32);
        first.extend(f);
        weight.extend(w);
    }
    // Each entry's distinct name across all shares, collected in place over `local`; then the
    // hashes are no longer needed.
    let mut name_of: Vec<u32> = local
        .into_iter()
        .zip(&hash)
        .map(|(l, &h)| offset[shard(h)] + l.into_inner())
        .collect();
    drop(hash);
    drop(p);
    let p = crate::phases::phase("build.names.sort_distinct");
    let name = |d: u32| entries[first[d as usize] as usize].name;
    let mut order: Vec<Sorted> = (0..first.len() as u32)
        .map(|d| Sorted {
            prefix: folded_prefix(name(d)),
            d,
        })
        .collect();
    // Distinct names never compare equal, so an unstable sort gives the one order.
    if crate::phases::enabled() {
        // How many distinct names share their 8-byte prefix with another: each such compare
        // reads both names through the entries.
        let mut p: Vec<u64> = order.iter().map(|x| x.prefix).collect();
        p.sort_unstable();
        let tied = (0..p.len())
            .filter(|&i| (i > 0 && p[i - 1] == p[i]) || (i + 1 < p.len() && p[i + 1] == p[i]))
            .count();
        crate::phases::count("build.names.distinct", p.len() as u64);
        crate::phases::count("build.names.prefix_tied", tied as u64);
    }
    sort_distinct(&mut order, &name, threads);
    drop(p);
    let _p = crate::phases::phase("build.names.rank");
    let mut rank = vec![0u32; first.len()];
    for (r, x) in order.iter().enumerate() {
        rank[x.d as usize] = r as u32;
    }
    for d in &mut name_of {
        *d = rank[*d as usize];
    }
    drop(rank);
    let distinct = order
        .iter()
        .map(|x| (name(x.d), weight[x.d as usize]))
        .collect();
    (name_of, distinct)
}

/// Buffers of one crawl's seals (`FirstIndex::seal`), reused from seal to seal and dropped
/// when the crawl ends: each entry's hash and name number, one table of distinct names per
/// grouping thread, and the distinct names' order. A seal grows them only when its chunk has
/// more entries or distinct names than any before, so from the second seal on it allocates
/// nothing here, and it never builds an `EntryInput` per entry: the names are read straight
/// from the chunk's one buffer.
///
/// Memory: 8 B an entry, and about 36 B a distinct name (a table's 16 B and its slots, the
/// order's 12 B), against `names_by_hash`'s 48 B an entry for the `EntryInput`s alone.
#[derive(Default)]
pub(crate) struct SealScratch {
    /// Each entry's name hash.
    hash: Vec<u32>,
    /// Each entry's name number within its shard of the hash values, then its name ID.
    local: Vec<std::sync::atomic::AtomicU32>,
    /// One table per grouping thread, lent to it for the seal.
    shards: Vec<IdTable>,
    /// The tables used by the last seal, and the number the first distinct name of each
    /// has among all of them.
    used: usize,
    first: [u32; 8],
    /// The distinct names in name order, which is their ID order.
    order: Vec<Sorted>,
}

/// A distinct name to sort: its folded 8-byte prefix, and its number among all tables. 12 B,
/// not 16: a seal sorts up to a million of them. (Fewer prefix bits, to fit the number into
/// 8 B, made the sort compare whole names much more often: seals about 20% slower on
/// NAS-like names.)
#[derive(Clone, Copy)]
#[repr(C, packed(4))]
pub(crate) struct Sorted {
    prefix: u64,
    d: u32,
}

/// One shard's distinct names: open addressing over the names' numbers, so that it borrows
/// no name and can be kept from seal to seal (a `HashMap<Hashed<'_>, u32>` borrows each
/// name). 4 B a slot, at most three quarters of the slots used, and 16 B a distinct name.
#[derive(Default)]
struct IdTable {
    /// A power of two long: 0 for an empty slot, else a distinct name's number plus one.
    slots: Vec<u32>,
    /// Each distinct name's hash while names are grouped, then its ID.
    key: Vec<u32>,
    /// Where each distinct name starts among the names, its length, and how many entries
    /// carry it.
    at: Vec<u32>,
    len: Vec<u32>,
    weight: Vec<u32>,
}

impl IdTable {
    /// Empty, with room for about `distinct` names before it grows.
    fn clear(&mut self, distinct: usize) {
        let want = (distinct + distinct / 3 + 1).next_power_of_two().max(1024);
        if self.slots.len() < want {
            self.slots = vec![0; want];
        } else {
            self.slots.fill(0);
        }
        self.key.clear();
        self.at.clear();
        self.len.clear();
        self.weight.clear();
    }

    #[inline]
    fn slot(&self, h: u32) -> usize {
        // Fibonacci hashing: the shard took the hash's high bits, so mix them all in.
        let bits = self.slots.len().trailing_zeros();
        ((h as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - bits)) as usize
    }

    fn name<'a>(&self, d: usize, names: &'a [u8]) -> &'a [u8] {
        let a = self.at[d] as usize;
        &names[a..a + self.len[d] as usize]
    }

    /// Ask the CPU to fetch the slot that `count(h, ..)` will look at first. Measured on the 10M
    /// perf corpus, grouping on one thread: 378 ms without, 301 ms with the slot fetched 16
    /// names ahead (fetching the name the slot holds as well was slower: a load waits for the
    /// slot first).
    #[inline]
    fn prefetch(&self, h: u32) {
        crate::vector::prefetch(&self.slots[self.slot(h)]);
    }

    /// The number of the name `names[at..at + len]` with hash `h`, added if new, with its
    /// weight counted.
    #[inline]
    fn count(&mut self, h: u32, at: usize, len: usize, names: &[u8]) -> u32 {
        let mask = self.slots.len() - 1;
        let mut s = self.slot(h);
        let name = &names[at..at + len];
        while let Some(d) = self.slots[s].checked_sub(1) {
            let d = d as usize;
            if self.key[d] == h && self.name(d, names) == name {
                self.weight[d] += 1;
                return d as u32;
            }
            s = (s + 1) & mask;
        }
        let d = self.key.len() as u32;
        self.slots[s] = d + 1;
        self.key.push(h);
        self.at.push(at as u32);
        self.len.push(len as u32);
        self.weight.push(1);
        if 4 * self.key.len() > 3 * self.slots.len() {
            self.grow();
        }
        d
    }

    /// Twice the slots, the names placed again from their hashes.
    fn grow(&mut self) {
        self.slots = vec![0; 2 * self.slots.len()];
        let mask = self.slots.len() - 1;
        for d in 0..self.key.len() {
            let mut s = self.slot(self.key[d]);
            while self.slots[s] != 0 {
                s = (s + 1) & mask;
            }
            self.slots[s] = d as u32 + 1;
        }
    }
}

impl SealScratch {
    /// Group the names given as one buffer, `names`, and the length of each in order, `lens`:
    /// as `names_by_hash` does for entries with these names. Afterwards `name_ids` gives each
    /// name's ID and `distinct` the distinct names in ID order with their weights.
    pub(crate) fn group(&mut self, names: &[u8], lens: &[u32]) {
        let threads = std::thread::available_parallelism()
            .map_or(1, |t| t.get())
            .min(8)
            .min(lens.len().div_ceil(1 << 16).max(1));
        self.group_on(names, lens, threads);
    }

    /// `group` split `threads` ways, 1 to 8. The answer does not depend on `threads`.
    fn group_on(&mut self, names: &[u8], lens: &[u32], threads: usize) {
        use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
        assert!((1..=8).contains(&threads), "1 to 8 threads");
        let n = lens.len();
        let SealScratch {
            hash,
            local,
            shards,
            used,
            first,
            order,
        } = self;
        // Each name's hash, in `threads` ranges, each starting where the names before it end.
        hash.clear();
        hash.resize(n, 0);
        let step = n.div_ceil(threads).max(1);
        let mut start = 0usize;
        run_all(
            hash.chunks_mut(step)
                .zip(lens.chunks(step))
                .map(|(out, part)| {
                    let mut a = start;
                    start += part.iter().map(|&l| l as usize).sum::<usize>();
                    move || {
                        for (h, &l) in out.iter_mut().zip(part) {
                            *h = name_hash(&names[a..a + l as usize]);
                            a += l as usize;
                        }
                    }
                }),
        );
        // Each share of the hash values grouped on its own, by the table lent to its thread.
        let shard = |h: u32| ((h as u64 * threads as u64) >> 32) as usize;
        local.clear();
        local.resize_with(n, || AtomicU32::new(0));
        if shards.len() < threads {
            shards.resize_with(threads, IdTable::default);
        }
        *used = threads;
        let shards = &mut shards[..threads];
        let group_phase = crate::phases::phase("first.seal.group");
        {
            let (hash, local) = (&*hash, &*local);
            run_all(shards.iter_mut().enumerate().map(|(t, table)| {
                move || {
                    // About as many distinct names as last time, or a quarter of the
                    // shard's entries the first time.
                    table.clear(table.key.len().max(n / threads / 4));
                    let mut a = 0usize;
                    // The slot of a name this many entries on is fetched ahead: about 16 of
                    // this shard's own names, to cover a miss on a table far larger than the
                    // caches.
                    let ahead = 16 * threads;
                    for (i, (&h, &l)) in hash.iter().zip(lens).enumerate() {
                        let l = l as usize;
                        if let Some(&next) = hash.get(i + ahead) {
                            if shard(next) == t {
                                table.prefetch(next);
                            }
                        }
                        if shard(h) == t {
                            local[i].store(table.count(h, a, l, names), Relaxed);
                        }
                        a += l;
                    }
                }
            }));
        }
        drop(group_phase);
        // The distinct names of all tables, numbered one table after another, in name order.
        let mut all = 0u32;
        for (t, table) in shards.iter().enumerate() {
            first[t] = all;
            all += table.key.len() as u32;
        }
        let first = &first[..threads];
        let name = |d: u32| {
            let (t, l) = split(first, d);
            shards[t].name(l, names)
        };
        let sort = crate::phases::phase("first.seal.sort_distinct");
        order.clear();
        order.extend((0..all).map(|d| Sorted {
            prefix: folded_prefix(name(d)),
            d,
        }));
        sort_distinct(order, &name, threads);
        drop(sort);
        // Each distinct name's ID in place of its hash, then each entry's.
        for (r, &x) in order.iter().enumerate() {
            let (t, l) = split(first, x.d);
            shards[t].key[l] = r as u32;
        }
        for (l, &h) in local.iter_mut().zip(hash.iter()) {
            let l = l.get_mut();
            *l = shards[shard(h)].key[*l as usize];
        }
    }

    /// Each name's ID, in the order the names were given to `group`.
    pub(crate) fn name_ids(&mut self) -> impl Iterator<Item = u32> + '_ {
        self.local.iter_mut().map(|l| *l.get_mut())
    }

    /// The distinct names of the last `group`, in ID order, each with the number of names
    /// equal to it; `names` is the buffer given to `group`.
    pub(crate) fn distinct<'a>(
        &'a self,
        names: &'a [u8],
    ) -> impl Iterator<Item = (&'a [u8], u32)> + 'a {
        let first = &self.first[..self.used];
        self.order.iter().map(move |&x| {
            let (t, l) = split(first, x.d);
            let table = &self.shards[t];
            (table.name(l, names), table.weight[l])
        })
    }

    /// Each name's `name_hash`, in the order the names were given to the last `group`.
    pub(crate) fn hashes(&self) -> &[u32] {
        &self.hash
    }

    /// Distinct names in the last `group`.
    pub(crate) fn distinct_len(&self) -> usize {
        self.order.len()
    }

    /// Where each buffer is and how many elements it has room for: equal before and after a
    /// grouping that allocated nothing here.
    #[cfg(test)]
    pub(crate) fn buffers(&self) -> Vec<(usize, usize)> {
        fn at<T>(v: &Vec<T>) -> (usize, usize) {
            (v.as_ptr() as usize, v.capacity())
        }
        let mut all = vec![at(&self.hash), at(&self.local), at(&self.order)];
        for t in &self.shards {
            all.extend([
                at(&t.slots),
                at(&t.key),
                at(&t.at),
                at(&t.len),
                at(&t.weight),
            ]);
        }
        all
    }
}

/// The table holding distinct name `d`, and its number there, given each table's first.
#[inline]
fn split(first: &[u32], d: u32) -> (usize, usize) {
    let t = first.partition_point(|&f| f <= d) - 1;
    (t, (d - first[t]) as usize)
}

/// The order of names below the dictionary's `names`, by ID; none for a name a merge added,
/// whose place among the dictionary's names a segment check cannot know.
pub(crate) fn dict_rank_below(names: usize) -> impl Fn(u32) -> Option<u64> {
    move |id| ((id as usize) < names).then(|| crate::delta::dict_rank(id))
}

/// A name with its hash, for grouping equal names: compared by hash first.
#[derive(PartialEq, Eq)]
struct Hashed<'a> {
    hash: u32,
    name: &'a [u8],
}

impl std::hash::Hash for Hashed<'_> {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        state.write_u32(self.hash);
    }
}

/// Spreads a name hash already computed over the 64 bits a table uses.
#[derive(Default)]
struct Spread(u64);

impl std::hash::Hasher for Spread {
    fn write(&mut self, _: &[u8]) {
        unreachable!("only a name's hash is written")
    }

    #[inline]
    fn write_u32(&mut self, h: u32) {
        self.0 = (h as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

/// A fast hash of a name's bytes, 8 at a time in the manner of FxHash, with the high half
/// folded down so that every bit depends on the whole name. Only used to group equal names in
/// a build; nothing outside the process sees it.
pub(crate) fn name_hash(name: &[u8]) -> u32 {
    const K: u64 = 0x517c_c1b7_2722_0a95;
    let mut x = name.len() as u64;
    let (words, r) = name.as_chunks::<8>();
    for &c in words {
        x = (x.rotate_left(5) ^ u64::from_le_bytes(c)).wrapping_mul(K);
    }
    let mut tail = [0u8; 8];
    tail[..r.len()].copy_from_slice(r);
    x = (x.rotate_left(5) ^ u64::from_le_bytes(tail)).wrapping_mul(K);
    (x ^ x >> 32) as u32
}

/// The first 8 bytes of a name, folded, big-endian and padded with zeros: comparing two of
/// these orders names as `cmp_folded` does whenever they differ. A name byte is never zero
/// (the separator), so padding sorts a shorter name first, as `cmp_folded` does.
fn folded_prefix(name: &[u8]) -> u64 {
    folded_word(name, 0)
}

/// As `folded_prefix`, for the 8 bytes of `name` from `depth` on: zero once the name has
/// ended. Two names whose bytes before `depth` fold equal order by these words whenever the
/// words differ.
fn folded_word(name: &[u8], depth: usize) -> u64 {
    let mut b = [0u8; 8];
    for (x, &y) in b.iter_mut().zip(name.get(depth..).unwrap_or_default()) {
        *x = fold_byte(y);
    }
    u64::from_be_bytes(b)
}

/// Distinct names into dictionary order (`cmp_folded`): each item is a name's folded
/// `folded_prefix` and its number, `name(d)` its bytes. Distinct names never compare equal,
/// so unstable sorts give the one order, whatever `threads` is.
///
/// A sort by prefix that compared whole names on a tie read both names through `name` on
/// every compare, from the first byte again; on a large tree most names tie on 8 bytes
/// (copies, numbered photos, versions). Here a run of tied items instead gets the next 8
/// folded bytes of each name as its key and is sorted again on that, down the names
/// (multikey sorting on 8-byte words: Bentley and Sedgewick; Bingmann, Eberle and Sanders
/// cache 8 bytes the same way). Each name is read once per 8 bytes of its tie, and the
/// compares touch only the 12-byte items. No memory beyond the items.
///
/// The first sort runs on one thread; the runs of tied prefixes are then sorted on up to
/// `threads` threads, the items cut into contiguous parts between runs.
pub(crate) fn sort_distinct<'n, N>(order: &mut [Sorted], name: &N, threads: usize)
where
    N: Fn(u32) -> &'n [u8] + Sync,
{
    order.sort_unstable_by_key(|x| x.prefix);
    let threads = threads.clamp(1, order.len().div_ceil(1 << 15).max(1));
    let mut parts: Vec<&mut [Sorted]> = Vec::with_capacity(threads);
    let mut rest = order;
    for t in (1..=threads).rev() {
        // Cut about an equal share off the front, past the run it lands in.
        let mut cut = rest.len().div_ceil(t);
        while cut < rest.len() && rest[cut].prefix == rest[cut - 1].prefix {
            cut += 1;
        }
        let (part, tail) = std::mem::take(&mut rest).split_at_mut(cut);
        parts.push(part);
        rest = tail;
    }
    run_all(
        parts
            .into_iter()
            .map(|part| move || sort_ties(part, name, 0)),
    );
}

/// Each run of equal keys in `items`, which are sorted by key and whose names fold equal
/// before `depth`, the key being the folded bytes `depth..depth + 8`: sorted by the rest of
/// the names.
fn sort_ties<'n, N: Fn(u32) -> &'n [u8]>(items: &mut [Sorted], name: &N, depth: usize) {
    let mut i = 0;
    while i < items.len() {
        let key = items[i].prefix;
        let mut j = i + 1;
        while j < items.len() && items[j].prefix == key {
            j += 1;
        }
        let run = &mut items[i..j];
        if run.len() > 1 {
            if key & 0xff == 0 {
                // Every name ended within these 8 bytes, and they fold equal: only the
                // exact bytes tell them apart, which `cmp_folded` compares last.
                run.sort_unstable_by(|x, y| cmp_folded(name(x.d), name(y.d)));
            } else {
                for x in run.iter_mut() {
                    x.prefix = folded_word(name(x.d), depth + 8);
                }
                run.sort_unstable_by_key(|x| x.prefix);
                sort_ties(run, name, depth + 8);
            }
        }
        i = j;
    }
}

#[cfg(test)]
mod name_order_tests {
    use super::*;
    use crate::base::NO_PARENT;
    use proptest::collection::vec;
    use proptest::prelude::*;
    use proptest::sample::select;

    /// The hashed path, split each of the ways in `threads`, and the plain sort must give the
    /// same IDs and distinct names.
    fn same(names: &[Vec<u8>], threads: &[usize]) {
        let entries: Vec<EntryInput<'_>> = names
            .iter()
            .map(|n| EntryInput {
                parent: NO_PARENT,
                name: n,
                is_dir: false,
                size: 0,
                modified: 0,
            })
            .collect();
        let plain = names_by_sort(&entries);
        let mut seal = SealScratch::default();
        for &t in threads {
            assert_eq!(
                names_by_hash_on(&entries, t),
                plain,
                "{t} threads, {names:?}"
            );
            sealed_as(&mut seal, names, t, &plain);
        }
        // Kept from one grouping to the next, as a crawl keeps it from seal to seal.
        sealed_as(&mut seal, names, threads[0], &plain);
    }

    /// `SealScratch::group_on` over `names` gives the name IDs and distinct names of `plain`.
    fn sealed_as(seal: &mut SealScratch, names: &[Vec<u8>], threads: usize, plain: &NameOrder<'_>) {
        let buf: Vec<u8> = names.concat();
        let lens: Vec<u32> = names.iter().map(|n| n.len() as u32).collect();
        seal.group_on(&buf, &lens, threads);
        assert_eq!(
            seal.distinct_len(),
            plain.1.len(),
            "{threads} threads, {names:?}"
        );
        assert!(
            seal.distinct(&buf).eq(plain.1.iter().copied()),
            "{threads} threads, {names:?}"
        );
        assert!(
            seal.name_ids().eq(plain.0.iter().copied()),
            "{threads} threads, {names:?}"
        );
    }

    /// One scratch through chunks of different sizes and names, as the seals of a crawl: more
    /// distinct names than the tables were sized for, then fewer entries than before.
    #[test]
    fn seal_scratch_kept_between_chunks_groups_each_as_the_plain_sort() {
        let mut seal = SealScratch::default();
        let mut s = 0x9E37_79B9_7F4A_7C15u64;
        for (n, spread) in [
            (70_000, 50),
            (200_000, 150_000),
            (1000, 7),
            (0, 1),
            (130_000, 3),
        ] {
            let names: Vec<Vec<u8>> = (0..n)
                .map(|_| {
                    s ^= s << 13;
                    s ^= s >> 7;
                    s ^= s << 17;
                    format!(
                        "{}name{}",
                        ["a", "B", "IMG_2024"][(s % 3) as usize],
                        (s >> 8) % spread
                    )
                    .into_bytes()
                })
                .collect();
            let entries: Vec<EntryInput<'_>> = names
                .iter()
                .map(|n| EntryInput {
                    parent: NO_PARENT,
                    name: n,
                    is_dir: false,
                    size: 0,
                    modified: 0,
                })
                .collect();
            let plain = names_by_sort(&entries);
            for t in [3, 1, 4] {
                sealed_as(&mut seal, &names, t, &plain);
            }
        }
    }

    /// Different names with one hash stay apart, through the table's growth, and equal
    /// names are counted together: what a seal relies on when two of its names collide.
    #[test]
    fn seal_table_keeps_names_with_one_hash_apart() {
        let names: Vec<Vec<u8>> = (0..3000u32)
            .map(|i| format!("n{}", i % 1500).into_bytes())
            .collect();
        let buf = names.concat();
        let mut table = IdTable::default();
        table.clear(0);
        let mut a = 0;
        let mut got = Vec::new();
        for (i, n) in names.iter().enumerate() {
            // Two hashes in all, so that every slot chain is long and the table grows.
            let h = (i % 2) as u32 * 0x8000_0000;
            got.push(table.count(h, a, n.len(), &buf));
            a += n.len();
        }
        assert_eq!(table.key.len(), 1500);
        for (i, &d) in got.iter().enumerate() {
            assert_eq!(table.name(d as usize, &buf), names[i].as_slice());
            assert_eq!(d, got[i % 1500], "one number for one name");
            assert_eq!(table.weight[d as usize], 2);
        }
    }

    /// A seal after the first, of a chunk no larger, allocates nothing in the scratch: the
    /// reuse the scratch is for.
    #[test]
    fn seal_scratch_allocates_nothing_for_a_chunk_no_larger_than_before() {
        let names = |k: u64| -> (Vec<u8>, Vec<u32>) {
            let all: Vec<Vec<u8>> = (0..100_000u64)
                .map(|i| format!("n{}", (i * k) % 70_000).into_bytes())
                .collect();
            (all.concat(), all.iter().map(|n| n.len() as u32).collect())
        };
        let mut seal = SealScratch::default();
        let (buf, lens) = names(1);
        seal.group_on(&buf, &lens, 3);
        let held = seal.buffers();
        // The same distinct names in another order, then fewer entries.
        let (buf, lens) = names(3);
        seal.group_on(&buf, &lens, 3);
        assert_eq!(seal.buffers(), held);
        seal.group_on(&buf, &lens[..10_000], 3);
        assert_eq!(seal.buffers(), held);
    }

    /// Thread counts for the small cases: one, a few, and more than the share of names.
    const SPLITS: [usize; 4] = [1, 2, 3, 8];

    #[test]
    fn prefixes_ties_and_case_order_as_the_plain_sort() {
        let names: Vec<Vec<u8>> = [
            &b"a"[..],
            b"A",
            b"a",
            b"ab",
            b"aB",
            b"abcdefgh",
            b"ABCDEFGH",
            b"abcdefghi",
            b"abcdefgh",
            b"abcdefg",
            b"abcdefgH1",
            b"abcdefgh0",
            b"\xC3\xA9",
            b"\xC3\x89",
            b"[",
            b"_",
            b"Z",
            b"z",
        ]
        .iter()
        .map(|n| n.to_vec())
        .collect();
        same(&names, &SPLITS);
    }

    /// Enough entries for several grouping threads, with names that repeat, differ only by
    /// case, and share long prefixes.
    #[test]
    fn many_names_on_several_threads_order_as_the_plain_sort() {
        let mut s = 0x2545_F491_4F6C_DD1Du64;
        let names: Vec<Vec<u8>> = (0..300_000)
            .map(|_| {
                s ^= s << 13;
                s ^= s >> 7;
                s ^= s << 17;
                let stem = [
                    "Report",
                    "report",
                    "REPORT_2024_final",
                    "a",
                    "\u{e9}t\u{e9}",
                ][(s % 5) as usize];
                format!("{stem}{}", (s >> 8) % 40_000).into_bytes()
            })
            .collect();
        same(&names, &[4]);
    }

    proptest! {
        #![proptest_config(testkit::config(256))]
        #[test]
        fn any_names_order_as_the_plain_sort(
            names in vec(
                vec(select(&b"aAbB.1Zz[\\]^_`\x7F\xBF\xC3\x80"[..]), 1..12),
                0..200,
            ),
        ) {
            same(&names, &SPLITS);
        }

        /// Names that share long prefixes, so that ties go on past 8, 16 and 24 bytes and
        /// end at and around word boundaries.
        #[test]
        fn long_shared_prefixes_order_as_the_plain_sort(
            stems in vec(vec(select(&b"aAbB._1"[..]), 0..30), 1..4),
            tails in vec((0usize..4, vec(select(&b"aAbB1\x7F\xC3\x80"[..]), 0..12)), 1..200),
        ) {
            let names: Vec<Vec<u8>> = tails
                .into_iter()
                .map(|(k, tail)| [stems[k % stems.len()].clone(), tail].concat())
                .filter(|n| !n.is_empty())
                .collect();
            same(&names, &SPLITS);
        }
    }

    /// Enough distinct names to cut the tie sort into parts on several threads, nearly all
    /// tied on their first 24 bytes, with case variants that fold equal.
    #[test]
    fn long_ties_cut_across_threads_order_as_the_plain_sort() {
        let names: Vec<Vec<u8>> = (0..120_000u32)
            .map(|i| {
                let stem = [
                    "IMG_20240101_backup_copy_",
                    "img_20240101_BACKUP_copy_",
                    "IMG_2024",
                ][(i % 3) as usize];
                format!("{stem}{}", i.wrapping_mul(2_654_435_761) % 50_000).into_bytes()
            })
            .collect();
        same(&names, &[3, 8]);
    }
}
