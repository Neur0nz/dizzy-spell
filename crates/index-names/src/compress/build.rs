//! Making compressed pages: how the names fall into pages, the training of the tables and the
//! coding, from a dictionary in memory or names read from a file.

use super::cache::PageCache;
use super::fsst::{put_varint, Table, SYM_MAX};
use super::{CompressedNames, CACHE_BYTES, MAX_TABLES, RAW, SLACK, WINDOW};
use crate::dict::{ArenaSource, Dictionary, PAD};
use crate::fold::SEP;
use crate::search::split_lanes;
use std::sync::atomic::AtomicBool;

/// Sample pages the tables are trained on, at most.
const TRAIN_PAGES: usize = 1024;
/// Training rounds: train, move each sample page to the table that codes it smallest, again.
const TRAIN_ROUNDS: usize = 3;
/// Slices of a page's code stream tried with every table to choose the page's table, and
/// their length in bytes. A page shorter than all of them is tried whole.
const CHOICE_SLICES: usize = 4;
const CHOICE_BYTES: usize = 96;

/// The names of `raw` (each followed by `SEP`) as one code stream: each name's unshared suffix
/// and terminator, with the shared prefix lengths in `shared`. `stream` keeps `SYM_MAX` bytes
/// of padding past its end; returns the stream's length.
fn front_code(raw: &[u8], shared: &mut Vec<usize>, stream: &mut Vec<u8>) -> usize {
    shared.clear();
    stream.clear();
    let mut prev: &[u8] = &[];
    for name in raw.split_inclusive(|&b| b == SEP) {
        let sh = prev
            .iter()
            .zip(name)
            .take_while(|(a, b)| a == b && **a != SEP)
            .count();
        shared.push(sh);
        stream.extend_from_slice(&name[sh..]);
        prev = name;
    }
    let len = stream.len();
    stream.resize(len + SYM_MAX, 0);
    len
}

/// How a dictionary's names fall into pages: everything but the codes.
struct PageLayout {
    first: Vec<u32>,
    /// Where each page's first name starts, and one more element with the end of the last.
    starts: Vec<usize>,
    last_window: Vec<u32>,
    max_raw: usize,
    max_names: usize,
    heads: Vec<u8>,
    head_at: Vec<u32>,
}

impl PageLayout {
    /// The layout of the raw names of `dict`.
    fn of(dict: &Dictionary) -> PageLayout {
        let mut pages = PageMaker::new(dict.len_bytes());
        for id in 0..dict.names() as u32 {
            pages.name(id, dict.start(id), dict.raw_name(id));
        }
        pages.layout(dict.names())
    }

    /// The pages, coded: see `PageMaker::code`.
    fn code(
        self,
        src: &dyn ArenaSource,
        lanes: usize,
        batch: usize,
        out: &mut dyn FnMut(&[u8]) -> std::io::Result<()>,
    ) -> std::io::Result<MadePages> {
        let (starts, windows) = (&self.starts, self.last_window.len());
        let mut buf = Vec::new();
        let full: Vec<usize> = (0..windows)
            .filter(|&p| starts[p + 1] > starts[p])
            .collect();
        let mut streams = Vec::new();
        for &p in full.iter().step_by(full.len().div_ceil(TRAIN_PAGES).max(1)) {
            let (mut shared, mut stream) = (Vec::new(), Vec::new());
            let raw = src.read(starts[p], starts[p + 1], &mut buf)?;
            let n = front_code(raw, &mut shared, &mut stream);
            streams.push((stream, n));
        }
        let tables = train_tables(streams, lanes);

        // The pages, a batch at a time, each batch in `lanes` runs of about equal size, side
        // by side.
        let mut at = Vec::with_capacity(windows + 1);
        let mut table_of = Vec::with_capacity(windows);
        let mut pos = 0u64;
        let mut p0 = 0;
        while p0 < windows {
            let mut p1 = p0 + 1;
            while p1 < windows && starts[p1 + 1] - starts[p0] <= batch {
                p1 += 1;
            }
            let base = starts[p0];
            let arena = src.read(base, starts[p1], &mut buf)?;
            let per = (p1 - p0).div_ceil(lanes.max(1));
            let tables = &tables;
            let coded = crate::par::run_all((p0..p1).step_by(per).map(|r0| {
                move || {
                    let run = r0..(r0 + per).min(p1);
                    let mut data = Vec::new();
                    let mut sizes = Vec::with_capacity(run.len());
                    let mut chosen = Vec::with_capacity(run.len());
                    let (mut shared, mut stream, mut codes) = (Vec::new(), Vec::new(), Vec::new());
                    for p in run {
                        let before = data.len();
                        chosen.push(code_page(
                            tables,
                            &arena[starts[p] - base..starts[p + 1] - base],
                            &mut shared,
                            &mut stream,
                            &mut codes,
                            &mut data,
                        ));
                        sizes.push(data.len() - before);
                    }
                    (data, sizes, chosen)
                }
            }));
            for (data, sizes, chosen) in coded {
                for size in sizes {
                    at.push(pos);
                    pos += size as u64;
                }
                out(&data)?;
                table_of.extend(chosen);
            }
            p0 = p1;
        }
        at.push(pos);
        Ok(MadePages {
            tables,
            at,
            table_of,
            raw: starts[windows],
            first: self.first,
            last_window: self.last_window,
            heads: self.heads,
            head_at: self.head_at,
            max_raw: self.max_raw,
            max_names: self.max_names,
        })
    }
}

impl CompressedNames {
    /// Check that these pages are those of `raw`, the same names decoded (`Dictionary::
    /// unpacked`, which decodes every page): laid out by window as a build lays them out, and
    /// every page decoded as its header says. For the audit.
    pub(crate) fn check(&self, raw: &Dictionary) -> Result<(), String> {
        if self.damaged() {
            return Err("a compressed page does not decode as its header says".into());
        }
        let l = PageLayout::of(raw);
        let same = l.first == self.first
            && l.last_window == self.last_window
            && l.max_raw == self.max_raw
            && l.max_names == self.max_names
            && l.heads == self.heads
            && l.head_at == self.head_at;
        if !same {
            return Err("the compressed pages are not laid out as their names are".into());
        }
        Ok(())
    }

    /// Compress the names of `dict`, on as many threads as the machine offers.
    pub(crate) fn build(dict: &Dictionary) -> CompressedNames {
        CompressedNames::build_with(dict, split_lanes())
    }

    /// `build` on `lanes` threads.
    pub(super) fn build_with(dict: &Dictionary, lanes: usize) -> CompressedNames {
        let mut data = Vec::new();
        let made = PageLayout::of(dict)
            .code(dict, lanes, usize::MAX, &mut |run| {
                data.reserve_exact(run.len() + SLACK);
                data.extend_from_slice(run);
                Ok(())
            })
            .expect("names in memory are read without a fault");
        data.resize(data.len() + SLACK, 0);
        CompressedNames {
            tables: made.tables,
            data,
            at: made.at,
            first: made.first,
            table_of: made.table_of,
            last_window: made.last_window,
            heads: made.heads,
            head_at: made.head_at,
            max_raw: made.max_raw,
            max_names: made.max_names,
            raw: made.raw,
            cache: PageCache::new(CACHE_BYTES / (WINDOW + PAD)),
            damaged: AtomicBool::new(false),
        }
    }
}

/// Compressed pages made from names read in order, so that a names file can be written as a
/// first build goes without the dictionary in memory (`first::save`): the layout name by name
/// (`name`), then the pages coded a batch at a time (`code`).
pub struct PageMaker {
    len: usize,
    windows: usize,
    first: Vec<u32>,
    starts: Vec<usize>,
    heads: Vec<u8>,
    head_at: Vec<u32>,
}

/// What `PageMaker::code` made besides the page bytes, which went out as they were coded.
pub struct MadePages {
    tables: Vec<Table>,
    pub at: Vec<u64>,
    pub first: Vec<u32>,
    pub table_of: Vec<u8>,
    pub last_window: Vec<u32>,
    pub heads: Vec<u8>,
    pub head_at: Vec<u32>,
    max_raw: usize,
    max_names: usize,
    raw: usize,
}

impl MadePages {
    /// `SavedPages::meta`, `sym` and `len`.
    pub fn saved_tables(&self) -> (Vec<u64>, Vec<u64>, Vec<u8>) {
        saved_tables(&self.tables, [self.raw, self.max_raw, self.max_names])
    }

    /// Bytes of page data.
    pub fn data_len(&self) -> u64 {
        *self.at.last().expect("an end")
    }
}

/// `SavedPages::meta`, `sym` and `len` of these tables and sizes.
pub(super) fn saved_tables(tables: &[Table], meta: [usize; 3]) -> (Vec<u64>, Vec<u64>, Vec<u8>) {
    (
        meta.map(|n| n as u64).to_vec(),
        tables.iter().flat_map(|t| t.sym.iter().copied()).collect(),
        tables.iter().flat_map(|t| t.len.iter().copied()).collect(),
    )
}

impl PageMaker {
    /// For names of `len` raw bytes with their terminators.
    pub fn new(len: usize) -> PageMaker {
        let windows = len.div_ceil(WINDOW);
        PageMaker {
            len,
            windows,
            first: Vec::with_capacity(windows + 1),
            starts: Vec::with_capacity(windows + 1),
            heads: Vec::new(),
            head_at: Vec::with_capacity(windows + 1),
        }
    }

    /// The next name, `id`, which starts at `start` (without its terminator).
    #[inline]
    pub fn name(&mut self, id: u32, start: usize, name: &[u8]) {
        // The pages whose windows start at or before this name and after the last name:
        // this is the first name starting in them.
        while self.first.len() < self.windows && self.first.len() * WINDOW <= start {
            self.page(id, start);
            self.heads.extend_from_slice(name);
        }
    }

    /// The next page, whose first name is `id`, at `start`.
    fn page(&mut self, id: u32, start: usize) {
        self.first.push(id);
        self.starts.push(start);
        self.head_at.push(self.heads.len() as u32);
    }

    /// The layout of the `names` names given to `name`.
    fn layout(mut self, names: usize) -> PageLayout {
        while self.first.len() <= self.windows {
            self.page(names as u32, self.len);
        }
        let mut last_window = Vec::with_capacity(self.windows);
        let (mut max_raw, mut max_names) = (0, 0);
        for p in 0..self.windows {
            let (a, b) = (self.starts[p], self.starts[p + 1]);
            last_window.push(if b > a { (b - 1) / WINDOW } else { p } as u32);
            max_raw = max_raw.max(b - a);
            max_names = max_names.max((self.first[p + 1] - self.first[p]) as usize);
        }
        PageLayout {
            first: self.first,
            starts: self.starts,
            last_window,
            max_raw,
            max_names,
            heads: self.heads,
            head_at: self.head_at,
        }
    }

    /// The pages of the `names` names given to `name`, read back from `src` (the same names),
    /// coded on up to `lanes` threads in batches of about `batch` raw bytes; each batch's
    /// page bytes go to `out` in order.
    pub fn code(
        self,
        names: usize,
        src: &dyn ArenaSource,
        lanes: usize,
        batch: usize,
        out: &mut dyn FnMut(&[u8]) -> std::io::Result<()>,
    ) -> std::io::Result<MadePages> {
        self.layout(names).code(src, lanes, batch, out)
    }
}

/// Train the symbol tables on a sample of the pages: up to `MAX_TABLES`, each trained on a
/// group of sample pages. The groups start as bands of the share of digits (photo dates,
/// counters and hashes code apart from words), then each sample page moves to the table that
/// codes it smallest and the tables are trained again (as k-means does). `streams`
/// are the sample pages' code streams (`front_code`), in page order.
fn train_tables(streams: Vec<(Vec<u8>, usize)>, lanes: usize) -> Vec<Table> {
    if streams.is_empty() {
        return vec![Table::empty()];
    }
    let k = MAX_TABLES.min((streams.len() / 16).max(1));
    let digits = |i: usize| {
        let (s, n) = &streams[i];
        s[..*n].iter().filter(|b| b.is_ascii_digit()).count() * 1000 / (*n).max(1)
    };
    let mut order: Vec<usize> = (0..streams.len()).collect();
    order.sort_by_key(|&i| (digits(i), i));
    let mut group = vec![0usize; streams.len()];
    for (r, &i) in order.iter().enumerate() {
        group[i] = r * k / streams.len();
    }
    let mut tables: Vec<Table> = Vec::new();
    for round in 0..TRAIN_ROUNDS {
        let group_ref = &group;
        let streams_ref = &streams;
        tables = crate::par::run_all((0..k).map(|g| {
            move || {
                let mut buf = Vec::new();
                for (i, (s, n)) in streams_ref.iter().enumerate() {
                    if group_ref[i] == g {
                        buf.extend_from_slice(&s[..*n]);
                    }
                }
                let n = buf.len();
                if n == 0 {
                    return Table::empty();
                }
                buf.resize(n + SYM_MAX, 0);
                Table::train(&buf, n)
            }
        }));
        if round + 1 == TRAIN_ROUNDS || k == 1 {
            break;
        }
        let per = streams.len().div_ceil(lanes.max(1)).max(1);
        let tables_ref = &tables;
        let moved = crate::par::run_all((0..streams.len()).step_by(per).map(|i0| {
            move || {
                (i0..(i0 + per).min(streams_ref.len()))
                    .map(|i| {
                        let (s, n) = &streams_ref[i];
                        (0..tables_ref.len())
                            .min_by_key(|&t| (tables_ref[t].cost(s, 0, *n), t))
                            .expect("a table")
                    })
                    .collect::<Vec<usize>>()
            }
        }));
        group = moved.into_iter().flatten().collect();
    }
    tables
}

/// Append page `raw` (names, each followed by `SEP`) to `data`, coded with the table that codes
/// it smallest, and return that table's index, or `RAW` when coding would not make it smaller.
fn code_page(
    tables: &[Table],
    raw: &[u8],
    shared: &mut Vec<usize>,
    stream: &mut Vec<u8>,
    codes: &mut Vec<u8>,
    data: &mut Vec<u8>,
) -> u8 {
    if raw.is_empty() {
        return RAW;
    }
    let n = front_code(raw, shared, stream);
    let whole = |t: usize| (tables[t].cost(stream, 0, n), t);
    let t = if tables.len() == 1 {
        0
    } else if n <= CHOICE_SLICES * CHOICE_BYTES {
        (0..tables.len())
            .min_by_key(|&t| whole(t))
            .expect("a table")
    } else {
        let step = (n - CHOICE_BYTES) / (CHOICE_SLICES - 1);
        (0..tables.len())
            .min_by_key(|&t| {
                let c: usize = (0..CHOICE_SLICES)
                    .map(|j| tables[t].cost(stream, j * step, j * step + CHOICE_BYTES))
                    .sum();
                (c, t)
            })
            .expect("a table")
    };
    codes.clear();
    tables[t].encode(stream, n, codes);
    let mut head = Vec::with_capacity(shared.len() + 8);
    for &sh in shared.iter() {
        put_varint(&mut head, sh);
    }
    let mut size = Vec::with_capacity(8);
    put_varint(&mut size, shared.len());
    put_varint(&mut size, head.len());
    if size.len() + head.len() + codes.len() >= raw.len() {
        data.extend_from_slice(raw);
        return RAW;
    }
    data.extend_from_slice(&size);
    data.extend_from_slice(&head);
    data.extend_from_slice(codes);
    t as u8
}
