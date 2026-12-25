//! The compressed name rung: the dictionary's names held as compressed pages, searched by
//! decoding only the pages the signatures leave.
//!
//! Page `p` holds the names whose first byte lies in window `p` of the dictionary's arena (the
//! 4 KiB windows the signatures describe), so that the signatures pick pages with no table of
//! their own, and every page holds whole names. A page is front coded (each name stores how
//! many bytes it shares with the name before it) and the unshared suffixes, each with its
//! terminator, are one stream of FSST codes: up to 255 symbols of 1 to 8 bytes, and an escape
//! code for a byte no symbol covers. Several symbol tables are trained per dictionary; each page
//! names the one that codes it smallest, chosen from a sample of the page. A page that the
//! coder would make larger is stored raw. Front coding plus 8 FSST tables came to 0.41 of the
//! raw names on a NAS-like set, decoded at over 1 GB/s per core.
//!
//! A terminator may only be the last byte of a symbol, and the one-byte symbol of the
//! terminator is in every table, so the decoder finds every name's end from the codes alone.
//!
//! The decoder is safe Rust: it may read and write past what it decodes, inside the slack its
//! buffers keep, and an index out of range panics rather than reads memory it should not.

mod build;
mod cache;
mod fsst;

pub use build::{MadePages, PageMaker};
pub(crate) use cache::Decoded;

use crate::dict::{Name, BLOCK, PAD};
use crate::fold::{cmp_folded, SEP};
use crate::needle::Needle;
use crate::scan::{scan_arena, Kernel};
use crate::signature::WINDOW_BLOCKS;
use build::saved_tables;
use cache::{PageCache, Slot};
use fsst::{varint_in, Table, SYMBOLS, SYM_MAX};
use std::cmp::Ordering;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;

/// Raw bytes per window, and so the most bytes of name starts one page covers.
const WINDOW: usize = WINDOW_BLOCKS * BLOCK;
/// Bytes past the decoded data that a decoder may read or write, in every buffer it uses.
pub const SLACK: usize = 64;
/// The most symbol tables a dictionary gets (8 tables reach 0.410 on a NAS-like set,
/// 16 tables 0.399 at twice the table memory and encode time).
const MAX_TABLES: usize = 8;
/// The table byte of a page stored without coding.
const RAW: u8 = u8::MAX;

/// Whether a page whose codes were just decoded into `s.tmp` (its `n` suffixes, each with its
/// terminator, ending where `s.ends` says) can hold a match of `nd`, its shared prefix lengths
/// starting at `src[h]`. Exact in one direction: `false` means no name of the page matches.
///
/// Proof. Take the first name `k` of the page that matches. If one of its matches lies in its
/// suffix, the scan of the suffixes finds it. Otherwise the match starts in the first `sh_k`
/// bytes, the prefix name `k` shares with name `k - 1`. If it also ends there, name `k - 1`
/// holds the same bytes at the same place and matches, against the choice of `k`. So it
/// crosses into the suffix: some proper suffix `needle[j..]` (`1 <= j <= sh_k`) begins the
/// suffix, which the second test looks for. The first name shares nothing (`sh_0 = 0`).
fn may_match(
    src: &[u8],
    mut h: usize,
    n: usize,
    s: &mut Scratch,
    nd: &Needle,
    kernel: Kernel,
) -> Result<bool, ()> {
    let m = nd.pat.len();
    let tmp = &mut s.tmp;
    let mut start = 0usize;
    for &e in &s.ends[..n] {
        let e = e as usize;
        let sh = varint_in(src, &mut h).ok_or(())?;
        // Does the suffix tmp[start..e] begin with needle[j..] for some 1 <= j <= sh?
        for j in 1..m.min(sh + 1) {
            let rest = m - j;
            if start + rest <= e
                && (0..rest).all(|t| {
                    let (or, v) = nd.pat[j + t];
                    tmp[start + t] | or == v
                })
            {
                return Ok(true);
            }
        }
        start = e + 1;
    }
    // The suffixes laid out as a dictionary's names: a match in any is a match of its name.
    let len = start;
    let blocks = len.div_ceil(BLOCK);
    if blocks * BLOCK + PAD > tmp.len() {
        return Err(());
    }
    tmp[len..blocks * BLOCK + PAD].fill(SEP);
    s.zeros.resize(blocks + 1, 0);
    let mut carry = 0u64;
    Ok(!scan_arena(
        tmp,
        &s.zeros,
        0,
        blocks,
        nd,
        &mut carry,
        true,
        kernel,
        &mut |_| false,
    ))
}

/// Buffers for decoding pages, reused from page to page.
pub(crate) struct Scratch {
    /// The decoded names, each followed by `SEP`, then `SEP` padding to whole blocks plus
    /// `PAD`, as `scan_arena` reads them.
    out: Vec<u8>,
    /// The decoded code stream.
    tmp: Vec<u8>,
    /// Where each terminator lands in `tmp`.
    ends: Vec<u32>,
    /// Each decoded name's start in `out`, and one more element past the last name.
    starts: Vec<u32>,
    /// Terminators before each block of `out`, and one more element with the total.
    rank: Vec<u32>,
    /// Zeros, as the rank table of a scan that only asks whether anything matches.
    zeros: Vec<u32>,
    /// A decoded page the cache dropped and no one holds, to copy the next page into
    /// (`CompressedNames::decoded`) instead of freeing it and allocating another.
    spare: Option<Arc<Decoded>>,
}

impl Scratch {
    pub(crate) fn new(c: &CompressedNames) -> Scratch {
        let room = c.max_raw.div_ceil(BLOCK) * BLOCK + PAD + SLACK;
        Scratch {
            out: vec![SEP; room],
            tmp: vec![0; room],
            // Room for four terminators past the last, which `decode_ends` checks for.
            ends: vec![0; c.max_names + 5],
            starts: Vec::with_capacity(c.max_names + 1),
            rank: Vec::with_capacity(room / BLOCK + 1),
            zeros: Vec::with_capacity(room / BLOCK + 1),
            spare: None,
        }
    }
}

impl Scratch {
    /// Whether these buffers are large enough for every page of `c`.
    fn fits(&self, c: &CompressedNames) -> bool {
        self.out.len() >= c.max_raw.div_ceil(BLOCK) * BLOCK + PAD + SLACK
            && self.ends.len() >= c.max_names + 5
    }
}

thread_local! {
    /// Buffers for decoding one name's page (`CompressedNames::name`), kept per thread.
    static SCRATCH: std::cell::RefCell<Option<Scratch>> = const { std::cell::RefCell::new(None) };
}

/// `v` set to `from`, its room grown to fit exactly when short: a page's buffers hold what the
/// largest page they have held needs, never more than the dictionary's largest page (the
/// bound `CompressedNames::cache_capacity` takes for each slot).
fn fill<T: Copy>(v: &mut Vec<T>, from: &[T]) {
    v.clear();
    v.reserve_exact(from.len());
    v.extend_from_slice(from);
}

/// Call `f` with this thread's scratch buffers, made large enough for `c`.
fn with_scratch<T>(c: &CompressedNames, f: impl FnOnce(&mut Scratch) -> T) -> T {
    SCRATCH.with(|cell| match cell.try_borrow_mut() {
        Ok(mut slot) => {
            if !slot.as_ref().is_some_and(|s| s.fits(c)) {
                *slot = Some(Scratch::new(c));
            }
            f(slot.as_mut().expect("set above"))
        }
        // Called again while in use on this thread: buffers of its own.
        Err(_) => f(&mut Scratch::new(c)),
    })
}

/// Pages a scan decodes on its own before helpers start decoding ahead of it.
const AHEAD_AFTER: usize = 32;
/// The most pages helpers decode ahead of a scan (and at most half the cache).
const AHEAD_PAGES: usize = 256;

/// Decoded pages kept by default: 16 MiB of names at most.
pub const CACHE_BYTES: usize = 16 << 20;

/// The dictionary's names as compressed pages, one per signature window.
pub struct CompressedNames {
    tables: Vec<Table>,
    /// The pages, one after another, then `SLACK` bytes.
    data: Vec<u8>,
    /// Each page's start in `data`, and one more element with the end of the last.
    at: Vec<u64>,
    /// The ID of each page's first name, and one more element with the number of names. A page
    /// with no name starting in its window has the same first ID as the next.
    first: Vec<u32>,
    /// Each page's table, or `RAW`.
    table_of: Vec<u8>,
    /// The last window each page's names reach.
    last_window: Vec<u32>,
    /// The bytes of name `first[p]` for each page `p` (none past the last name), one after
    /// another, so that `find_name` decodes one page only.
    heads: Vec<u8>,
    /// Each page's head's start in `heads`, and one more element with the end of the last.
    head_at: Vec<u32>,
    /// The most raw bytes, and the most names, of one page.
    max_raw: usize,
    max_names: usize,
    /// Raw bytes of all the names with their terminators.
    raw: usize,
    cache: PageCache,
    /// Set when a page did not decode as its header says (`decode_page`).
    damaged: AtomicBool,
}

/// The parts of `CompressedNames` that are saved.
pub struct SavedPages<'a> {
    /// Raw bytes, most raw bytes of a page, most names of a page.
    pub meta: Vec<u64>,
    /// Each table's 256 symbols and 256 lengths.
    pub sym: Vec<u64>,
    pub len: Vec<u8>,
    pub data: &'a [u8],
    pub at: &'a [u64],
    pub first: &'a [u32],
    pub table_of: &'a [u8],
    pub last_window: &'a [u32],
    pub heads: &'a [u8],
    pub head_at: &'a [u32],
}

/// `SavedPages` as read back, for `CompressedNames::from_saved`.
pub struct ReadPages {
    pub meta: Vec<u64>,
    pub sym: Vec<u64>,
    pub len: Vec<u8>,
    /// With `SLACK` bytes of room past its end.
    pub data: Vec<u8>,
    pub at: Vec<u64>,
    pub first: Vec<u32>,
    pub table_of: Vec<u8>,
    pub last_window: Vec<u32>,
    pub heads: Vec<u8>,
    pub head_at: Vec<u32>,
}

impl CompressedNames {
    /// Number of pages: one per window of the raw names.
    pub(crate) fn pages(&self) -> usize {
        self.table_of.len()
    }

    /// Number of names.
    pub(crate) fn names(&self) -> usize {
        self.first[self.pages()] as usize
    }

    /// Heap bytes held: the pages, their tables of starts, first IDs, tables and reach, and
    /// the symbol tables.
    pub(crate) fn bytes(&self) -> usize {
        self.data.len()
            + self.at.len() * 8
            + self.first.len() * 4
            + self.table_of.len()
            + self.last_window.len() * 4
            + self.heads.len()
            + self.head_at.len() * 4
            + self.tables.len() * (256 * 8 + 3 * 256 + 257 * 2 + SYMBOLS)
    }

    /// The parts saved with the names (`store::parts`).
    pub fn saved(&self) -> SavedPages<'_> {
        let (meta, sym, len) = saved_tables(&self.tables, [self.raw, self.max_raw, self.max_names]);
        SavedPages {
            meta,
            sym,
            len,
            data: &self.data[..self.data.len() - SLACK],
            at: &self.at,
            first: &self.first,
            table_of: &self.table_of,
            last_window: &self.last_window,
            heads: &self.heads,
            head_at: &self.head_at,
        }
    }

    /// Pages as saved (`saved`), for a dictionary of `names` names and `raw` bytes of names
    /// with terminators. Checks the shape every read relies on to stay in bounds or to stop
    /// at a panic the reads catch (`decode_page`), not that the pages decode to the names in
    /// order: the audit does (`validate`).
    pub fn from_saved(names: usize, raw: usize, p: ReadPages) -> Result<CompressedNames, String> {
        let ReadPages {
            meta,
            sym,
            len,
            mut data,
            at,
            first,
            table_of,
            last_window,
            heads,
            head_at,
        } = p;
        let bad = |what: &str| Err(format!("the compressed names: {what}"));
        let [saved_raw, max_raw, max_names] = meta[..] else {
            return bad("the sizes have the wrong length");
        };
        if saved_raw != raw as u64 {
            return bad("they hold another length of names");
        }
        // Bounded by what the file holds, so that the scratch buffers stay small.
        if max_raw > raw as u64 || max_names > names as u64 {
            return bad("a page is larger than the names");
        }
        let pages = raw.div_ceil(WINDOW);
        if sym.len() != len.len() || !sym.len().is_multiple_of(256) || sym.len() / 256 > MAX_TABLES
        {
            return bad("the symbol tables have the wrong shape");
        }
        let mut tables = Vec::with_capacity(sym.len() / 256);
        for (sym, len) in sym.chunks(256).zip(len.chunks(256)) {
            let n = len.iter().take_while(|&&l| l > 0).count();
            if n > SYMBOLS || len[n..].iter().any(|&l| l > 0) {
                return bad("a symbol table has a gap or too many symbols");
            }
            let mut list = Vec::with_capacity(n);
            for c in 0..n {
                let l = len[c];
                if l as usize > SYM_MAX || (l < 8 && sym[c] >> (8 * l as u64) != 0) {
                    return bad("a symbol is longer than its length");
                }
                if (0..l - 1).any(|k| (sym[c] >> (8 * k)) as u8 == SEP) {
                    return bad("a symbol holds a terminator before its end");
                }
                list.push((sym[c], l));
            }
            tables.push(Table::from_symbols(&list));
        }
        let ends_in = |v: &[u32], end: u32| {
            v.len() == pages + 1 && v[0] == 0 && v[pages] == end && v.is_sorted()
        };
        if at.len() != pages + 1 || at[0] != 0 || at[pages] != data.len() as u64 || !at.is_sorted()
        {
            return bad("the page starts do not cover the pages in order");
        }
        if !ends_in(&first, names as u32) || (pages == 0 && names > 0) {
            return bad("the first names of the pages do not count the names in order");
        }
        if table_of.len() != pages
            || table_of
                .iter()
                .any(|&t| t != RAW && t as usize >= tables.len())
        {
            return bad("a page names a table there is not");
        }
        if last_window.len() != pages
            || last_window
                .iter()
                .enumerate()
                .any(|(p, &w)| (w as usize) < p || w as usize >= pages)
        {
            return bad("a page reaches a window before it or past the last");
        }
        if !ends_in(&head_at, heads.len() as u32) {
            return bad("the pages' first names do not cover their bytes in order");
        }
        data.resize(data.len() + SLACK, 0);
        Ok(CompressedNames {
            tables,
            data,
            at,
            first,
            table_of,
            last_window,
            heads,
            head_at,
            max_raw: max_raw as usize,
            max_names: max_names as usize,
            raw,
            cache: PageCache::new(CACHE_BYTES / (WINDOW + PAD)),
            damaged: AtomicBool::new(false),
        })
    }

    /// Whether a page failed to decode as its header says (a damaged or crafted file): its
    /// names were read as empty. The audit reports it.
    pub(crate) fn damaged(&self) -> bool {
        self.damaged.load(Relaxed)
    }

    /// Keep up to `bytes` of decoded pages (none with 0), dropping those kept now.
    #[cfg(test)]
    pub(crate) fn set_cache(&mut self, bytes: usize) {
        self.cache = PageCache::new(bytes / (WINDOW + PAD));
    }

    /// Drop every decoded page kept.
    pub(crate) fn clear_cache(&self) {
        self.cache.clear();
    }

    /// Heap bytes of the decoded pages kept.
    pub(crate) fn cache_bytes(&self) -> usize {
        self.cache.bytes()
    }

    /// The most `cache_bytes` can reach: each slot holding a page of the most raw bytes and
    /// names, or every page decoded when there are fewer pages than slots. At 20M names this
    /// is about 18 MB that opening, with the cache empty, does not see in `cache_bytes`.
    pub(crate) fn cache_capacity(&self) -> usize {
        let slots = self.cache.slots.len();
        let blocks = self.max_raw.div_ceil(BLOCK);
        let page = blocks * BLOCK + PAD + (blocks + 1 + self.max_names + 1) * 4;
        let every =
            self.raw + self.pages() * (BLOCK + PAD + 12) + (self.raw / BLOCK + self.names()) * 4;
        (slots.min(self.pages()) * page).min(every) + slots * std::mem::size_of::<Slot>()
    }

    /// Bytes of the names with their terminators, uncompressed.
    pub(crate) fn raw_bytes(&self) -> usize {
        self.raw
    }

    /// Bytes of the coded pages alone.
    #[cfg(test)]
    fn page_bytes(&self) -> usize {
        self.data.len() - SLACK
    }

    /// Adds this structure's large arrays to `s`, for prefaulting.
    pub(crate) fn sections<'a>(&'a self, s: &mut crate::pages::Sections<'a>) {
        s.push("compressed names", &self.data);
        s.push("compressed page starts", &self.at);
        s.push("compressed page names", &self.first);
    }

    /// Decode page `p` into `s.out`, with each name's start in `s.starts` and the rank of each
    /// block in `s.rank`. Returns the bytes of names and terminators.
    pub(crate) fn decode(&self, p: usize, s: &mut Scratch) -> usize {
        self.decode_if(p, s, None)
            .expect("a page decoded without a test")
    }

    /// As `decode`, but with `test`, `None` without rebuilding the names when the page's code
    /// stream shows it holds no match (`may_match`).
    ///
    /// Pages read from a file are only checked for shape when it opens (`from_saved`), so a
    /// page may not decode as its header says: it would write past the buffers, or end with
    /// another number of names than the page has. The decoder checks for that as it goes, and
    /// such a page is read as that many empty names (which match nothing), with `damaged` set
    /// for the audit. A page built here always decodes.
    fn decode_if(
        &self,
        p: usize,
        s: &mut Scratch,
        test: Option<(&Needle, Kernel)>,
    ) -> Option<usize> {
        let n = (self.first[p + 1] - self.first[p]) as usize;
        match self.decode_page(p, s, test) {
            Ok(None) => return None,
            Ok(Some(o)) if s.starts.len() == n + 1 => return Some(o),
            _ => {}
        }
        self.damaged.store(true, Relaxed);
        if test.is_some() {
            return None;
        }
        // `n` empty names.
        let blocks = n.div_ceil(BLOCK);
        if s.out.len() < blocks * BLOCK + PAD {
            s.out.resize(blocks * BLOCK + PAD, SEP);
        }
        s.out[..blocks * BLOCK + PAD].fill(SEP);
        s.starts.clear();
        s.starts.extend(0..=n as u32);
        s.rank.clear();
        s.rank
            .extend((0..=blocks).map(|b| (b * BLOCK).min(n) as u32));
        Some(n)
    }

    /// `decode_if` without its fallback: `Err` for a page that does not decode within the
    /// buffers or as its header says.
    fn decode_page(
        &self,
        p: usize,
        s: &mut Scratch,
        test: Option<(&Needle, Kernel)>,
    ) -> Result<Option<usize>, ()> {
        let (a, b) = (self.at[p] as usize, self.at[p + 1] as usize);
        let src = &self.data[a..b + SLACK];
        let end = b - a;
        // Every write below stays inside `room`, and so inside both buffers.
        let room = s.out.len().min(s.tmp.len());
        s.starts.clear();
        let o = if self.table_of[p] == RAW {
            if end.div_ceil(BLOCK) * BLOCK + PAD > room {
                return Err(());
            }
            s.out[..end].copy_from_slice(&src[..end]);
            s.starts.push(0);
            for (i, &c) in s.out[..end].iter().enumerate() {
                if c == SEP {
                    s.starts.push(i as u32 + 1);
                }
            }
            s.starts.pop();
            end
        } else {
            let t = &self.tables[self.table_of[p] as usize];
            let mut i = 0;
            let n = varint_in(src, &mut i).ok_or(())?;
            let hl = varint_in(src, &mut i).ok_or(())?;
            let mut h = i;
            let codes = i.checked_add(hl).filter(|&c| c <= end).ok_or(())?;
            let ne = t
                .decode_ends(src, codes, end, &mut s.tmp[..room], &mut s.ends)
                .ok_or(())?;
            if ne != n {
                return Err(());
            }
            if let Some((nd, kernel)) = test {
                if !may_match(src, h, n, s, nd, kernel)? {
                    return Ok(None);
                }
            }
            let (out, tmp) = (&mut s.out[..room], &s.tmp[..room]);
            let (mut ti, mut o, mut prev) = (0usize, 0usize, 0usize);
            for &e in &s.ends[..n] {
                let e = e as usize;
                let sh = varint_in(src, &mut h).ok_or(())?;
                // A name shares at most the whole of the one before it (`o - prev` holds its
                // terminator too).
                if sh > (o - prev).saturating_sub(1) {
                    return Err(());
                }
                let d = o + sh;
                let l = e - ti;
                if d + l + 16 > room || e + 16 > room {
                    return Err(());
                }
                s.starts.push(o as u32);
                if sh > 0 {
                    if sh <= 16 {
                        let x: [u8; 16] = out[prev..prev + 16].try_into().expect("16 bytes");
                        out[o..o + 16].copy_from_slice(&x);
                    } else {
                        out.copy_within(prev..prev + sh, o);
                    }
                }
                // The suffix and its terminator, 16 bytes at a time.
                let mut k = 0;
                loop {
                    let x: [u8; 16] = tmp[ti + k..ti + k + 16].try_into().expect("16 bytes");
                    out[d + k..d + k + 16].copy_from_slice(&x);
                    k += 16;
                    if k > l {
                        break;
                    }
                }
                ti = e + 1;
                prev = o;
                o = d + l + 1;
            }
            o
        };
        s.starts.push(o as u32);
        let blocks = o.div_ceil(BLOCK);
        if blocks * BLOCK + PAD > room {
            return Err(());
        }
        s.out[o..blocks * BLOCK + PAD].fill(SEP);
        s.rank.clear();
        s.rank.resize(blocks + 1, 0);
        for &st in &s.starts[1..] {
            s.rank[(st as usize - 1) / BLOCK + 1] += 1;
        }
        for b in 0..blocks {
            s.rank[b + 1] += s.rank[b];
        }
        Ok(Some(o))
    }

    /// The page holding name `id` (below `names`).
    fn page_of(&self, id: u32) -> usize {
        self.first[..self.pages()].partition_point(|&f| f <= id) - 1
    }

    /// Whether page `p` may hold a match: one of the windows its names reach is a candidate.
    #[inline]
    fn candidate(&self, p: usize, words: &[u64]) -> bool {
        (p..=self.last_window[p] as usize).any(|w| words[w / 64] >> (w % 64) & 1 == 1)
    }

    /// The bytes of name `id`, into `out`.
    #[cfg(test)]
    pub(crate) fn name_into(&self, id: u32, s: &mut Scratch, out: &mut Vec<u8>) {
        let p = self.page_of(id);
        self.decode(p, s);
        let k = (id - self.first[p]) as usize;
        out.clear();
        out.extend_from_slice(&s.out[s.starts[k] as usize..s.starts[k + 1] as usize - 1]);
    }

    /// The bytes of name `id`: from its page in the cache, or decoded now (on this thread's
    /// scratch buffers) and kept there.
    pub(crate) fn name(&self, id: u32) -> Name<'static> {
        let p = self.page_of(id);
        let d = match self.cache.get(p) {
            Some(d) => d,
            None => with_scratch(self, |s| {
                self.decoded(p, s, None)
                    .expect("a page decoded without a test")
            }),
        };
        let k = (id - self.first[p]) as usize;
        let (a, b) = (d.starts[k] as usize, d.starts[k + 1] as usize - 1);
        Name::page(d, a, b)
    }

    /// Call `f` with each name of IDs `a..b` in order, decoding each page once (cached pages
    /// are read from the cache; others are not added to it).
    pub fn for_names(&self, a: u32, b: u32, mut f: impl FnMut(u32, &[u8])) {
        if a >= b {
            return;
        }
        let mut s = Scratch::new(self);
        let mut p = self.page_of(a);
        while p < self.pages() && self.first[p] < b {
            let (f0, f1) = (self.first[p], self.first[p + 1]);
            if f0 < f1 {
                let cached = self.cache.get(p);
                let (out, starts): (&[u8], &[u32]) = match &cached {
                    Some(d) => (&d.out, &d.starts),
                    None => {
                        self.decode(p, &mut s);
                        (&s.out, &s.starts)
                    }
                };
                for id in f0.max(a)..f1.min(b) {
                    let k = (id - f0) as usize;
                    f(id, &out[starts[k] as usize..starts[k + 1] as usize - 1]);
                }
            }
            p += 1;
        }
    }

    /// The first name of page `p` (that of the next page for a page with none); empty past
    /// the last name.
    fn head(&self, p: usize) -> &[u8] {
        &self.heads[self.head_at[p] as usize..self.head_at[p + 1] as usize]
    }

    /// The ID of the name with exactly these bytes, as `Dictionary::find`: the page is found
    /// by its first name, then that page alone is read.
    pub(crate) fn find_name(&self, name: &[u8]) -> Option<u32> {
        let names = self.names() as u32;
        // The last page whose first name (the next page's, for a page with none) is not after
        // `name`. It holds names, since a page with none shares its first ID with the next.
        let (mut lo, mut hi) = (
            0,
            self.first[..self.pages()].partition_point(|&f| f < names),
        );
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if cmp_folded(self.head(mid), name) != Ordering::Greater {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let p = lo.checked_sub(1)?;
        let n = self.first[p + 1] - self.first[p];
        let base = self.first[p];
        let d = match self.cache.get(p) {
            Some(d) => d,
            None => with_scratch(self, |s| {
                self.decoded(p, s, None)
                    .expect("a page decoded without a test")
            }),
        };
        let at =
            |k: u32| &d.out[d.starts[k as usize] as usize..d.starts[k as usize + 1] as usize - 1];
        let k = crate::dict::find_id(n, |k| cmp_folded(at(k), name))?;
        Some(base + k)
    }

    /// Call `f` for every name ID at least `from` whose bytes contain the query, in order,
    /// until it returns `false`, decoding only the pages `words` leaves (one bit per window,
    /// as `Signatures::candidates` gives them), or every page without them. Returns `false`
    /// when `f` stopped the scan.
    pub(crate) fn for_each_match<F: FnMut(u32) -> bool + ?Sized>(
        &self,
        nd: &Needle,
        kernel: Kernel,
        from: u32,
        words: Option<&[u64]>,
        lanes: usize,
        f: &mut F,
    ) -> bool {
        if from as usize >= self.names() {
            return true;
        }
        let mut s = Scratch::new(self);
        let p0 = self.page_of(from);
        let wanted = |p: usize| {
            self.first[p] < self.first[p + 1] && words.is_none_or(|w| self.candidate(p, w))
        };
        let mut pages = (p0..self.pages()).filter(|&p| wanted(p));
        let ahead = AHEAD_PAGES.min(self.cache.slots.len() / 2);
        if lanes < 2 || ahead == 0 {
            return self.scan_pages(pages, nd, kernel, from, &mut s, None, f);
        }
        // A scan that has not stopped after its first pages is likely long: helpers decode the
        // pages ahead of it into the cache, while this thread scans them in order and calls
        // `f`, which may stop the scan at any point.
        let mut last = p0;
        for _ in 0..AHEAD_AFTER {
            let Some(p) = pages.next() else { return true };
            if !self.scan_pages(std::iter::once(p), nd, kernel, from, &mut s, None, f) {
                return false;
            }
            last = p;
        }
        // `pos`: the page this thread scans now; helpers take the pages after it, in order,
        // and stay at most `ahead` pages in front.
        let pos = AtomicUsize::new(last);
        let next = AtomicUsize::new(last + 1);
        let stop = AtomicBool::new(false);
        let end = self.pages();
        // Pages a helper found to hold no match, so that this thread does not decode them.
        let ruled: Vec<AtomicU64> = (0..end.div_ceil(64)).map(|_| AtomicU64::new(0)).collect();
        std::thread::scope(|sc| {
            // Set however this thread leaves the scan: the scope waits for the helpers, also
            // when `f` panics, and they wait for this thread until then.
            let _stop = StopOnDrop(&stop);
            for _ in 1..lanes {
                let helper = || {
                    let mut s = Scratch::new(self);
                    loop {
                        let p = next.fetch_add(1, Relaxed);
                        if p >= end || stop.load(Relaxed) {
                            return;
                        }
                        while p > pos.load(Relaxed) + ahead {
                            if stop.load(Relaxed) {
                                return;
                            }
                            std::thread::sleep(std::time::Duration::from_micros(20));
                        }
                        if p > pos.load(Relaxed)
                            && wanted(p)
                            && self.decoded(p, &mut s, Some((nd, kernel))).is_none()
                        {
                            ruled[p / 64].fetch_or(1 << (p % 64), Relaxed);
                        }
                    }
                };
                // A helper the OS refuses to start is done without.
                let _ = std::thread::Builder::new().spawn_scoped(sc, helper);
            }
            for p in pages {
                pos.store(p, Relaxed);
                if !self.scan_pages(
                    std::iter::once(p),
                    nd,
                    kernel,
                    from,
                    &mut s,
                    Some(&ruled),
                    f,
                ) {
                    return false;
                }
            }
            true
        })
    }

    /// Page `p` decoded: from the cache, or decoded now and kept. With `test`, `None` when the
    /// page's codes show it holds no match (nothing is kept then).
    fn decoded(
        &self,
        p: usize,
        s: &mut Scratch,
        test: Option<(&Needle, Kernel)>,
    ) -> Option<Arc<Decoded>> {
        if let Some(d) = self.cache.get(p) {
            return Some(d);
        }
        let len = self.decode_if(p, s, test)?;
        let blocks = len.div_ceil(BLOCK);
        // Into the page the cache last dropped on this thread, when no one holds it: a scan
        // over more pages than the cache keeps then decodes without allocating, rather than
        // freeing a page and allocating one for every page it reads.
        // A spare grown by another index's larger pages (this thread's scratch outlives an
        // index) is dropped, so that each slot stays within `cache_capacity`.
        let most = self.max_raw.div_ceil(BLOCK);
        let mut d = s
            .spare
            .take()
            .filter(|d| {
                d.out.capacity() <= most * BLOCK + PAD
                    && d.rank.capacity() <= most + 1
                    && d.starts.capacity() <= self.max_names + 1
            })
            .unwrap_or_default();
        let m = Arc::get_mut(&mut d).expect("a spare page no one else holds");
        fill(&mut m.out, &s.out[..blocks * BLOCK + PAD]);
        fill(&mut m.rank, &s.rank[..blocks + 1]);
        fill(&mut m.starts, &s.starts);
        m.len = len;
        if let Some(mut old) = self.cache.put(p, d.clone()) {
            if Arc::get_mut(&mut old).is_some() {
                s.spare = Some(old);
            }
        }
        Some(d)
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_pages<F: FnMut(u32) -> bool + ?Sized>(
        &self,
        pages: impl Iterator<Item = usize>,
        nd: &Needle,
        kernel: Kernel,
        from: u32,
        s: &mut Scratch,
        ruled: Option<&[AtomicU64]>,
        f: &mut F,
    ) -> bool {
        for p in pages {
            if ruled.is_some_and(|r| r[p / 64].load(Relaxed) >> (p % 64) & 1 == 1) {
                continue;
            }
            let Some(d) = self.decoded(p, s, Some((nd, kernel))) else {
                continue;
            };
            let base = self.first[p];
            let mut carry = 0u64;
            let blocks = d.len.div_ceil(BLOCK);
            let go = scan_arena(
                &d.out,
                &d.rank,
                0,
                blocks,
                nd,
                &mut carry,
                true,
                kernel,
                &mut |k| {
                    let id = base + k;
                    id < from || f(id)
                },
            );
            if !go {
                return false;
            }
            debug_assert_eq!(carry, 0, "a page ends with a whole name");
        }
        true
    }

    /// Every matching name ID, in order, found by up to `lanes` threads that each decode and
    /// scan a contiguous share of the candidate pages. `None` when there are fewer than two
    /// shares of at least `lane_pages` pages.
    pub(crate) fn split_matches(
        &self,
        nd: &Needle,
        kernel: Kernel,
        words: Option<&[u64]>,
        lanes: usize,
        lane_pages: usize,
    ) -> Option<Vec<u32>> {
        let lane_pages = lane_pages.max(1);
        let pages: Vec<usize> = (0..self.pages())
            .filter(|&p| {
                self.first[p] < self.first[p + 1] && words.is_none_or(|w| self.candidate(p, w))
            })
            .collect();
        let lanes = lanes.min(pages.len() / lane_pages);
        if lanes < 2 {
            return None;
        }
        let share = pages.len().div_ceil(lanes);
        let found = crate::par::run_all(pages.chunks(share).map(|part| {
            move || {
                let mut s = Scratch::new(self);
                let mut ids = Vec::new();
                self.scan_pages(
                    part.iter().copied(),
                    nd,
                    kernel,
                    0,
                    &mut s,
                    None,
                    &mut |id| {
                        ids.push(id);
                        true
                    },
                );
                ids
            }
        }));
        Some(found.concat())
    }
}

/// Sets its flag when dropped, by a panic too.
struct StopOnDrop<'a>(&'a AtomicBool);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::fsst::{has_esc, ESC};
    use super::*;
    use crate::dict::Dictionary;
    use crate::needle::Needle;
    use crate::signature::Signatures;

    fn dict(names: &[String]) -> Dictionary {
        Dictionary::build(names.iter().map(|n| (n.as_bytes().to_vec(), 1))).unwrap()
    }

    /// Names that look like a file tree's: words, numbers, dates, hashes, long names.
    fn tree_names(n: usize, seed: u64) -> Vec<String> {
        let words = [
            "report", "IMG_", "photo", "config", "main", "lib", "test", "Readme", "build", "video",
            "song", "draft", "final", "backup", "log", "src", "index", "über", "日本",
        ];
        let exts = [
            ".txt", ".jpg", ".rs", ".mp3", ".json", ".log", "", ".tar.gz",
        ];
        let mut x = seed | 1;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        (0..n)
            .map(|i| {
                let r = next();
                let w = words[(r % words.len() as u64) as usize];
                let e = exts[((r >> 8) % exts.len() as u64) as usize];
                match (r >> 16) % 6 {
                    0 => format!("{w}{:04}{e}", (r >> 24) % 10_000),
                    1 => format!("{:016x}", next()),
                    2 => format!("{w} {w}_{i}{e}"),
                    3 => format!("20{:02}-{:02}-{:02} {w}{e}", r % 30, r % 12 + 1, r % 28 + 1),
                    4 => "x".repeat(((r >> 24) % 300) as usize + 1) + w,
                    _ => format!("{w}{e}"),
                }
            })
            .collect()
    }

    #[test]
    fn the_escape_check_finds_every_escape_byte() {
        for v in [
            0u32,
            0xff,
            0xff00,
            0xff_0000,
            0xff00_0000,
            0xfefe_fefe,
            0x7fff_fffe,
            0x80ff_0101,
        ] {
            let esc = (!v).wrapping_sub(0x0101_0101) & v & 0x8080_8080;
            assert_eq!(esc != 0, has_esc(v), "{v:#x}");
        }
    }

    #[test]
    fn every_name_decodes_and_is_found_at_its_id() {
        for (n, seed) in [(0, 1), (1, 2), (5, 3), (2000, 4), (20_000, 5)] {
            let d = dict(&tree_names(n, seed));
            for lanes in [1, 3] {
                let c = CompressedNames::build_with(&d, lanes);
                assert_eq!(c.names(), d.names());
                assert_eq!(c.pages(), d.len_bytes().div_ceil(WINDOW));
                let mut s = Scratch::new(&c);
                let mut buf = Vec::new();
                for id in 0..d.names() as u32 {
                    c.name_into(id, &mut s, &mut buf);
                    assert_eq!(buf, d.name(id), "name {id}");
                    assert_eq!(c.find_name(&d.name(id)), Some(id), "find {id}");
                    assert_eq!(c.name(id), d.name(id), "name {id}");
                }
                for near in [&b"zzzz"[..], b"", b"\x01", b"report", b"Report0000"] {
                    assert_eq!(c.find_name(near), d.find(near));
                }
            }
        }
    }

    #[test]
    fn a_decoded_page_is_laid_out_as_the_arena() {
        let d = dict(&tree_names(5000, 9));
        let c = CompressedNames::build(&d);
        let mut s = Scratch::new(&c);
        for p in 0..c.pages() {
            let len = c.decode(p, &mut s);
            let (a, b) = (d.start(c.first[p]), d.start(c.first[p + 1]));
            assert_eq!(&s.out[..len], &d.arena()[a..b], "page {p}");
            let blocks = len.div_ceil(BLOCK);
            assert!(s.out[len..blocks * BLOCK + PAD].iter().all(|&x| x == SEP));
            for blk in 0..=blocks {
                let want = s.out[..(blk * BLOCK).min(len)]
                    .iter()
                    .filter(|&&x| x == SEP)
                    .count();
                assert_eq!(s.rank[blk] as usize, want, "page {p} block {blk}");
            }
        }
    }

    #[test]
    fn incompressible_pages_are_stored_raw() {
        let mut x = 7u64;
        let names: Vec<String> = (0..3000)
            .map(|_| {
                (0..12)
                    .map(|_| {
                        x = x
                            .wrapping_mul(6364136223846793005)
                            .wrapping_add(1442695040888963407);
                        char::from(33 + (x >> 33) as u8 % 90)
                    })
                    .collect()
            })
            .collect();
        let d = dict(&names);
        let c = CompressedNames::build(&d);
        assert!(c.page_bytes() <= d.len_bytes() + c.pages() * 8);
        let mut s = Scratch::new(&c);
        let mut buf = Vec::new();
        for id in (0..d.names() as u32).step_by(7) {
            c.name_into(id, &mut s, &mut buf);
            assert_eq!(buf, d.name(id));
        }
    }

    #[test]
    fn tree_names_compress_well() {
        let d = dict(&tree_names(50_000, 11));
        let c = CompressedNames::build(&d);
        let ratio = c.page_bytes() as f64 / d.len_bytes() as f64;
        assert!(ratio < 0.6, "ratio {ratio}");
    }

    fn naive(d: &Dictionary, nd: &Needle, from: u32) -> Vec<u32> {
        (from..d.names() as u32)
            .filter(|&id| nd.matches(&d.name(id)))
            .collect()
    }

    #[test]
    fn page_scans_find_what_the_naive_test_finds() {
        let names = tree_names(20_000, 21);
        let d = dict(&names);
        let mut c = CompressedNames::build(&d);
        let sig = Signatures::build(&d);
        // Without a cache, with a cache smaller than the pages, and with the default one.
        for cache in [0, 3 * (WINDOW + PAD), CACHE_BYTES] {
            c.set_cache(cache);
            let queries = [
                "e",
                "rep",
                "report",
                "IMG_0",
                "ü",
                "日本",
                "xxxxxxxxxxxxxxxx",
                ".tar",
                "2021-0",
                "zzqq",
                "a",
                "_1",
                "o",
                "r_19",
            ];
            for q in queries {
                let nd = Needle::new(q.as_bytes(), &d).unwrap();
                let words = sig.candidates(&nd);
                for from in [0u32, 1, 777, 19_000, d.names() as u32] {
                    let want = naive(&d, &nd, from);
                    for (kernel, lanes) in [
                        (Kernel::scalar(), 1),
                        (Kernel::best(), 1),
                        (Kernel::best(), 4),
                    ] {
                        let mut got = Vec::new();
                        assert!(c.for_each_match(
                            &nd,
                            kernel,
                            from,
                            words.as_deref(),
                            lanes,
                            &mut |id| {
                                got.push(id);
                                true
                            }
                        ));
                        assert_eq!(got, want, "{q:?} from {from}");
                        let mut got = Vec::new();
                        c.for_each_match(&nd, kernel, from, None, lanes, &mut |id| {
                            got.push(id);
                            true
                        });
                        assert_eq!(got, want, "{q:?} from {from} unfiltered");
                    }
                }
                let all = naive(&d, &nd, 0);
                for lanes in [2, 3, 8] {
                    for lane_pages in [1, 2, 5] {
                        if let Some(got) = c.split_matches(
                            &nd,
                            Kernel::best(),
                            words.as_deref(),
                            lanes,
                            lane_pages,
                        ) {
                            assert_eq!(got, all, "{q:?} split {lanes}x{lane_pages}");
                        }
                    }
                }
                // A stop is honoured, before, while and after helpers decode ahead.
                for lanes in [1, 4] {
                    for stop in [3, 1000, 5000] {
                        let mut got = Vec::new();
                        let done = c.for_each_match(
                            &nd,
                            Kernel::best(),
                            0,
                            words.as_deref(),
                            lanes,
                            &mut |id| {
                                got.push(id);
                                got.len() < stop
                            },
                        );
                        assert_eq!(done, all.len() < stop, "{q:?} stop {stop}");
                        assert_eq!(got, all[..all.len().min(stop)], "{q:?} stop {stop}");
                    }
                }
            }
            assert!(cache > 0 || c.cache_bytes() == 0);
            c.clear_cache();
        }
    }

    #[test]
    fn a_panic_in_a_long_scan_reaches_the_caller() {
        let d = dict(&tree_names(20_000, 25));
        let mut c = CompressedNames::build(&d);
        // Helpers stay one page ahead, so they are waiting when the scan panics.
        c.set_cache(3 * (WINDOW + PAD));
        let late = c.first[AHEAD_AFTER + 4];
        let (tx, rx) = std::sync::mpsc::channel();
        // On a thread of its own, so that a scan that never ends fails the test.
        std::thread::spawn(move || {
            let nd = Needle::new(b"e", &d).unwrap();
            let scan = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                c.for_each_match(&nd, Kernel::best(), 0, None, 4, &mut |id| {
                    assert!(id < late, "stopped here");
                    true
                })
            }));
            let _ = tx.send(scan.is_err());
        });
        let panicked = rx.recv_timeout(std::time::Duration::from_secs(60));
        assert_eq!(panicked, Ok(true));
    }

    #[test]
    fn a_scan_longer_than_the_cache_refills_the_pages_it_drops() {
        let d = dict(&tree_names(20_000, 25));
        let mut c = CompressedNames::build(&d);
        c.set_cache(3 * (WINDOW + PAD));
        let slots = c.cache.slots.len();
        assert!(slots > 0 && c.pages() > 3 * slots, "{} pages", c.pages());
        let mut s = Scratch::new(&c);
        let first = c.decoded(0, &mut s, None).expect("decodes");
        let at = Arc::as_ptr(&first);
        drop(first);
        // Page `slots` takes page 0's slot, and page 0, held by no one, becomes the spare that
        // the next page decoded is copied into.
        drop(c.decoded(slots, &mut s, None));
        let p = 2 * slots;
        let again = c.decoded(p, &mut s, None).expect("decodes");
        assert_eq!(Arc::as_ptr(&again), at, "page 0 was refilled");
        let mut fresh = Scratch::new(&c);
        let len = c.decode(p, &mut fresh);
        assert_eq!(again.len, len);
        assert_eq!(
            &again.out[..],
            &fresh.out[..len.div_ceil(BLOCK) * BLOCK + PAD]
        );
        assert_eq!(&again.starts[..], &fresh.starts[..]);
        assert_eq!(&again.rank[..], &fresh.rank[..len.div_ceil(BLOCK) + 1]);
        // A page someone still holds is not refilled.
        let held = c.decoded(3 * slots, &mut s, None).expect("decodes");
        let next = c.decoded(4 * slots, &mut s, None).expect("decodes");
        assert_ne!(Arc::as_ptr(&next), Arc::as_ptr(&held));
    }

    /// A spare page grown by one index is not refilled for another whose pages are smaller:
    /// this thread's scratch outlives an index, and each slot must stay within the bound
    /// `cache_capacity` counts.
    #[test]
    fn a_spare_from_another_index_is_not_refilled() {
        let mut short = CompressedNames::build(&dict(&tree_names(20_000, 25)));
        short.set_cache(3 * (WINDOW + PAD));
        let long: Vec<String> = (0..2_000)
            .map(|i| format!("{}-{i}", "x".repeat(300)))
            .collect();
        let mut long = CompressedNames::build(&dict(&long));
        long.set_cache(3 * (WINDOW + PAD));
        assert!(
            long.max_names < short.max_names,
            "{} {}",
            long.max_names,
            short.max_names
        );
        // Name lookups on this thread decode into its scratch, and leave a spare behind.
        for p in 0..short.pages() {
            drop(short.name(short.first[p]));
        }
        for p in 0..long.pages() {
            drop(long.name(long.first[p]));
        }
        let most = long.max_raw.div_ceil(BLOCK);
        for slot in &long.cache.slots {
            if let Some((_, d)) = &*slot.lock().unwrap() {
                assert!(d.starts.capacity() <= long.max_names + 1);
                assert!(d.out.capacity() <= most * BLOCK + PAD);
                assert!(d.rank.capacity() <= most + 1);
            }
        }
        assert!(long.cache_bytes() <= long.cache_capacity());
    }

    /// The decoded-page cache never holds more than `cache_capacity`, which Auto counts as
    /// held from the opening on: with fewer slots than pages, and with room for every page.
    #[test]
    fn the_name_cache_stays_within_its_capacity() {
        let names = tree_names(20_000, 23);
        let d = dict(&names);
        let mut c = CompressedNames::build(&d);
        for cache in [0, 3 * (WINDOW + PAD), CACHE_BYTES] {
            c.set_cache(cache);
            let cap = c.cache_capacity();
            assert!(c.cache_bytes() <= cap);
            let nd = Needle::new(b"e", &d).unwrap();
            c.for_each_match(&nd, Kernel::best(), 0, None, 1, &mut |_| true);
            let full = c.cache_bytes();
            assert!(full <= cap, "{full} of {cap} with {cache}");
            if cache == CACHE_BYTES {
                // Every page decoded: the bound is near what they hold.
                assert!(c.pages() < c.cache.slots.len());
                assert!(
                    cap - full < full / 4 + c.cache.slots.len() * 64,
                    "{full} of {cap}"
                );
            }
            c.clear_cache();
        }
    }

    #[test]
    fn a_match_that_crosses_from_the_shared_prefix_into_the_suffix_is_found() {
        // Names share long prefixes; each query matches only across a prefix/suffix border,
        // or only inside a shared prefix, of some names.
        let mut names: Vec<String> = Vec::new();
        for i in 0..3000 {
            names.push(format!("common-prefix-{:05}-tail{}", i, i % 7));
            names.push(format!("common-prefix-{:05}-tail{}x", i, i % 7));
        }
        let d = dict(&names);
        let c = CompressedNames::build(&d);
        let sig = Signatures::build(&d);
        for q in [
            "01234-t",
            "4-tail3x",
            "ail6x",
            "prefix-0",
            "x-0",
            "-tail",
            "999-tail6",
            "l5x",
        ] {
            let nd = Needle::new(q.as_bytes(), &d).unwrap();
            let words = sig.candidates(&nd);
            for lanes in [1, 4] {
                let mut got = Vec::new();
                c.for_each_match(&nd, Kernel::best(), 0, words.as_deref(), lanes, &mut |id| {
                    got.push(id);
                    true
                });
                assert_eq!(got, naive(&d, &nd, 0), "{q:?}");
                c.clear_cache();
            }
        }
    }

    /// The scan numbers names by their terminators, so a page must not hold one that is not
    /// counted.
    #[test]
    fn a_saved_table_or_page_with_an_uncounted_terminator_is_refused() {
        let d = dict(&tree_names(20_000, 31));
        let c = CompressedNames::build(&d);
        let read = |sym: &[u64]| {
            let s = c.saved();
            let pages = ReadPages {
                meta: s.meta,
                sym: sym.to_vec(),
                len: s.len,
                data: s.data.to_vec(),
                at: s.at.to_vec(),
                first: s.first.to_vec(),
                table_of: s.table_of.to_vec(),
                last_window: s.last_window.to_vec(),
                heads: s.heads.to_vec(),
                head_at: s.head_at.to_vec(),
            };
            CompressedNames::from_saved(d.names(), d.len_bytes(), pages)
        };
        let mut sym = c.saved().sym;
        assert!(read(&sym).is_ok());
        let long = c.saved().len.iter().position(|&l| l >= 2).unwrap();
        sym[long] = sym[long] & !0xff | SEP as u64;
        assert!(read(&sym).is_err());

        let (mut out, mut ends) = ([0u8; 64], [0u32; 16]);
        for codes in [&[ESC, SEP][..], &[ESC, b'a', ESC, SEP, ESC, b'b']] {
            let src = [codes, &[0; SLACK]].concat();
            let n = Table::empty().decode_ends(&src, 0, codes.len(), &mut out, &mut ends);
            assert_eq!(n, None, "{codes:?}");
        }
    }

    #[test]
    fn a_table_never_puts_the_terminator_inside_a_symbol() {
        let d = dict(&tree_names(20_000, 31));
        let c = CompressedNames::build(&d);
        assert!(c.tables.len() > 1);
        for t in &c.tables {
            assert!(t.symbols() <= SYMBOLS);
            assert_eq!(t.len[ESC as usize], 0);
            assert!((0..256).any(|k| t.len[k] == 1 && t.sym[k] == SEP as u64));
            for k in 0..256 {
                let l = t.len[k] as usize;
                for j in 0..l.saturating_sub(1) {
                    assert_ne!((t.sym[k] >> (8 * j)) as u8, SEP);
                }
            }
        }
    }
}
