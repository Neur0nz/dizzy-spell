use crate::compress::{CompressedNames, Decoded};
use crate::error::BuildError;
use crate::fold::{cmp_folded, fold_byte, SEP};
use std::cmp::Ordering;
use std::sync::Arc;

/// The scan works on blocks of this many bytes.
pub const BLOCK: usize = 64;
/// Separator bytes kept after the last block so the scan may read past the end.
pub const PAD: usize = 128;
// The scan reads less than a block and a needle past the last block.
const _: () = assert!(PAD >= BLOCK + crate::needle::MAX_NEEDLE);

/// Continue a rank table, the terminators of `arena` before each block, up to block `blocks`. It
/// starts as `[0]`.
fn extend_rank(rank: &mut Vec<u32>, arena: &[u8], blocks: usize) {
    let mut acc = rank[rank.len() - 1];
    for block in arena[(rank.len() - 1) * BLOCK..blocks * BLOCK]
        .as_chunks::<BLOCK>()
        .0
    {
        acc += block.iter().filter(|&&b| b == SEP).count() as u32;
        rank.push(acc);
    }
}

/// Binary search over the IDs `0..count` of items held in ascending order. `cmp(id)` is how item
/// `id` compares with the item looked for.
pub(crate) fn find_id(count: u32, cmp: impl Fn(u32) -> Ordering) -> Option<u32> {
    let (mut lo, mut hi) = (0u32, count);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match cmp(mid) {
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
            Ordering::Equal => return Some(mid),
        }
    }
    None
}

/// The bytes of one name: borrowed from the arena of raw names, or held in a decoded page of
/// compressed names (`Dictionary::compress`). Reads as `&[u8]`.
#[derive(Clone)]
pub struct Name<'a>(NameRef<'a>);

#[derive(Clone)]
enum NameRef<'a> {
    Raw(&'a [u8]),
    Page(Arc<Decoded>, u32, u32),
}

impl<'a> Name<'a> {
    #[inline]
    pub fn raw(b: &'a [u8]) -> Name<'a> {
        Name(NameRef::Raw(b))
    }

    pub(crate) fn page(d: Arc<Decoded>, a: usize, b: usize) -> Name<'static> {
        Name(NameRef::Page(d, a as u32, b as u32))
    }

    /// The bytes as a slice that lives as long as the dictionary, when the name is read from
    /// raw names; `None` when it was decoded.
    #[inline]
    pub fn borrowed(&self) -> Option<&'a [u8]> {
        match self.0 {
            NameRef::Raw(b) => Some(b),
            NameRef::Page(..) => None,
        }
    }
}

impl std::ops::Deref for Name<'_> {
    type Target = [u8];
    #[inline]
    fn deref(&self) -> &[u8] {
        match &self.0 {
            NameRef::Raw(b) => b,
            NameRef::Page(d, a, b) => &d.out[*a as usize..*b as usize],
        }
    }
}

impl AsRef<[u8]> for Name<'_> {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self
    }
}

impl std::fmt::Debug for Name<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", String::from_utf8_lossy(self))
    }
}

impl PartialEq for Name<'_> {
    fn eq(&self, o: &Name<'_>) -> bool {
        **self == **o
    }
}

impl Eq for Name<'_> {}

impl PartialEq<[u8]> for Name<'_> {
    fn eq(&self, o: &[u8]) -> bool {
        **self == *o
    }
}

impl PartialEq<&[u8]> for Name<'_> {
    fn eq(&self, o: &&[u8]) -> bool {
        **self == **o
    }
}

impl<const N: usize> PartialEq<&[u8; N]> for Name<'_> {
    fn eq(&self, o: &&[u8; N]) -> bool {
        **self == o[..]
    }
}

impl PartialEq<Name<'_>> for Vec<u8> {
    fn eq(&self, o: &Name<'_>) -> bool {
        self[..] == **o
    }
}

impl PartialEq<Name<'_>> for &[u8] {
    fn eq(&self, o: &Name<'_>) -> bool {
        **self == **o
    }
}

impl<const N: usize> PartialEq<Name<'_>> for &[u8; N] {
    fn eq(&self, o: &Name<'_>) -> bool {
        self[..] == **o
    }
}

impl PartialEq<Vec<u8>> for Name<'_> {
    fn eq(&self, o: &Vec<u8>) -> bool {
        **self == o[..]
    }
}

/// Every distinct name once, in `cmp_folded` order, with helpers for scanning.
///
/// A name's ID is its rank in that order. The names are held raw, in one arena the byte scan
/// reads, or compressed in pages (`compress`), when the arena, the starts and the rank table
/// are empty and only the methods that say so for raw names must not be called.
#[derive(Clone)]
pub struct Dictionary {
    /// Names, each followed by `SEP`, then `SEP` padding up to a whole number of blocks plus `PAD`.
    arena: Vec<u8>,
    /// Bytes of `arena` holding names and their terminators.
    len: usize,
    /// Start of each name. One extra element equal to `len`.
    offsets: Vec<u32>,
    /// For each block, the number of terminators before it. One extra element with the total.
    rank: Vec<u32>,
    /// For each name, how many entries carry it.
    weights: Vec<u32>,
    /// How often each folded byte occurs in the names.
    hist: [u64; 256],
    /// The names as compressed pages, in place of the arena, starts and rank table.
    packed: Option<Arc<CompressedNames>>,
}

/// See `OrderedNames`.
pub type NameSink<'f> = dyn FnMut(&[u8], u32) -> Result<(), BuildError> + 'f;

/// The raw names of a dictionary, held in memory or elsewhere (a scratch file), read by byte
/// range: the arena of `Dictionary::arena` up to `len`, without its padding.
pub trait ArenaSource: Sync {
    /// Raw bytes, names and their terminators.
    fn len(&self) -> usize;
    /// Bytes `a..b` of the arena, `b <= len()`; read into `buf`, in place of what it held,
    /// when they are not in memory.
    fn read<'a>(&'a self, a: usize, b: usize, buf: &'a mut Vec<u8>) -> std::io::Result<&'a [u8]>;
}

impl ArenaSource for Dictionary {
    fn len(&self) -> usize {
        self.len_bytes()
    }

    fn read<'a>(&'a self, a: usize, b: usize, _: &'a mut Vec<u8>) -> std::io::Result<&'a [u8]> {
        Ok(&self.arena()[a..b])
    }
}

/// The names of a dictionary held elsewhere, read in ID order: what a names file needs of
/// them besides their bytes (`ArenaSource`).
pub trait NameSource: ArenaSource {
    fn names(&self) -> usize;
    /// `Dictionary::hist`.
    fn hist(&self) -> [u64; 256];
    /// The entry counts of the names in ID order, a run at a time.
    fn weights(&self, f: &mut dyn FnMut(&[u32]) -> std::io::Result<()>) -> std::io::Result<()>;
    /// Every name in ID order: its ID, where it starts, its bytes and its entry count.
    #[allow(clippy::type_complexity)]
    fn each_name(
        &self,
        f: &mut dyn FnMut(u32, usize, &[u8], u32) -> std::io::Result<()>,
    ) -> std::io::Result<()>;
}

/// Names in dictionary order, each with its weight, handed to `f` one at a time: a name need
/// only live for its call, so a source can read them from a file into one buffer. Stops at
/// the first error, from `f` or from reading.
pub trait OrderedNames {
    fn each_name(self, f: &mut NameSink<'_>) -> Result<(), BuildError>;

    /// At most how many distinct names `each_name` gives, and how many bytes they and a
    /// separator after each come to, when the source knows (`NameTotals`).
    /// `Dictionary::from_ordered` reserves that much once instead of growing by doubling.
    fn bound(&self) -> Option<NameTotals> {
        None
    }
}

/// Totals of a run of names: how many, and their bytes with one separator after each (what
/// they take in a dictionary's arena before its padding).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NameTotals {
    pub names: usize,
    pub bytes: usize,
}

impl NameTotals {
    /// Count one more name of `len` bytes.
    #[inline]
    pub fn add(&mut self, len: usize) {
        self.names += 1;
        self.bytes += len + 1;
    }

    /// The totals of `names`, counted one by one.
    pub fn of<'a>(names: impl IntoIterator<Item = &'a [u8]>) -> NameTotals {
        let mut t = NameTotals::default();
        for n in names {
            t.add(n.len());
        }
        t
    }
}

impl<'a, I: Iterator<Item = (&'a [u8], u32)>> OrderedNames for I {
    fn each_name(self, f: &mut NameSink<'_>) -> Result<(), BuildError> {
        for (name, w) in self {
            f(name, w)?;
        }
        Ok(())
    }
}

/// Names with their weights as `(Name, weight)` pairs, for `OrderedNames`.
pub struct Named<I>(pub I);

impl<'a, I: Iterator<Item = (Name<'a>, u32)>> OrderedNames for Named<I> {
    fn each_name(self, f: &mut NameSink<'_>) -> Result<(), BuildError> {
        for (name, w) in self.0 {
            f(&name, w)?;
        }
        Ok(())
    }
}

/// Ordered names with totals known beforehand (`OrderedNames::bound`): at most `.1` of them.
pub struct Bounded<N>(pub N, pub NameTotals);

impl<N: OrderedNames> OrderedNames for Bounded<N> {
    fn each_name(self, f: &mut NameSink<'_>) -> Result<(), BuildError> {
        self.0.each_name(f)
    }

    fn bound(&self) -> Option<NameTotals> {
        Some(self.1)
    }
}

impl Dictionary {
    /// Build from `(name, weight)` pairs in any order. Equal names are merged and their weights added.
    pub fn build<I>(names: I) -> Result<Dictionary, BuildError>
    where
        I: IntoIterator<Item = (Vec<u8>, u32)>,
    {
        let mut v: Vec<(Vec<u8>, u32)> = Vec::new();
        for (name, w) in names {
            if name.is_empty() {
                return Err(BuildError::EmptyName);
            }
            if name.contains(&SEP) {
                return Err(BuildError::SeparatorInName);
            }
            v.push((name, w));
        }
        v.sort_by(|a, b| cmp_folded(&a.0, &b.0));
        let bound = NameTotals::of(v.iter().map(|(n, _)| n.as_slice()));
        Dictionary::from_ordered(Bounded(v.iter().map(|(n, w)| (n.as_slice(), *w)), bound))
    }

    /// Build from `(name, weight)` pairs already in dictionary order, equal names side by
    /// side (they are merged and their weights added). Copies each name once, into the arena,
    /// so a caller that holds the names already needs no copy of its own. Fails as `build`
    /// does on an empty name or one holding the separator.
    ///
    /// With a bound (`OrderedNames::bound`) the arena, the starts and the counts are reserved
    /// once at that size and trimmed to what was used at the end, instead of doubling as they
    /// grow: a doubled vector keeps up to half its capacity unused for the dictionary's life,
    /// which Windows commits in full, and each doubling copies it there.
    pub(crate) fn from_ordered(names: impl OrderedNames) -> Result<Dictionary, BuildError> {
        let bound = names.bound();
        let (mut arena, mut offsets, mut weights): (Vec<u8>, Vec<u32>, Vec<u32>) = match bound {
            // Past `u32::MAX` bytes the build fails as too large: no point reserving more.
            Some(t) if t.bytes <= u32::MAX as usize => (
                Vec::with_capacity(t.bytes.div_ceil(BLOCK) * BLOCK + PAD),
                Vec::with_capacity(t.names + 1),
                Vec::with_capacity(t.names),
            ),
            _ => (Vec::new(), Vec::new(), Vec::new()),
        };
        let mut hist = [0u64; 256];
        // Too large is reported only after every name is checked, so that a bad name is
        // reported first, as `build` reports it.
        let mut too_large = false;
        names.each_name(&mut |name, w| {
            if name.is_empty() {
                return Err(BuildError::EmptyName);
            }
            if name.contains(&SEP) {
                return Err(BuildError::SeparatorInName);
            }
            if too_large {
                return Ok(());
            }
            // The previous name is the last one in the arena, before its separator.
            let prev = offsets
                .last()
                .map(|&at| &arena[at as usize..arena.len() - 1]);
            if prev == Some(name) {
                let last = weights.last_mut().expect("a previous name exists");
                match last.checked_add(w) {
                    Some(sum) => *last = sum,
                    None => too_large = true,
                }
                return Ok(());
            }
            debug_assert!(
                prev.is_none_or(|p| cmp_folded(p, name).is_lt()),
                "names come in dictionary order"
            );
            if arena.len() + name.len() + 1 > u32::MAX as usize {
                too_large = true;
                return Ok(());
            }
            offsets.push(arena.len() as u32);
            arena.extend_from_slice(name);
            arena.push(SEP);
            weights.push(w);
            for &b in name {
                hist[fold_byte(b) as usize] += 1;
            }
            Ok(())
        })?;
        if too_large {
            return Err(BuildError::TooLarge);
        }
        let len = arena.len();
        offsets.push(len as u32);

        let blocks = len.div_ceil(BLOCK);
        arena.resize(blocks * BLOCK + PAD, SEP);
        if bound.is_some() {
            // Names repeated across a bound's parts were counted more than once.
            arena.shrink_to_fit();
            offsets.shrink_to_fit();
            weights.shrink_to_fit();
        }

        let mut rank = Vec::with_capacity(blocks + 1);
        rank.push(0);
        extend_rank(&mut rank, &arena, blocks);
        Ok(Dictionary {
            arena,
            len,
            offsets,
            rank,
            weights,
            hist,
            packed: None,
        })
    }

    /// A dictionary from its saved parts: the names as `from_arena` takes them (in a buffer
    /// with room for the padding), each name's start, the rank table, the entry counts and the
    /// byte counts. Checks only the shape every method relies on (`check_layout`, and a rank
    /// table of one element per block and one more), not that the names are in order or that
    /// the helpers agree with them: the audit checks those (`validate`).
    pub fn from_saved(
        mut arena: Vec<u8>,
        offsets: Vec<u32>,
        rank: Vec<u32>,
        weights: Vec<u32>,
        hist: [u64; 256],
    ) -> Result<Dictionary, String> {
        let len = arena.len();
        if len > u32::MAX as usize || (len > 0 && arena[len - 1] != SEP) {
            return Err("the names do not end in the separator, or are too long".into());
        }
        let blocks = len.div_ceil(BLOCK);
        if rank.len() != blocks + 1 {
            return Err("the rank table does not have one element per block and one more".into());
        }
        arena.reserve_exact((blocks * BLOCK + PAD).saturating_sub(arena.len()));
        arena.resize(blocks * BLOCK + PAD, SEP);
        let d = Dictionary {
            arena,
            len,
            offsets,
            rank,
            weights,
            hist,
            packed: None,
        };
        d.check_layout()?;
        Ok(d)
    }

    /// The entry counts, by ID.
    pub fn weights(&self) -> &[u32] {
        &self.weights
    }

    /// An empty dictionary that takes names in order of arrival, for names added after a build.
    /// The scan reads it like any other; it is not sorted, so `find` and `validate` do not
    /// apply to it.
    pub fn unsorted() -> Dictionary {
        Dictionary {
            arena: vec![SEP; PAD],
            len: 0,
            offsets: vec![0],
            rank: vec![0],
            weights: Vec::new(),
            hist: [0; 256],
            packed: None,
        }
    }

    /// Append a name to a dictionary made by `unsorted`. Costs the name's length and the rank of
    /// the blocks it reaches.
    pub fn push(&mut self, name: &[u8]) {
        debug_assert!(!name.is_empty() && !name.contains(&SEP));
        // The last block may gain terminators; the ones before it keep their ranks.
        let from = self.blocks().saturating_sub(1);
        self.arena.truncate(self.len);
        self.arena.extend_from_slice(name);
        self.arena.push(SEP);
        self.len = self.arena.len();
        self.offsets.push(self.len as u32);
        self.weights.push(0);
        for &b in name {
            self.hist[fold_byte(b) as usize] += 1;
        }
        let blocks = self.len.div_ceil(BLOCK);
        self.arena.resize(blocks * BLOCK + PAD, SEP);
        self.rank.truncate(from + 1);
        extend_rank(&mut self.rank, &self.arena, blocks);
    }

    /// Check that the arrays have the shape every other method relies on, without reading out
    /// of bounds. `validate` calls this before it reads any name.
    pub(crate) fn check_layout(&self) -> Result<(), String> {
        if let Some(c) = &self.packed {
            if c.names() != self.weights.len() || c.raw_bytes() != self.len {
                return Err("the compressed names do not hold the dictionary's names".into());
            }
            return Ok(());
        }
        if self.offsets.len() != self.weights.len() + 1 {
            return Err("the dictionary does not have one start per name and one more".to_string());
        }
        if self.offsets[0] != 0 || self.offsets.windows(2).any(|w| w[0] >= w[1]) {
            return Err("the dictionary's name starts do not begin at 0 and increase".to_string());
        }
        if self.offsets[self.offsets.len() - 1] as usize != self.len {
            return Err("the dictionary's last start is not the length of its names".to_string());
        }
        if self.len > self.arena.len() {
            return Err("the dictionary's names run past its arena".to_string());
        }
        if self.rank.is_empty() {
            return Err("the dictionary's rank table is empty".to_string());
        }
        Ok(())
    }

    /// Number of distinct names.
    pub fn names(&self) -> usize {
        self.weights.len()
    }

    /// The exact bytes of name `id`.
    #[inline]
    pub fn name(&self, id: u32) -> Name<'_> {
        match &self.packed {
            None => Name::raw(self.raw_name(id)),
            Some(c) => c.name(id),
        }
    }

    /// The bytes of name `id` from the arena of raw names. Raw names only.
    #[inline]
    pub fn raw_name(&self, id: u32) -> &[u8] {
        let a = self.offsets[id as usize] as usize;
        let b = self.offsets[id as usize + 1] as usize;
        &self.arena[a..b - 1]
    }

    /// Call `f` with each name of IDs `a..b` in order, decoding each compressed page once:
    /// for passes over many names, which `name` would look up one by one.
    pub fn for_names(&self, a: u32, b: u32, mut f: impl FnMut(u32, &[u8])) {
        match &self.packed {
            None => {
                for id in a..b {
                    f(id, self.raw_name(id));
                }
            }
            Some(c) => c.for_names(a, b, &mut f),
        }
    }

    /// The ID of the name with exactly these bytes. A name that differs only in case is a
    /// different name.
    pub fn find(&self, name: &[u8]) -> Option<u32> {
        match &self.packed {
            None => find_id(self.names() as u32, |id| {
                cmp_folded(self.raw_name(id), name)
            }),
            Some(c) => c.find_name(name),
        }
    }

    /// How many entries carry name `id`.
    pub fn weight(&self, id: u32) -> u32 {
        self.weights[id as usize]
    }

    /// Whether the names are held as compressed pages (`compress`).
    pub fn is_compressed(&self) -> bool {
        self.packed.is_some()
    }

    /// With compressed names: how many more bytes the cache of decoded pages can come to hold
    /// than it holds now (`CompressedNames::cache_capacity`); 0 with raw names.
    pub fn name_cache_room(&self) -> usize {
        self.packed
            .as_ref()
            .map_or(0, |c| c.cache_capacity().saturating_sub(c.cache_bytes()))
    }

    /// The compressed pages, when the names are held that way.
    pub fn packed(&self) -> Option<&CompressedNames> {
        self.packed.as_deref()
    }

    /// Hold the names as compressed pages from now on (`CompressedNames`), dropping the arena,
    /// the starts and the rank table. Nothing changes when they already are.
    pub fn compress(&mut self) {
        if self.packed.is_some() {
            return;
        }
        self.packed = Some(Arc::new(CompressedNames::build(self)));
        self.arena = Vec::new();
        self.offsets = Vec::new();
        self.rank = Vec::new();
    }

    /// A copy holding the names as compressed pages, made from this one's names without
    /// copying them raw first; a clone when they already are.
    pub(crate) fn compressed_copy(&self) -> Dictionary {
        if self.packed.is_some() {
            return self.clone();
        }
        let c = CompressedNames::build(self);
        Dictionary {
            arena: Vec::new(),
            len: self.len,
            offsets: Vec::new(),
            rank: Vec::new(),
            weights: self.weights.clone(),
            hist: self.hist,
            packed: Some(Arc::new(c)),
        }
    }

    /// Hold the names raw again, in an arena (`compress` undone). Nothing changes when they
    /// already are.
    pub(crate) fn decompress(&mut self) {
        if let Some(raw) = self.unpacked_parts() {
            (self.arena, self.offsets, self.rank) = raw;
            self.packed = None;
        }
    }

    /// The same names held raw: this dictionary when it holds them so, else a decoded copy.
    /// For the passes that read the arena directly (saving, the audit), which hold the copy
    /// only while they run.
    pub fn unpacked(&self) -> std::borrow::Cow<'_, Dictionary> {
        match self.unpacked_parts() {
            None => std::borrow::Cow::Borrowed(self),
            Some((arena, offsets, rank)) => std::borrow::Cow::Owned(Dictionary {
                arena,
                len: self.len,
                offsets,
                rank,
                weights: self.weights.clone(),
                hist: self.hist,
                packed: None,
            }),
        }
    }

    /// The arena, starts and rank table of the names, decoded from the compressed pages;
    /// `None` when the names are raw.
    fn unpacked_parts(&self) -> Option<(Vec<u8>, Vec<u32>, Vec<u32>)> {
        let c = self.packed.as_ref()?;
        let blocks = self.len.div_ceil(BLOCK);
        let mut arena = Vec::with_capacity(blocks * BLOCK + PAD);
        let mut offsets = Vec::with_capacity(self.names() + 1);
        c.for_names(0, self.names() as u32, |_, name: &[u8]| {
            offsets.push(arena.len() as u32);
            arena.extend_from_slice(name);
            arena.push(SEP);
        });
        // Pages of a damaged file may decode to another length: the audit finds the last
        // start is not `len` (`check_layout`).
        offsets.push(arena.len() as u32);
        arena.resize(blocks * BLOCK + PAD, SEP);
        let mut rank = Vec::with_capacity(blocks + 1);
        rank.push(0);
        extend_rank(&mut rank, &arena, blocks);
        Some((arena, offsets, rank))
    }

    /// Where name `id` starts in the arena. Raw names only.
    pub(crate) fn start(&self, id: u32) -> usize {
        debug_assert!(self.packed.is_none(), "raw names");
        self.offsets[id as usize] as usize
    }

    /// Adds this structure's large arrays to `s`, for prefaulting.
    pub(crate) fn sections<'a>(&'a self, s: &mut crate::pages::Sections<'a>) {
        if let Some(c) = &self.packed {
            c.sections(s);
        } else {
            s.push("names", &self.arena);
            s.push("name starts", &self.offsets);
            s.push("name rank", &self.rank);
        }
        s.push("name weights", &self.weights);
    }

    /// Heap bytes held, as `(names, rank)`: the arena (or the compressed pages, with their
    /// cache of decoded pages) with each name's start and entry count, and the rank table.
    pub fn bytes(&self) -> (usize, usize) {
        let names = match &self.packed {
            Some(c) => c.bytes() + c.cache_bytes(),
            None => self.arena.len() + self.offsets.len() * 4,
        };
        (names + self.weights.len() * 4, self.rank.len() * 4)
    }

    /// `bytes` with the names raw, as the arena holds them (padded to whole blocks), whether
    /// or not they are compressed.
    pub(crate) fn plain_bytes(&self) -> (usize, usize) {
        let blocks = self.len.div_ceil(BLOCK);
        let names = self.weights.len();
        (
            blocks * BLOCK + PAD + (names + 1) * 4 + names * 4,
            (blocks + 1) * 4,
        )
    }

    /// Heap bytes allocated beyond those `bytes` counts: capacity no value fills yet. Committed
    /// on Windows; on Linux resident only once written.
    pub fn spare(&self) -> usize {
        crate::par::spare(&self.arena)
            + crate::par::spare(&self.offsets)
            + crate::par::spare(&self.weights)
            + crate::par::spare(&self.rank)
    }

    /// The padded arena. Readable for `PAD` bytes past the last block. Raw names only.
    pub fn arena(&self) -> &[u8] {
        assert!(self.packed.is_none(), "raw names");
        &self.arena
    }

    /// A dictionary whose names are the compressed pages `c` (as saved with them), of `len`
    /// bytes with terminators, with the entry counts and byte counts. Checks only that the
    /// pages hold as many names and bytes; the audit checks that they decode to names in
    /// order, with these byte counts (`validate`).
    pub fn from_pages(
        c: CompressedNames,
        len: usize,
        weights: Vec<u32>,
        hist: [u64; 256],
    ) -> Result<Dictionary, String> {
        if c.names() != weights.len() || c.raw_bytes() != len {
            return Err("the compressed names do not hold the dictionary's names".into());
        }
        Ok(Dictionary {
            arena: Vec::new(),
            len,
            offsets: Vec::new(),
            rank: Vec::new(),
            weights,
            hist,
            packed: Some(Arc::new(c)),
        })
    }

    /// Each name's start in the arena, and one more with its length. Raw names only.
    pub fn offsets(&self) -> &[u32] {
        assert!(self.packed.is_none(), "raw names");
        &self.offsets
    }

    /// Bytes holding names and terminators, without padding.
    pub fn len_bytes(&self) -> usize {
        self.len
    }

    /// Number of 64-byte blocks covering `len_bytes`.
    pub fn blocks(&self) -> usize {
        match &self.packed {
            Some(_) => self.len.div_ceil(BLOCK),
            None => self.rank.len() - 1,
        }
    }

    /// Terminators before each block. Raw names only.
    pub fn rank(&self) -> &[u32] {
        assert!(self.packed.is_none(), "raw names");
        &self.rank
    }

    pub fn hist(&self) -> &[u64; 256] {
        &self.hist
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_saved_parts_equals_build_and_refuses_a_wrong_shape() {
        let built = dict(&["a", "B.txt", "c", "longer name here"]);
        let parts = |d: &Dictionary| {
            (
                d.arena()[..d.len_bytes()].to_vec(),
                d.offsets.clone(),
                d.rank.clone(),
                d.weights.clone(),
                d.hist,
            )
        };
        let (a, o, r, w, h) = parts(&built);
        let read = Dictionary::from_saved(a.clone(), o.clone(), r.clone(), w.clone(), h).unwrap();
        assert_eq!(read.arena(), built.arena());
        assert_eq!(
            (read.offsets(), read.rank(), read.weights()),
            (built.offsets(), built.rank(), built.weights())
        );
        let short = || o[..o.len() - 1].to_vec();
        assert!(Dictionary::from_saved(a.clone(), short(), r.clone(), w.clone(), h).is_err());
        assert!(Dictionary::from_saved(a.clone(), o.clone(), vec![0], w.clone(), h).is_err());
        assert!(Dictionary::from_saved(
            a[..a.len() - 1].to_vec(),
            o.clone(),
            r.clone(),
            w.clone(),
            h
        )
        .is_err());
        let mut back = o.clone();
        back.swap(1, 2);
        assert!(Dictionary::from_saved(a.clone(), back, r.clone(), w.clone(), h).is_err());
        assert_eq!(
            Dictionary::from_saved(Vec::new(), vec![0], vec![0], vec![], [0; 256])
                .unwrap()
                .names(),
            0
        );
    }

    #[test]
    fn from_ordered_reports_a_bad_name_before_too_large() {
        let names: [(&[u8], u32); 3] = [(b"a", u32::MAX), (b"a", 1), (b"b\0", 1)];
        assert!(matches!(
            Dictionary::from_ordered(names.into_iter()),
            Err(BuildError::SeparatorInName)
        ));
        assert!(matches!(
            Dictionary::from_ordered(names[..2].iter().copied()),
            Err(BuildError::TooLarge)
        ));
        let d =
            Dictionary::from_ordered([(&b"a"[..], 2), (b"a", 1), (b"B", 1)].into_iter()).unwrap();
        assert_eq!((d.names(), d.weight(0), d.weight(1)), (2, 3, 1));
    }

    #[test]
    fn a_bound_changes_only_the_capacity() {
        // Enough names to cross a few doublings, with repeats, as chunks hold them.
        let mut names: Vec<Vec<u8>> = (0..3000u32)
            .map(|i| format!("n{}~{}", i % 1700, i % 2).into_bytes())
            .collect();
        names.sort_by(|a, b| cmp_folded(a, b));
        let pairs = || names.iter().map(|n| (n.as_slice(), 1u32));
        let grown = Dictionary::from_ordered(pairs()).unwrap();
        let exact = NameTotals::of(names.iter().map(|n| n.as_slice()));
        let over = NameTotals {
            names: exact.names * 2,
            bytes: exact.bytes * 2,
        };
        let under = NameTotals {
            names: 3,
            bytes: 10,
        };
        for bound in [exact, over, under, NameTotals::default()] {
            let d = Dictionary::from_ordered(Bounded(pairs(), bound)).unwrap();
            assert_eq!(d.arena, grown.arena);
            assert_eq!(
                (d.len, &d.offsets, &d.rank, &d.weights),
                (grown.len, &grown.offsets, &grown.rank, &grown.weights)
            );
            assert_eq!(d.hist, grown.hist);
            // Reserved once and trimmed: no spare capacity is kept.
            assert_eq!(d.arena.capacity(), d.arena.len());
            assert_eq!(d.offsets.capacity(), d.offsets.len());
            assert_eq!(d.weights.capacity(), d.weights.len());
        }
        assert!(grown.arena.capacity() > grown.arena.len());
        // Repeats are merged within the bound's names.
        assert!(grown.names() < exact.names);
    }

    fn dict(names: &[&str]) -> Dictionary {
        Dictionary::build(names.iter().map(|n| (n.as_bytes().to_vec(), 1))).unwrap()
    }

    #[test]
    fn names_are_sorted_folded_and_ids_are_ranks() {
        let d = dict(&["banana", "Apple", "cherry", "apple"]);
        assert_eq!(d.names(), 4);
        assert_eq!(d.name(0), b"Apple");
        assert_eq!(d.name(1), b"apple");
        assert_eq!(d.name(2), b"banana");
        assert_eq!(d.name(3), b"cherry");
    }

    #[test]
    fn equal_names_merge_and_add_weights() {
        let d = Dictionary::build(vec![
            (b"a.txt".to_vec(), 2),
            (b"b.txt".to_vec(), 1),
            (b"a.txt".to_vec(), 5),
        ])
        .unwrap();
        assert_eq!(d.names(), 2);
        assert_eq!(d.weight(0), 7);
        assert_eq!(d.weight(1), 1);
    }

    #[test]
    fn rejects_empty_names_and_separators() {
        assert_eq!(
            Dictionary::build(vec![(Vec::new(), 1)]).err(),
            Some(BuildError::EmptyName)
        );
        assert_eq!(
            Dictionary::build(vec![(vec![b'a', SEP, b'b'], 1)]).err(),
            Some(BuildError::SeparatorInName)
        );
    }

    #[test]
    fn a_weight_that_would_overflow_is_an_error_not_a_wrong_count() {
        let r = Dictionary::build(vec![(b"a".to_vec(), u32::MAX), (b"a".to_vec(), 1)]);
        assert_eq!(r.err(), Some(BuildError::TooLarge));
    }

    #[test]
    fn find_returns_every_name_at_its_own_id() {
        let d = dict(&[
            "banana",
            "Apple",
            "cherry",
            "apple",
            "app",
            "apple pie",
            "a",
            "APPLE",
        ]);
        for id in 0..d.names() as u32 {
            assert_eq!(d.find(&d.name(id)), Some(id), "name {id}");
        }
    }

    #[test]
    fn find_misses_names_that_are_only_close() {
        let d = dict(&["banana", "Apple", "cherry"]);
        for near in [
            &b"apple"[..], // other case
            b"APPLE",      // other case
            b"Appl",       // strict prefix
            b"b",          // strict prefix
            b"Apples",     // longer
            b"cherry.txt", // longer, after every name
            b"blueberry",  // absent, between names
            b"aardvark",   // absent, before every name
            b"",           // never a name
        ] {
            assert_eq!(d.find(near), None, "{:?}", String::from_utf8_lossy(near));
        }
    }

    #[test]
    fn find_is_exact_among_names_that_differ_only_in_case() {
        let d = dict(&["readme", "README", "ReadMe"]);
        assert_eq!(d.find(b"README"), Some(0));
        assert_eq!(d.find(b"ReadMe"), Some(1));
        assert_eq!(d.find(b"readme"), Some(2));
        assert_eq!(d.find(b"Readme"), None);
    }

    #[test]
    fn find_in_an_empty_dictionary_finds_nothing() {
        let d = Dictionary::build(Vec::new()).unwrap();
        assert_eq!(d.find(b"a"), None);
    }

    #[test]
    fn arena_is_padded_to_blocks_plus_pad() {
        let d = dict(&["abc"]);
        assert_eq!(d.len_bytes(), 4);
        assert_eq!(d.blocks(), 1);
        assert_eq!(d.arena().len(), BLOCK + PAD);
        assert!(d.arena()[3..].iter().all(|&b| b == SEP));
    }

    #[test]
    fn rank_counts_terminators_before_each_block() {
        // 40 names of 9 bytes + terminator = 400 bytes = 6.25 blocks
        let names: Vec<String> = (0..40).map(|i| format!("name{i:05}")).collect();
        let d = Dictionary::build(names.iter().map(|n| (n.as_bytes().to_vec(), 1))).unwrap();
        assert_eq!(d.blocks(), 7);
        for blk in 0..=d.blocks() {
            let want = d.arena()[..blk * BLOCK]
                .iter()
                .filter(|&&b| b == SEP)
                .count();
            assert_eq!(d.rank()[blk] as usize, want, "block {blk}");
        }
        assert_eq!(d.rank()[0], 0);
    }

    #[test]
    fn hist_counts_folded_bytes() {
        let d = dict(&["Aa", "b"]);
        assert_eq!(d.hist()[b'a' as usize], 2);
        assert_eq!(d.hist()[b'A' as usize], 0);
        assert_eq!(d.hist()[b'b' as usize], 1);
    }

    #[test]
    fn empty_dictionary_is_valid() {
        let d = Dictionary::build(Vec::new()).unwrap();
        assert_eq!(d.names(), 0);
        assert_eq!(d.blocks(), 0);
        assert_eq!(d.arena().len(), PAD);
    }

    #[test]
    fn a_built_dictionary_has_a_sound_layout() {
        assert_eq!(dict(&["banana", "Apple", "cherry"]).check_layout(), Ok(()));
        assert_eq!(
            Dictionary::build(Vec::new()).unwrap().check_layout(),
            Ok(())
        );
        let names: Vec<String> = (0..40).map(|i| format!("name{i:05}")).collect();
        let d = Dictionary::build(names.iter().map(|n| (n.as_bytes().to_vec(), 1))).unwrap();
        assert_eq!(d.check_layout(), Ok(()));
    }

    /// Damage a built dictionary and check that the layout check reports it without panicking.
    fn layout_rejected(what: &str, damage: impl Fn(&mut Dictionary)) {
        let mut d = dict(&["ab", "cd", "ef"]);
        damage(&mut d);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| d.check_layout()));
        assert!(matches!(r, Ok(Err(_))), "{what}: {r:?}");
    }

    #[test]
    fn a_damaged_layout_is_reported_without_a_panic() {
        layout_rejected("a start that repeats the one before", |d| d.offsets[1] = 0);
        layout_rejected("starts that go backwards", |d| d.offsets.swap(1, 2));
        layout_rejected("a first start that is not 0", |d| d.offsets[0] = 1);
        layout_rejected("a start past the arena", |d| d.offsets[2] = 1 << 20);
        layout_rejected("a last start that is not the length", |d| d.offsets[3] -= 1);
        layout_rejected("a start table that is too short", |d| {
            d.offsets.pop();
        });
        layout_rejected("an empty start table", |d| d.offsets.clear());
        layout_rejected("a start table that is too long", |d| d.offsets.push(9));
        layout_rejected("a length past the arena", |d| {
            d.len = d.arena.len() + 1;
            d.offsets[3] = d.len as u32;
        });
        layout_rejected("an empty rank table", |d| d.rank.clear());
    }

    /// Damage a built index's dictionary and check that `validate` reports it without panicking.
    fn validate_rejected(what: &str, damage: impl Fn(&mut Dictionary)) {
        let mut ix =
            crate::search::NameIndex::build(vec![(b"ab".to_vec(), 1), (b"cd".to_vec(), 1)])
                .unwrap();
        damage(&mut ix.dict);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            crate::check_names::validate(&ix)
        }));
        assert!(matches!(r, Ok(Err(_))), "{what}: {r:?}");
    }

    #[test]
    fn validate_reports_a_damaged_layout_instead_of_panicking() {
        validate_rejected("a start that repeats the one before", |d| d.offsets[1] = 0);
        validate_rejected("a start past the arena", |d| d.offsets[1] = 1 << 20);
        validate_rejected("a start table that is too short", |d| {
            d.offsets.pop();
        });
        validate_rejected("an empty rank table", |d| d.rank.clear());
    }
}
