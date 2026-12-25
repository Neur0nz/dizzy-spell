//! The conditions tested on a row's own columns, and on the headers of blocks of rows.

use super::query::{Kind, RowOptions};
use crate::attr::{Attr, Ranges};
use crate::base::{Segment, FLAG_DIR};
use crate::chunks::Bits;
use crate::delta::Run;
use crate::packed::RowFlags;
use std::ops::Range;

/// The conditions tested on a row's own columns.
#[derive(Clone, Copy)]
pub(super) struct Filter {
    pub(super) kind: Kind,
    /// In the stored form, see `bias`.
    pub(super) ranges: Ranges,
    /// `(mask, want)`: a row passes when its flags masked by `mask` are `want`. Only bits of
    /// `Attrs::FLAG_BITS`, and `mask` is never 0.
    pub(super) flags: Option<(u8, u8)>,
}

/// Whether every range given holds the value `value` reads for its attribute. A value is read
/// only for the attributes with a range.
#[inline]
pub(super) fn in_ranges(ranges: &Ranges, value: impl Fn(Attr) -> u64) -> bool {
    Attr::ALL.into_iter().zip(ranges).all(|(attr, range)| {
        range.is_none_or(|(lo, hi)| {
            let v = value(attr);
            lo <= v && v <= hi
        })
    })
}

/// Judge a block by its header, which gives the least and greatest value of an attribute: false
/// when no row of the block is in every range, else with the ranges that hold all of its rows
/// dropped, as they need no test.
#[inline]
pub(super) fn narrow(ranges: &mut Ranges, header: impl Fn(Attr) -> (u64, u64)) -> bool {
    for (attr, range) in Attr::ALL.into_iter().zip(ranges) {
        if let Some((lo, hi)) = *range {
            let (min, max) = header(attr);
            if max < lo || min > hi {
                return false;
            }
            if lo <= min && max <= hi {
                *range = None;
            }
        }
    }
    true
}

impl Filter {
    pub(super) fn any(&self) -> bool {
        self.kind != Kind::Any || self.ranged()
    }

    /// Whether any attribute has a range, or the flags are tested: whether anything thins the
    /// rows by an amount only reading them tells.
    pub(super) fn ranged(&self) -> bool {
        self.ranges.iter().any(Option::is_some) || self.flags.is_some()
    }

    #[inline]
    pub(super) fn flags_pass(&self, flags: u8) -> bool {
        self.flags.is_none_or(|(mask, want)| flags & mask == want)
    }

    pub(super) fn kind_passes(&self, is_dir: bool) -> bool {
        match self.kind {
            Kind::Any => true,
            Kind::Files => !is_dir,
            Kind::Folders => is_dir,
        }
    }

    /// Whether row `i` of `seg` passes.
    pub(super) fn passes(&self, seg: &Segment, i: usize) -> bool {
        let flags = seg.flags.get(i);
        self.kind_passes(flags & FLAG_DIR != 0)
            && self.flags_pass(flags)
            && in_ranges(&self.ranges, |attr| seg.column(attr).get(i))
    }

    /// Whether row `i` of a run passes.
    pub(super) fn passes_run(&self, run: &Run, i: u32) -> bool {
        self.passes_run_in(run, i, &self.ranges)
    }

    /// Whether row `i` of a run is of the kind asked for and inside `ranges`, which stand in
    /// for the filter's own.
    #[inline]
    pub(super) fn passes_run_in(&self, run: &Run, i: u32, ranges: &Ranges) -> bool {
        let i = i as usize;
        self.kind_passes(run.flags[i] & FLAG_DIR != 0)
            && self.flags_pass(run.flags[i])
            && in_ranges(ranges, |attr| run.values(attr)[i])
    }

    /// Whether some row of block `blk` of `seg` may pass the ranges, by the block's header.
    pub(super) fn may_hold(&self, seg: &Segment, blk: usize) -> bool {
        narrow(&mut { self.ranges }, |attr| {
            seg.column(attr).block_range(blk)
        })
    }

    /// Fill `sel` with the living rows among `rows` that pass, all of them in block `blk` of
    /// `seg`, whose dead rows are `dead`.
    pub(super) fn select(
        &self,
        seg: &Segment,
        dead: Option<&Bits>,
        blk: usize,
        rows: Range<u32>,
        opt: &RowOptions,
        sel: &mut Vec<u32>,
    ) {
        sel.clear();
        let mut ranges = self.ranges;
        if opt.zone_maps && !narrow(&mut ranges, |attr| seg.column(attr).block_range(blk)) {
            return;
        }
        // Of the kind asked for: with `folder_rows`, from the segment's list of folder rows
        // instead of each row's flags, so a block with no folder row costs two searches and
        // the flags are not read. Equivalence: `dir_rows` holds exactly the rows whose flags
        // say folder.
        let kind_done = opt.folder_rows && self.kind != Kind::Any;
        if kind_done {
            let d = &seg.dir_rows;
            // Read in place: a packed list decoded into a list of its own was an allocation
            // for every block walked.
            let (a, b) = (d.below(rows.start), d.below(rows.end));
            if self.kind == Kind::Folders {
                d.for_range(a, b, |r| sel.push(r));
            } else {
                let mut from = rows.start;
                d.for_range(a, b, |r| {
                    sel.extend(from..r);
                    from = r + 1;
                });
                sel.extend(from..rows.end);
            }
            if sel.is_empty() {
                return;
            }
        } else {
            sel.extend(rows.clone());
        }
        // Only living rows. A block whose chunk of the dead-row bitmap is absent costs one test.
        if let Some(dead) = dead {
            if dead.any_chunk_in(rows.start, rows.end) {
                sel.retain(|&r| !dead.get(r));
            }
        }
        for (attr, range) in Attr::ALL.into_iter().zip(ranges) {
            if let Some((lo, hi)) = range {
                if sel.is_empty() {
                    return;
                }
                let column = seg.column(attr);
                if opt.block_decode {
                    // Tested in place on the packed values: no decode of the block.
                    column.retain_in(blk, lo, hi, sel);
                } else {
                    sel.retain(|&r| (lo..=hi).contains(&column.get(r as usize)));
                }
            }
        }
        match self.kind {
            _ if kind_done => {}
            Kind::Any => {}
            Kind::Files => retain_by_flags(sel, &seg.flags, |f| f & FLAG_DIR == 0),
            Kind::Folders => retain_by_flags(sel, &seg.flags, |f| f & FLAG_DIR != 0),
        }
        if let Some((mask, want)) = self.flags {
            retain_by_flags(sel, &seg.flags, |f| f & mask == want);
        }
    }
}

/// Keep the rows of `sel` whose flags pass: a byte load each when the flags are a byte a
/// row, else through the packed form.
#[inline(always)]
fn retain_by_flags(sel: &mut Vec<u32>, flags: &RowFlags, pass: impl Fn(u8) -> bool) {
    match flags.plain() {
        Some(f) => sel.retain(|&r| pass(f[r as usize])),
        None => sel.retain(|&r| pass(flags.get(r as usize))),
    }
}
