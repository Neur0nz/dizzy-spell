//! What `rows_bench` and `changes_bench` share, so that both measure the same thing: the tree
//! synthesized around a file of names with a fixed seed, and the list of queries.

use index_core::{
    extension_of, fold_byte, Attr, Base, EntryInput, Kind, Order, RowQuery, SortKey, NO_PARENT, SEP,
};
use std::collections::{BTreeMap, HashSet};
use std::ops::Bound;

pub const DAY: i64 = 86_400;
/// The newest modified time the generator produces.
pub const GEN_NOW: i64 = 1_760_000_000;
/// Five years before it, the oldest.
const GEN_OLDEST: i64 = GEN_NOW - 5 * 365 * DAY;
/// The modified-time filter covers this many days up to the newest time in the data.
pub const RANGE_DAYS: i64 = 30;

/// xorshift64*: small, fast, and the same sequence on every run and platform.
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform in `[0, 1)`.
    pub fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// True about once in `n` calls.
    pub fn one_in(&mut self, n: u64) -> bool {
        self.next().is_multiple_of(n)
    }

    /// Uniform in `lo..hi`.
    pub fn between(&mut self, lo: i64, hi: i64) -> i64 {
        lo + (self.next() % (hi - lo) as u64) as i64
    }
}

/// A folder that is still receiving children.
struct OpenFolder<'a> {
    /// Its position in the entries, or `NO_PARENT` for the root.
    entry: u32,
    /// It is closed once it has this many children.
    target: u32,
    children: u32,
    /// Most of its children are modified near this time.
    base_time: i64,
    /// Its children's names, to refuse a second child with the same bytes.
    names: HashSet<&'a [u8]>,
}

/// How many children a new folder gets. Real trees have many small folders and a few huge
/// ones, so this is a Pareto draw (shape 1.5, scale 2.9, so the mean is a little above 8),
/// capped at 50,000. About one folder in 6,000 gets a thousand children or more. With 12% of
/// entries being folders, a folder has just under one folder child on average, so trees grow
/// deep and wide before they die out and the root gets few children.
fn draw_children(rng: &mut Rng) -> u32 {
    let u = 1.0 - rng.unit(); // (0, 1]
    (2.9 * u.powf(-2.0 / 3.0)).min(50_000.0) as u32
}

/// A file's size. Files of one extension tend to have similar sizes, so the extension picks a
/// typical magnitude, log-uniform from 1 KB to 10 MB, and each file varies around it by a
/// log-uniform factor of 0.25 to 4. About 3% of files are empty and about one in 2,000 is huge
/// (1 to 4 GB), which gives the "largest files" query a thin tail to find.
pub fn draw_size(rng: &mut Rng, name: &[u8]) -> u64 {
    if rng.one_in(2_000) {
        return (1u64 << 30) + rng.next() % (3u64 << 30);
    }
    if rng.unit() < 0.03 {
        return 0;
    }
    // FNV-1a of the folded extension, then spread to a fraction.
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in extension_of(name).unwrap_or(b"") {
        h = (h ^ u64::from(fold_byte(b))).wrapping_mul(0x0000_0100_0000_01b3);
    }
    let magnitude = (h.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 11) as f64 / (1u64 << 53) as f64;
    let base = 1_000.0 * 10f64.powf(4.0 * magnitude);
    let factor = 2f64.powf(4.0 * rng.unit() - 2.0);
    (base * factor) as u64
}

/// Any time in the five years the generator covers.
pub fn draw_any_time(rng: &mut Rng) -> i64 {
    rng.between(GEN_OLDEST, GEN_NOW + 1)
}

/// A modified time, in seconds. Files in one folder are mostly written together: 97% fall
/// within six hours of the folder's base time, and 3% are anywhere in the five years.
fn draw_time(rng: &mut Rng, base_time: i64) -> i64 {
    if rng.unit() < 0.03 {
        draw_any_time(rng)
    } else {
        (base_time + rng.between(-6 * 3600, 6 * 3600 + 1)).clamp(GEN_OLDEST, GEN_NOW)
    }
}

#[derive(Default)]
pub struct TreeStats {
    pub folders: usize,
    /// Names that duplicated a sibling where they first fell and were placed in a later folder.
    pub deferred_placed: usize,
    pub skipped: usize,
    pub max_depth: usize,
    /// The most children of any folder but the root.
    pub largest_folder: u32,
    pub root_children: u32,
    /// Folders added under the root after the input, to hold names still deferred.
    pub flush_folders: usize,
}

/// Arranges names into a tree, one entry per name.
///
/// The folder on top of a stack of open folders receives each name. A new folder is pushed so
/// the names that follow become its children, and it is popped once it has the count it drew.
struct Generator<'a> {
    rng: Rng,
    entries: Vec<EntryInput<'a>>,
    /// The root, then the open folders from the outermost in.
    stack: Vec<OpenFolder<'a>>,
    /// Names that duplicated a sibling, with how many copies wait. Ordered, so that taking
    /// from it is the same on every run.
    deferred: BTreeMap<&'a [u8], u32>,
    /// The last deferred name handed out. The next folder takes the names after it, so every
    /// deferred name gets its turn and not only the first ones in byte order.
    cursor: &'a [u8],
    /// Folders that were never opened and so have no children: those at the depth limit.
    unopened: Vec<u32>,
    stats: TreeStats,
}

impl<'a> Generator<'a> {
    /// The stack holds at most this many folders below the root.
    const MAX_DEPTH: usize = 12;
    /// About this share of entries are folders.
    const FOLDER_SHARE: f64 = 0.12;

    fn new() -> Generator<'a> {
        Generator {
            rng: Rng(0x9E37_79B9_7F4A_7C15),
            entries: Vec::new(),
            // The root is never full.
            stack: vec![OpenFolder {
                entry: NO_PARENT,
                target: u32::MAX,
                children: 0,
                base_time: 0,
                names: HashSet::new(),
            }],
            deferred: BTreeMap::new(),
            cursor: b"",
            unopened: Vec::new(),
            stats: TreeStats::default(),
        }
    }

    fn at_root(&self) -> bool {
        self.stack.len() == 1
    }

    fn draw_is_dir(&mut self) -> bool {
        self.rng.unit() < Self::FOLDER_SHARE
    }

    /// Add `name` to the folder on top and return its position, or `None` when that folder
    /// already has a child with these bytes.
    fn place(&mut self, name: &'a [u8], is_dir: bool) -> Option<u32> {
        let at_root = self.at_root();
        let top = self.stack.last_mut().expect("the root stays open");
        if !top.names.insert(name) {
            return None;
        }
        top.children += 1;
        // The root's children are unrelated trees, so their times are unrelated too.
        let modified = if at_root {
            draw_any_time(&mut self.rng)
        } else {
            draw_time(&mut self.rng, top.base_time)
        };
        let size = if is_dir {
            0
        } else {
            draw_size(&mut self.rng, name)
        };
        self.stats.folders += usize::from(is_dir);
        self.entries.push(EntryInput {
            parent: top.entry,
            name,
            is_dir,
            size,
            modified,
        });
        Some(self.entries.len() as u32 - 1)
    }

    fn take_deferred(&mut self, name: &'a [u8]) {
        if let Some(copies) = self.deferred.get_mut(name) {
            *copies -= 1;
            if *copies == 0 {
                self.deferred.remove(name);
            }
            self.stats.deferred_placed += 1;
        }
    }

    /// Up to `n` distinct deferred names, starting after the cursor and wrapping around.
    fn next_deferred(&mut self, n: usize) -> Vec<&'a [u8]> {
        let after = (Bound::Excluded(self.cursor), Bound::Unbounded);
        let upto = (Bound::Unbounded, Bound::Included(self.cursor));
        let mut names: Vec<&'a [u8]> = Vec::new();
        names.extend(
            self.deferred
                .range::<[u8], _>(after)
                .map(|(k, _)| *k)
                .take(n),
        );
        let more = n - names.len();
        names.extend(
            self.deferred
                .range::<[u8], _>(upto)
                .map(|(k, _)| *k)
                .take(more),
        );
        if let Some(last) = names.last() {
            self.cursor = last;
        }
        names
    }

    /// Push the folder at `entry` so that what follows becomes its children.
    fn open(&mut self, entry: u32) {
        let target = draw_children(&mut self.rng);
        self.stack.push(OpenFolder {
            entry,
            target,
            children: 0,
            base_time: draw_any_time(&mut self.rng),
            names: HashSet::new(),
        });
        self.stats.max_depth = self.stats.max_depth.max(self.stack.len() - 1);
    }

    fn close_top(&mut self) {
        let done = self.stack.pop().expect("only called below the root");
        self.stats.largest_folder = self.stats.largest_folder.max(done.children);
    }

    /// Close every folder that is full; closing one can leave its parent on top, full.
    fn close_full(&mut self) {
        while self.stack.last().is_some_and(|f| f.children >= f.target) {
            self.close_top();
        }
    }

    /// Put `name` in the folder on top, as a file or a folder. False when it would duplicate a
    /// sibling there. The root holds only folders, so that it does not collect every name that
    /// arrives while nothing else is open: at the root the entry is always a folder.
    fn try_add(&mut self, name: &'a [u8]) -> bool {
        let is_dir = self.at_root() || self.draw_is_dir();
        let Some(entry) = self.place(name, is_dir) else {
            return false;
        };
        if is_dir && self.stack.len() <= Self::MAX_DEPTH {
            self.open(entry);
        } else if is_dir {
            self.unopened.push(entry);
        }
        self.close_full();
        true
    }

    /// Offer the next deferred name to the folder on top. True when it was placed.
    fn try_deferred(&mut self) -> bool {
        let Some(&name) = self.next_deferred(1).first() else {
            return false;
        };
        let placed = self.try_add(name);
        if placed {
            self.take_deferred(name);
        }
        placed
    }

    /// The next name of the input. A name that would duplicate a sibling is deferred, not
    /// dropped. After each input name one deferred name is offered to the folder then on top,
    /// so deferred names join the tree the same way input names do and as fast as they arrive.
    fn add(&mut self, name: &'a [u8]) {
        if !self.try_add(name) {
            *self.deferred.entry(name).or_insert(0) += 1;
        }
        if !self.at_root() {
            self.try_deferred();
        }
    }

    /// Give the folder at `entry`, which has no children, one copy of each deferred name its
    /// target allows, as files. None of them can duplicate a sibling there.
    fn fill(&mut self, entry: u32) {
        self.open(entry);
        let target = self.stack.last().map_or(0, |f| f.target);
        for name in self.next_deferred(target as usize) {
            if self.place(name, false).is_some() {
                self.take_deferred(name);
            }
        }
        self.close_top();
    }

    /// After the input: place what is still deferred. A name with many copies needs that many
    /// folders. First the tree keeps growing from the deferred names alone, until they stop
    /// fitting. Then the folders that were never opened each take a share. What is left goes in
    /// further folders under the root, each named by a deferred name the root does not have
    /// yet. A name is skipped only when every name left is already a child of the root.
    fn flush(&mut self) {
        let mut refused = 0;
        while !self.deferred.is_empty() && refused < 1_000 {
            refused = if self.try_deferred() { 0 } else { refused + 1 };
        }
        while !self.at_root() {
            self.close_top();
        }
        for entry in std::mem::take(&mut self.unopened) {
            if self.deferred.is_empty() {
                break;
            }
            self.fill(entry);
        }
        loop {
            let root = &self.stack[0];
            let free = self.deferred.keys().find(|n| !root.names.contains(*n));
            let Some(&name) = free else {
                break;
            };
            let entry = self.place(name, true).expect("not in the root yet");
            self.take_deferred(name);
            self.stats.flush_folders += 1;
            self.fill(entry);
        }
        self.stats.skipped += self.deferred.values().map(|&c| c as usize).sum::<usize>();
        self.deferred.clear();
        self.stats.root_children = self.stack[0].children;
    }
}

/// One entry per usable line of `data`, in file order, arranged into a tree.
pub fn synthesize(data: &[u8]) -> (Vec<EntryInput<'_>>, TreeStats) {
    let mut g = Generator::new();
    let usable = |l: &&[u8]| !l.is_empty() && !l.contains(&SEP) && !l.contains(&0);
    for name in data.split(|&b| b == b'\n').filter(usable) {
        g.add(name);
    }
    g.flush();
    (g.entries, g.stats)
}

// ---------------------------------------------------------------------------------------------
// Queries

/// A folder to search beneath, with the label its queries carry.
pub type Scope = (&'static str, u32);

/// The folder, not the root, whose subtree holds closest to `want` entries.
fn folder_with_about(base: &Base, want: u64) -> Option<u32> {
    (1..base.folders())
        .min_by_key(|&f| u64::from(base.entries_under(f).unwrap_or(0)).abs_diff(want))
}

/// A large scope, about 5% of all rows, and a small one, about 2,000 rows. Prints only their
/// numbers.
pub fn pick_scopes(base: &Base) -> Vec<Scope> {
    let wanted = [("scope5%", u64::from(base.rows()) / 20), ("scope2k", 2_000)];
    let mut scopes = Vec::new();
    println!();
    for (label, want) in wanted {
        let Some(f) = folder_with_about(base, want) else {
            println!("{label}: none, the base has no folder but the root");
            continue;
        };
        let under = base.entries_under(f).unwrap_or(0);
        println!(
            "{}: folder number {} with {} children and {} entries beneath it ({:.3}% of rows)",
            label,
            f,
            base.children(f).map_or(0, |c| c.len()),
            under,
            100.0 * f64::from(under) / f64::from(base.rows().max(1))
        );
        scopes.push((label, f));
    }
    scopes
}

pub fn order_label(order: Order) -> String {
    let key = match order.key {
        SortKey::Tree => "Tree",
        SortKey::Name => "Name",
        SortKey::Attr(Attr::Size) => "Size",
        SortKey::Attr(Attr::Modified) => "Modified",
        SortKey::Attr(Attr::Created) => "Created",
        SortKey::Attr(Attr::Accessed) => "Accessed",
        SortKey::Attr(Attr::Owner) => "Owner",
        SortKey::Label(_) => "Label",
        SortKey::Flags => "Flags",
    };
    format!("{key} {}", if order.descending { "desc" } else { "asc" })
}

pub fn asc(key: SortKey) -> Order {
    Order {
        key,
        descending: false,
    }
}

pub fn desc(key: SortKey) -> Order {
    Order {
        key,
        descending: true,
    }
}

/// Collects the queries to time. Each one added is timed with and without the total, and its
/// window is always the first 50 rows.
#[derive(Default)]
pub struct QueryList {
    pub queries: Vec<(String, RowQuery<'static>)>,
}

impl QueryList {
    pub fn add(&mut self, what: &str, filter: &str, q: RowQuery<'static>) {
        for want_total in [true, false] {
            let mut q = q;
            q.limit = 50;
            q.want_total = want_total;
            let total = if want_total { "total" } else { "window" };
            let label = format!("{what} | {filter} | {} | {total}", order_label(q.order));
            self.queries.push((label, q));
        }
    }

    /// The four needles, each alone, under each scope, under the time range, and under both.
    pub fn add_needles(&mut self, scopes: &[Scope], range: (i64, i64)) {
        const NEEDLES: [&[u8]; 4] = [b"e", b"config", b"readme", b"zzqqzz"];
        let mut filters: Vec<(String, Option<u32>, bool)> =
            vec![("-".into(), None, false), ("range".into(), None, true)];
        for &(label, folder) in scopes {
            filters.push((label.into(), Some(folder), false));
            filters.push((format!("{label}+range"), Some(folder), true));
        }
        for needle in NEEDLES {
            let what = String::from_utf8_lossy(needle).into_owned();
            for (filter, scope, ranged) in &filters {
                for order in [asc(SortKey::Name), desc(SortKey::Attr(Attr::Modified))] {
                    let mut q = RowQuery::default();
                    q.text = Some(needle);
                    q.scope = *scope;
                    q.modified = ranged.then_some(range);
                    q.order = order;
                    self.add(&what, filter, q);
                }
            }
        }
    }

    /// Queries with no name condition: largest, most recent, a scope's listing, all by name.
    pub fn add_unfiltered(&mut self, scopes: &[Scope]) {
        for order in [
            desc(SortKey::Attr(Attr::Size)),
            desc(SortKey::Attr(Attr::Modified)),
        ] {
            let mut q = RowQuery::default();
            q.order = order;
            self.add("(all)", "-", q);
        }
        for &(label, folder) in scopes {
            let mut q = RowQuery::default();
            q.scope = Some(folder);
            q.order = asc(SortKey::Tree);
            self.add("(all)", label, q);
        }
        let mut q = RowQuery::default();
        q.order = asc(SortKey::Name);
        self.add("(all)", "-", q);
    }

    /// More texts, an extension, and the common needle under other orders and a kind.
    pub fn add_extras(&mut self) {
        let text = |needle: &'static [u8], order| {
            let mut q = RowQuery::default();
            q.text = Some(needle);
            q.order = order;
            q
        };
        self.add("e", "-", text(b"e", asc(SortKey::Tree)));
        self.add("e", "-", text(b"e", desc(SortKey::Attr(Attr::Size))));
        let mut files = text(b"e", desc(SortKey::Attr(Attr::Modified)));
        files.kind = Kind::Files;
        self.add("e", "files", files);
        for (what, needle) in [("er", b"er".as_slice()), (".dll", b".dll".as_slice())] {
            for order in [asc(SortKey::Name), desc(SortKey::Attr(Attr::Modified))] {
                self.add(what, "-", text(needle, order));
            }
        }
        for order in [asc(SortKey::Name), desc(SortKey::Attr(Attr::Size))] {
            let mut q = RowQuery::default();
            q.ext = Some(b"json");
            q.order = order;
            self.add("ext=json", "-", q);
        }
    }
}
