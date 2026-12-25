//! Name search: the dictionary, its helpers, and the switches that turn each optimization off.

use crate::counts::CountTables;
use crate::dict::{Dictionary, BLOCK};
use crate::error::{BuildError, QueryError};
use crate::ext::Extensions;
use crate::fold::Fold;
use crate::needle::Needle;
use crate::scan::{scan, Kernel};
use crate::side::{merged, Sides};
use crate::signature::{Signatures, WINDOW_BLOCKS};
use std::sync::Arc;

/// Which code finds the matching names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KernelChoice {
    /// The fastest block kernel this CPU supports.
    Auto,
    /// The block kernel with plain scalar code.
    Scalar,
    /// No kernel: test every name with `Needle::matches`. The simplest path, and the meaning of
    /// every other one.
    Naive,
}

/// One switch per optimization. Every combination returns the same results.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Options {
    /// Skip windows the signatures rule out.
    pub prefilter: bool,
    /// Take counts for queries of up to three bytes from the count tables.
    pub count_table: bool,
    /// Stop scanning once the requested first names are found (only possible when the count
    /// comes from a table).
    pub early_exit: bool,
    pub kernel: KernelChoice,
    /// Split a long scan whose every match is wanted across cores.
    pub split: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            prefilter: true,
            count_table: true,
            early_exit: true,
            kernel: KernelChoice::Auto,
            split: true,
        }
    }
}

impl Options {
    /// Every optimization off.
    pub fn all_off() -> Options {
        Options {
            prefilter: false,
            count_table: false,
            early_exit: false,
            kernel: KernelChoice::Naive,
            split: false,
        }
    }
}

/// The answer to a name query.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NameHits {
    /// Distinct names containing the query.
    pub names: u64,
    /// Entries carrying those names.
    pub entries: u64,
    /// The first matching name IDs in dictionary order, at most as many as were asked for.
    pub first: Vec<u32>,
}

pub struct NameIndex {
    pub(crate) dict: Dictionary,
    // The helpers are shared between copies that differ only in how the names are held
    // (`compressed_copy`): each is a quarter of the raw names or more at the scale of a NAS.
    // Public for index-core, the crate above (its layers read these when saving and when
    // counting changes); hidden from its documentation, and no caller outside index-core uses
    // them.
    #[doc(hidden)]
    pub sig: Arc<Signatures>,
    #[doc(hidden)]
    pub counts: Arc<CountTables>,
    #[doc(hidden)]
    pub ext: Arc<Extensions>,
    /// The names whose Unicode fold differs from their ASCII fold, folded.
    pub(crate) sides: Arc<Sides>,
}

impl NameIndex {
    /// Build from `(name, weight)` pairs in any order. Everything is built now: builds run off
    /// the query path (a first index, a dictionary rewrite), so nothing is left for a query.
    pub fn build<I>(names: I) -> Result<NameIndex, BuildError>
    where
        I: IntoIterator<Item = (Vec<u8>, u32)>,
    {
        let ix = NameIndex::from_dictionary(Dictionary::build(names)?);
        ix.warm();
        Ok(ix)
    }

    /// As `build`, from names already in dictionary order (see `Dictionary::from_ordered`).
    pub fn build_ordered(names: impl crate::dict::OrderedNames) -> Result<NameIndex, BuildError> {
        let p = crate::phases::phase("name_index.dictionary");
        let dict = Dictionary::from_ordered(names)?;
        drop(p);
        let ix = NameIndex::from_dictionary(dict);
        let _p = crate::phases::phase("name_index.warm");
        ix.warm();
        Ok(ix)
    }

    /// The index over a dictionary: its signatures, count tables and extensions. The
    /// three-byte count table is left for first use or `warm`, so that opening a saved index
    /// does not wait for it.
    pub(crate) fn from_dictionary(dict: Dictionary) -> NameIndex {
        // The three are independent; building them side by side is most of what reading a
        // saved dictionary costs.
        let (mut sig, mut counts, mut ext) = (None, None, None);
        let whole = crate::phases::phase("name_index.helpers");
        let jobs: [Box<dyn FnOnce() + Send + '_>; 3] = [
            Box::new(|| {
                let _p = crate::phases::phase("name_index.counts12");
                counts = Some(CountTables::build(&dict));
            }),
            Box::new(|| {
                let _p = crate::phases::phase("name_index.signatures");
                sig = Some(Signatures::build(&dict));
            }),
            Box::new(|| {
                let _p = crate::phases::phase("name_index.extensions");
                ext = Some(Extensions::build(&dict));
            }),
        ];
        crate::par::run_all(jobs);
        drop(whole);
        let ix = NameIndex {
            dict,
            sig: Arc::new(sig.expect("built")),
            counts: Arc::new(counts.expect("built")),
            ext: Arc::new(ext.expect("built")),
            sides: Arc::default(),
        };
        #[cfg(debug_assertions)]
        if let Err(why) = crate::check_names::validate(&ix) {
            panic!("NameIndex::build produced an invalid index: {why}");
        }
        ix
    }

    /// The index from its saved parts, nothing derived again. The audit checks the parts are
    /// the dictionary's (`validate`).
    pub fn from_saved(
        dict: Dictionary,
        sig: Signatures,
        counts: CountTables,
        ext: Extensions,
    ) -> NameIndex {
        NameIndex {
            dict,
            sig: Arc::new(sig),
            counts: Arc::new(counts),
            ext: Arc::new(ext),
            sides: Arc::default(),
        }
    }

    /// Hold the names as compressed pages from now on (`compress`, the compressed name rung
    /// of the RAM limit), dropping the arena; or raw in an arena again with `false`. Results do
    /// not change.
    pub fn compress_names(&mut self, on: bool) {
        if on {
            self.dict.compress();
        } else {
            self.dict.decompress();
        }
    }

    /// A copy of this index with its names compressed (`compress_names`); the helpers are
    /// shared as they are.
    pub fn compressed_copy(&self) -> NameIndex {
        NameIndex {
            dict: self.dict.compressed_copy(),
            sig: self.sig.clone(),
            counts: self.counts.clone(),
            ext: self.ext.clone(),
            sides: self.sides.clone(),
        }
    }

    /// With compressed names: drop the decoded pages kept. For benches that time a first
    /// keystroke.
    #[doc(hidden)]
    pub fn clear_name_cache(&self) {
        if let Some(c) = self.dict.packed() {
            c.clear_cache();
        }
    }

    /// Build now what the index otherwise builds on first use (the three-byte count table and
    /// the side dictionary of accent-free folded names), so that no query pays for it. For a
    /// background thread right after opening; a query that arrives meanwhile waits for this
    /// build instead of starting its own.
    pub fn warm(&self) {
        // The side dictionary first: every query of the default fold waits for it, while
        // the three-byte table, the longer build, only spares a scan.
        let p = crate::phases::phase("name_index.warm.side");
        self.sides.warm(&self.dict);
        drop(p);
        let _p = crate::phases::phase("name_index.warm.counts3");
        self.counts.g3(&self.dict);
    }

    pub fn dictionary(&self) -> &Dictionary {
        &self.dict
    }

    pub fn extensions(&self) -> &Extensions {
        &self.ext
    }

    /// Adds this structure's large arrays to `s`, for prefaulting.
    pub fn sections<'a>(&'a self, s: &mut crate::pages::Sections<'a>) {
        self.dict.sections(s);
        self.sig.sections(s);
        self.counts.sections(s);
        self.ext.sections(s);
        self.sides.sections(s);
    }

    /// Heap bytes held, as `(dictionary, helpers)`: the names with their per-name records, and
    /// the rank table, signatures, count tables and extension table.
    pub fn bytes(&self) -> (usize, usize) {
        let (names, rank) = self.dict.bytes();
        (
            names,
            rank + self.sig.bytes() + self.counts.bytes() + self.ext.bytes() + self.sides.bytes(),
        )
    }

    /// `bytes` with the names raw (`Dictionary::plain_bytes`).
    pub fn plain_bytes(&self) -> (usize, usize) {
        let (names, rank) = self.dict.plain_bytes();
        (
            names,
            rank + self.sig.bytes() + self.counts.bytes() + self.ext.bytes() + self.sides.bytes(),
        )
    }

    /// Names containing `text`, ignoring case (`Fold::Case`; see `search_with`): how many, how
    /// many entries they stand for, and the first `k` of them in dictionary order. Fails when
    /// `text` is not a valid query.
    pub fn search(&self, text: &[u8], k: usize, opt: &Options) -> Result<NameHits, QueryError> {
        let nd = Needle::new(text, &self.dict)?;
        self.search_needle(&nd, k, opt)
    }

    /// As `search`, comparing with `fold`.
    pub fn search_with(
        &self,
        text: &[u8],
        fold: Fold,
        k: usize,
        opt: &Options,
    ) -> Result<NameHits, QueryError> {
        let nd = Needle::with_fold(text, &self.dict, fold)?;
        self.search_needle(&nd, k, opt)
    }

    fn search_needle(&self, nd: &Needle, k: usize, opt: &Options) -> Result<NameHits, QueryError> {
        let mut hits = NameHits::default();
        let table = self.table_counts(nd, opt);
        match table {
            Some((names, entries)) => {
                hits.names = names;
                hits.entries = entries;
                if k > 0 && names > 0 {
                    if opt.early_exit {
                        self.for_each_match(nd, opt, 0, &mut |id| {
                            hits.first.push(id);
                            hits.first.len() < k
                        });
                    } else {
                        self.for_each_match(nd, opt, 0, &mut |id| {
                            hits.first.push(id);
                            true
                        });
                        hits.first.truncate(k);
                    }
                }
            }
            None => {
                let dict = &self.dict;
                self.for_each_match_whole(nd, opt, &mut |id| {
                    hits.names += 1;
                    hits.entries += dict.weight(id) as u64;
                    if hits.first.len() < k {
                        hits.first.push(id);
                    }
                    true
                });
            }
        }
        Ok(hits)
    }

    /// The first `k` matching name IDs that are at least `from`, in dictionary order. To read a
    /// long result in pieces, pass the last ID received plus one: the scan then starts at that
    /// name instead of at the beginning.
    pub fn search_from(
        &self,
        text: &[u8],
        from: u32,
        k: usize,
        opt: &Options,
    ) -> Result<Vec<u32>, QueryError> {
        self.search_from_with(text, Fold::Case, from, k, opt)
    }

    /// As `search_from`, comparing with `fold`.
    pub fn search_from_with(
        &self,
        text: &[u8],
        fold: Fold,
        from: u32,
        k: usize,
        opt: &Options,
    ) -> Result<Vec<u32>, QueryError> {
        let nd = Needle::with_fold(text, &self.dict, fold)?;
        let mut out: Vec<u32> = Vec::new();
        if k == 0 {
            return Ok(out);
        }
        if opt.early_exit {
            self.for_each_match(&nd, opt, from, &mut |id| {
                out.push(id);
                out.len() < k
            });
        } else {
            // The simple path: everything from the beginning, cut down afterwards.
            self.for_each_match(&nd, opt, 0, &mut |id| {
                if id >= from {
                    out.push(id);
                }
                true
            });
            out.truncate(k);
        }
        Ok(out)
    }

    /// How many names contain the query and how many entries those names stand for, when the
    /// count tables are switched on and hold it.
    pub fn table_counts(&self, nd: &Needle, opt: &Options) -> Option<(u64, u64)> {
        if !opt.count_table {
            return None;
        }
        let (mut names, mut entries) = self.counts.lookup(nd.folded())?;
        // The table counts the names whose bytes contain the query; add the names only their
        // fold contains.
        for id in self.side_only(nd, opt) {
            names += 1;
            entries += self.dict.weight(id) as u64;
        }
        Some((names, entries))
    }

    /// The names that match by their fold but whose bytes the scan does not find, in order.
    pub fn side_only(&self, nd: &Needle, opt: &Options) -> Vec<u32> {
        let mut ids = self.sides.matching(nd, &self.dict, kernel_of(opt));
        ids.retain(|&id| !nd.matches_bytes(&self.dict.name(id)));
        ids
    }

    /// Call `f` for every matching name ID that is at least `from`, in dictionary order, until
    /// it returns `false`: the byte scan's names merged with the side dictionary's.
    pub fn for_each_match<F: FnMut(u32) -> bool + ?Sized>(
        &self,
        nd: &Needle,
        opt: &Options,
        from: u32,
        f: &mut F,
    ) {
        let windows = self.candidates(nd, opt);
        self.for_each_match_in(nd, opt, windows.as_deref(), from, f)
    }

    /// `for_each_match` in these windows (`candidates`).
    fn for_each_match_in<F: FnMut(u32) -> bool + ?Sized>(
        &self,
        nd: &Needle,
        opt: &Options,
        windows: Option<&[u64]>,
        from: u32,
        f: &mut F,
    ) {
        let extra = self.side_extra(nd, opt, from);
        if extra.is_empty() {
            self.for_each_byte_match(nd, opt, windows, from, f)
        } else {
            merged(
                &extra,
                |g| self.for_each_byte_match(nd, opt, windows, from, g),
                &mut |id| f(id),
            );
        }
    }

    /// As `for_each_match` from the first name, for a caller that reads every match: a long
    /// scan is split across cores first (`Options::split`), so a stop costs that whole scan.
    pub fn for_each_match_whole<F: FnMut(u32) -> bool + ?Sized>(
        &self,
        nd: &Needle,
        opt: &Options,
        f: &mut F,
    ) {
        // A dictionary too small for two lanes does not ask how many cores there are.
        let big = self.dict.blocks() >= 2 * SPLIT_LANE_BLOCKS;
        let lanes = if opt.split && big { split_lanes() } else { 1 };
        let windows = self.candidates(nd, opt);
        let windows = windows.as_deref();
        let split = self.split_byte_matches(nd, opt, windows, lanes, SPLIT_LANE_BLOCKS);
        let Some(ids) = split else {
            return self.for_each_match_in(nd, opt, windows, 0, f);
        };
        let extra = self.side_extra(nd, opt, 0);
        if extra.is_empty() {
            for &id in &ids {
                if !f(id) {
                    return;
                }
            }
        } else {
            merged(
                &extra,
                |g| {
                    for &id in &ids {
                        if !g(id) {
                            return;
                        }
                    }
                },
                &mut |id| f(id),
            );
        }
    }

    /// The names at least `from` that only the side dictionary finds, with the IDs the byte
    /// scan also reports among them; empty when the side dictionary does not apply.
    fn side_extra(&self, nd: &Needle, opt: &Options, from: u32) -> Vec<u32> {
        if opt.kernel == KernelChoice::Naive {
            return Vec::new();
        }
        let mut extra = self.sides.matching(nd, &self.dict, kernel_of(opt));
        extra.retain(|&id| id >= from);
        extra
    }

    /// The windows a scan for `nd` has to look at, one bit each; `None` for all of them.
    fn candidates(&self, nd: &Needle, opt: &Options) -> Option<Vec<u64>> {
        opt.prefilter.then(|| self.sig.candidates(nd))?
    }

    /// The blocks of these windows (`candidates`) from block `from` on, as ascending, disjoint
    /// ranges: consecutive windows joined, each range found when it is asked for.
    fn block_ranges<'a>(
        &self,
        windows: Option<&'a [u64]>,
        from: usize,
    ) -> impl Iterator<Item = (usize, usize)> + 'a {
        let (blocks, end) = (self.dict.blocks(), self.sig.windows());
        // The first window from `w` on whose bit is `set`.
        let seek = move |w: usize, set: bool| -> usize {
            let Some(words) = windows else {
                return if set { w } else { end };
            };
            let mut skip = !0u64 << (w % 64);
            for (i, &word) in words.iter().enumerate().skip(w / 64) {
                let bits = if set { word } else { !word } & skip;
                if bits != 0 {
                    return end.min(i * 64 + bits.trailing_zeros() as usize);
                }
                skip = !0;
            }
            end
        };
        let mut w = from / WINDOW_BLOCKS;
        std::iter::from_fn(move || {
            let first = seek(w, true);
            if first >= end {
                return None;
            }
            w = seek(first, false);
            Some((
                from.max(first * WINDOW_BLOCKS),
                blocks.min(w * WINDOW_BLOCKS),
            ))
        })
    }

    /// Scan these ranges of blocks (ascending and disjoint) and call `f` for every name with a
    /// match starting in one of them, once and in order, until it returns `false`.
    fn scan_ranges<F: FnMut(u32) -> bool>(
        &self,
        ranges: impl IntoIterator<Item = (usize, usize)>,
        nd: &Needle,
        kernel: Kernel,
        f: &mut F,
    ) {
        let blocks = self.dict.blocks();
        let (mut carry, mut done) = (0u64, 0);
        for (b0, b1) in ranges.into_iter().chain([(blocks, blocks)]) {
            // A range that ends inside a matching name leaves a carry: finish that name in the
            // blocks up to this range. If it runs on into this range, the carry is still set
            // and the scan of the range continues it, so that a second match in the same name
            // does not report it twice.
            if carry != 0 && !scan(&self.dict, done, b0, nd, &mut carry, false, kernel, f) {
                return;
            }
            if !scan(&self.dict, b0, b1, nd, &mut carry, true, kernel, f) {
                return;
            }
            done = b1;
        }
    }

    /// Every name ID whose bytes contain the query, in dictionary order, found by `lanes`
    /// threads that each scan a contiguous share of the candidate blocks. `None`, to scan on
    /// this thread instead, when there are fewer than two lanes of at least `lane_blocks`
    /// blocks each, or with the naive kernel.
    ///
    /// A lane starts at any block with no carry: a name that began in the lane before is
    /// reported by this lane when a match starts in its part of the name, and by the lane
    /// before when a match started in its part, which finishes that name past its own end. The
    /// lanes are joined in order and such a name, reported by both, appears twice in a row,
    /// once kept.
    fn split_byte_matches(
        &self,
        nd: &Needle,
        opt: &Options,
        windows: Option<&[u64]>,
        lanes: usize,
        lane_blocks: usize,
    ) -> Option<Vec<u32>> {
        if lanes < 2
            || opt.kernel == KernelChoice::Naive
            || self.dict.blocks() < 2 * lane_blocks.max(1)
        {
            return None;
        }
        if let Some(c) = self.dict.packed() {
            let lane_pages = lane_blocks.div_ceil(WINDOW_BLOCKS);
            return c.split_matches(nd, kernel_of(opt), windows, lanes, lane_pages);
        }
        let ranges: Vec<(usize, usize)> = self.block_ranges(windows, 0).collect();
        let total: usize = ranges.iter().map(|r| r.1 - r.0).sum();
        let lanes = lanes.min(total / lane_blocks.max(1));
        if lanes < 2 {
            return None;
        }
        // Cut the ranges into `lanes` shares of about equal size.
        let share = total.div_ceil(lanes);
        let mut parts: Vec<Vec<(usize, usize)>> = vec![Vec::new()];
        let mut room = share;
        for &(mut b0, b1) in &ranges {
            while b0 < b1 {
                if room == 0 {
                    parts.push(Vec::new());
                    room = share;
                }
                let end = b1.min(b0 + room);
                parts.last_mut().expect("one part").push((b0, end));
                room -= end - b0;
                b0 = end;
            }
        }
        // A lane whose thread the OS refuses to start runs on this thread instead.
        let found = crate::par::run_all(parts.into_iter().map(|part| {
            move || {
                let mut ids = Vec::new();
                self.scan_ranges(part, nd, kernel_of(opt), &mut |id| {
                    ids.push(id);
                    true
                });
                ids
            }
        }));
        let mut ids: Vec<u32> = Vec::with_capacity(found.iter().map(Vec::len).sum());
        for lane in found {
            let skip = usize::from(ids.last().is_some() && lane.first() == ids.last());
            ids.extend_from_slice(&lane[skip..]);
        }
        Some(ids)
    }

    /// Call `f` for every name ID at least `from` whose bytes contain the query, ignoring ASCII
    /// case, in dictionary order, until it returns `false`. With the naive kernel: every
    /// matching name.
    fn for_each_byte_match<F: FnMut(u32) -> bool + ?Sized>(
        &self,
        nd: &Needle,
        opt: &Options,
        windows: Option<&[u64]>,
        from: u32,
        f: &mut F,
    ) {
        let names = self.dict.names() as u32;
        if from >= names {
            return;
        }
        if opt.kernel == KernelChoice::Naive {
            for id in from..names {
                if nd.matches(&self.dict.name(id)) && !f(id) {
                    return;
                }
            }
            return;
        }
        let kernel = kernel_of(opt);
        if let Some(c) = self.dict.packed() {
            let lanes = if opt.split { split_lanes() } else { 1 };
            c.for_each_match(nd, kernel, from, windows, lanes, f);
            return;
        }
        // Start at the block holding the first byte of name `from`. No earlier name reaches past
        // that byte, so there is no carry to bring in. That block can also hold the ends of
        // earlier names, and the scan reports them when a match starts inside the block, so IDs
        // below `from` are dropped here.
        let ranges = self.block_ranges(windows, self.dict.start(from) / BLOCK);
        self.scan_ranges(ranges, nd, kernel, &mut |id| id < from || f(id));
    }
}

/// The fewest blocks (64 bytes each) a lane of a split scan gets: 4 MiB, about a millisecond
/// of scanning. At 1 MiB, scans of a few MiB (`config` over a 10M-entry Linux tree) came out no
/// faster and noisier. This crate's tests split their small dictionaries too. index-core's
/// tests, a crate above, run with the real size, as its integration tests always have: a cargo
/// feature to shrink it there would reach its examples and benchmarks too, which build with
/// its dev-dependencies.
const SPLIT_LANE_BLOCKS: usize = if cfg!(test) { 4 } else { 64 * 1024 };

/// How many threads a piece of work is split over at most: one a core, up to 8.
pub fn split_lanes() -> usize {
    static LANES: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *LANES.get_or_init(|| std::thread::available_parallelism().map_or(1, |n| n.get().min(8)))
}

/// The block kernel the options ask for; the scalar one for `Naive`.
pub fn kernel_of(opt: &Options) -> Kernel {
    match opt.kernel {
        KernelChoice::Auto => Kernel::best(),
        _ => Kernel::scalar(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fold::SEP;
    use crate::needle::MAX_NEEDLE;

    fn index() -> NameIndex {
        NameIndex::build(vec![
            (b"config.json".to_vec(), 4),
            (b"README.md".to_vec(), 2),
            (b"tsconfig.json".to_vec(), 3),
            (b"main.rs".to_vec(), 1),
            (b"Config.toml".to_vec(), 1),
        ])
        .unwrap()
    }

    fn configs() -> Vec<Options> {
        let on = Options::default();
        vec![
            on,
            Options::all_off(),
            Options {
                prefilter: false,
                ..on
            },
            Options {
                count_table: false,
                ..on
            },
            Options {
                early_exit: false,
                ..on
            },
            Options {
                kernel: KernelChoice::Scalar,
                ..on
            },
            Options {
                kernel: KernelChoice::Naive,
                ..on
            },
        ]
    }

    /// Every configuration, first over the arena, then over compressed pages.
    fn packed_configs() -> Vec<(bool, Options)> {
        [false, true]
            .into_iter()
            .flat_map(|p| configs().into_iter().map(move |o| (p, o)))
            .collect()
    }

    #[test]
    fn counts_names_and_entries_and_returns_the_first_ids() {
        let ix = index();
        // dictionary order: config.json, Config.toml, main.rs, README.md, tsconfig.json
        let hits = ix.search(b"config", 2, &Options::default()).unwrap();
        assert_eq!(
            hits,
            NameHits {
                names: 3,
                entries: 8,
                first: vec![0, 1]
            }
        );
    }

    #[test]
    fn every_switch_combination_agrees() {
        let mut ix = index();
        for q in [
            &b"config"[..],
            b"CONFIG",
            b"e",
            b"js",
            b"jso",
            b".",
            b"zzz",
            b"main.rs",
            b"m",
        ] {
            for k in [0usize, 1, 2, 10] {
                ix.compress_names(false);
                let want = ix.search(q, k, &Options::all_off()).unwrap();
                for (packed, opt) in packed_configs() {
                    ix.compress_names(packed);
                    assert_eq!(
                        ix.search(q, k, &opt).unwrap(),
                        want,
                        "query {:?} k {k} {opt:?}",
                        String::from_utf8_lossy(q)
                    );
                }
            }
        }
    }

    #[test]
    fn each_invalid_query_returns_its_own_error() {
        let ix = index();
        for opt in configs() {
            assert_eq!(ix.search(b"", 5, &opt), Err(QueryError::EmptyText));
            assert_eq!(
                ix.search(&[b'a'; MAX_NEEDLE + 1], 5, &opt),
                Err(QueryError::TextTooLong)
            );
            assert_eq!(
                ix.search(&[b'a', SEP, b'b'], 5, &opt),
                Err(QueryError::SeparatorInText)
            );
        }
    }

    #[test]
    fn an_empty_index_answers_with_nothing() {
        let ix = NameIndex::build(Vec::new()).unwrap();
        for opt in configs() {
            assert_eq!(ix.search(b"abc", 5, &opt).unwrap(), NameHits::default());
            assert_eq!(ix.search(b"a", 5, &opt).unwrap(), NameHits::default());
        }
    }

    /// Every matching name ID, by the plain definition.
    fn all_matches(ix: &NameIndex, q: &[u8]) -> Vec<u32> {
        let nd = Needle::new(q, &ix.dict).unwrap();
        (0..ix.dict.names() as u32)
            .filter(|&id| nd.matches(&ix.dict.name(id)))
            .collect()
    }

    fn check_search_from(ix: &mut NameIndex, queries: &[&[u8]], froms: &[u32], ks: &[usize]) {
        for packed in [false, true] {
            ix.compress_names(packed);
            check_search_from_now(ix, queries, froms, ks);
        }
    }

    fn check_search_from_now(ix: &NameIndex, queries: &[&[u8]], froms: &[u32], ks: &[usize]) {
        for q in queries {
            let all = all_matches(ix, q);
            for &from in froms {
                for &k in ks {
                    let want: Vec<u32> = all
                        .iter()
                        .copied()
                        .filter(|&id| id >= from)
                        .take(k)
                        .collect();
                    for opt in configs() {
                        assert_eq!(
                            ix.search_from(q, from, k, &opt).unwrap(),
                            want,
                            "query {:?} from {from} k {k} {opt:?}",
                            String::from_utf8_lossy(q)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn search_from_resumes_at_any_name() {
        let mut ix = index();
        let froms: Vec<u32> = (0..=ix.dict.names() as u32 + 1).collect();
        check_search_from(
            &mut ix,
            &[b"config", b"e", b"js", b"jso", b".", b"zzz", b"m"],
            &froms,
            &[0, 1, 2, 10],
        );
    }

    #[test]
    fn search_from_drops_earlier_names_that_end_in_its_first_block() {
        // Seven bytes per name with its terminator, so nine names share each 64-byte block and
        // every one of them holds the query. Starting in the middle of a block, the names before
        // `from` in that block match too and must not be returned.
        let mut ix =
            NameIndex::build((0..200).map(|i| (format!("x{i:03}ab").into_bytes(), 1))).unwrap();
        let froms: Vec<u32> = (0..=201).collect();
        check_search_from(
            &mut ix,
            &[b"ab", b"b", b"x1", b"0ab", b"9ab"],
            &froms,
            &[1, 3, 500],
        );
        assert_eq!(
            ix.search_from(b"ab", 5, 3, &Options::default()).unwrap(),
            vec![5, 6, 7]
        );
    }

    #[test]
    fn search_from_starts_in_any_window() {
        // 1,500 names of ten bytes with terminator: 15,000 bytes, more than three windows.
        let mut ix =
            NameIndex::build((0..1500).map(|i| (format!("n{i:05}.tx").into_bytes(), 1))).unwrap();
        let mut froms: Vec<u32> = (0..1500).step_by(37).collect();
        // Names 409 and 819 straddle the first two window edges.
        froms.extend([
            408, 409, 410, 411, 818, 819, 820, 1228, 1229, 1499, 1500, 9000,
        ]);
        check_search_from(
            &mut ix,
            &[b"n0", b".tx", b"00", b"123", b"n01499", b"n00409", b"99."],
            &froms,
            &[1, 2, 2000],
        );
    }

    #[test]
    fn search_from_reports_each_invalid_query() {
        let ix = index();
        for opt in configs() {
            assert_eq!(ix.search_from(b"", 0, 5, &opt), Err(QueryError::EmptyText));
            assert_eq!(
                ix.search_from(&[b'a'; MAX_NEEDLE + 1], 0, 5, &opt),
                Err(QueryError::TextTooLong)
            );
            assert_eq!(
                ix.search_from(&[b'a', SEP, b'b'], 0, 5, &opt),
                Err(QueryError::SeparatorInText)
            );
            // An invalid query is an error even when nothing was asked for.
            assert_eq!(ix.search_from(b"", 0, 0, &opt), Err(QueryError::EmptyText));
        }
    }

    #[test]
    fn a_build_carries_the_extension_table() {
        let ix = index();
        let e = ix.extensions();
        // extensions in byte order: json, md, rs, toml
        assert_eq!(e.len(), 4);
        assert_eq!(e.find(b"JSON"), Some(0));
        // dictionary order: config.json, Config.toml, main.rs, README.md, tsconfig.json
        assert_eq!(e.of_name(0), 0);
        assert_eq!(e.of_name(1), 3);
        assert_eq!(e.of_name(4), 0);
        assert_eq!(e.count(0), (2, 7));
    }

    #[test]
    fn a_compressed_copy_keeps_the_folded_names() {
        let names = ["Été.txt", "ete", "ПРИВЕТ", "plain"];
        let ix = NameIndex::build(names.map(|n| (n.as_bytes().to_vec(), 1))).unwrap();
        let copy = ix.compressed_copy();
        assert!(Arc::ptr_eq(&ix.sides, &copy.sides), "not folded again");
        for q in ["ete", "привет", "ПРИВЕТ", "plain"] {
            let hits = |ix: &NameIndex| ix.search(q.as_bytes(), 10, &Options::default());
            assert_eq!(hits(&copy).unwrap(), hits(&ix).unwrap(), "{q}");
        }
    }

    /// The serial scan's matches, every one.
    fn serial_byte_matches(ix: &NameIndex, nd: &Needle, opt: &Options) -> Vec<u32> {
        let mut ids = Vec::new();
        ix.for_each_byte_match(nd, opt, ix.candidates(nd, opt).as_deref(), 0, &mut |id| {
            ids.push(id);
            true
        });
        ids
    }

    proptest::proptest! {
            #![proptest_config(proptest::prelude::ProptestConfig::with_cases(200))]
            #[test]
            fn a_split_scan_finds_what_the_serial_scan_finds(
                short in proptest::collection::btree_set("[abc-]{1,12}", 1..300),
                long in proptest::collection::btree_set("[abc-]{60,250}", 0..12),
                queries in proptest::collection::vec("[abc-]{1,6}", 1..6),
                lanes in 2usize..7,
                lane_blocks in 1usize..4,
                prefilter: bool,
                packed: bool,
            ) {
                let names: Vec<(Vec<u8>, u32)> = short
                    .union(&long)
                    .map(|n| (n.clone().into_bytes(), 1))
                    .collect();
                let mut ix = NameIndex::build(names).unwrap();
                ix.compress_names(packed);
                for q in &queries {
                    let nd = Needle::new(q.as_bytes(), &ix.dict).unwrap();
                    for kernel in [KernelChoice::Auto, KernelChoice::Scalar] {
                        let opt = Options { prefilter, kernel, ..Options::default() };
                        let want = serial_byte_matches(&ix, &nd, &opt);
                        proptest::prop_assert_eq!(&want, &all_matches(&ix, q.as_bytes()));
                        let windows = ix.candidates(&nd, &opt);
    if let Some(got) = ix.split_byte_matches(&nd, &opt, windows.as_deref(), lanes, lane_blocks) {
                            proptest::prop_assert_eq!(got, want, "query {:?}", q);
                        }
                    }
                }
            }
        }

    #[test]
    fn a_split_scan_runs_on_a_dictionary_of_a_few_lanes() {
        let names: Vec<(Vec<u8>, u32)> = (0..5000)
            .map(|i| (format!("name-{i:05}.txt").into_bytes(), 1))
            .collect();
        let ix = NameIndex::build(names).unwrap();
        let nd = Needle::new(b"-01", &ix.dict).unwrap();
        let opt = Options::default();
        let windows = ix.candidates(&nd, &opt);
        let got = ix
            .split_byte_matches(&nd, &opt, windows.as_deref(), 4, 8)
            .expect("split");
        assert_eq!(got.len(), 1000);
        assert_eq!(got, serial_byte_matches(&ix, &nd, &opt));
    }

    /// `filler` names of 10 bytes each (with terminator) come first, then one long name holding
    /// the query, then names that share nothing with it. Window 0 is bytes 0..4096.
    fn one_long_name_after(filler: usize) -> (NameIndex, u32) {
        let mut names: Vec<(Vec<u8>, u32)> = (0..filler)
            .map(|i| (format!("aa{i:07}").into_bytes(), 1))
            .collect();
        let mut long = b"ab-needle-".to_vec();
        long.extend_from_slice(&[b'm'; 190]);
        names.push((long.clone(), 1));
        names.extend((0..600).map(|i| (format!("zz{i:07}").into_bytes(), 1)));
        let ix = NameIndex::build(names).unwrap();
        let id = (0..ix.dictionary().names() as u32)
            .find(|&i| ix.dictionary().name(i) == long.as_slice())
            .unwrap();
        (ix, id)
    }

    #[test]
    fn a_name_that_matches_in_one_window_and_ends_in_a_skipped_one_is_reported() {
        // The long name starts at byte 4000: the query lies wholly inside window 0, the name ends
        // in window 1, and the pre-filter rules window 1 out.
        let (mut ix, id) = one_long_name_after(400);
        for (packed, opt) in packed_configs() {
            ix.compress_names(packed);
            let hits = ix.search(b"needle", 5, &opt).unwrap();
            assert_eq!(
                hits,
                NameHits {
                    names: 1,
                    entries: 1,
                    first: vec![id]
                },
                "{opt:?}"
            );
        }
    }

    #[test]
    fn a_name_longer_than_a_window_with_two_matches_is_reported_once() {
        // Found by review. The name spans windows 0 to 2. Windows 0 and 2 hold the query and
        // window 1 does not, so the pre-filter skips window 1 with the name still pending.
        let mut long = b"needle".to_vec();
        long.extend_from_slice(&[b'm'; 8300]);
        long.extend_from_slice(b"needle");
        let mut ix = NameIndex::build(vec![(long, 1), (b"zzz".to_vec(), 1)]).unwrap();
        for (packed, opt) in packed_configs() {
            ix.compress_names(packed);
            let hits = ix.search(b"needle", 5, &opt).unwrap();
            assert_eq!(
                hits,
                NameHits {
                    names: 1,
                    entries: 1,
                    first: vec![0]
                },
                "{opt:?}"
            );
        }
    }

    #[test]
    fn a_pending_name_is_finished_before_a_later_window_is_scanned() {
        // Window 0: a long name matches and ends in window 1. Window 1 is skipped. Window 2 holds
        // a second, different matching name. If the pending name were not finished first, its
        // carry would land on the wrong name in window 2.
        let (_, long_id) = one_long_name_after(400);
        let mut names: Vec<(Vec<u8>, u32)> = (0..400)
            .map(|i| (format!("aa{i:07}").into_bytes(), 1))
            .collect();
        let mut long = b"ab-needle-".to_vec();
        long.extend_from_slice(&[b'm'; 190]);
        names.push((long, 1));
        names.extend((0..800).map(|i| (format!("zz{i:07}").into_bytes(), 1)));
        names.push((b"zzzz-needle-two".to_vec(), 1));
        let mut ix = NameIndex::build(names).unwrap();
        let last = ix.dictionary().names() as u32 - 1;
        assert_eq!(ix.dictionary().name(last), b"zzzz-needle-two");
        for (packed, opt) in packed_configs() {
            ix.compress_names(packed);
            let hits = ix.search(b"needle", 5, &opt).unwrap();
            assert_eq!(
                hits,
                NameHits {
                    names: 2,
                    entries: 2,
                    first: vec![long_id, last]
                },
                "{opt:?}"
            );
        }
    }

    #[test]
    fn the_longest_query_straddling_a_window_edge_is_reported() {
        // A 64-byte query starting on the last byte of window 0.
        let query: Vec<u8> = (0..64usize)
            .map(|i| b'c' + ((i * 5 + i / 7) % 20) as u8)
            .collect();
        let mut names: Vec<(Vec<u8>, u32)> = (0..409)
            .map(|i| (format!("aa{i:07}").into_bytes(), 1))
            .collect();
        let mut name = b"abcde".to_vec();
        name.extend_from_slice(&query);
        name.extend_from_slice(b"-tail");
        names.push((name.clone(), 1));
        names.extend((0..500).map(|i| (format!("zz{i:07}").into_bytes(), 1)));
        let mut ix = NameIndex::build(names).unwrap();
        let id = (0..ix.dictionary().names() as u32)
            .find(|&i| ix.dictionary().name(i) == name.as_slice())
            .unwrap();
        for (packed, opt) in packed_configs() {
            ix.compress_names(packed);
            let hits = ix.search(&query, 5, &opt).unwrap();
            assert_eq!(
                hits,
                NameHits {
                    names: 1,
                    entries: 1,
                    first: vec![id]
                },
                "{opt:?}"
            );
        }
    }

    #[test]
    fn a_match_that_straddles_a_window_edge_is_reported() {
        // The long name starts at byte 4090: the query starts at 4093 in window 0 and ends at
        // 4098 in window 1.
        let (mut ix, id) = one_long_name_after(409);
        for (packed, opt) in packed_configs() {
            ix.compress_names(packed);
            let hits = ix.search(b"needle", 5, &opt).unwrap();
            assert_eq!(
                hits,
                NameHits {
                    names: 1,
                    entries: 1,
                    first: vec![id]
                },
                "{opt:?}"
            );
        }
    }
}
