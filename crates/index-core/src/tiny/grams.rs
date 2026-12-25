//! The grams of the names: which name pages, or which blocks of names, can hold a word.

use super::format::{get_varint, gram_key, u32_at, u64_at, PAGE};
use super::query::Prep;
use super::Tiny;
use crate::fold::Fold;
use crate::store::container::Reader;

/// A gram directory and its lists: the name pages that hold each gram (`S_GRAM_DIR`), or the
/// blocks (`S_BGRAM_DIR`).
pub(super) struct GramDir {
    pub(super) at: u64,
    /// The first key of each directory page.
    pub(super) fences: Vec<u64>,
    grams: u64,
    /// Bytes of an entry: `GRAM` or `BGRAM`.
    entry: usize,
    /// Place and length of the lists section.
    pub(super) lists: (u64, u64),
    /// The name pages, or blocks, there are: the lists' values are below it.
    places: u64,
}

/// A gram's directory entry: where its list is and how many places it names. The rows and tabs
/// (see `GRAM`) are 0 in a directory that has none.
#[derive(Clone, Copy, Debug)]
pub(super) struct GramEntry {
    pub(super) off: u64,
    pub(super) len: u32,
    pub(super) places: u32,
    pub(super) rows: [u64; 3],
    pub(super) tabs: [u64; 4],
}

impl GramDir {
    /// The directory of `grams` entries of `entry` bytes in the sections `dir`, `fences` and
    /// `lists`.
    pub(super) fn open(
        r: &mut Reader,
        [dir, fences, lists]: [u32; 3],
        entry: usize,
        grams: u64,
        places: usize,
    ) -> Result<GramDir, String> {
        let (at, len) = r.place(dir)?;
        let d = GramDir {
            at,
            fences: r.u64s(fences)?,
            grams,
            entry,
            lists: r.place(lists)?,
            places: places as u64,
        };
        let pages = d.fences.len() as u64;
        if !d.fences.windows(2).all(|w| w[0] < w[1])
            || pages != grams.div_ceil(d.per_page())
            || len < pages.saturating_sub(1) * PAGE as u64
        {
            return Err(format!("tiny section {dir} does not fit its fences"));
        }
        Ok(d)
    }

    fn per_page(&self) -> u64 {
        (PAGE / self.entry) as u64
    }

    /// The directory page that has `key` if any has.
    pub(super) fn page_of(&self, key: u64) -> Option<u64> {
        let p = self.fences.partition_point(|&k| k <= key).checked_sub(1)?;
        Some(p as u64)
    }
}

impl Tiny {
    /// The entry of `key` in `d`; `None` when no name holds it.
    pub(super) fn gram(&self, d: &GramDir, key: u64) -> Option<GramEntry> {
        let p = d.page_of(key)?;
        let page = self.page(d.at, p);
        let n = (d.grams - p * d.per_page()).min(d.per_page()) as usize;
        let (mut lo, mut hi) = (0usize, n);
        while lo < hi {
            let m = lo + (hi - lo) / 2;
            if u64_at(&page[..], m * d.entry) < key {
                lo = m + 1;
            } else {
                hi = m;
            }
        }
        if lo == n || u64_at(&page[..], lo * d.entry) != key {
            return None;
        }
        let e = &page[lo * d.entry..(lo + 1) * d.entry];
        let mut sums = [0u64; 7];
        for (v, b) in sums.iter_mut().zip(e[24..].as_chunks().0) {
            *v = u64::from_le_bytes(*b);
        }
        let [a, b, c, tabs @ ..] = sums;
        Some(GramEntry {
            off: u64_at(e, 8),
            len: u32_at(e, 16),
            places: u32_at(e, 20),
            rows: [a, b, c],
            tabs,
        })
    }

    /// The places in the list of `g`, an entry of `d`, sorted.
    pub(super) fn gram_list(&self, d: &GramDir, g: &GramEntry) -> Vec<u32> {
        // At most one value of at most 5 bytes per place.
        if g.places as u64 > d.places || g.len as u64 > g.places as u64 * 5 {
            self.file.mark_damaged();
            return Vec::new();
        }
        let bytes = self.stream(d.lists, g.off, g.len as u64);
        let mut out = Vec::with_capacity(g.places as usize);
        let mut at = 0;
        let mut p = 0u64;
        while let Some(v) = get_varint(&bytes, &mut at) {
            p = p.saturating_add(v);
            if p >= d.places || out.len() >= g.places as usize {
                break;
            }
            out.push(p as u32);
        }
        out
    }
}

/// The candidates of a query's name conditions: the name pages that can hold a match, and an
/// upper bound on the rows that match.
pub(super) struct Cands {
    /// Sorted; `None` for every page.
    pub(super) pages: Option<Vec<u32>>,
    pub(super) bound: u64,
    /// The count of the name conditions, when the grams tell it exactly.
    pub(super) exact: Option<u64>,
}

/// `Tiny::list_blocks` of every file.
pub(super) const LIST_BLOCKS: u64 = 160_000;

impl Tiny {
    /// The name pages whose names can hold the folded word `w` in form `form` (0 ASCII, 1
    /// case, 2 bare), and an upper bound on the rows of the names that do; with the exact
    /// count when `w` is a whole gram. `None` when no name can hold it. Pages `None`: all.
    #[allow(clippy::type_complexity)]
    fn word_pages(&self, w: &[u8], form: usize) -> Option<(Option<Vec<u32>>, u64, Option<u64>)> {
        if w.is_empty() {
            return Some((None, self.rows, None));
        }
        let keys: Vec<u64> = if w.len() <= 4 {
            vec![gram_key(w)]
        } else {
            let mut k: Vec<u64> = w.windows(4).map(gram_key).collect();
            k.sort_unstable();
            k.dedup();
            k
        };
        let mut entries = Vec::with_capacity(keys.len());
        for &k in &keys {
            entries.push(self.gram(&self.grams, k)?);
        }
        entries.sort_by_key(|e| e.places);
        let bound = entries.iter().map(|e| e.rows[form]).min().unwrap_or(0);
        let exact = (w.len() <= 4).then(|| entries[0].rows[form]);
        let fewest = entries[0].places.max(1) as u64;
        let mut pages: Option<Vec<u32>> = None;
        for e in &entries {
            if e.places as u64 > fewest * 8 && pages.is_some() {
                break;
            }
            let list = self.gram_list(&self.grams, e);
            pages = Some(match pages {
                None => list,
                Some(p) => intersect(&p, &list),
            });
        }
        Some((pages, bound, exact))
    }

    pub(super) fn cands(&self, p: &Prep) -> Cands {
        let mut c = Cands {
            pages: None,
            bound: self.rows,
            exact: None,
        };
        let alone = p.ext.is_none() && p.more.is_none();
        for (w, form) in Self::must_words(p) {
            let word = self.word_pages(&w, form);
            let Some((pages, bound, exact)) = word.filter(|w| w.1 > 0) else {
                return Cands {
                    pages: Some(Vec::new()),
                    bound: 0,
                    exact: Some(0),
                };
            };
            c.bound = c.bound.min(bound);
            if alone {
                c.exact = exact;
            }
            c.pages = match (c.pages, pages) {
                (Some(a), Some(b)) => Some(intersect(&a, &b)),
                (a, b) => a.or(b),
            };
        }
        c
    }

    /// The words every matching name holds: the text, `.ext`, the extra words. Each folded,
    /// with the form of the names it is looked for in (as `word_pages`).
    fn must_words(p: &Prep) -> Vec<(Vec<u8>, usize)> {
        let form = |plain: bool, fold: Fold| match (plain, fold) {
            (true, _) => 0,
            (_, Fold::Case) => 1,
            _ => 2,
        };
        let mut words = Vec::new();
        if let Some(nd) = &p.needle {
            words.push((nd.folded().to_vec(), form(nd.plain(), nd.fold())));
        }
        if let Some(e) = &p.ext {
            words.push(([b".", e.as_slice()].concat(), 0));
        }
        if let Some(m) = &p.more {
            words.extend(
                m.also
                    .iter()
                    .map(|(w, plain)| (w.clone(), form(*plain, m.fold))),
            );
        }
        words
    }

    /// The blocks whose names can match `p`, sorted: those that hold every gram of its words
    /// (each word's trigrams, or a shorter word whole), from the lists of the rarest grams
    /// (the names are tested anyway). `Some(None)` for every block, when even the rarest
    /// gram's list is too long to be worth reading. `None` when the file has no blocks or the
    /// query no words.
    pub(super) fn block_cands(&self, p: &Prep) -> Option<Option<Vec<u32>>> {
        if self.block_fences.is_empty() {
            return None;
        }
        let mut keys: Vec<u64> = Vec::new();
        for (w, _) in Self::must_words(p) {
            if w.len() < 3 {
                keys.push(gram_key(&w));
            } else {
                keys.extend(w.windows(3).map(gram_key));
            }
        }
        if keys.is_empty() {
            return None;
        }
        keys.sort_unstable();
        keys.dedup();
        let mut dir_pages: Vec<u64> = keys
            .iter()
            .filter_map(|&k| self.bgrams.page_of(k))
            .collect();
        dir_pages.dedup();
        self.fetch(self.bgrams.at, &dir_pages);
        let mut entries = Vec::with_capacity(keys.len());
        for &k in &keys {
            match self.gram(&self.bgrams, k) {
                Some(e) => entries.push(e),
                None => return Some(Some(Vec::new())),
            }
        }
        entries.sort_by_key(|e| e.places);
        // The lists read, fewest blocks first, while they fit the allowance together; none
        // when even the fewest does not: the blocks are read in order then.
        let fewest = entries[0].places.max(1) as u64;
        let mut chosen: Vec<GramEntry> = Vec::new();
        let mut sum = 0u64;
        for &e in &entries {
            let n = e.places as u64;
            if sum + n > self.list_blocks || (!chosen.is_empty() && n > fewest * 8) {
                break;
            }
            sum += n;
            chosen.push(e);
        }
        if chosen.is_empty() {
            return Some(None);
        }
        // Every list's pages read at once.
        let mut pages: Vec<u64> = Vec::new();
        for &GramEntry { off, len, .. } in &chosen {
            if len > 0
                && off
                    .checked_add(len as u64)
                    .is_some_and(|end| end <= self.bgrams.lists.1)
            {
                let (a, b) = (off / PAGE as u64, (off + len as u64 - 1) / PAGE as u64);
                pages.extend(a..=b);
            }
        }
        pages.sort_unstable();
        pages.dedup();
        self.fetch(self.bgrams.lists.0, &pages);
        let mut out: Option<Vec<u32>> = None;
        for e in &chosen {
            let list = self.gram_list(&self.bgrams, e);
            out = Some(match out {
                None => list,
                Some(o) => intersect(&o, &list),
            });
        }
        Some(out)
    }
}

fn intersect(a: &[u32], b: &[u32]) -> Vec<u32> {
    let (mut i, mut j) = (0, 0);
    let mut out = Vec::new();
    while i < a.len() && j < b.len() {
        match a[i].cmp(&b[j]) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                out.push(a[i]);
                i += 1;
                j += 1;
            }
        }
    }
    out
}
