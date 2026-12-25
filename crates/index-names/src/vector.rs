//! The one primitive the scan needs from a CPU: compare 64 bytes against a value.
//!
//! The scan is written once, generic over `Vector`. `Scalar` is the plain definition; every other
//! implementation must return exactly what `Scalar` returns.

pub(crate) trait Vector {
    /// Bit `i` of the result is set when `(p[i] | or) == val`, for `i` in `0..64`.
    ///
    /// # Safety
    /// `p` must be readable for 64 bytes, and the CPU must support the implementation.
    unsafe fn eq_mask(p: *const u8, or: u8, val: u8) -> u64;
}

/// Ask the CPU to bring `x` into its caches ahead of a read, for loops that look up memory
/// far larger than the caches at places known in advance. It changes nothing, and does
/// nothing where there is no instruction for it (or under Miri).
#[inline(always)]
pub fn prefetch<T>(x: &T) {
    #[cfg(all(target_arch = "x86_64", not(miri)))]
    // SAFETY: SSE is part of every x86_64 target, and a prefetch reads nothing the program
    // sees and never faults; `x` is a valid reference besides.
    unsafe {
        use std::arch::x86_64::{_mm_prefetch, _MM_HINT_T0};
        _mm_prefetch::<_MM_HINT_T0>((x as *const T).cast());
    }
    #[cfg(not(all(target_arch = "x86_64", not(miri))))]
    let _ = x;
}

pub(crate) struct Scalar;

impl Vector for Scalar {
    #[inline(always)]
    unsafe fn eq_mask(p: *const u8, or: u8, val: u8) -> u64 {
        let mut m = 0u64;
        for i in 0..64 {
            m |= (((*p.add(i) | or) == val) as u64) << i;
        }
        m
    }
}

#[cfg(target_arch = "x86_64")]
pub(crate) struct Avx2;

#[cfg(target_arch = "x86_64")]
impl Vector for Avx2 {
    #[inline(always)]
    unsafe fn eq_mask(p: *const u8, or: u8, val: u8) -> u64 {
        use std::arch::x86_64::*;
        let o = _mm256_set1_epi8(or as i8);
        let v = _mm256_set1_epi8(val as i8);
        let a = _mm256_loadu_si256(p as *const __m256i);
        let b = _mm256_loadu_si256(p.add(32) as *const __m256i);
        let ma = _mm256_movemask_epi8(_mm256_cmpeq_epi8(_mm256_or_si256(a, o), v)) as u32 as u64;
        let mb = _mm256_movemask_epi8(_mm256_cmpeq_epi8(_mm256_or_si256(b, o), v)) as u32 as u64;
        ma | (mb << 32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_marks_matching_bytes() {
        let mut buf = [b'x'; 64];
        buf[0] = b'a';
        buf[5] = b'A';
        buf[63] = b'a';
        let exact = unsafe { Scalar::eq_mask(buf.as_ptr(), 0, b'a') };
        assert_eq!(exact, 1 | (1 << 63));
        let folded = unsafe { Scalar::eq_mask(buf.as_ptr(), 0x20, b'a') };
        assert_eq!(folded, 1 | (1 << 5) | (1 << 63));
        let zero = [0u8; 64];
        assert_eq!(unsafe { Scalar::eq_mask(zero.as_ptr(), 0, 0) }, u64::MAX);
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn avx2_mask(p: *const u8, or: u8, val: u8) -> u64 {
        Avx2::eq_mask(p, or, val)
    }

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn avx2_equals_scalar_on_every_byte_value_and_position() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        // a buffer whose 64-byte windows cover every byte value at varying positions
        let buf: Vec<u8> = (0..1024u32)
            .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
            .collect();
        for start in 0..(buf.len() - 64) {
            let p = unsafe { buf.as_ptr().add(start) };
            for &(or, val) in &[
                (0u8, 0u8),
                (0, b'a'),
                (0x20, b'a'),
                (0x20, b'z'),
                (0, 0xFF),
                (0, b'.'),
            ] {
                let s = unsafe { Scalar::eq_mask(p, or, val) };
                let a = unsafe { avx2_mask(p, or, val) };
                assert_eq!(s, a, "start {start} or {or} val {val}");
            }
        }
    }
}
