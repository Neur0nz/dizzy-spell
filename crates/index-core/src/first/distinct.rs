//! How many distinct names several chunks hold together, estimated from their name hashes
//! without merging them: a HyperLogLog sketch per chunk (Flajolet et al. 2007, with the
//! small-range correction of Heule et al. 2013), so that a merge of the chunks' names can
//! reserve the dictionary once at about its size (`Merged::bound`). Summing the chunks'
//! distinct names instead counts a name once for each chunk that holds it: twenty copies of
//! one tree reserved twenty times the dictionary.

/// Registers: 2^12, 4 KiB a sketch, a standard error of 1.04 / 64, about 1.6%.
const BITS: u32 = 12;
const REGISTERS: usize = 1 << BITS;

/// The registers of one or more chunks' name hashes.
#[derive(Clone)]
pub(super) struct Sketch {
    reg: Box<[u8; REGISTERS]>,
}

impl Sketch {
    /// The sketch of `hashes`, each name's `name_hash` (a name given twice counts once).
    pub(super) fn of(hashes: &[u32]) -> Sketch {
        let mut reg = Box::new([0u8; REGISTERS]);
        for &h in hashes {
            // `name_hash` is 32 bits: spread it over 64 (the SplitMix64 finalizer, a
            // bijection), take the register from the top bits and the rank from the rest.
            let mut x = h as u64;
            x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            x ^= x >> 31;
            let r = (x >> (64 - BITS)) as usize;
            let rank = ((x << BITS) | (1 << (BITS - 1))).leading_zeros() as u8 + 1;
            reg[r] = reg[r].max(rank);
        }
        Sketch { reg }
    }

    /// Fold `other` in: the sketch of both chunks' names together.
    pub(super) fn add(&mut self, other: &Sketch) {
        for (a, &b) in self.reg.iter_mut().zip(other.reg.iter()) {
            *a = (*a).max(b);
        }
    }

    /// About how many distinct names were given.
    pub(super) fn estimate(&self) -> f64 {
        let m = REGISTERS as f64;
        let alpha = 0.7213 / (1.0 + 1.079 / m);
        let sum: f64 = self.reg.iter().map(|&r| (-(r as f64)).exp2()).sum();
        let raw = alpha * m * m / sum;
        let zeros = self.reg.iter().filter(|&&r| r == 0).count();
        if raw <= 2.5 * m && zeros > 0 {
            // Linear counting, which is closer while many registers are empty.
            m * (m / zeros as f64).ln()
        } else {
            raw
        }
    }

    /// Bytes it holds.
    pub(super) const BYTES: usize = REGISTERS;
}

/// Relative margin added to an estimate before it is reserved: three standard errors, so that
/// a reservation is short (and grows once, as without one) about one time in a thousand.
pub(super) const MARGIN: f64 = 3.0 * 1.04 / 64.0;

#[cfg(test)]
mod tests {
    use super::*;

    fn hashes(names: impl Iterator<Item = u64>) -> Vec<u32> {
        names
            .map(|i| crate::base::name_hash(format!("IMG_{i:08}.jpg").as_bytes()))
            .collect()
    }

    #[test]
    fn estimates_within_the_margin_and_ignores_repeats() {
        for n in [0u64, 1, 10, 1000, 5000, 50_000, 400_000] {
            let mut s = Sketch::of(&hashes(0..n));
            // The same names again, in another chunk: no more distinct names.
            s.add(&Sketch::of(&hashes((0..n).rev())));
            let e = s.estimate();
            let err = (e - n as f64).abs() / (n as f64).max(1.0);
            assert!(err <= MARGIN, "{n} names estimated as {e}");
        }
        // Disjoint chunks add up.
        let mut s = Sketch::of(&hashes(0..100_000));
        s.add(&Sketch::of(&hashes(100_000..300_000)));
        let e = s.estimate();
        assert!((e - 300_000.0).abs() / 300_000.0 <= MARGIN, "{e}");
    }
}
