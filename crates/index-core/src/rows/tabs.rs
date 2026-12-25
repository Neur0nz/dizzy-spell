//! The totals of the type tabs, in one pass.

use super::ahead::RowsAhead;
use super::filter::Filter;
use super::names::{ExtIds, NameTest, SharedNames};
use super::prepare::Prepared;
use super::query::{ExtSet, Kind, RowOptions, RowQuery};
use crate::base::{Segment, FLAG_DIR};
use crate::error::QueryError;
use crate::view::View;

/// What `tab_totals` answers: the query's total, its folders, and its files in each set.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct TabTotals {
    /// Every matching entry.
    pub all: u64,
    /// The matching folders.
    pub folders: u64,
    /// For each set, the matching files whose extension the set admits.
    pub files: Vec<u64>,
}

/// The totals of `q` and, in the same pass, of `q` restricted to folders and to the files of
/// each set: what `run` answers for each with `want_total`, `kind` set to folders or files and
/// `exts` to the set, with no window. One scan of the matching names and one pass over the
/// folder table, where asking for each total scans the names once per total. `None` when `q`
/// is not one this answers (a scope, a size or date range, a kind, its own set of extensions,
/// or the folder table switched off): ask for each total then.
pub(crate) fn tab_totals(
    view: &View<'_>,
    q: &RowQuery<'_>,
    sets: &[ExtSet<'_>],
    opt: &RowOptions,
) -> Result<Option<TabTotals>, QueryError> {
    // Every field is checked, as `run` checks it, so an invalid query is an error here too.
    let prepared = Prepared::new(view, q)?;
    let ext_sets: Vec<ExtIds> = sets
        .iter()
        .map(|set| ExtIds::new(view, set))
        .collect::<Result<_, _>>()?;
    let scoped = prepared.scope.is_some() || q.within.is_some();
    if !opt.folder_table || scoped || q.exts.is_some() || q.kind != Kind::Any {
        return Ok(None);
    }
    let mut out = TabTotals {
        files: vec![0; sets.len()],
        ..TabTotals::default()
    };
    if prepared.impossible() {
        return Ok(Some(out));
    }
    let test = prepared.test(view, &opt.names);
    let filter = prepared.filter;
    if filter.ranged() {
        filtered_tab_totals(view, &test, &filter, opt, &mut out, &|e| {
            ext_sets.iter().map(|set| set.admits(e)).collect()
        });
        return Ok(Some(out));
    }
    // The empty query and queries of one or two bytes, from the type-class tables, when the
    // sets are the type tabs' classes and nothing else is asked.
    if test.ext.is_none() && test.more.is_none() {
        if let (Some(masks), Some(cell)) = (
            crate::classes::masks_of(sets.iter().map(|s| (s.exts, s.outside))),
            view.class_counts(test.needle, test.opt),
        ) {
            use crate::classes::K;
            out.all = cell[..K].iter().sum();
            out.folders = cell[K..].iter().sum();
            for (n, mask) in masks.iter().enumerate() {
                out.files[n] = (0..K)
                    .filter(|c| mask >> c & 1 != 0)
                    .map(|c| cell[c] - cell[K + c])
                    .sum();
            }
            return Ok(Some(out));
        }
    }
    // Entries and folders per set, name by name: the directory counts the folders carrying
    // each name, so no pass over the folders is needed.
    let dir = &view.layout().tree.dir;
    let mut entries = vec![0u64; sets.len()];
    let mut folders_in = vec![0u64; sets.len()];
    test.for_each_whole(&mut |id, w| {
        out.all += w;
        let f = dir.folders_named(id) as u64;
        out.folders += f;
        let e = view.ext_of(id);
        for (n, set) in ext_sets.iter().enumerate() {
            if set.admits(e) {
                entries[n] += w;
                folders_in[n] += f;
            }
        }
        true
    });
    for n in 0..sets.len() {
        out.files[n] = entries[n] - folders_in[n];
    }
    Ok(Some(out))
}

/// The fewest base rows a lane of `filtered_tab_totals` walks: below this the walk stays on
/// the calling thread. Tests split their small indexes too.
const TAB_LANE_ROWS: usize = if cfg!(test) { 64 } else { 1 << 20 };

/// Rows counted by `filtered_tab_totals`: all, folders, and files by extension, slot 0 for no
/// extension and `e + 1` for extension `e`.
#[derive(Default)]
struct Tally {
    all: u64,
    folders: u64,
    files: Vec<u64>,
}

impl Tally {
    #[inline]
    fn add(&mut self, view: &View<'_>, is_dir: bool, name: u32) {
        self.all += 1;
        if is_dir {
            self.folders += 1;
            return;
        }
        let e = view.ext_of(name);
        let slot = if e == crate::ext::NO_EXT {
            0
        } else {
            e as usize + 1
        };
        if slot >= self.files.len() {
            self.files.resize(slot + 1, 0);
        }
        self.files[slot] += 1;
    }

    fn join(&mut self, other: Tally) {
        self.all += other.all;
        self.folders += other.folders;
        if self.files.len() < other.files.len() {
            self.files.resize(other.files.len(), 0);
        }
        for (a, b) in self.files.iter_mut().zip(other.files) {
            *a += b;
        }
    }
}

/// `tab_totals` of a query whose rows a size, date or flag filter thins: one walk over every
/// living row, base and run, that counts each row that passes the filter and the name test
/// as a folder or as a file of its extension, where asking for each total walks the rows once
/// per total. Blocks whose headers miss a range are passed over and blocks inside every range
/// are not tested, as in a walk (`Filter::select`); the base blocks are split into lanes on
/// threads of their own. Names are tested one by one within the direct-test budget (with
/// `direct_names`), else from one scan of the dictionary. `admits` gives, for an extension ID
/// (`NO_EXT` included), whether each set admits it.
fn filtered_tab_totals(
    view: &View<'_>,
    test: &NameTest<'_>,
    filter: &Filter,
    opt: &RowOptions,
    out: &mut TabTotals,
    admits: &dyn Fn(u32) -> Vec<bool>,
) {
    let base = view.base;
    let block_rows = base.opt.block_rows;
    let names = SharedNames {
        test: *test,
        any: test.any(),
        left: std::sync::atomic::AtomicUsize::new(if opt.direct_names {
            test.direct_budget()
        } else {
            0
        }),
        found: std::sync::OnceLock::new(),
    };
    // Every base block, as (segment, block), and the base rows, which decide the lanes.
    let blocks: Vec<(u32, u32)> = base
        .segments
        .iter()
        .enumerate()
        .flat_map(|(s, seg)| {
            (0..(seg.rows() as usize).div_ceil(block_rows)).map(move |b| (s as u32, b as u32))
        })
        .collect();
    let rows: usize = base.segments.iter().map(|seg| seg.rows() as usize).sum();
    let lanes = (rows / TAB_LANE_ROWS).clamp(1, crate::search::split_lanes());
    let per_lane = blocks.len().div_ceil(lanes).max(1);
    // Test the names of rows that pass the filter, and count those that match.
    let count = |tally: &mut Tally, seg: &Segment, sel: &mut Vec<u32>| {
        names.retain(seg, sel);
        let mut c = seg.name_ids.cursor();
        let plain = seg.flags.plain();
        for &r in sel.iter() {
            let r = r as usize;
            let flags = match plain {
                Some(f) => f[r],
                None => seg.flags.get(r),
            };
            tally.add(view, flags & FLAG_DIR != 0, c.get(r));
        }
    };
    let lane = |part: &[(u32, u32)]| -> Tally {
        let mut tally = Tally::default();
        let mut sel: Vec<u32> = Vec::with_capacity(block_rows);
        let mut ahead = RowsAhead::new(base, lanes);
        for &(s, blk) in part {
            if test.stopped() {
                break;
            }
            let (seg, blk) = (&base.segments[s as usize], blk as usize);
            let from = blk * block_rows;
            let rows = from as u32..(seg.rows() as usize).min(from + block_rows) as u32;
            filter.select(seg, view.dead(s), blk, rows, opt, &mut sel);
            if sel.is_empty() {
                continue;
            }
            // Only rows whose name IDs are on disk wait for a batch: a segment held in RAM
            // (one a merge has not yet saved) would queue its rows without bound.
            if let Some(a) = ahead.as_mut().filter(|_| seg.name_ids.disk().is_some()) {
                if a.push(s, seg, &sel) {
                    a.take(&mut |s, rows| {
                        sel.clear();
                        sel.extend_from_slice(rows);
                        count(&mut tally, &base.segments[s as usize], &mut sel);
                    });
                }
                continue;
            }
            count(&mut tally, seg, &mut sel);
        }
        if let Some(a) = &mut ahead {
            a.rest(&mut |s, rows| {
                sel.clear();
                sel.extend_from_slice(rows);
                count(&mut tally, &base.segments[s as usize], &mut sel);
            });
        }
        tally
    };
    let mut tally = Tally::default();
    for t in crate::par::run_all(blocks.chunks(per_lane).map(|part| move || lane(part))) {
        tally.join(t);
    }
    // Run rows get a budget of their own, as `Names::refill` gives them.
    if opt.direct_names && names.found.get().is_none() {
        names
            .left
            .store(test.direct_budget(), std::sync::atomic::Ordering::Relaxed);
    }
    for (run, dead) in view.runs {
        for i in 0..run.len() {
            let name = run.name[i as usize];
            if !dead.get(i) && filter.passes_run(run, i) && names.test(name) {
                tally.add(view, run.flags[i as usize] & FLAG_DIR != 0, name);
            }
        }
    }
    out.all = tally.all;
    out.folders = tally.folders;
    for (slot, &n) in tally.files.iter().enumerate() {
        if n == 0 {
            continue;
        }
        let e = if slot == 0 {
            crate::ext::NO_EXT
        } else {
            slot as u32 - 1
        };
        for (total, admitted) in out.files.iter_mut().zip(admits(e)) {
            if admitted {
                *total += n;
            }
        }
    }
}

/// The number of living entries of one kind whose name passes `test`, from the directory's
/// folder count per name: every living folder has a record there, and the root, which has
/// none in the rows, is left out. Files are the entries behind the matching names less the
/// matching folders. `None` when no kind is asked for.
pub(super) fn folder_total(view: &View<'_>, test: &NameTest<'_>, kind: Kind) -> Option<u64> {
    if kind == Kind::Any {
        return None;
    }
    let dir = &view.layout().tree.dir;
    let (folders, entries) = if test.any() {
        let (mut folders, mut entries) = (0u64, 0u64);
        test.for_each_whole(&mut |id, w| {
            entries += w;
            folders += dir.folders_named(id) as u64;
            true
        });
        (folders, entries)
    } else {
        (dir.folders(), view.living())
    };
    Some(match kind {
        Kind::Folders => folders,
        _ => entries - folders,
    })
}
