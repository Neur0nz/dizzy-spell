//! The index's memory as a list of sections, so that a client can touch it back in after the
//! operating system took it out of the process's working set (the summon prefault).
//!
//! Windows trims the working set of an idle program even with RAM to spare; the pages go to
//! the standby list, memory compression or the pagefile, and the first query after that
//! faults them back one at a time (14-20 ms against 0.6 ms warm at 20M on a PC with a SATA SSD).
//! Touching one value per page of the sections below, on a few threads, while the person is
//! still reaching for the keyboard, brings them back in bulk.
//!
//! Sections are listed in the order to touch them (`Snapshot::sections`, by `TOUCH_ORDER`):
//! the kinds a first screen (its rows and its type-tab counts) reads the most of per byte
//! first, the same kind of every segment together, then what it does not read
//! (`Section::first`). Nothing here writes, and nothing needs `unsafe`: a touch reads one
//! element of a typed slice.

/// One run of the index's memory.
pub struct Section<'a> {
    name: &'static str,
    first: bool,
    data: Box<dyn Pages + 'a>,
}

impl Section<'_> {
    /// What the section holds, for reports.
    pub fn name(&self) -> &'static str {
        self.name
    }

    /// Whether a first screen reads it: a query's first rows and its type-tab counts. The
    /// rest (the scan's pre-filter, the name starts) only a later query may need.
    pub fn first(&self) -> bool {
        self.first
    }

    /// Its length in bytes.
    pub fn bytes(&self) -> usize {
        self.data.bytes()
    }

    /// Where the section starts in memory. For benchmarks that ask the operating system
    /// which of its pages are resident.
    #[doc(hidden)]
    pub fn address(&self) -> usize {
        self.data.address()
    }

    /// Read one value in each page of bytes `from..to` of the section (clamped to its
    /// length), so that every page that range spans is resident afterwards. Returns a value
    /// made from what was read, which callers can ignore.
    pub fn touch(&self, from: usize, to: usize) -> u64 {
        self.data.touch(from, to.min(self.bytes()))
    }
}

impl std::fmt::Debug for Section<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Section")
            .field("name", &self.name)
            .field("first", &self.first)
            .field("bytes", &self.bytes())
            .finish()
    }
}

/// The page size the touch steps by. Smaller than or equal to every page size in use (4 KiB
/// on Windows, Linux x86 and most ARM; 16 KiB on Apple silicon only touches more often).
pub const PAGE: usize = 4096;

trait Pages: Sync {
    fn bytes(&self) -> usize;
    fn address(&self) -> usize;
    fn touch(&self, from: usize, to: usize) -> u64;
}

struct Slice<'a, T>(&'a [T]);

impl<T: Copy + Sync> Pages for Slice<'_, T> {
    fn bytes(&self) -> usize {
        std::mem::size_of_val(self.0)
    }

    fn address(&self) -> usize {
        self.0.as_ptr() as usize
    }

    fn touch(&self, from: usize, to: usize) -> u64 {
        let size = std::mem::size_of::<T>();
        if size == 0 || from >= to {
            return 0;
        }
        let (a, b) = (from / size, to.div_ceil(size).min(self.0.len()));
        if a >= b {
            return 0;
        }
        // One element every PAGE bytes from `a` reaches every page `a..b` spans except, when
        // the slice does not start on a page, possibly the last one: the last element is
        // touched too.
        let step = (PAGE / size).max(1);
        let mut n = 0u64;
        let mut i = a;
        while i < b {
            std::hint::black_box(self.0[i]);
            n += 1;
            i += step;
        }
        std::hint::black_box(self.0[b - 1]);
        n + 1
    }
}

/// The kinds of section a first screen reads, in the order to touch them: by how much of
/// each its first 200 rows and type-tab counts read per byte, measured as the pages of `con`
/// and `lib` mapped right after a page-out against the kind's pages (`perf idle <dir>
/// touched`, 20M entries from /usr, 4 KiB pages). First the small tables every query reads
/// some of; the folders' names (70%), the names' rank (34%), extension (25%) and weight
/// (16%); the folder tables (11-16%) and folder directory (5-9%); the row columns (4-8%);
/// the name-to-entries lists (0.2-1%); last the names themselves (0-10%), which only the
/// counts read, and not for a one-letter query: before the lists, they left the first rows
/// 150 ms after the summon at 2.2-2.4 ms, after them at 1.3-1.6 ms (warm 1.0-1.1). Each kind
/// is touched across every segment before the next: segment by segment, a first screen's
/// pages came in no faster than the bytes, and 50 ms after the summon most were still
/// missing. After these, `READ_LATER`; a kind in neither list goes last.
const TOUCH_ORDER: &[&str] = &[
    "counts g1",
    "counts g2",
    "extensions",
    "extension starts",
    "extension counts",
    "side ids",
    "order map",
    "live counts",
    "type class counts",
    "folder names",
    "name rank",
    "extension of name",
    "name weights",
    "folder rows",
    "folder directory",
    "flags",
    "modified",
    "size",
    "attributes",
    "name ids",
    "postings present",
    "postings starts",
    "postings rows",
    "names",
    "compressed page starts",
    "compressed page names",
    "compressed names",
];

/// The kinds a first screen does not read, touched after `TOUCH_ORDER`: the scan's
/// pre-filter (unread once the three-byte table is built) and the name starts.
const READ_LATER: &[&str] = &["signatures", "name starts"];

/// Where sections named `name` go in the order to touch them: `TOUCH_ORDER`, then
/// `READ_LATER`, then any other.
pub fn touch_rank(name: &str) -> usize {
    let at = |list: &[&str]| list.iter().position(|&n| n == name);
    at(TOUCH_ORDER)
        .or_else(|| at(READ_LATER).map(|i| TOUCH_ORDER.len() + i))
        .unwrap_or(TOUCH_ORDER.len() + READ_LATER.len())
}

/// Whether `TOUCH_ORDER` or `READ_LATER` names the kind `name`.
#[cfg(any(test, feature = "test-support"))]
pub fn listed(name: &str) -> bool {
    touch_rank(name) < TOUCH_ORDER.len() + READ_LATER.len()
}

/// Sections being collected, in the order they are pushed.
pub struct Sections<'a> {
    pub list: Vec<Section<'a>>,
}

impl<'a> Sections<'a> {
    pub fn new() -> Sections<'a> {
        Sections { list: Vec::new() }
    }

    /// The sections in the order to touch them: by kind (`TOUCH_ORDER`), and as pushed within
    /// a kind.
    pub fn in_touch_order(mut self) -> Vec<Section<'a>> {
        self.list.sort_by_key(|s| touch_rank(s.name));
        self.list
    }

    /// Add `v` as a section, unless it is empty.
    pub fn push<T: Copy + Sync>(&mut self, name: &'static str, v: &'a [T]) {
        if v.is_empty() || std::mem::size_of::<T>() == 0 {
            return;
        }
        self.list.push(Section {
            name,
            first: touch_rank(name) < TOUCH_ORDER.len(),
            data: Box::new(Slice(v)),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Touch bytes `from..to` of `n` copies of `fill`: the pages that range spans, counted by
    /// address, and the values read.
    fn pages_touched<T: Copy + Sync>(fill: T, n: usize, from: usize, to: usize) -> (usize, u64) {
        let v = vec![fill; n];
        let mut s = Sections::new();
        s.push("v", &v[..]);
        let touched = s.list[0].touch(from, to);
        let size = std::mem::size_of::<T>();
        let start = v.as_ptr() as usize + (from / size) * size;
        let end = v.as_ptr() as usize + to.min(n * size).div_ceil(size) * size;
        let spanned = if end > start {
            (end - 1) / PAGE - start / PAGE + 1
        } else {
            0
        };
        (spanned, touched)
    }

    #[test]
    fn a_touch_reads_at_least_one_value_per_page_spanned() {
        for (n, from, to) in [
            (1, 0, 4),
            (1024, 0, 4096),
            (1025, 0, 4100),
            (100_000, 13, 399_999),
        ] {
            let (spanned, touched) = pages_touched(0u32, n, from, to);
            assert!(
                touched as usize >= spanned,
                "{n} {from} {to}: {touched} < {spanned}"
            );
            assert!(
                touched as usize <= spanned + 2,
                "{n} {from} {to}: {touched} reads for {spanned} pages"
            );
        }
        let (spanned, touched) = pages_touched((0u32, 0u64), 10_000, 0, usize::MAX);
        assert!(touched as usize >= spanned);
        // Elements larger than a page are read whole, once each, plus the last one again.
        let (_, touched) = pages_touched([0u32; 2048], 5, 0, usize::MAX);
        assert_eq!(touched, 6);
    }

    #[test]
    fn empty_slices_are_not_sections() {
        let mut s = Sections::new();
        s.push::<u32>("empty", &[]);
        s.push::<()>("unit", &[(), ()]);
        assert!(s.list.is_empty());
    }
}
