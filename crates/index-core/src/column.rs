//! A column of `u64` values stored in blocks, each relative to its block's minimum.
//!
//! Values are cut into blocks of a fixed number of rows. A block keeps its minimum, its maximum
//! and a bit width, and stores `value - minimum` for each row in that many bits. Rows next to
//! each other are children of one folder, whose sizes and times tend to be close, so the widths
//! are small. The minimum and maximum are also a zone map: a range filter can accept or reject
//! a whole block from its header without reading the values.

use crate::error::BuildError;

/// Zero bytes kept after the packed values so that any value can be read with one 16-byte load.
const PAD: usize = 16;

#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct Column {
    /// Number of values.
    len: usize,
    /// Values per block. The last block may hold fewer.
    block_rows: usize,
    /// The smallest value of each block.
    pub(crate) mins: Vec<u64>,
    /// The largest value of each block.
    pub(crate) maxs: Vec<u64>,
    /// Bits per value in each block: the fewest that hold `max - min`. Zero when every value in
    /// the block is the same.
    pub(crate) widths: Vec<u8>,
    /// Where each block's packed values start in `data`. One extra element for the end.
    pub(crate) offsets: Vec<u32>,
    /// The packed values, each block starting on a byte, then `PAD` zero bytes.
    pub(crate) data: Vec<u8>,
}

/// The fewest bits that hold `range`.
fn width_for(range: u64) -> u8 {
    (64 - range.leading_zeros()) as u8
}

/// A mask of the low `width` bits.
#[inline(always)]
fn mask(width: u8) -> u64 {
    if width >= 64 {
        u64::MAX
    } else {
        (1u64 << width) - 1
    }
}

impl Column {
    /// Fails with `TooLarge` when the packed values do not fit in 4 GiB.
    pub(crate) fn build(values: &[u64], block_rows: usize) -> Result<Column, BuildError> {
        assert!(block_rows > 0, "a block holds at least one row");
        let blocks = values.len().div_ceil(block_rows);
        let mut mins = Vec::with_capacity(blocks);
        let mut maxs = Vec::with_capacity(blocks);
        let mut widths = Vec::with_capacity(blocks);
        let mut offsets = Vec::with_capacity(blocks + 1);
        let mut data: Vec<u8> = Vec::new();
        for block in values.chunks(block_rows) {
            let min = *block.iter().min().expect("chunks are never empty");
            let max = *block.iter().max().expect("chunks are never empty");
            let width = width_for(max - min);
            if data.len() > u32::MAX as usize {
                return Err(BuildError::TooLarge);
            }
            offsets.push(data.len() as u32);
            mins.push(min);
            maxs.push(max);
            widths.push(width);
            if width == 0 {
                continue;
            }
            // Little-endian bit order: the first value occupies the lowest bits of the first
            // byte. At most 7 bits are pending when a value is added, so 128 bits are enough.
            let mut acc = 0u128;
            let mut bits = 0u32;
            for &v in block {
                acc |= ((v - min) as u128) << bits;
                bits += width as u32;
                while bits >= 8 {
                    data.push(acc as u8);
                    acc >>= 8;
                    bits -= 8;
                }
            }
            if bits > 0 {
                data.push(acc as u8);
            }
        }
        if data.len() > u32::MAX as usize {
            return Err(BuildError::TooLarge);
        }
        offsets.push(data.len() as u32);
        data.resize(data.len() + PAD, 0);
        data.shrink_to_fit();
        Ok(Column {
            len: values.len(),
            block_rows,
            mins,
            maxs,
            widths,
            offsets,
            data,
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// A column from the parts a saved file holds, not yet checked: `check` (through
    /// `check_segment`) must pass before it is read. The caller has checked `len` against the
    /// rows it expects, so that the check allocates no more than the rows need.
    pub(crate) fn from_parts(
        len: usize,
        block_rows: usize,
        mins: Vec<u64>,
        maxs: Vec<u64>,
        widths: Vec<u8>,
        offsets: Vec<u32>,
        data: Vec<u8>,
    ) -> Column {
        Column {
            len,
            block_rows,
            mins,
            maxs,
            widths,
            offsets,
            data,
        }
    }

    pub(crate) fn block_rows(&self) -> usize {
        self.block_rows
    }

    /// The smallest and largest value in block `b`.
    #[inline]
    pub(crate) fn block_range(&self, b: usize) -> (u64, u64) {
        (self.mins[b], self.maxs[b])
    }

    /// Value `i`. Always inlined: a merge reads two or more of these for each row it copies,
    /// and left to itself the optimized build makes each a call.
    #[inline(always)]
    pub(crate) fn get(&self, i: usize) -> u64 {
        assert!(i < self.len, "row past the end of the column");
        let b = i / self.block_rows;
        let width = self.widths[b];
        if width == 0 {
            return self.mins[b];
        }
        let bit = (i % self.block_rows) * width as usize;
        let at = self.offsets[b] as usize + bit / 8;
        let word = u128::from_le_bytes(self.data[at..at + 16].try_into().expect("a 16-byte slice"));
        // A well-formed column never wraps; a damaged one must be rejected by `check`, not crash.
        self.mins[b].wrapping_add((word >> (bit % 8)) as u64 & mask(width))
    }

    /// Replace the contents of `out` with the values of block `b`, in row order.
    pub(crate) fn decode_block(&self, b: usize, out: &mut Vec<u64>) {
        out.clear();
        let rows = self.block_rows.min(self.len - b * self.block_rows);
        let min = self.mins[b];
        let width = self.widths[b];
        if width == 0 {
            out.resize(rows, min);
            return;
        }
        let start = self.offsets[b] as usize;
        let m = mask(width);
        // A well-formed column never wraps; a damaged one must be rejected by `check`, not crash.
        if width <= 56 {
            // A value starts at most 7 bits into a byte, so 64 bits always hold it.
            let mut bit = 0usize;
            for _ in 0..rows {
                let at = start + bit / 8;
                let word =
                    u64::from_le_bytes(self.data[at..at + 8].try_into().expect("an 8-byte slice"));
                out.push(min.wrapping_add((word >> (bit % 8)) & m));
                bit += width as usize;
            }
        } else {
            let mut bit = 0usize;
            for _ in 0..rows {
                let at = start + bit / 8;
                let word = u128::from_le_bytes(
                    self.data[at..at + 16].try_into().expect("a 16-byte slice"),
                );
                out.push(min.wrapping_add((word >> (bit % 8)) as u64 & m));
                bit += width as usize;
            }
        }
    }

    /// Keep in `sel` only the rows whose value lies in `lo..=hi`. `sel` holds rows of block `b`
    /// (column rows, ascending or not). The test runs on the stored differences from the
    /// block's minimum, one row at a time without decoding the block first, and the kept rows
    /// are written back without a branch per row. Equivalence: the same rows as decoding the
    /// block and keeping those with `lo <= value <= hi`.
    pub(crate) fn retain_in(&self, b: usize, lo: u64, hi: u64, sel: &mut Vec<u32>) {
        let (min, max) = (self.mins[b], self.maxs[b]);
        if max < lo || min > hi || lo > hi {
            sel.clear();
            return;
        }
        let width = self.widths[b];
        if width == 0 || (lo <= min && max <= hi) {
            // Every value in the block is in range.
            return;
        }
        // min <= hi here, so the difference bounds do not wrap.
        let (dlo, dhi) = (lo.saturating_sub(min), hi - min);
        let first = b * self.block_rows;
        let start = self.offsets[b] as usize;
        let m = mask(width);
        let w = width as usize;
        let data = &self.data[..];
        let mut kept = 0usize;
        let n = sel.len();
        let contiguous = n > 0 && (sel[n - 1] - sel[0]) as usize == n - 1;
        if width <= 56 && contiguous {
            // Every row from the first: the bit position steps by the width.
            let r0 = sel[0];
            let mut bit = (r0 as usize - first) * w;
            let end = start + (bit + n * w).div_ceil(8);
            let block = &data[start..end + 8];
            for k in 0..n as u32 {
                let word =
                    u64::from_le_bytes(block[bit / 8..bit / 8 + 8].try_into().expect("8 bytes"));
                let d = (word >> (bit % 8)) & m;
                sel[kept] = r0 + k;
                kept += (dlo <= d && d <= dhi) as usize;
                bit += w;
            }
        } else if width <= 56 {
            for i in 0..sel.len() {
                let r = sel[i];
                let bit = (r as usize - first) * w;
                let at = start + bit / 8;
                let word = u64::from_le_bytes(data[at..at + 8].try_into().expect("8 bytes"));
                let d = (word >> (bit % 8)) & m;
                sel[kept] = r;
                kept += (dlo <= d && d <= dhi) as usize;
            }
        } else {
            for i in 0..sel.len() {
                let r = sel[i];
                let bit = (r as usize - first) * w;
                let at = start + bit / 8;
                let word = u128::from_le_bytes(data[at..at + 16].try_into().expect("16 bytes"));
                let d = (word >> (bit % 8)) as u64 & m;
                sel[kept] = r;
                kept += (dlo <= d && d <= dhi) as usize;
            }
        }
        sel.truncate(kept);
    }

    /// Heap bytes allocated beyond those `bytes` counts.
    pub(crate) fn spare(&self) -> usize {
        use crate::par::spare;
        spare(&self.mins)
            + spare(&self.maxs)
            + spare(&self.widths)
            + spare(&self.offsets)
            + spare(&self.data)
    }

    /// Adds this structure's large arrays to `s`, for prefaulting.
    pub(crate) fn sections<'a>(&'a self, name: &'static str, s: &mut crate::pages::Sections<'a>) {
        s.push(name, &self.mins);
        s.push(name, &self.maxs);
        s.push(name, &self.widths);
        s.push(name, &self.offsets);
        s.push(name, &self.data);
    }

    /// Heap bytes held.
    pub(crate) fn bytes(&self) -> usize {
        self.mins.len() * 8
            + self.maxs.len() * 8
            + self.widths.len()
            + self.offsets.len() * 4
            + self.data.len()
    }

    /// Check the shape every read relies on, without decoding a value: one header per block,
    /// each block where the one before ends, and the zero padding after the last. A column
    /// that passes is read without going out of bounds; `check` checks its values.
    pub(crate) fn check_shape(&self) -> Result<(), String> {
        let blocks = self.len.div_ceil(self.block_rows.max(1));
        if self.block_rows == 0
            || self.mins.len() != blocks
            || self.maxs.len() != blocks
            || self.widths.len() != blocks
            || self.offsets.len() != blocks + 1
        {
            return Err("a column's block arrays have the wrong length".to_string());
        }
        let mut at = 0usize;
        for b in 0..blocks {
            let rows = self.block_rows.min(self.len - b * self.block_rows);
            if self.widths[b] > 64 || self.offsets[b] as usize != at {
                return Err(format!("column block {b} is out of place"));
            }
            at += (rows * self.widths[b] as usize).div_ceil(8);
        }
        let packed = self.offsets[blocks] as usize;
        if at != packed
            || self.data.len() != packed + PAD
            || self.data[packed..].iter().any(|&b| b != 0)
        {
            return Err("a column is not followed by its zero padding".to_string());
        }
        Ok(())
    }

    /// Check the column against its own definition. `validate_base` calls this for every column.
    pub(crate) fn check(&self) -> Result<(), String> {
        self.check_shape()?;
        let mut values: Vec<u64> = Vec::new();
        let mut all: Vec<u64> = Vec::with_capacity(self.len);
        for b in 0..self.mins.len() {
            let (min, max) = (self.mins[b], self.maxs[b]);
            if max < min || self.widths[b] != width_for(max - min) {
                return Err(format!(
                    "column block {b} does not have the smallest width that fits"
                ));
            }
            self.decode_block(b, &mut values);
            if values.iter().min() != Some(&min) || values.iter().max() != Some(&max) {
                return Err(format!(
                    "column block {b}: the header does not hold the true minimum and maximum"
                ));
            }
            all.extend_from_slice(&values);
        }
        // Everything above holds, so the only difference a rebuild can show is a bit set in the
        // unused part of a block's last byte.
        if Column::build(&all, self.block_rows).ok().as_ref() != Some(self) {
            return Err("a column does not equal a rebuild from its values".to_string());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::collection::vec;
    use proptest::prelude::*;

    /// Build, check, and read every value back both ways.
    fn round_trip(values: &[u64], block_rows: usize) -> Column {
        let c = Column::build(values, block_rows).unwrap();
        assert_eq!(c.check(), Ok(()));
        assert_eq!(c.len(), values.len());
        assert_eq!(c.block_rows(), block_rows);
        assert_eq!(c.mins.len(), values.len().div_ceil(block_rows));
        let mut all: Vec<u64> = Vec::new();
        let mut buf: Vec<u64> = vec![99; 3];
        for b in 0..c.mins.len() {
            c.decode_block(b, &mut buf);
            let block = &values[b * block_rows..values.len().min((b + 1) * block_rows)];
            assert_eq!(buf, block, "block {b}");
            assert_eq!(
                c.block_range(b),
                (*block.iter().min().unwrap(), *block.iter().max().unwrap())
            );
            all.extend_from_slice(&buf);
        }
        assert_eq!(all, values);
        for (i, &v) in values.iter().enumerate() {
            assert_eq!(c.get(i), v, "row {i}");
        }
        c
    }

    #[test]
    fn every_width_round_trips_at_every_block_size() {
        for width in 0..=64u32 {
            let top = if width == 64 {
                u64::MAX
            } else {
                (1u64 << width) - 1
            };
            for min in [0u64, 1, 1000, u64::MAX - top] {
                if min.checked_add(top).is_none() {
                    continue;
                }
                // The extremes of the width, then values spread across it.
                let mut values = vec![min, min + top, min + top / 2, min + top / 3, min];
                let mut s = 0x9E37_79B9_7F4A_7C15u64 ^ width as u64;
                for _ in 0..40 {
                    s ^= s << 13;
                    s ^= s >> 7;
                    s ^= s << 17;
                    values.push(min + (s & top));
                }
                for block_rows in [1usize, 2, 3, 7, 45, 64, 256] {
                    let c = round_trip(&values, block_rows);
                    if block_rows >= values.len() {
                        assert_eq!(c.widths, vec![width as u8], "width {width} min {min}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_width_is_the_fewest_bits_that_hold_the_range() {
        for (range, width) in [
            (0u64, 0u8),
            (1, 1),
            (2, 2),
            (3, 2),
            (4, 3),
            (255, 8),
            (256, 9),
            (u64::MAX, 64),
        ] {
            let c = round_trip(&[5, 5 + range.min(u64::MAX - 5)], 2);
            let want = if range == u64::MAX { 64 } else { width };
            assert_eq!(c.widths, vec![want], "range {range}");
        }
        // A range that is an exact power of two needs one bit more than the power.
        assert_eq!(round_trip(&[0, 8], 2).widths, vec![4]);
        assert_eq!(round_trip(&[0, 7], 2).widths, vec![3]);
    }

    #[test]
    fn the_whole_u64_range_in_one_block() {
        let c = round_trip(&[u64::MAX, 0, 1, u64::MAX - 1, 1 << 63], 8);
        assert_eq!(c.widths, vec![64]);
        assert_eq!(c.block_range(0), (0, u64::MAX));
    }

    #[test]
    fn a_constant_block_stores_no_values() {
        let c = round_trip(&[7; 300], 256);
        assert_eq!(c.widths, vec![0, 0]);
        assert_eq!(c.offsets, vec![0, 0, 0]);
        assert_eq!(c.data.len(), PAD);
        // Each block is constant on its own even when the column is not.
        let mut v = vec![3u64; 4];
        v.extend([9u64; 4]);
        let c = round_trip(&v, 4);
        assert_eq!(c.widths, vec![0, 0]);
        assert_eq!(c.mins, vec![3, 9]);
    }

    #[test]
    fn blocks_start_on_a_byte_and_the_last_may_be_short() {
        // Width 3: a block of 5 rows takes 15 bits, so 2 bytes. The last block has 2 rows.
        let values = [0u64, 7, 1, 6, 2, 10, 17, 11, 16, 12, 20, 27];
        let c = round_trip(&values, 5);
        assert_eq!(c.widths, vec![3, 3, 3]);
        assert_eq!(c.offsets, vec![0, 2, 4, 5]);
        assert_eq!(c.mins, vec![0, 10, 20]);
        assert_eq!(c.maxs, vec![7, 17, 27]);
        assert_eq!(c.data.len(), 5 + PAD);
    }

    #[test]
    fn an_empty_column_is_valid() {
        let c = round_trip(&[], 256);
        assert_eq!(c.mins.len(), 0);
        assert_eq!(c.offsets, vec![0]);
    }

    #[test]
    fn check_reports_a_header_that_does_not_bound_its_block() {
        let values: Vec<u64> = (0..20).map(|i| 100 + i * 3).collect();
        let good = Column::build(&values, 8).unwrap();
        assert_eq!(good.check(), Ok(()));

        let mut c = good.clone();
        c.mins[1] -= 1;
        assert!(c.check().is_err(), "a minimum below the true minimum");

        let mut c = good.clone();
        c.maxs[1] += 1;
        assert!(c.check().is_err(), "a maximum above the true maximum");

        let mut c = good.clone();
        c.widths[0] += 1;
        assert!(c.check().is_err(), "a width wider than needed");

        let mut c = good.clone();
        c.offsets[1] += 1;
        assert!(c.check().is_err(), "a block that starts at the wrong byte");

        let mut c = good.clone();
        let last = c.data.len() - 1;
        c.data[last] = 1;
        assert!(c.check().is_err(), "padding that is not zero");

        let mut c = good.clone();
        c.data.pop();
        assert!(c.check().is_err(), "padding that is too short");
    }

    #[test]
    fn check_reports_a_bit_set_in_the_unused_part_of_a_block() {
        // Width 3, 5 rows: 15 bits in 2 bytes, so the top bit of the second byte is unused.
        let good = Column::build(&[0, 7, 1, 6, 2], 5).unwrap();
        assert_eq!(good.widths, vec![3]);
        let mut c = good.clone();
        c.data[1] |= 0x80;
        let mut values = Vec::new();
        c.decode_block(0, &mut values);
        assert_eq!(values, [0, 7, 1, 6, 2], "the stray bit is in no value");
        let err = c.check().expect_err("the stray bit should be reported");
        assert!(err.contains("rebuild"), "{err}");
    }

    #[test]
    fn check_rejects_a_minimum_too_close_to_the_top_instead_of_panicking() {
        // Deltas of up to 3 on a minimum 2 below the top do not fit in a `u64`.
        let mut c = Column::build(&[0, 3], 2).unwrap();
        c.mins[0] = u64::MAX - 2;
        c.maxs[0] = u64::MAX;
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.check()));
        assert!(matches!(r, Ok(Err(_))), "check panicked or accepted: {r:?}");
    }

    proptest! {
        #[test]
        fn any_values_round_trip(
            values in vec(prop_oneof![
                3 => 0u64..16,
                3 => 1_000_000u64..1_000_256,
                1 => any::<u64>(),
            ], 0..200),
            block_rows in 1usize..20,
        ) {
            round_trip(&values, block_rows);
        }

        #[test]
        fn retain_in_keeps_exactly_the_rows_in_range(
            values in vec(prop_oneof![
                3 => 0u64..16,
                3 => 1_000_000u64..1_000_256,
                1 => any::<u64>(),
            ], 1..200),
            block_rows in 1usize..40,
            lo in prop_oneof![0u64..20, 999_990u64..1_000_300, any::<u64>()],
            span in prop_oneof![0u64..20, 0u64..300, any::<u64>()],
            gaps in any::<u64>(),
        ) {
            let c = Column::build(&values, block_rows).unwrap();
            let hi = lo.saturating_add(span);
            for b in 0..values.len().div_ceil(block_rows) {
                let rows = b * block_rows..values.len().min((b + 1) * block_rows);
                // Every row of the block (the contiguous form), and some of them.
                let some: Vec<u32> = rows
                    .clone()
                    .filter(|r| gaps >> (r % 64) & 1 != 0)
                    .map(|r| r as u32)
                    .collect();
                for sel0 in [rows.clone().map(|r| r as u32).collect::<Vec<u32>>(), some] {
                    let want: Vec<u32> = sel0
                        .iter()
                        .copied()
                        .filter(|&r| (lo..=hi).contains(&values[r as usize]))
                        .collect();
                    let mut sel = sel0.clone();
                    c.retain_in(b, lo, hi, &mut sel);
                    prop_assert_eq!(&sel, &want, "block {} of {:?}", b, sel0);
                }
            }
        }
    }
}
