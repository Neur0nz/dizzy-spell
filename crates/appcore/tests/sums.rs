//! The answers to sums typed in the query, held to arithmetic done another way, and to the law of
//! the fuzz target `sums`, which includes this file: whatever is typed, an answer or a reason
//! comes back, and what it says can be read and copied.

use std::time::Duration;

use appcore::sums::{self, Answer};

/// The answer in the time that the window gives it, or twice that: beside other tests one may
/// still take longer, so that [`TOO_MUCH`] says nothing of the text.
fn soon(text: &str) -> Result<Answer, String> {
    sums::forced_within(text, Duration::from_millis(50))
}
const TOO_MUCH: &str = "That is too much to work out here.";

/// Parts of sums, for inputs that get past the reading of the text.
#[rustfmt::skip]
const PARTS: &[&str] = &[
    "0", "1", "2", "3", "7", "10", "12", "64", "99", "999", "12345", "99999", "0.5", ".5", "1.05",
    "0.3333", "1.0001", "1,234", "3/8", "1 1/2", "1e9", "1e30", "1e300", "1e999", "1e-9", "1e-30",
    "1e-300", "0xff", "0b101", "0x", "123456789012345678901234567890", "0.1234", " ", " ",
    "+", "+", "-", "-", "*", "*", "/", "/", "^", "^", "^", "%", "!", "(", "(", "(", ")", ")", ")",
    "**", "×", "÷", "−", "²", "√", "°", "'", "\"", " mod ", " of ", " off ", " choose ",
    " permute ", "sqrt", "cbrt", "abs", "floor", "ceil", "round", "sin", "cos", "tan", "asin",
    "acos", "atan", "sinh", "cosh", "tanh", "asinh", "acosh", "atanh", "ln", "log", "log2", "exp",
    "fib", "pi", "tau", "e", "phi", " to ", " in ", "kg", "lb", " km", "m", "h", "s^-1", " deg",
    "°C", "GB", "MiB", " light year", " ft ", "hex", "base 7", "roman", "fraction", "float",
    "exact", "2 dp", "20 sf", "i", "d6", "roll ", "today", " + 3 weeks", "2024-02-30", "USD",
    "\u{202e}", "\0", "x",
];

/// The entry point of the fuzz target: after an even first byte the others are the text itself,
/// after an odd one they are parts of sums.
pub fn fuzz_one(data: &[u8]) {
    let Some((kind, data)) = data.split_first() else {
        return;
    };
    let part = |b: &u8| PARTS[usize::from(*b) % PARTS.len()];
    match kind % 2 {
        0 => holds(&String::from_utf8_lossy(data)),
        _ => holds(&data.iter().map(part).collect::<String>()),
    }
}

fn holds(text: &str) {
    let told = soon(text);
    if let Some(clear) = sums::clear(text) {
        // (Dice come out otherwise each time, and a day may end between the two.)
        let late = matches!(&told, Err(why) if why == TOO_MUCH);
        if !clear.rolled && !text.contains("da") && !late {
            assert_eq!(Ok(clear), told, "{text:?}");
        }
    }
    let answer = match told {
        Ok(answer) => answer,
        Err(why) => return assert!(why.ends_with('.'), "{text:?}: {why}"),
    };
    let (shown, copied) = (&answer.shown, &answer.copied);
    assert!(!copied.is_empty() && copied.len() <= 2_100, "{text:?}");
    assert!(!shown.contains(char::is_control), "{text:?}: {shown:?}");
    let plain = |s: &str| s.trim_start_matches("≈ ").replace(',', "");
    assert_eq!(plain(shown), plain(copied), "{text:?}");
    // A number that was copied is the same number typed.
    let decimals = copied.split_once('.').map_or(0, |(_, d)| d.len());
    let number = copied
        .bytes()
        .all(|b| matches!(b, b'0'..=b'9' | b'.' | b'-'));
    let in_ten = !text.contains("hex") && !text.contains("base");
    if number && in_ten && decimals <= 10 && copied.len() <= 190 {
        match soon(copied) {
            Err(why) if why == TOO_MUCH => {}
            again => assert_eq!(again.map(|a| a.copied).as_ref(), Ok(copied), "{text:?}"),
        }
    }
}

#[cfg(test)]
mod laws {
    use super::*;
    use proptest::prelude::*;

    /// The answer, in time enough beside other tests.
    fn forced(text: &str) -> Result<Answer, String> {
        sums::forced_within(text, Duration::from_secs(5))
    }

    #[test]
    fn saved_fuzz_inputs_still_pass() {
        testkit::replay_bytes("sums", fuzz_one);
    }

    #[derive(Clone, Debug)]
    enum Sum {
        /// So many hundredths.
        Number(u32),
        Minus(Box<Sum>),
        /// The sign is one of `+-*/`.
        Two(Box<Sum>, char, Box<Sum>),
        /// Added to or taken from what is before it: `350 + 20%`.
        Percent(Box<Sum>, char, u32),
        Power(Box<Sum>, u32),
        /// `floor`, `ceil` or `round`, which takes a half away from 0.
        Whole(&'static str, Box<Sum>),
    }

    fn sum() -> impl Strategy<Value = Sum> {
        let number = prop_oneof![
            (0u32..200).prop_map(|n| Sum::Number(n * 100)),
            (0u32..100_000).prop_map(Sum::Number),
        ];
        number.prop_recursive(4, 12, 2, |sum| {
            let part = sum.prop_map(Box::new);
            let sign = prop::sample::select(vec!['+', '-', '*', '/']);
            let whole = prop::sample::select(vec!["floor", "ceil", "round"]);
            let adds = prop::sample::select(vec!['+', '-']);
            prop_oneof![
                4 => (part.clone(), sign, part.clone()).prop_map(|(a, s, b)| Sum::Two(a, s, b)),
                1 => part.clone().prop_map(Sum::Minus),
                1 => (part.clone(), adds, 0u32..200).prop_map(|(a, s, p)| Sum::Percent(a, s, p)),
                1 => (whole, part.clone()).prop_map(|(name, a)| Sum::Whole(name, a)),
                1 => (part, 0u32..4).prop_map(|(a, n)| Sum::Power(a, n)),
            ]
        })
    }

    /// A fraction in its lowest terms, the lower half above 0.
    type Exact = (i128, i128);

    /// `None` for what is divided by 0, or too long for this.
    fn fraction(n: Option<i128>, d: Option<i128>) -> Option<Exact> {
        let (n, d) = (n?, d?);
        let (mut a, mut b) = (n.checked_abs()?, d.checked_abs()?);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        (d != 0).then(|| (n / a * d.signum(), d.abs() / a))
    }

    fn two((a, b): Exact, sign: char, (c, d): Exact) -> Option<Exact> {
        let (ad, cb) = (a.checked_mul(d), c.checked_mul(b));
        match sign {
            '+' => fraction(ad?.checked_add(cb?), b.checked_mul(d)),
            '-' => fraction(ad?.checked_sub(cb?), b.checked_mul(d)),
            '*' => fraction(a.checked_mul(c), b.checked_mul(d)),
            _ => fraction(ad, b.checked_mul(c)),
        }
    }

    fn exact(sum: &Sum) -> Option<Exact> {
        match sum {
            Sum::Number(n) => fraction(Some((*n).into()), Some(100)),
            Sum::Minus(a) => exact(a).map(|(a, b)| (-a, b)),
            Sum::Two(a, sign, b) => two(exact(a)?, *sign, exact(b)?),
            Sum::Percent(a, sign, p) => {
                let part = two((1, 1), *sign, ((*p).into(), 100))?;
                two(exact(a)?, '*', part)
            }
            Sum::Whole(name, a) => {
                let (a, b) = exact(a)?;
                let whole = match *name {
                    "floor" => a.div_euclid(b),
                    "ceil" => -(-a).div_euclid(b),
                    _ => a.signum() * (2 * a.abs() + b).div_euclid(2 * b),
                };
                Some((whole, 1))
            }
            Sum::Power(a, n) => {
                let a = exact(a)?;
                // (Nothing to the power of nothing is no number.)
                (*n > 0 || a.0 != 0).then_some(())?;
                (0..*n).try_fold((1, 1), |power, _| two(power, '*', a))
            }
        }
    }

    /// The sum as someone types it, with no bracket that is not needed, and how tightly it binds.
    fn typed(sum: &Sum) -> (String, u8) {
        let at_least = |sum: &Sum, tight: u8| match typed(sum) {
            (text, binds) if binds >= tight => text,
            (text, _) => format!("({text})"),
        };
        match sum {
            Sum::Number(n) if n % 100 == 0 => ((n / 100).to_string(), 4),
            Sum::Number(n) => (format!("{}.{:02}", n / 100, n % 100), 4),
            Sum::Minus(a) => (format!("-{}", at_least(a, 2)), 2),
            Sum::Two(a, sign @ ('+' | '-'), b) => {
                let text = format!("{} {sign} {}", at_least(a, 0), at_least(b, 1));
                (text, 0)
            }
            Sum::Two(a, sign, b) => {
                let text = format!("{} {sign} {}", at_least(a, 1), at_least(b, 2));
                (text, 1)
            }
            Sum::Percent(a, sign, p) => (format!("{} {sign} {p}%", at_least(a, 0)), 0),
            Sum::Whole(name, a) => (format!("{name}({})", typed(a).0), 4),
            Sum::Power(a, n) => (format!("{}^{n}", at_least(a, 4)), 3),
        }
    }

    /// A number with ten decimals at most, half of the last one up; and whether that is all of it.
    fn decimals((n, d): Exact) -> Option<(String, bool)> {
        let scale = 10i128.pow(10);
        let n = n.checked_mul(scale)?;
        let (whole, left) = (n.abs() / d, n.abs() % d);
        let whole = whole + i128::from(left.checked_mul(2)? >= d);
        let text = format!("{}.{:010}", whole / scale, whole % scale);
        let text = text.trim_end_matches('0').trim_end_matches('.');
        let sign = if n < 0 && whole != 0 { "-" } else { "" };
        Some((format!("{sign}{text}"), left == 0))
    }

    type Function = (&'static str, fn(f64) -> f64);

    /// A function or a power of some numbers, and a machine's own answer.
    fn function() -> impl Strategy<Value = (String, f64)> {
        let functions: Vec<Function> = vec![
            ("sqrt", f64::sqrt),
            ("cbrt", f64::cbrt),
            ("sin", f64::sin),
            ("cos", f64::cos),
            ("atan", f64::atan),
            ("sinh", f64::sinh),
            ("tanh", f64::tanh),
            ("asinh", f64::asinh),
            ("ln", f64::ln),
            ("log", f64::log10),
            ("log2", f64::log2),
            ("exp", f64::exp),
        ];
        // With so many decimals, as typed.
        let number = || {
            let number = (1u32..100_000, 0usize..6);
            number.prop_map(|(n, d)| format!("{:.d$}", f64::from(n) / 10f64.powi(d as i32)))
        };
        let value = |text: &str| text.parse::<f64>().unwrap();
        prop_oneof![
            (prop::sample::select(functions), number())
                .prop_map(move |((name, f), n)| (format!("{name}({n})"), f(value(&n)))),
            (number(), number(), any::<bool>()).prop_map(move |(a, b, less)| {
                let b = if less { format!("-{b}") } else { b };
                (format!("{a}^{b}"), value(&a).powf(value(&b)))
            }),
        ]
    }

    proptest! {
        #![proptest_config(testkit::config(2_000))]

        #[test]
        fn sums_are_what_exact_arithmetic_says(sum in sum()) {
            let (text, _) = typed(&sum);
            let Some((exact, (decimals, all))) = exact(&sum).and_then(|e| Some((e, decimals(e)?)))
            else {
                return Ok(());
            };
            // (One smaller than a millionth is written with a power of ten.)
            prop_assume!(all || exact.0.abs() > exact.1 / 100_000);
            let answer = forced(&text);
            let answer = answer.map_err(|e| TestCaseError::fail(format!("{text}: {e}")))?;
            let about = answer.shown.starts_with('≈');
            // (Up to twelve decimals are shown where they are all there are.)
            if all || about {
                prop_assert_eq!((&answer.copied, about), (&decimals, !all), "{}", text);
            }
        }

        #[test]
        fn functions_are_what_a_machine_says((text, value) in function()) {
            let answer = match forced(&text) {
                Ok(answer) => answer.copied,
                // Only what is past a machine's own numbers may be too much.
                Err(why) => {
                    let past = !(1e-300..1e300).contains(&value.abs());
                    prop_assert!(past, "{}: {}", text, why);
                    return Ok(());
                }
            };
            prop_assume!(value.is_normal());
            let said: f64 = answer.parse().unwrap();
            let decimals = if answer.contains('e') { 0.0 } else { 5.1e-11 };
            // (Of a power of ten thousands ten digits are right, and no more are shown.)
            let off = (value.abs() * 1e-9).max(decimals);
            prop_assert!((said - value).abs() <= off, "{}: {} and not {}", text, answer, value);
        }

    }

    proptest! {
        // (Some of these take all of their time; the fuzz target tries far more.)
        #![proptest_config(testkit::config(500))]

        #[test]
        fn whatever_is_typed_has_an_answer_or_a_reason(
            data in proptest::collection::vec(any::<u8>(), 0..14)
        ) {
            fuzz_one(&data);
        }
    }
}
