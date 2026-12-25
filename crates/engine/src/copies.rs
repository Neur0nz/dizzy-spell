//! Copies merged (`Handle::merging`): files with the same name, case aside, and the
//! same size are one result, which lists where each copy is.
//!
//! A handle that merges takes every match of its query once, in its order, and gives each a
//! group: a folder is always its own, and a file joins the first earlier file with its name
//! and size. A group stands where its first member does, and that member is the row the list
//! shows. The groups are built over the query without its own `type:`, so that every type
//! tab counts groups as the list does; copies share a name and so a type, and the query's own
//! tab is the groups of its type.
//!
//! Names are compared by a 64-bit hash of their ASCII-folded bytes, the fold the index orders
//! names by (`cmp_folded`). Two different names with the same hash and size would be taken
//! for copies: about one chance in 10^7 among two million distinct files.
//!
//! What it costs: every match read once, and 4 bytes a match and 5 a group kept beside the
//! handles. In name order the matches with one name come together, so only the sizes of the
//! name at hand are looked up; in any other order a table holds every name and size seen, 16
//! bytes each plus the table's own, only while the groups are built.

use crate::handle::{Handle, Hits, Memo, Pinned, Tab};
use crate::rows::row;
use crate::{tiny, FileType, Row, SortBy, TypeCounts};
use index_core::{fold_byte, Hit};
use std::collections::HashMap;
use std::ops::Range;
use std::sync::OnceLock;

/// Matches merged at most in name order, as `Handle::keep` keeps: 64 MiB of handles.
const MERGE_MAX: usize = 8 << 20;
/// The same in any other order, whose table of names grows with the matches.
const MERGE_MAX_BY_KEY: usize = 2 << 20;
/// The same with the tiny profile, whose matches are kept as whole rows.
pub(crate) const MERGE_MAX_TINY: usize = 1 << 16;

/// The matches, each group's together.
pub(crate) enum Members {
    Hits(Vec<Hit>),
    Rows(Vec<Row>),
}

/// The groups of a query's matches.
pub(crate) struct Merged {
    pub(crate) members: Members,
    /// Where each group starts in `members`, and one more for the end.
    starts: Vec<u32>,
    /// Each group's type, its first member's.
    kinds: Vec<FileType>,
    /// The groups the list shows when the query's own type picks some: their numbers.
    shown: Option<Vec<u32>>,
    /// Groups per type tab, as `Handle::type_counts` gives matches.
    pub(crate) counts: TypeCounts,
}

/// What grouping needs of one match.
pub(crate) struct Key<'a> {
    pub(crate) name: &'a [u8],
    pub(crate) is_dir: bool,
    pub(crate) size: u64,
}

/// The hash of `name` folded as the index orders names: FNV-1a, then mixed, so that names
/// that differ in their last bytes spread over the table too. Fixed, so that a group never
/// depends on the process.
fn name_hash(name: &[u8]) -> u64 {
    let mut h = oskit::fnv1a(name.iter().map(|&b| fold_byte(b)));
    // The finaliser of MurmurHash3.
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h
}

/// Gives each match, in order, its group's number.
struct Grouper {
    /// Whether matches with one name come together (name order): then only the current
    /// name's sizes are remembered.
    adjacent: bool,
    /// The name being grouped, in name order.
    name: Option<u64>,
    seen: HashMap<(u64, u64), u32>,
    /// Each match's group, by its place.
    group_of: Vec<u32>,
    kinds: Vec<FileType>,
}

impl Grouper {
    pub(crate) fn new(adjacent: bool, matches: usize) -> Grouper {
        Grouper {
            adjacent,
            name: None,
            seen: HashMap::new(),
            group_of: Vec::with_capacity(matches),
            kinds: Vec::new(),
        }
    }

    /// The next match in order.
    pub(crate) fn push(&mut self, k: Key<'_>) {
        let next = self.kinds.len() as u32;
        let g = if k.is_dir {
            next
        } else {
            let hash = name_hash(k.name);
            if self.adjacent && self.name != Some(hash) {
                self.seen.clear();
                self.name = Some(hash);
            }
            *self.seen.entry((hash, k.size)).or_insert(next)
        };
        if g == next {
            self.kinds.push(kind_of(k.is_dir, k.name));
        }
        self.group_of.push(g);
    }

    /// The groups, given the matches in the order they were pushed, and the query's own
    /// type, if it picks one.
    pub(crate) fn finish<T>(
        self,
        matches: Vec<T>,
        own: Option<FileType>,
        wrap: impl FnOnce(Vec<T>) -> Members,
    ) -> Merged {
        debug_assert_eq!(matches.len(), self.group_of.len());
        let groups = self.kinds.len();
        // A counting sort of the matches by group, each group's in their order.
        let mut starts = vec![0u32; groups + 1];
        for &g in &self.group_of {
            starts[g as usize + 1] += 1;
        }
        for i in 0..groups {
            starts[i + 1] += starts[i];
        }
        let mut at: Vec<u32> = starts[..groups].to_vec();
        let mut placed: Vec<Option<T>> = (0..matches.len()).map(|_| None).collect();
        for (m, g) in matches.into_iter().zip(self.group_of) {
            placed[at[g as usize] as usize] = Some(m);
            at[g as usize] += 1;
        }
        let members = placed
            .into_iter()
            .map(|m| m.expect("every place filled"))
            .collect();
        let mut counts = TypeCounts {
            all: groups as u64,
            ..TypeCounts::default()
        };
        for &k in &self.kinds {
            *counts.get_mut(k) += 1;
        }
        let shown = own.map(|t| {
            (0..groups as u32)
                .filter(|&g| self.kinds[g as usize] == t)
                .collect()
        });
        Merged {
            members: wrap(members),
            starts,
            kinds: self.kinds,
            shown,
            counts,
        }
    }
}

/// The longest extension a file tab lists has fewer bytes than this: a longer one is no
/// tab's.
const EXT_MAX: usize = 16;

/// A name's type tab, from its extension lowercased as `Row::ext` gives it. Lowered on the
/// stack: it runs once a group.
fn kind_of(is_dir: bool, name: &[u8]) -> FileType {
    if is_dir {
        return FileType::Folders;
    }
    let ext = index_core::extension_of(name).unwrap_or_default();
    let mut buf = [0u8; EXT_MAX];
    match buf.get_mut(..ext.len()) {
        Some(low) => {
            low.copy_from_slice(ext);
            low.make_ascii_lowercase();
            FileType::of(false, low)
        }
        None => FileType::Other,
    }
}

impl Merged {
    /// The groups the list shows.
    pub(crate) fn len(&self) -> usize {
        match &self.shown {
            Some(s) => s.len(),
            None => self.kinds.len(),
        }
    }

    /// The members of the `i`-th group shown, as places in `members`.
    pub(crate) fn group(&self, i: usize) -> Range<usize> {
        let g = match &self.shown {
            Some(s) => s[i] as usize,
            None => i,
        };
        self.starts[g] as usize..self.starts[g + 1] as usize
    }

    /// The shown groups `offset..offset + limit`, as far as there are any.
    pub(crate) fn window(&self, offset: usize, limit: usize) -> Range<usize> {
        let end = offset.saturating_add(limit).min(self.len());
        offset.min(end)..end
    }

    /// The number of members of each shown group in a window.
    pub(crate) fn sizes(&self, offset: usize, limit: usize) -> Vec<u32> {
        self.window(offset, limit)
            .map(|i| self.group(i).len() as u32)
            .collect()
    }

    /// The type of a shown group.
    #[cfg(test)]
    pub(crate) fn kind(&self, i: usize) -> FileType {
        self.kinds[match &self.shown {
            Some(s) => s[i] as usize,
            None => i,
        }]
    }
}

impl Handle {
    /// The handle with copies merged, or not: files with the same name, case aside, and the
    /// same size are then one row (`copies`), and the rows, counts and windows are the
    /// groups'. No handle merges until asked, so that what reads matches for itself (a
    /// search inside files reading the files its names find, the counts by place, a
    /// folder's entries) reads every one. A search inside files never merges.
    pub fn merging(self, on: bool) -> Handle {
        Handle {
            merge: on && self.q.content.is_empty(),
            memo: Memo {
                merged: OnceLock::new(),
                ..self.memo
            },
            ..self
        }
    }

    /// Whether copies are merged (`merging`).
    pub fn merges(&self) -> bool {
        self.merge
    }

    /// Every copy that row `i` stands for when copies are merged (`merging`),
    /// itself first, then the others in the handle's order; the row alone otherwise. Builds
    /// the groups if they are not yet: call it off the interface thread.
    pub fn copies(&self, i: usize) -> Vec<Row> {
        let _busy = self.activity.enter();
        match self.merged() {
            Some(m) if i < m.len() => self.member_rows(m, m.group(i)),
            Some(_) => Vec::new(),
            None => self.rows(i, 1),
        }
    }

    /// How many copies each row of a window stands for (`copies`): 1 for a file with no
    /// other copy and for a folder. Empty when copies are not merged, and until the groups
    /// are built: it never waits for them.
    pub fn copies_at(&self, offset: usize, limit: usize) -> Vec<u32> {
        self.merged_now()
            .map(|m| m.sizes(offset, limit))
            .unwrap_or_default()
    }

    /// The groups of the matches when copies are merged, built on first use (`copies.rs`).
    /// `None` without merging, for a search inside files, for too many matches, or once
    /// stopped.
    pub(crate) fn merged(&self) -> Option<&Merged> {
        if !self.merge || self.content.is_some() {
            return None;
        }
        self.memo.merged.get_or_init(|| self.merge_now()).as_ref()
    }

    /// The groups, if they are built: never waits.
    pub(crate) fn merged_now(&self) -> Option<&Merged> {
        self.memo.merged.get().and_then(Option::as_ref)
    }

    /// Read every match once and group the copies.
    fn merge_now(&self) -> Option<Merged> {
        // Over the query without its own type, so that every tab counts groups. `type:app`
        // is no tab: its own matches.
        let own = self.q.file_type.filter(|&t| t != FileType::Apps);
        let tab = if own.is_some() { Tab::Ignore } else { Tab::Own };
        // In name order the copies of a name come together.
        let adjacent = self.sort.by == SortBy::Name;
        let most = match self.snap.as_ref()? {
            Pinned::Tiny(_) => MERGE_MAX_TINY,
            Pinned::Snap(_) if adjacent => MERGE_MAX,
            Pinned::Snap(_) => MERGE_MAX_BY_KEY,
        };
        // The query's own count is kept for the handle (`raw_count`).
        let n = match tab {
            Tab::Own => self.raw_count(),
            _ => self.total(tab),
        };
        let n = usize::try_from(n).ok()?;
        if n > most || self.cancelled() {
            return None;
        }
        let mut g = Grouper::new(adjacent, n);
        let merged = match (self.snap.as_ref()?, self.run(0, n, false, tab)?.1) {
            (Pinned::Snap(snap), Hits::Snap(hits)) => {
                let mut read = Vec::with_capacity(hits.len());
                for (i, h) in hits.into_iter().enumerate() {
                    if i % 65_536 == 65_535 && self.cancelled() {
                        return None;
                    }
                    let Some(e) = snap.entry(h) else {
                        continue;
                    };
                    g.push(Key {
                        name: &e.name,
                        is_dir: e.is_dir,
                        size: e.size,
                    });
                    read.push(h);
                }
                g.finish(read, own, Members::Hits)
            }
            (Pinned::Tiny(t), Hits::Tiny(rows)) => {
                let rows: Vec<Row> = t
                    .entries(&rows)
                    .into_iter()
                    .map(|e| tiny::row(t.tiny(), e))
                    .collect();
                for r in &rows {
                    g.push(Key {
                        name: r.name.as_bytes(),
                        is_dir: r.is_dir,
                        size: r.size,
                    });
                }
                g.finish(rows, own, Members::Rows)
            }
            _ => return None,
        };
        (!self.cancelled()).then_some(merged)
    }

    /// The rows of the members at `places` of `m`.
    fn member_rows(&self, m: &Merged, places: impl Iterator<Item = usize>) -> Vec<Row> {
        match (&m.members, &self.snap) {
            (Members::Hits(hits), Some(Pinned::Snap(snap))) => {
                places.filter_map(|p| row(snap, hits[p])).collect()
            }
            (Members::Rows(rows), _) => places.map(|p| rows[p].clone()).collect(),
            _ => Vec::new(),
        }
    }

    /// A window of the groups' rows: each group's first member.
    pub(crate) fn group_rows(&self, m: &Merged, offset: usize, limit: usize) -> Vec<Row> {
        self.member_rows(m, m.window(offset, limit).map(|i| m.group(i).start))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn merged(adjacent: bool, own: Option<FileType>, es: &[(&str, bool, u64)]) -> Merged {
        let mut g = Grouper::new(adjacent, es.len());
        for &(name, is_dir, size) in es {
            g.push(Key {
                name: name.as_bytes(),
                is_dir,
                size,
            });
        }
        let places: Vec<u32> = (0..es.len() as u32).collect();
        g.finish(places, own, |p| {
            Members::Rows(
                p.into_iter()
                    .map(|i| Row {
                        name: es[i as usize].0.to_string(),
                        folder: Default::default(),
                        path: format!("/{i}").into(),
                        is_dir: false,
                        size: 0,
                        folder_total: false,
                        modified: 0,
                        ext: String::new(),
                        created: None,
                        accessed: None,
                        owner: None,
                        flags: None,
                    })
                    .collect(),
            )
        })
    }

    fn groups(m: &Merged) -> Vec<Vec<String>> {
        let Members::Rows(rows) = &m.members else {
            unreachable!()
        };
        (0..m.len())
            .map(|i| {
                rows[m.group(i)]
                    .iter()
                    .map(|r| r.path.display().to_string())
                    .collect()
            })
            .collect()
    }

    #[test]
    fn files_of_one_name_and_size_are_one_group_where_the_first_stands() {
        let m = merged(
            false,
            None,
            &[
                ("b.txt", false, 5),
                ("Report.PDF", false, 10),
                ("a", true, 0),
                ("report.pdf", false, 10),
                ("report.pdf", false, 11),
                ("A", true, 0),
                ("B.TXT", false, 5),
            ],
        );
        assert_eq!(
            groups(&m),
            [
                vec!["/0", "/6"],
                vec!["/1", "/3"],
                vec!["/2"],
                vec!["/4"],
                vec!["/5"],
            ]
        );
        assert_eq!(m.sizes(0, 10), [2, 2, 1, 1, 1]);
        assert_eq!(m.sizes(3, 10), [1, 1]);
        assert_eq!(m.counts.all, 5);
        assert_eq!(m.counts.folders, 2);
        assert_eq!(m.counts.documents, 3);
    }

    #[test]
    fn in_name_order_only_the_name_at_hand_is_remembered() {
        let es = [
            ("a.txt", false, 1),
            ("A.txt", false, 1),
            ("a.txt", false, 2),
            ("b.txt", false, 1),
            ("B.TXT", false, 1),
        ];
        let m = merged(true, None, &es);
        assert_eq!(groups(&m), [vec!["/0", "/1"], vec!["/2"], vec!["/3", "/4"]]);
        // The same groups as with every name remembered.
        assert_eq!(groups(&m), groups(&merged(false, None, &es)));
    }

    #[test]
    fn the_own_type_shows_its_groups_and_the_counts_keep_every_type() {
        let m = merged(
            false,
            Some(FileType::Images),
            &[
                ("x.png", false, 1),
                ("x.txt", false, 1),
                ("X.PNG", false, 1),
                ("y.png", false, 2),
            ],
        );
        assert_eq!(groups(&m), [vec!["/0", "/2"], vec!["/3"]]);
        assert_eq!(m.kind(1), FileType::Images);
        assert_eq!(m.counts.all, 3);
        assert_eq!(m.counts.images, 2);
        assert_eq!(m.counts.documents, 1);
    }

    #[test]
    fn a_window_past_the_end_is_empty() {
        let m = merged(false, None, &[("a", false, 1), ("a", false, 1)]);
        assert_eq!(m.len(), 1);
        assert_eq!(m.window(0, 5), 0..1);
        assert_eq!(m.window(3, 5), 1..1);
        assert!(m.sizes(1, 5).is_empty());
    }

    #[test]
    fn a_names_type_is_its_extensions_any_case() {
        let longest = [index_core::CODE, index_core::DOCUMENTS, index_core::IMAGES]
            .concat()
            .iter()
            .map(|x| x.len())
            .max()
            .unwrap();
        assert!(longest < EXT_MAX, "{longest}");
        assert_eq!(kind_of(false, b"Photo.JPG"), FileType::Images);
        assert_eq!(kind_of(false, b"notes.Md"), FileType::of(false, b"md"));
        assert_eq!(kind_of(true, b"src.rs"), FileType::Folders);
        assert_eq!(kind_of(false, b"README"), FileType::Other);
        assert_eq!(
            kind_of(false, b"x.abcdefghijklmnopqrstuvwxyz"),
            FileType::Other
        );
    }
}
