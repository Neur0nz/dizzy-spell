//! The chunks' names merged into one ordered list, each distinct name once, and what the
//! dictionary will need for them.

use super::distinct::{self, Sketch};
use super::rows::read_name;
use super::{Chunk, Held};
use crate::dict::{NameSink, NameTotals, OrderedNames};
use crate::error::BuildError;
use crate::fold::{cmp_folded_from, folded_lcp};
use crate::spill::{Reader, Spill};
use std::cmp::Ordering;

/// The next name of one chunk, as the merge holds it.
enum Name<'a> {
    Ram(&'a [u8]),
    Disk(Vec<u8>),
}

impl Name<'_> {
    fn bytes(&self) -> &[u8] {
        match self {
            Name::Ram(b) => b,
            Name::Disk(v) => v,
        }
    }
}

struct Head<'a> {
    name: Name<'a>,
    weight: u32,
    chunk: usize,
    rank: usize,
}

/// The heads of a merge as a tree of losers that knows how much of each name it has already
/// compared (an LCP loser tree: Bingmann, Eberle and Sanders, "Engineering Parallel String
/// Sorting", 2017). Order: `cmp_folded`, equal names by chunk.
///
/// Every node holds the chunk that lost the match there and `h`, the folded bytes its head
/// shares with the head that beat it; the root holds the winner and the bytes it shares with
/// the name given before it (none at the start). After the winner's chunk moves to its next
/// name, that name's `h` against the name just given is all a replay up the winner's path
/// needs: on that path every loser's `h` is against the same name, so the one with the larger
/// `h` comes first without reading either name, and only equal `h`s compare bytes, from `h`
/// on. A binary heap compared whole names from their first byte, about log k times a name;
/// with names that share long prefixes that was most of the merge.
struct Losers {
    /// A power of two, at least the number of chunks; chunks past the last have no head.
    size: usize,
    /// `node[0]` is the winner, `node[i]` for `i` in `1..size` the loser at node `i`: a chunk
    /// and its `h`.
    node: Vec<(usize, usize)>,
}

impl Losers {
    /// The tree over `heads`, one per chunk, `None` where a chunk has no name left.
    fn new(heads: &[Option<Head<'_>>]) -> Losers {
        let size = heads.len().next_power_of_two();
        // Winners of each subtree, leaves from `size`, against an empty name before them.
        let mut win: Vec<(usize, usize)> =
            (0..2 * size).map(|i| (i.saturating_sub(size), 0)).collect();
        let mut node = vec![(0, 0); size];
        for i in (1..size).rev() {
            let (w, l) = play(heads, win[2 * i], win[2 * i + 1]);
            node[i] = l;
            win[i] = w;
        }
        node[0] = win[1];
        Losers { size, node }
    }

    /// The chunk whose head comes first; it has none when every chunk is done.
    fn winner(&self) -> usize {
        self.node[0].0
    }

    /// After the winner's chunk moved to its next head, `h` the folded bytes that head shares
    /// with the name just given (0 when it has none): the matches on its path played again.
    fn replay(&mut self, heads: &[Option<Head<'_>>], h: usize) {
        let mut cur = (self.node[0].0, h);
        let mut i = (self.size + cur.0) / 2;
        while i >= 1 {
            let (w, l) = play(heads, cur, self.node[i]);
            self.node[i] = l;
            cur = w;
            i /= 2;
        }
        self.node[0] = cur;
    }
}

/// One match: chunks `a` and `b`, each with its `h` against the same earlier name. Returns the
/// winner and the loser, the loser with its `h` against the winner. A chunk with no head
/// loses; the larger `h` wins without a compare (the other name differs from the earlier one
/// sooner, and after it); equal `h`s compare from there.
fn play(
    heads: &[Option<Head<'_>>],
    a: (usize, usize),
    b: (usize, usize),
) -> ((usize, usize), (usize, usize)) {
    let at = |c: usize| heads.get(c).and_then(Option::as_ref);
    let (x, y) = match (at(a.0), at(b.0)) {
        (None, _) => return (b, a),
        (_, None) => return (a, b),
        (Some(x), Some(y)) => (x, y),
    };
    if a.1 != b.1 {
        // The loser shares with the winner what it shared with the earlier name.
        return if a.1 > b.1 { (a, b) } else { (b, a) };
    }
    let (order, l) = cmp_folded_from(x.name.bytes(), y.name.bytes(), a.1);
    if order.then(a.0.cmp(&b.0)) == Ordering::Less {
        (a, (b.0, l))
    } else {
        (b, (a.0, l))
    }
}

/// Where the merge reads one chunk's names.
enum Source<'a> {
    Ram {
        bytes: &'a [u8],
        starts: &'a [u32],
        weights: &'a [u32],
    },
    Disk(Reader<'a>),
}

/// About the most distinct names the chunks hold together, and their bytes with a separator
/// each (`OrderedNames::bound`). A chunk's own totals are exact; a name held by several
/// chunks counts once for each, which twenty copies of one tree make twenty times the
/// dictionary. So for the chunks with a sketch the count is their sketches' estimate of the
/// distinct names among them with a margin (`distinct::MARGIN`), never more than their sum
/// nor less than the largest of them; the bytes are that many names at the most bytes a name
/// takes in any of them, within the same limits. An estimate that falls short lets the
/// dictionary grow by doubling from there, so the margin keeps that rare.
pub(super) fn bound_of(chunks: &[Chunk]) -> NameTotals {
    let mut exact = NameTotals::default();
    let mut sketched = NameTotals::default();
    let mut largest = NameTotals::default();
    let mut widest = 0usize;
    let mut union: Option<Sketch> = None;
    for c in chunks {
        let (names, bytes) = (c.len, bytes_of(c));
        match &c.sketch {
            None => {
                exact.names += names;
                exact.bytes += bytes;
            }
            Some(s) => {
                sketched.names += names;
                sketched.bytes += bytes;
                largest.names = largest.names.max(names);
                largest.bytes = largest.bytes.max(bytes);
                widest = widest.max(bytes.div_ceil(names.max(1)));
                match &mut union {
                    Some(u) => u.add(s),
                    None => union = Some(s.clone()),
                }
            }
        }
    }
    if let Some(u) = union {
        let est = (u.estimate() * (1.0 + distinct::MARGIN)).ceil() as usize;
        let names = est.clamp(largest.names, sketched.names.max(largest.names));
        // At the longest names of any chunk, so that long names held by one chunk and short
        // ones held by many are not under-counted.
        let bytes = names.saturating_mul(widest);
        exact.names += names;
        exact.bytes += bytes.clamp(largest.bytes, sketched.bytes);
    }
    exact
}

/// About the bytes of the chunks' distinct names: as many names as their sketches tell apart
/// (`bound_of`), at the average length of a name.
pub(super) fn names_of(chunks: &[Chunk]) -> u64 {
    let (names, bytes) = chunks.iter().fold((0u64, 0u64), |(n, b), c| {
        (n + c.len as u64, b + bytes_of(c) as u64)
    });
    let distinct = (bound_of(chunks).names as u64).min(names);
    (bytes as u128 * distinct as u128 / names.max(1) as u128) as u64
}

/// Bytes of a chunk's names, each with a separator.
fn bytes_of(c: &Chunk) -> usize {
    c.len
        + match &c.held {
            Held::Ram { bytes, .. } => bytes.len(),
            // Records of a weight, a length and the bytes (`write_chunks`).
            Held::Disk { names, .. } => (names.bytes as usize).saturating_sub(8 * c.len),
        }
}

/// Where a merge of the chunks' names puts the dictionary ID of each chunk's names: name
/// `rank` of chunk `chunk`, each chunk's in rank order.
pub(super) trait Remap {
    fn set(&mut self, chunk: usize, rank: usize, id: u32);
}

impl Remap for Vec<Vec<u32>> {
    #[inline]
    fn set(&mut self, chunk: usize, rank: usize, id: u32) {
        self[chunk][rank] = id;
    }
}

/// The names of several chunks merged in dictionary order, equal names one after another, each
/// with its chunk's weight; as they go by, each chunk's map gets the dictionary ID of each of
/// its names: the number of distinct names before it.
pub(super) struct Merged<'a, 'r> {
    lens: Vec<usize>,
    sources: Vec<Source<'a>>,
    remap: &'r mut dyn Remap,
    /// The next name of each chunk, `None` once it has none left.
    heads: Vec<Option<Head<'a>>>,
    /// The order of the heads.
    tree: Losers,
    /// A name buffer per chunk for the name after its head, when the chunk is on disk.
    spare: Vec<Vec<u8>>,
    /// About the most names the merge gives (`bound_of`).
    bound: NameTotals,
}

impl<'a, 'r> Merged<'a, 'r> {
    pub(super) fn new(
        file: Option<&'a Spill>,
        chunks: &'a [Chunk],
        remap: &'r mut dyn Remap,
    ) -> Result<Merged<'a, 'r>, BuildError> {
        let sources = chunks
            .iter()
            .map(|c| match &c.held {
                Held::Ram {
                    bytes,
                    starts,
                    weights,
                } => Source::Ram {
                    bytes,
                    starts,
                    weights,
                },
                Held::Disk { names, .. } => {
                    Source::Disk(Reader::new(file.expect("a spill file"), names))
                }
            })
            .collect();
        let bound = bound_of(chunks);
        let mut m = Merged {
            bound,
            lens: chunks.iter().map(|c| c.len).collect(),
            sources,
            remap,
            heads: Vec::with_capacity(chunks.len()),
            tree: Losers {
                size: 0,
                node: Vec::new(),
            },
            spare: vec![Vec::new(); chunks.len()],
        };
        for c in 0..chunks.len() {
            let head = m.read(c, 0, Vec::new())?;
            m.heads.push(head);
        }
        m.tree = Losers::new(&m.heads);
        Ok(m)
    }

    /// Name `rank` of chunk `c`, if it has one, read into `buf` if it is on disk.
    fn read(
        &mut self,
        c: usize,
        rank: usize,
        mut buf: Vec<u8>,
    ) -> Result<Option<Head<'a>>, BuildError> {
        if rank >= self.lens[c] {
            return Ok(None);
        }
        let (name, weight) = match &mut self.sources[c] {
            Source::Ram {
                bytes,
                starts,
                weights,
            } => {
                let bytes: &'a [u8] = bytes;
                (
                    Name::Ram(&bytes[starts[rank] as usize..starts[rank + 1] as usize]),
                    weights[rank],
                )
            }
            Source::Disk(r) => {
                let (weight, name) = read_name(r)?;
                buf.clear();
                buf.extend_from_slice(name);
                (Name::Disk(buf), weight)
            }
        };
        Ok(Some(Head {
            name,
            weight,
            chunk: c,
            rank,
        }))
    }
}

impl OrderedNames for Merged<'_, '_> {
    /// About the most names the merge gives (`bound_of`).
    fn bound(&self) -> Option<NameTotals> {
        Some(self.bound)
    }

    fn each_name(mut self, f: &mut NameSink<'_>) -> Result<(), BuildError> {
        let mut last: Vec<u8> = Vec::new();
        let mut ids = 0u32;
        loop {
            let c = self.tree.winner();
            let Some(head) = self.heads.get_mut(c).and_then(Option::take) else {
                return Ok(());
            };
            let name = head.name.bytes();
            if ids == 0 || last != name {
                last.clear();
                last.extend_from_slice(name);
                ids += 1;
            }
            self.remap.set(head.chunk, head.rank, ids - 1);
            f(name, head.weight)?;
            let spare = std::mem::take(&mut self.spare[c]);
            let next = self.read(c, head.rank + 1, spare)?;
            let h = next
                .as_ref()
                .map_or(0, |n| folded_lcp(name, n.name.bytes()));
            if let Name::Disk(v) = head.name {
                self.spare[c] = v;
            }
            self.heads[c] = next;
            self.tree.replay(&self.heads, h);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{folded_lcp, Head, Losers, Name};

    /// The loser tree gives the names of sorted runs in `cmp_folded` order, equal names by
    /// run: runs of names that share long prefixes, differ in case, repeat across runs, or end
    /// inside another's prefix, from 1 to 9 runs.
    #[test]
    fn loser_tree_merges_runs_as_a_sort() {
        use crate::fold::cmp_folded;
        let mut s = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        for round in 0..200 {
            let k = 1 + round % 9;
            let mut runs: Vec<Vec<Vec<u8>>> = (0..k)
                .map(|_| {
                    let n = (next() % 40) as usize;
                    (0..n)
                        .map(|_| {
                            let stem = ["IMG_20240101_", "img_20240101_", "IMG_2024", "a", "A"]
                                [(next() % 5) as usize];
                            let tail: Vec<u8> = (0..next() % 12)
                                .map(|_| b"aAbB1_\xC3"[(next() % 7) as usize])
                                .collect();
                            [stem.as_bytes(), &tail].concat()
                        })
                        .collect()
                })
                .collect();
            for r in &mut runs {
                r.sort_by(|a, b| cmp_folded(a, b));
            }
            let mut want: Vec<(&[u8], usize)> = runs
                .iter()
                .enumerate()
                .flat_map(|(c, r)| r.iter().map(move |n| (n.as_slice(), c)))
                .collect();
            want.sort_by(|a, b| cmp_folded(a.0, b.0).then(a.1.cmp(&b.1)));
            let head = |c: usize, rank: usize| {
                runs[c].get(rank).map(|n| Head {
                    name: Name::Ram(n),
                    weight: 1,
                    chunk: c,
                    rank,
                })
            };
            let mut heads: Vec<Option<Head<'_>>> = (0..k).map(|c| head(c, 0)).collect();
            let mut tree = Losers::new(&heads);
            let mut got: Vec<(&[u8], usize)> = Vec::new();
            loop {
                let c = tree.winner();
                let Some(h) = heads.get_mut(c).and_then(Option::take) else {
                    break;
                };
                let Name::Ram(name) = h.name else {
                    unreachable!("names in memory")
                };
                got.push((name, c));
                let n = head(c, h.rank + 1);
                let lcp = n.as_ref().map_or(0, |n| folded_lcp(name, n.name.bytes()));
                heads[c] = n;
                tree.replay(&heads, lcp);
            }
            assert_eq!(got, want, "round {round}");
        }
    }
}
