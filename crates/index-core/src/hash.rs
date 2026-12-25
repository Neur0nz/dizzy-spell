//! XXH64, the checksum of every section and log record. Fast enough to check a whole file as it
//! is read, and strong enough that a torn or damaged write is caught. It does not defend against
//! a file made to pass; that is what validation after it is for.

const P1: u64 = 0x9E37_79B1_85EB_CA87;
const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const P3: u64 = 0x1656_67B1_9E37_79F9;
const P4: u64 = 0x85EB_CA77_C2B2_AE63;
const P5: u64 = 0x27D4_EB2F_1656_67C5;

#[inline(always)]
fn read64(b: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(b[i..i + 8].try_into().expect("8 bytes"))
}

#[inline(always)]
fn read32(b: &[u8], i: usize) -> u64 {
    u32::from_le_bytes(b[i..i + 4].try_into().expect("4 bytes")) as u64
}

#[inline(always)]
fn round(acc: u64, input: u64) -> u64 {
    acc.wrapping_add(input.wrapping_mul(P2))
        .rotate_left(31)
        .wrapping_mul(P1)
}

#[inline(always)]
fn merge(acc: u64, v: u64) -> u64 {
    (acc ^ round(0, v)).wrapping_mul(P1).wrapping_add(P4)
}

/// XXH64 of `data` with seed 0.
pub(crate) fn xxh64(data: &[u8]) -> u64 {
    xxh64_seeded(data, 0)
}

/// XXH64 of `data` with `seed`.
pub(crate) fn xxh64_seeded(data: &[u8], seed: u64) -> u64 {
    let (stripes, tail) = data.as_chunks::<32>();
    let mut v = lanes(seed);
    for s in stripes {
        stripe(&mut v, s);
    }
    finish(v, seed, data.len() as u64, tail)
}

/// The four lanes before any input.
#[inline(always)]
fn lanes(seed: u64) -> [u64; 4] {
    [
        seed.wrapping_add(P1).wrapping_add(P2),
        seed.wrapping_add(P2),
        seed,
        seed.wrapping_sub(P1),
    ]
}

#[inline(always)]
fn stripe(v: &mut [u64; 4], b: &[u8; 32]) {
    v[0] = round(v[0], read64(b, 0));
    v[1] = round(v[1], read64(b, 8));
    v[2] = round(v[2], read64(b, 16));
    v[3] = round(v[3], read64(b, 24));
}

/// The hash of `len` bytes from the lanes after their whole stripes and the `tail` after those.
fn finish(v: [u64; 4], seed: u64, len: u64, tail: &[u8]) -> u64 {
    let mut h = if len >= 32 {
        let joined = v[0]
            .rotate_left(1)
            .wrapping_add(v[1].rotate_left(7))
            .wrapping_add(v[2].rotate_left(12))
            .wrapping_add(v[3].rotate_left(18));
        v.into_iter().fold(joined, merge)
    } else {
        seed.wrapping_add(P5)
    };
    h = h.wrapping_add(len);
    let mut i = 0;
    while i + 8 <= tail.len() {
        h ^= round(0, read64(tail, i));
        h = h.rotate_left(27).wrapping_mul(P1).wrapping_add(P4);
        i += 8;
    }
    if i + 4 <= tail.len() {
        h ^= read32(tail, i).wrapping_mul(P1);
        h = h.rotate_left(23).wrapping_mul(P2).wrapping_add(P3);
        i += 4;
    }
    for &b in &tail[i..] {
        h ^= (b as u64).wrapping_mul(P5);
        h = h.rotate_left(11).wrapping_mul(P1);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(P2);
    h ^= h >> 29;
    h = h.wrapping_mul(P3);
    h ^ h >> 32
}

/// XXH64 over data handed in pieces: the same value as `xxh64_seeded` of the pieces joined,
/// for a section written as it is produced.
pub(crate) struct Xxh64 {
    v: [u64; 4],
    seed: u64,
    len: u64,
    /// Bytes not yet a whole 32-byte stripe.
    tail: [u8; 32],
    held: usize,
}

impl Xxh64 {
    pub(crate) fn new(seed: u64) -> Xxh64 {
        Xxh64 {
            v: lanes(seed),
            seed,
            len: 0,
            tail: [0; 32],
            held: 0,
        }
    }

    pub(crate) fn update(&mut self, mut data: &[u8]) {
        self.len += data.len() as u64;
        if self.held > 0 {
            let take = (32 - self.held).min(data.len());
            self.tail[self.held..self.held + take].copy_from_slice(&data[..take]);
            self.held += take;
            data = &data[take..];
            if self.held < 32 {
                return;
            }
            let t = self.tail;
            stripe(&mut self.v, &t);
            self.held = 0;
        }
        let (stripes, rest) = data.as_chunks::<32>();
        let mut v = self.v;
        for s in stripes {
            stripe(&mut v, s);
        }
        self.v = v;
        self.tail[..rest.len()].copy_from_slice(rest);
        self.held = rest.len();
    }

    pub(crate) fn finish(&self) -> u64 {
        finish(self.v, self.seed, self.len, &self.tail[..self.held])
    }
}

/// The seed of data page `page`'s checksum in a file with `nonce`: a page moved to another
/// place, or taken from another file, fails.
#[inline]
pub(crate) fn page_seed(nonce: u64, page: u64) -> u64 {
    nonce ^ (page + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

#[cfg(test)]
mod tests {
    use super::{xxh64, xxh64_seeded, Xxh64};

    #[test]
    fn pieces_hash_as_the_whole() {
        let data: Vec<u8> = (0..300u32).map(|i| (i * 31 % 251) as u8).collect();
        for len in [0, 1, 3, 4, 7, 8, 31, 32, 33, 63, 64, 65, 100, 300] {
            let d = &data[..len];
            for cut in [1, 2, 5, 13, 32, 33, 64, 1000] {
                let mut h = Xxh64::new(7);
                for c in d.chunks(cut) {
                    h.update(c);
                }
                assert_eq!(h.finish(), xxh64_seeded(d, 7), "len {len} cut {cut}");
            }
        }
        assert_eq!(Xxh64::new(0).finish(), xxh64(&[]));
    }

    #[test]
    fn known_values() {
        // Reference values of XXH64 with seed 0.
        assert_eq!(xxh64(b""), 0xEF46_DB37_51D8_E999);
        assert_eq!(xxh64(b"a"), 0xD24E_C4F1_A98C_6E5B);
        assert_eq!(xxh64(b"abc"), 0x44BC_2CF5_AD77_0999);
        assert_eq!(
            xxh64(b"Nobody inspects the spammish repetition"),
            0xFBCE_A83C_8A37_8BF1
        );
    }

    #[test]
    fn known_seeded_values() {
        // Reference values of XXH64 with a seed (xxhsum's test vectors).
        assert_eq!(xxh64_seeded(b"", 1), 0xD5AF_BA13_36A3_BE4B);
        assert_eq!(xxh64_seeded(b"abc", 0), xxh64(b"abc"));
        let long: Vec<u8> = (0..100u32).map(|i| i as u8).collect();
        assert_ne!(xxh64_seeded(&long, 1), xxh64_seeded(&long, 2));
    }

    #[test]
    fn every_length_and_one_flipped_bit_differ() {
        let data: Vec<u8> = (0..200u32).map(|i| (i * 31 % 251) as u8).collect();
        for n in 0..data.len() {
            let h = xxh64(&data[..n]);
            if n > 0 {
                let mut d = data[..n].to_vec();
                d[n / 2] ^= 1;
                assert_ne!(h, xxh64(&d), "length {n}");
            }
        }
    }
}
