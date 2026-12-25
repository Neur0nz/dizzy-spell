//! Short fractions, worked out in full. A machine's own number cannot tell `0.3 - 0.1*3` from
//! something, and what fend is given shorter it answers sooner.

/// A fraction in its lowest terms, the lower half above 0. Nothing here gives an answer (`None`)
/// that would take more than an `i128` for a half, on the way to it either.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Exact {
    over: i128,
    under: i128,
}

impl Exact {
    pub fn new(over: i128, under: i128) -> Option<Exact> {
        let (mut a, mut b) = (over.checked_abs()?, under.checked_abs()?);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        (under != 0).then(|| Exact {
            over: over / a * under.signum(),
            under: under.abs() / a,
        })
    }

    /// (Any but `i128::MIN`, which has no opposite.)
    pub const fn from(whole: i128) -> Exact {
        Exact {
            over: whole,
            under: 1,
        }
    }

    /// `12`, `0.05` or `1.5e-3`.
    pub fn decimal(digits: &str, power: i32) -> Option<Exact> {
        let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
        let all: i128 = format!("{whole}{fraction}").parse().ok()?;
        let power = power.checked_sub(i32::try_from(fraction.len()).ok()?)?;
        let tens = 10i128.checked_pow(power.unsigned_abs())?;
        match power < 0 {
            true => Exact::new(all, tens),
            false => Exact::new(all.checked_mul(tens)?, 1),
        }
    }

    pub fn whole(self) -> Option<i128> {
        (self.under == 1).then_some(self.over)
    }

    pub fn parts(self) -> (i128, i128) {
        (self.over, self.under)
    }

    pub fn value(self) -> f64 {
        self.over as f64 / self.under as f64
    }

    /// Whether a machine's own number is all of it.
    pub fn is_short(self) -> bool {
        let odd = self.over.unsigned_abs() >> self.over.trailing_zeros().min(127);
        self.under.count_ones() == 1 && odd < 1 << 53
    }

    /// The bits of its two halves.
    pub fn bits(self) -> f64 {
        let bits = |n: i128| 128 - n.unsigned_abs().leading_zeros();
        f64::from(bits(self.over) + bits(self.under))
    }

    pub fn minus(self) -> Exact {
        Exact {
            over: -self.over,
            ..self
        }
    }

    pub fn plus(self, b: Exact) -> Option<Exact> {
        let (x, y) = (
            self.over.checked_mul(b.under)?,
            b.over.checked_mul(self.under)?,
        );
        Exact::new(x.checked_add(y)?, self.under.checked_mul(b.under)?)
    }

    pub fn times(self, b: Exact) -> Option<Exact> {
        // (Across first, so that no more than the answer has to fit.)
        let (x, y) = (
            Exact::new(self.over, b.under)?,
            Exact::new(b.over, self.under)?,
        );
        Exact::new(x.over.checked_mul(y.over)?, x.under.checked_mul(y.under)?)
    }

    pub fn divided(self, b: Exact) -> Option<Exact> {
        self.times(Exact::new(b.under, b.over)?)
    }

    pub fn power(self, by: i128) -> Option<Exact> {
        let base = match by < 0 {
            true => Exact::new(self.under, self.over)?,
            false => self,
        };
        if by == 0 {
            // (`0^0` is left to fend.)
            return (self.over != 0).then_some(Exact::from(1));
        }
        let mut by = by.unsigned_abs();
        let (mut power, mut square) = (Exact::from(1), base);
        loop {
            if by & 1 == 1 {
                power = power.times(square)?;
            }
            by >>= 1;
            if by == 0 {
                return Some(power);
            }
            square = square.times(square)?;
        }
    }

    /// The root, where that is a fraction too.
    pub fn root(self, nth: u32) -> Option<Exact> {
        let of = |n: i128| {
            let near = (n as f64).powf(1.0 / f64::from(nth)).round() as i128;
            // (A machine's own number may be off by a few hundred at 2^63.)
            let mut root = near;
            for _ in 0..4 {
                let below = root.checked_pow(nth - 1).filter(|b| *b != 0)?;
                root += (n / below - root) / i128::from(nth);
            }
            [root - 1, root, root + 1]
                .into_iter()
                .find(|r| r.checked_pow(nth) == Some(n))
        };
        let sign = match self.over < 0 {
            true if nth.is_multiple_of(2) => return None,
            true => -1,
            false => 1,
        };
        if self.over == 0 {
            return Some(self);
        }
        Exact::new(sign * of(self.over.abs())?, of(self.under)?)
    }

    pub fn floor(self) -> Exact {
        Exact::from(self.over.div_euclid(self.under))
    }

    pub fn ceil(self) -> Exact {
        self.minus().floor().minus()
    }

    /// What is left of it over whole turns of 360.
    pub fn turned(self) -> Option<Exact> {
        let all = self.under.checked_mul(360)?;
        Exact::new(self.over.rem_euclid(all), self.under)
    }

    /// The nearest whole number, of two the one further from 0.
    pub fn round(self) -> Option<Exact> {
        let half = Exact { over: 1, under: 2 };
        Some(match self.over < 0 {
            true => self.minus().plus(half)?.floor().minus(),
            false => self.plus(half)?.floor(),
        })
    }
}

/// `base ^ by mod of`, which takes no more than the numbers in it however large the power is.
pub(super) fn power_mod(base: i128, mut by: u128, of: i128) -> Option<i128> {
    // (So that no product of two is past a `u128`.)
    let of = u64::try_from(of).ok().filter(|of| *of > 0)?;
    let mut square = base.rem_euclid(of.into()) as u128;
    let of = u128::from(of);
    let mut power = 1 % of;
    while by > 0 {
        if by & 1 == 1 {
            power = power * square % of;
        }
        square = square * square % of;
        by >>= 1;
    }
    Some(power as i128)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn exact(over: i128, under: i128) -> Exact {
        Exact::new(over, under).unwrap()
    }

    #[test]
    fn what_does_not_fit_is_none() {
        let most = exact(i128::MAX, 1);
        assert_eq!(most.plus(Exact::from(1)), None);
        assert_eq!(most.times(most), None);
        assert_eq!(most.round(), None);
        assert_eq!(Exact::from(3).power(-80), exact(1, 3).power(80));
        assert_eq!(Exact::from(3).power(81), None);
        assert_eq!(Exact::from(0).power(-1), None);
        assert_eq!(Exact::from(-1).power(i128::MAX), Some(Exact::from(-1)));
        assert_eq!(Exact::from(1).divided(Exact::from(0)), None);
        assert_eq!(Exact::decimal("1.5", -3), Some(exact(3, 2000)));
        assert_eq!(Exact::decimal("1", 39), None);
        assert_eq!(Exact::decimal("1", i32::MIN), None);
        assert_eq!(Exact::new(i128::MIN, 1), None);
    }

    proptest! {
        #![proptest_config(testkit::config(500))]

        #[test]
        fn roots_and_whole_numbers(
            a in 1i128..1 << 42, b in 1i128..1 << 42, nth in 2u32..4, minus in any::<bool>()
        ) {
            let sign = if minus { -1 } else { 1 };
            let a = exact(sign * a, b);
            let power = a.power(nth.into()).unwrap();
            // (The square of what is below 0 has a root above it.)
            let sign = if nth == 2 { 1 } else { sign };
            let root = exact(sign * a.over.abs(), a.under);
            prop_assert_eq!(power.root(nth), Some(root));
            let more = power.plus(exact(sign, power.under));
            prop_assert_eq!(more.and_then(|m| m.root(nth)), None);
            let (down, up) = (a.floor(), a.ceil());
            let less = |a: Exact, b: Exact| a.plus(b.minus()).unwrap().over < 0;
            prop_assert!(!less(a, down) && less(a, down.plus(Exact::from(1)).unwrap()));
            prop_assert!(!less(up, a) && less(up.plus(Exact::from(-1)).unwrap(), a));
            let near = a.round().unwrap().plus(a.minus()).unwrap();
            prop_assert!(2 * near.over.abs() <= near.under);
        }

        #[test]
        fn powers_left_by_a_division(base in 0i128..50, by in 0u32..20, of in 1i128..1000) {
            let power = base.checked_pow(by);
            prop_assume!(power.is_some());
            prop_assert_eq!(power_mod(base, by.into(), of), power.map(|p| p % of));
        }
    }
}
