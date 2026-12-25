//! What people write as a sum, put into words that `fend` takes the same way. It has rules of its
//! own for what no bracket settles: `100 / 20%` is 5% to it, `100 km / 2 h` is "50 km h", `sin 30°`
//! the sine of 30 radians called degrees, a small `mb` a thousandth of a bit. So the sum is read
//! here, by the rules of a pocket calculator and a shop, and handed over with every quantity and
//! percentage in brackets. fend gets only what is written here, never the text itself.
//!
//! ```text
//! sum     = term (("+" | "-") term)*              350 + 20% is 420
//! term    = power (("*" | "/" | mod | of | off | nothing) power)*
//! power   = "-" power | postfix ("^" power)?
//! postfix = atom ("!" | "%")*
//! atom    = "(" sum ")" unit? | function argument | constant unit? | quantity | unit
//! ```

use std::f64::consts::{E, LOG2_E, PI, TAU};
use std::time::Instant;

use super::exact::{power_mod, Exact};

/// The most bits of a number in the sum, its two halves together as a fraction. fend works with
/// whole fractions of any length, and heeds no time as it compares two: `1e-99999` took it half a
/// second after it was told to stop, and `99^99^-99999` over eight. Of this length it takes 35 ms.
const LARGEST: f64 = 80_000.0;
/// The same of a number that a machine's own is near enough to.
const LARGEST_KNOWN: f64 = 40_000.0;
/// The most bits of a power that is worked out in full though a machine's own number holds it.
/// Asked for all its digits fend takes up to 10 ms.
const LARGEST_POWER: f64 = 30_000.0;
/// And those that take it no time at all.
const SMALL_POWER: f64 = 2_000.0;
/// What a machine's own numbers are off by, of their size, after a step.
const OFF: f64 = 1.2e-16;
/// What is off by less than this from a whole number, or from nothing, is meant to be that.
const NOISE: f64 = 1e-9;
/// The number from which whole ones are no longer all there.
const WHOLE_MOST: f64 = 9_007_199_254_740_992.0;
/// The highest root that is worked out in full (it takes steps of that many products); the others
/// are left to a machine's own numbers.
const ROOT_MOST: u32 = 100;
/// The factors written out for `10000 choose 2`, for which fend would work out 10000!.
const CHOSEN_MOST: f64 = 20.0;
/// And those worked out here, beside fend.
const WAYS_MOST: f64 = 1_000.0;

/// The deepest the brackets of a sum nest: it is read by recursion, here and by fend.
const DEEPEST: usize = 64;
/// The most digits that may be asked for.
const DIGITS_MOST: usize = 20;

/// The functions there are.
pub(super) const FUNCTIONS: [&str; 24] = [
    "sqrt", "cbrt", "abs", "floor", "ceil", "round", "sin", "cos", "tan", "asin", "acos", "atan",
    "sinh", "cosh", "tanh", "asinh", "acosh", "atanh", "ln", "log", "log2", "log10", "exp", "fib",
];
/// Those of an angle, which is in radians when it does not say.
pub(super) const OF_ANGLES: [&str; 3] = ["sin", "cos", "tan"];
const LOGARITHMS: [&str; 4] = ["ln", "log", "log2", "log10"];
/// Those that give a whole number.
const TO_WHOLES: [&str; 3] = ["floor", "ceil", "round"];
/// Those that tell an angle, in radians.
const TO_ANGLES: [&str; 3] = ["asin", "acos", "atan"];
pub(super) const DEGREES: [&str; 4] = ["°", "deg", "degree", "degrees"];
const CONSTANTS: [&str; 5] = ["pi", "π", "tau", "e", "phi"];
/// Words between a value and what to turn it into.
pub(super) const INTO: [&str; 4] = ["to", "in", "as", "into"];
/// Words that are operators between two numbers.
pub(super) const WORDS: [&str; 5] = ["mod", "choose", "permute", "nCr", "nPr"];
/// Those that choose some out of many, and fend's words for them.
const CHOICES: [(&str, &str); 4] = [
    ("choose", "choose"),
    ("nCr", "choose"),
    ("permute", "permute"),
    ("nPr", "permute"),
];
/// The ways to write a number whose digits are not grouped by thousands.
const BASES: [&str; 11] = [
    "hex",
    "hexadecimal",
    "bin",
    "binary",
    "oct",
    "octal",
    "base",
    "ternary",
    "senary",
    "seximal",
    "roman",
];
/// The others.
const WRITTEN: [&str; 5] = [
    "fraction",
    "mixed_fraction",
    "improper_fraction",
    "float",
    "exact",
];
/// Lengths whose square and cube are written `m2` and `m3`.
const LENGTHS: [&str; 9] = ["mm", "cm", "dm", "m", "km", "in", "ft", "yd", "mi"];

pub(super) fn is(word: &str, all: &[&str]) -> bool {
    all.iter().any(|w| word.eq_ignore_ascii_case(w))
}

/// A sum as fend takes it.
#[derive(Debug, PartialEq)]
pub(super) struct Read {
    pub text: String,
    /// The functions in it that are of a unit, each with what it is of.
    pub calls: Vec<String>,
    /// It has a number too long to work with.
    pub too_much: bool,
    /// It has a root or a function of what has none.
    pub unreal: bool,
    /// Its answer is not exact, though fend may say so.
    pub about: bool,
    /// The first digits of the answer that are right, where not all are.
    pub sure: Option<usize>,
    /// How many digits of the answer are asked for.
    pub digits: Option<Digits>,
    /// What to say beside the answer: how an angle was read.
    pub note: Option<&'static str>,
    /// Its answer may be in another base than ten.
    pub in_a_base: bool,
    /// It asks for a way to write the number, such as a fraction, which is left as it comes.
    pub written: bool,
    /// It adds up what is not exact, such as roots, and there is no telling here how far off it is:
    /// of `sqrt(2 m^2)^2 - 2 m^2` only their last digits may be left, and it is 0.
    pub leaves_noise: bool,
}

/// How a number is rounded: to so many decimals, or so many digits that say something.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Digits {
    Decimals(usize),
    Significant(usize),
}

/// `text` as fend takes it; `None` when it is no whole sum.
///
/// (What has a unit to the power of what has none only when it is worked out, such as
/// `2^(6 h / 2 h)`, is asked of fend on the way, `until` when there is time.)
pub(super) fn read(text: &str, until: Instant) -> Option<Read> {
    let tokens = tokens(text)?;
    let words = || tokens.iter().filter_map(|t| t.word());
    // fend's hertz are radians a second beside rpm.
    if words().any(|w| is(w, &["rpm"])) && words().any(|w| is(w, &["hz"])) {
        return None;
    }
    // Times of the day, not picometres.
    let day = |w: &str| is(w, &["am", "pm"]);
    if words().any(day) && !words().any(|w| is(w, &INTO)) {
        return None;
    }
    // A unit or a function alone is no sum.
    if let [Token { kind: Word(w), .. }] = &tokens[..] {
        if !is(w, &CONSTANTS) {
            return None;
        }
    }
    let mut reader = Reader {
        temperatures: temperatures(&tokens),
        tokens: &tokens,
        until,
        at: 0,
        depth: 0,
        radians: false,
        leaves_noise: false,
        too_much: false,
        unreal: false,
        calls: Vec::new(),
        digits: None,
    };
    let sum = reader.sum()?;
    reader.too_much |= !sum.fits();
    let pi = |t: &Token| matches!(t.word(), Some(w) if is(w, &["pi", "π", "tau"]));
    // What is nearly nothing beside what it came from is nothing; but not where that says little.
    if sum.inexact && sum.sized() && sum.sure() == 0 && sum.off > NOISE {
        reader.too_much = true;
    }
    let sure = match sum.inexact {
        true => Some(sum.sure()),
        // fend knows 37 digits of it.
        false => tokens.iter().any(pi).then_some(30),
    };
    let known = sum.sized() && sum.sure() > 0;
    // A machine's own number is as good, and fend may take 25 ms and more to write a fraction of
    // thousands of digits. (What is short it may know to be whole after all: `sin(pi/2)`.)
    let long = sum.here || sum.size > SMALL_POWER;
    let sum = match sum.inexact && sum.known() && !sum.unit && long {
        true => Piece {
            percent: sum.percent,
            ..Piece::about(sum.value, sum.off)
        },
        false => sum,
    };
    let mut text = sum.text;
    if sum.percent && reader.at == tokens.len() {
        text = format!("({text}) to %");
    }
    let mut turned = false;
    while reader.word().is_some_and(|w| is(w, &INTO)) {
        reader.at += 1;
        if let Some(target) = reader.target()? {
            text = format!("{text} to {target}");
        }
        turned = true;
    }
    if reader.at < tokens.len() || nesting(&text) > DEEPEST {
        return None;
    }
    let tells_angle = !turned && tokens[0].word().is_some_and(|w| is(w, &TO_ANGLES));
    let note = match () {
        () if reader.radians => Some("in radians; write 30° for degrees"),
        () if tells_angle => Some("in radians; add “to degrees” for degrees"),
        () => None,
    };
    let based = |t: &Token| match &t.kind {
        Number(n) => n.starts_with("0x") || n.starts_with("0b") || n.starts_with("0o"),
        Word(w) => is(w, &BASES),
        Sign(_) => false,
    };
    Some(Read {
        text,
        note,
        in_a_base: tokens.iter().any(based),
        written: words().any(|w| is(w, &WRITTEN)),
        leaves_noise: reader.leaves_noise && !known,
        too_much: reader.too_much,
        unreal: reader.unreal,
        about: sum.here,
        sure,
        calls: reader.calls,
        digits: reader.digits,
    })
}

fn nesting(text: &str) -> usize {
    let (mut now, mut most) = (0usize, 0);
    for c in text.bytes() {
        match c {
            b'(' => now += 1,
            b')' => now = now.saturating_sub(1),
            _ => {}
        }
        most = most.max(now);
    }
    most
}

// The words and signs of it.

#[derive(Debug)]
enum Kind {
    Number(String),
    Word(String),
    Sign(char),
}
use Kind::{Number, Sign, Word};

#[derive(Debug)]
struct Token {
    kind: Kind,
    /// Whether a space stands before it.
    spaced: bool,
}

impl Token {
    fn word(&self) -> Option<&str> {
        match &self.kind {
            Word(w) => Some(w),
            _ => None,
        }
    }
}

/// The numbers, words and signs of `text`; `None` when anything else is in it.
fn tokens(text: &str) -> Option<Vec<Token>> {
    let mut out: Vec<Token> = Vec::new();
    let mut rest = text;
    loop {
        let trimmed = rest.trim_start();
        let spaced = trimmed.len() < rest.len();
        rest = trimmed;
        let Some(c) = rest.chars().next() else {
            return Some(out);
        };
        let next = rest[c.len_utf8()..].chars().next();
        let after_number = !spaced && matches!(out.last(), Some(t) if matches!(t.kind, Number(_)));
        let mut push = |kind| out.push(Token { kind, spaced });
        let mut taken = c.len_utf8();
        match c {
            '0'..='9' | '.' => {
                // `1.2.3` is a version.
                if after_number {
                    return None;
                }
                let (number, len) = number(rest)?;
                push(Number(number));
                taken = len;
            }
            // `3x4`.
            'x' | 'X' if after_number && next.is_some_and(|n| n.is_ascii_digit()) => {
                push(Sign('*'))
            }
            '*' if next == Some('*') => {
                push(Sign('^'));
                taken = 2;
            }
            '+' | '-' | '*' | '/' | '^' | '(' | ')' | '%' | '!' => push(Sign(c)),
            '−' => push(Sign('-')),
            '×' | '·' => push(Sign('*')),
            '÷' => push(Sign('/')),
            '√' => push(Word("sqrt".into())),
            '²' | '³' => {
                push(Sign('^'));
                push(Number(if c == '²' { "2" } else { "3" }.into()));
            }
            '\'' | '′' if after_number => push(Word("'".into())),
            '"' | '″' if after_number => push(Word("\"".into())),
            c if c == '°' || c.is_alphabetic() => {
                let more = |c: char| c.is_alphanumeric() && !matches!(c, '²' | '³');
                let end = rest[taken..].find(|c| !more(c));
                taken = end.map_or(rest.len(), |end| taken + end);
                // `1h30m` has two units; `log10` and `m2` are one word.
                if let Some(at) = rest[..taken].find(|c: char| c.is_ascii_digit()) {
                    if rest[at..taken].contains(char::is_alphabetic) {
                        taken = at;
                    }
                }
                match &rest[..taken] {
                    // (Never what is left of a division, as `%` may be.)
                    w if w.eq_ignore_ascii_case("percent") => out.push(Token {
                        kind: Sign('%'),
                        spaced: false,
                    }),
                    w => push(Word(w.into())),
                }
            }
            _ => return None,
        }
        rest = &rest[taken..];
    }
}

/// The number that `text` starts with, without its commas, and how much of the text it is.
fn number(text: &str) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let digit = |i: usize| bytes.get(i).is_some_and(u8::is_ascii_digit);
    let base = |b: u8, digits: fn(&u8) -> bool| {
        let n = bytes[2.min(bytes.len())..].iter().take_while(|b| digits(b));
        let n = n.count();
        (bytes[0] == b'0' && bytes.get(1) == Some(&b) && n > 0).then_some(n + 2)
    };
    let based = base(b'x', u8::is_ascii_hexdigit)
        .or_else(|| base(b'b', |b| matches!(b, b'0' | b'1')))
        .or_else(|| base(b'o', |b| matches!(b, b'0'..=b'7')));
    if let Some(len) = based {
        return Some((text[..len].into(), len));
    }
    let mut end = 0;
    while digit(end) || (bytes.get(end) == Some(&b',') && digit(end + 1)) {
        end += 1;
    }
    let mut number = text[..end].replace(',', "");
    if number.is_empty() {
        number.push('0');
    }
    if bytes.get(end) == Some(&b'.') {
        let from = end + 1;
        end = from;
        while digit(end) {
            end += 1;
        }
        if end > from {
            number.push('.');
            number.push_str(&text[from..end]);
        } else if from == 1 {
            return None;
        }
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(bytes.get(end + 1), Some(b'+' | b'-')));
        if digit(end + 1 + sign) {
            let from = end + 1;
            end = from + sign;
            while digit(end) {
                end += 1;
            }
            number.push('e');
            number.push_str(text[from..end].trim_start_matches('+'));
        }
    }
    Some((number, end))
}

// Units.

/// A temperature as fend has it: to it, a small `f` is no unit and `c` the speed of light.
fn temperature(unit: &str) -> Option<&'static str> {
    Some(match unit.to_lowercase().trim_start_matches('°') {
        "c" | "celsius" => "°C",
        "f" | "fahrenheit" => "°F",
        "k" | "kelvin" => "K",
        _ => return None,
    })
}

/// Whether the bare letters `c`, `f` and `k` are temperatures: when one of them says so, there are
/// two, or a number has one and is not turned into anything (`20 c / 2`). `5 c to km/s` is about
/// the speed of light.
fn temperatures(tokens: &[Token]) -> bool {
    let (mut sure, mut letters, mut kelvins) = (false, 0, 0);
    let mut before = "";
    for word in tokens.iter().map(|t| t.word().unwrap_or_default()) {
        match temperature(word) {
            Some("K") => kelvins += 1,
            Some(_) => {
                letters += 1;
                sure |= is(before, &DEGREES) || word.chars().count() > 1;
            }
            None => {}
        }
        before = word;
    }
    let turned = tokens
        .iter()
        .any(|t| t.word().is_some_and(|w| is(w, &INTO)));
    let measured = tokens.windows(2).any(|two| {
        let letter = two[1].word().and_then(temperature);
        matches!(two[0].kind, Number(_)) && matches!(letter, Some("°C" | "°F"))
    });
    sure || (letters > 0 && letters + kelvins > 1) || (measured && !turned)
}

/// Units as they are typed in a hurry, and those fend calls by another name. Left alone, fend
/// takes a small `mb` for a thousandth of a bit and `mv` for a million volts.
fn renamed(unit: &str) -> Option<&'static str> {
    Some(match unit {
        "in" | "In" | "IN" | "\"" => "inches",
        "'" => "ft",
        "sq" => "square",
        "mv" => "mV",
        "ma" => "mA",
        "mah" => "mAh",
        "mw" => "mW",
        "mj" => "mJ",
        "mn" => "mN",
        "mf" => "mF",
        "mh" => "mH",
        "mk" => "mK",
        "mt" => "mT",
        "ML" => "ml",
        "kb" => "kB",
        "mb" => "MB",
        "gb" => "GB",
        "tb" => "TB",
        "pb" => "PB",
        "kib" => "KiB",
        "mib" => "MiB",
        "gib" => "GiB",
        "tib" => "TiB",
        "pib" => "PiB",
        "mbps" => "Mbps",
        "gbps" => "Gbps",
        "tbps" => "Tbps",
        _ => return None,
    })
}

/// Units of two words, with fend's name for them.
const OF_TWO_WORDS: [(&str, [&str; 2], &str); 4] = [
    ("fl", ["oz", "ounces"], "floz"),
    ("fluid", ["ounce", "ounces"], "floz"),
    ("nautical", ["mile", "miles"], "nmi"),
    ("metric", ["ton", "tons"], "tonne"),
];

// The sum.

/// A whole number to the power of another.
#[derive(Clone, Copy)]
struct Power {
    base: i128,
    by: u128,
    /// Whether the sum was too much before it, whatever it is itself.
    too_much: bool,
}

/// A part of the sum, written for fend.
#[derive(Clone)]
struct Piece {
    text: String,
    /// It is a percentage: the sum it is added to gives it its meaning.
    percent: bool,
    /// It has a unit.
    unit: bool,
    /// Its last digits are not right: a root's, a sine's.
    inexact: bool,
    /// Some of it was worked out here, and fend takes it for exact.
    here: bool,
    /// The bits that it takes as a fraction, or a few more.
    size: f64,
    /// About how much it is, and how far off that may be: so many of `units`, or radians. Not a
    /// number where it is too large or too small for one.
    value: f64,
    off: f64,
    /// The units other than an angle's, as fend takes them.
    units: String,
    /// How far off it may be, of its size, where `value` is not a number.
    loose: f64,
    /// All of it, where it has no unit and is a short fraction.
    exact: Option<Exact>,
    /// The degrees of an angle, where they are.
    degrees: Option<Exact>,
    /// It is this whole number to the power of that one, for `7^1000000 mod 5`.
    power: Option<Power>,
}

impl Piece {
    /// What fend works out in full from `text`.
    fn new(text: String, value: f64, off: f64, size: f64) -> Piece {
        Piece {
            text,
            percent: false,
            unit: false,
            inexact: false,
            here: false,
            size,
            value,
            off: off + OFF * value.abs(),
            units: String::new(),
            loose: 0.0,
            exact: None,
            degrees: None,
            power: None,
        }
    }

    /// `exact`, which fend is to work out from what this says.
    fn all(self, exact: Option<Exact>) -> Piece {
        let Some(e) = exact else { return self };
        let value = e.value();
        Piece {
            value,
            off: if e.is_short() {
                0.0
            } else {
                2.0 * OFF * value.abs()
            },
            inexact: false,
            here: false,
            exact,
            ..self
        }
    }

    /// `e`, worked out here.
    fn exact(e: Exact) -> Piece {
        let text = match e.parts() {
            (over, 1) => format!("({over})"),
            (over, under) => format!("({over}/{under})"),
        };
        Piece::new(text, 0.0, 0.0, e.bits()).all(Some(e))
    }

    /// The same with no more for fend to do than there has to be.
    fn short(self) -> Piece {
        match self.exact {
            Some(e) if e.bits() + 8.0 < self.size => Piece {
                percent: self.percent,
                ..Piece::exact(e)
            },
            _ => self,
        }
    }

    /// Whether fend can work with it. (What is no number is too long too.)
    fn fits(&self) -> bool {
        self.size <= LARGEST
    }

    /// What two of them give, with their size.
    fn of(a: &Piece, b: &Piece, text: String, value: f64, off: f64) -> Piece {
        // (`1e-200 * 1e-200` is not 0, and too small for a machine's own number.)
        let lost = value == 0.0 && off == 0.0 && a.value != 0.0 && b.value != 0.0;
        let value = if lost { f64::NAN } else { value };
        Piece {
            unit: a.unit || b.unit,
            inexact: a.inexact || b.inexact,
            here: a.here || b.here,
            units: a.units.clone(),
            // (Of what is not known, as if one of them were all of it, or a product.)
            loose: [a, b]
                .map(|p| if p.sized() { 0.0 } else { p.loose })
                .iter()
                .sum(),
            ..Piece::new(text, value, off, a.size + b.size + 1.0)
        }
    }

    /// The number `value`, worked out here and not by fend.
    fn about(value: f64, off: f64) -> Piece {
        Piece {
            inexact: true,
            here: true,
            ..Piece::new(
                format!("({value:e})"),
                value,
                off + OFF * value.abs(),
                sized_here(value),
            )
        }
    }

    /// Whether it is known how many of its units it is.
    fn sized(&self) -> bool {
        self.value.is_finite() && self.off.is_finite()
    }

    /// Whether it is known how much it is, as a number without units.
    fn known(&self) -> bool {
        self.sized() && self.units.is_empty()
    }

    /// How far off it may be, of its size.
    fn loose(&self) -> f64 {
        match self.sized() {
            true if self.off == 0.0 => 0.0,
            true => self.off / self.value.abs(),
            false => self.loose,
        }
    }

    /// The first digits that are right.
    fn sure(&self) -> usize {
        (-(2.0 * self.loose()).log10()).clamp(0.0, 15.0) as usize
    }
}

/// The highest power of a unit.
const UNIT_POWER: f64 = 100.0;
/// The bits that turning a unit into another may add to a number.
const UNIT: f64 = 64.0;
/// A number longer than this has a half that no machine's own number holds, which fend takes for
/// a function.
const F64_MOST: f64 = 900.0;
/// The powers that one too large for a machine's own numbers is made of.
const PARTS: f64 = 16.0;

fn constant(name: &str) -> Piece {
    let name = name.to_lowercase().replace('π', "pi");
    // (fend knows 19 digits of `e`.)
    let (text, value) = match &*name {
        "pi" | "tau" => {
            let value = if name == "pi" { PI } else { TAU };
            return Piece::new(name, value, 0.0, 130.0);
        }
        "e" => ("2.7182818284590452353602874713526624977572", E),
        _ => (
            "1.6180339887498948482045868343656381177203",
            (1.0 + 5f64.sqrt()) / 2.0,
        ),
    };
    Piece {
        inexact: true,
        here: true,
        ..Piece::new(text.into(), value, 0.0, 270.0)
    }
}

/// The function `name` of `x` as a machine has it.
fn work_out(name: &str, x: f64) -> f64 {
    match name {
        "sqrt" => x.sqrt(),
        "cbrt" => x.cbrt(),
        "floor" => x.floor(),
        "ceil" => x.ceil(),
        "round" => x.round(),
        "sin" => x.sin(),
        "cos" => x.cos(),
        "tan" => x.tan(),
        "asin" => x.asin(),
        "acos" => x.acos(),
        "atan" => x.atan(),
        "sinh" => x.sinh(),
        "cosh" => x.cosh(),
        "tanh" => x.tanh(),
        "asinh" => x.asinh(),
        "acosh" => x.acosh(),
        "atanh" => x.atanh(),
        "ln" => x.ln(),
        "log" | "log10" => x.log10(),
        "log2" => x.log2(),
        _ => f64::NAN,
    }
}

fn factorial(n: f64) -> f64 {
    match n {
        ..=170.0 => (1..=n as u32).map(f64::from).product(),
        _ => f64::INFINITY,
    }
}

/// `n choose r` or `n permute r`. fend works out every factorial whole, that of `n` too.
/// `None` unless both are whole and `r` is not the larger.
fn chosen(n: &Piece, operator: &str, r: &Piece) -> Option<Piece> {
    let (count, mut few) = (n.value, r.value);
    let choose = operator == "choose";
    if choose {
        few = few.min(count - few);
    }
    let text = format!("({} {operator} {})", n.text, r.text);
    let whole = |p: &Piece| p.exact.and_then(Exact::whole).is_some();
    let fits = |x: f64| (0.0..WHOLE_MOST).contains(&x);
    if !whole(n) || !whole(r) || !fits(count) || !fits(few) || !fits(count - few) {
        return None;
    }
    let size = count.max(2.0).log2() * few;
    let all = count * count.max(2.0).log2();
    if few == 0.0 {
        return Some(Piece::exact(Exact::from(1)));
    }
    // One factor after another, which stays whole.
    let ways = |k: u64| if choose { k + 1 } else { 1 };
    let (mut value, mut exact) = (1.0, Some(Exact::from(1)));
    for k in 0..few.min(WAYS_MOST) as u64 {
        value = value * (count - k as f64) / ways(k) as f64;
        exact = exact
            .and_then(|all| all.times(Exact::from(count as i128 - i128::from(k))))
            .and_then(|all| all.divided(Exact::from(ways(k).into())));
    }
    if few > WAYS_MOST {
        (value, exact) = (f64::INFINITY, None);
    }
    let off = 3.0 * few * OFF * value;
    if few > CHOSEN_MOST {
        return Some(Piece::new(text, value, off, size.max(all)).all(exact));
    }
    let few = few as u64;
    let factors: Vec<String> = (0..few).map(|k| (count as u64 - k).to_string()).collect();
    let factors = factors.join(" * ");
    let ways: u64 = (0..few).map(ways).product();
    // (Where fend is as quick, in the base of the numbers.)
    let text = match all < 2.0 * SMALL_POWER {
        true => text,
        false => format!("({factors} / {ways})"),
    };
    Some(Piece::new(text, value, off, size + 64.0).all(exact))
}

/// The bits of a machine's own number, written with its power of ten.
fn sized_here(value: f64) -> f64 {
    let power = if value == 0.0 {
        0.0
    } else {
        value.abs().log10()
    };
    113.0 + power.abs() * BITS
}

/// The bits of a decimal digit.
const BITS: f64 = std::f64::consts::LOG2_10;

/// The number `n`, as [`number`] has written it, and the bits it takes.
fn sized(n: &str) -> (f64, f64) {
    let base = |b: &str| match b {
        "0x" => Some(16),
        "0o" => Some(8),
        "0b" => Some(2),
        _ => None,
    };
    if let Some((digits, base)) = n.get(..2).and_then(base).map(|b| (&n[2..], b)) {
        let digit = |c: char| f64::from(c.to_digit(base).unwrap_or(0));
        let value = digits
            .chars()
            .fold(0.0, |v, c| v * f64::from(base) + digit(c));
        return (value, value.log2().max(1.0));
    }
    let (digits, power) = n.split_once('e').unwrap_or((n, "0"));
    let power = power.parse().unwrap_or(f64::INFINITY);
    let fraction = digits.split_once('.').map_or(0, |(_, f)| f.len()) as f64;
    let value: f64 = n.parse().unwrap_or(f64::NAN);
    let lost = value == 0.0 && digits.contains(|c: char| matches!(c, '1'..='9'));
    let value = if lost { f64::NAN } else { value };
    let size = match fraction == 0.0 && power == 0.0 && value.is_finite() {
        true => value.log2().max(1.0),
        false => (digits.len() as f64 + fraction + power.abs()) * BITS,
    };
    (value, size)
}

/// The number `n`, as [`number`] has written it, in full.
fn in_full(n: &str) -> Option<Exact> {
    let radix = match n.get(..2) {
        Some("0x") => 16,
        Some("0o") => 8,
        Some("0b") => 2,
        _ => {
            let (digits, power) = n.split_once('e').unwrap_or((n, "0"));
            return Exact::decimal(digits, power.parse().ok()?);
        }
    };
    i128::from_str_radix(&n[2..], radix).ok().map(Exact::from)
}

/// The function `name` of a fraction, where that is a fraction too, and fend's rounding or that
/// of a machine would be all that could go wrong.
fn plain(name: &str, x: Exact) -> Option<Exact> {
    match name {
        "abs" if x.parts().0 < 0 => Some(x.minus()),
        "abs" => Some(x),
        "sqrt" => x.root(2),
        "cbrt" => x.root(3),
        "floor" => Some(x.floor()),
        "ceil" => Some(x.ceil()),
        "round" => x.round(),
        "ln" | "log" | "log2" | "log10" | "acos" | "acosh" if x == Exact::from(1) => {
            Some(Exact::from(0))
        }
        "cos" | "cosh" if x == Exact::from(0) => Some(Exact::from(1)),
        "sin" | "tan" | "asin" | "atan" | "sinh" | "tanh" | "asinh" | "atanh"
            if x == Exact::from(0) =>
        {
            Some(x)
        }
        "fib" => {
            let n = u32::try_from(x.whole()?).ok().filter(|n| *n <= 180)?;
            let next = |(a, b): (i128, i128), _| (b, a + b);
            Some(Exact::from((0..n).fold((0, 1), next).0))
        }
        _ => None,
    }
}

/// The sine, cosine or tangent of so many degrees, where that is a plain number: `sin 30°` is a
/// half. `Some(None)` where there is no tangent.
fn plain_angle(name: &str, degrees: Exact) -> Option<Option<Exact>> {
    let at = degrees.whole()?.rem_euclid(360);
    let sine = |at: i128| {
        let half = |n: i128| Exact::new(n, 2);
        match at % 360 {
            0 | 180 => half(0),
            30 | 150 => half(1),
            90 => half(2),
            210 | 330 => half(-1),
            270 => half(-2),
            _ => None,
        }
    };
    match (name, at) {
        ("sin", _) => sine(at).map(Some),
        ("cos", _) => sine(at + 90).map(Some),
        (_, 0 | 180) => Some(Some(Exact::from(0))),
        (_, 45 | 225) => Some(Some(Exact::from(1))),
        (_, 135 | 315) => Some(Some(Exact::from(-1))),
        (_, 90 | 270) => Some(None),
        _ => None,
    }
}

/// The units of a product.
fn times(a: &str, b: &str) -> String {
    match (a, b) {
        ("", one) | (one, "") => one.into(),
        _ => format!("{a} * {b}"),
    }
}

struct Reader<'a> {
    tokens: &'a [Token],
    until: Instant,
    at: usize,
    depth: usize,
    temperatures: bool,
    /// An angle did not say what it is in.
    radians: bool,
    leaves_noise: bool,
    too_much: bool,
    unreal: bool,
    calls: Vec<String>,
    digits: Option<Digits>,
}

impl<'a> Reader<'a> {
    fn kind(&self, at: usize) -> Option<&'a Kind> {
        self.tokens.get(at).map(|t| &t.kind)
    }

    fn word(&self) -> Option<&'a str> {
        self.tokens.get(self.at)?.word()
    }

    /// Whether the sign `c` comes next, which is then taken.
    fn take(&mut self, c: char) -> bool {
        let there = matches!(self.kind(self.at), Some(Sign(s)) if *s == c);
        self.at += usize::from(there);
        there
    }

    fn sum(&mut self) -> Option<Piece> {
        let mut sum = self.term()?;
        loop {
            let sign = match self.kind(self.at) {
                Some(Sign(sign @ ('+' | '-'))) => sign,
                _ => return Some(sum),
            };
            self.at += 1;
            let more = self.term()?;
            let more = if more.percent {
                more
            } else {
                self.alike(&sum, more)
            };
            let inexact = sum.inexact || more.inexact;
            self.leaves_noise |= inexact;
            // fend says of units that they do not go together, but its degrees are numbers, and
            // `30° + 60` would be 60 radians more.
            if more.unit != sum.unit && !more.percent && self.in_degrees() {
                return None;
            }
            let by = if *sign == '-' {
                -more.value
            } else {
                more.value
            };
            let (a, b) = (&sum, &more);
            sum = match more.percent && !sum.percent {
                // Of what is there so far.
                true => {
                    let text = format!("({}) * (1 {sign} {})", a.text, b.text);
                    let off = a.value.abs() * b.off + (1.0 + by).abs() * a.off;
                    let part = b.exact.and_then(|b| match sign {
                        '-' => Exact::from(1).plus(b.minus()),
                        _ => Exact::from(1).plus(b),
                    });
                    let exact = a.exact.zip(part).and_then(|(a, b)| a.times(b));
                    Piece::of(a, b, text, a.value * (1.0 + by), off).all(exact)
                }
                false => {
                    let text = format!("{} {sign} {}", a.text, b.text);
                    let exact = a.exact.zip(b.exact).and_then(|(a, b)| match sign {
                        '-' => a.plus(b.minus()),
                        _ => a.plus(b),
                    });
                    Piece {
                        percent: a.percent && b.percent,
                        ..Piece::of(a, b, text, a.value + by, a.off + b.off).all(exact)
                    }
                }
            };
            sum = self.weighed(sum);
        }
    }

    /// `more`, which is added to `sum`, as so many of the units of that: of `1 kg * sin(1) + 5 g`
    /// how many digits are right depends on how they compare. fend knows.
    fn alike(&self, sum: &Piece, more: Piece) -> Piece {
        if sum.units == more.units || self.too_much {
            return more;
        }
        let one = |units: &str| {
            if units.is_empty() {
                "1".into()
            } else {
                units.to_string()
            }
        };
        let ratio = format!("({}) / ({}) to 20 sf", one(&more.units), one(&sum.units));
        let ratio = super::asked(&ratio, self.until);
        let ratio = ratio.and_then(|r| r.trim_start_matches(super::ABOUT).parse::<f64>().ok());
        // (None: they do not go together, as fend will say.)
        let ratio = ratio.unwrap_or(f64::NAN);
        let value = more.value * ratio;
        Piece {
            value,
            off: more.off * ratio.abs() + 2.0 * OFF * value.abs(),
            units: sum.units.clone(),
            ..more
        }
    }

    /// `piece`, short enough to work with, or a sum to give up on.
    fn weighed(&mut self, piece: Piece) -> Piece {
        // (`1.0054^360` four times over: as far as a machine's own number goes there is no need
        // to work with all of them.)
        let about = piece.known() && piece.value.is_normal() && !piece.unit;
        let most = if about { LARGEST_KNOWN } else { LARGEST };
        let piece = if piece.size <= most {
            piece
        } else {
            piece.short()
        };
        if about && piece.size > most {
            return Piece {
                percent: piece.percent,
                ..Piece::about(piece.value, piece.off)
            };
        }
        self.too_much |= !piece.fits();
        piece
    }

    /// Whether `piece`, a fraction too long for `Exact`, is below (-1), at (0) or above `point`,
    /// which fend can tell.
    fn side(&self, piece: &Piece, point: &str) -> Option<i8> {
        let less = super::asked(&format!("({}) - ({point}) to 3 sf", piece.text), self.until)?;
        let less = less.trim_start_matches(super::ABOUT);
        Some(match less.strip_prefix('-') {
            _ if !less.contains(|c: char| matches!(c, '1'..='9')) => 0,
            Some(_) => -1,
            None => 1,
        })
    }

    /// `piece`, a fraction too long for `Exact`, rounded as `name` says. (To fend's own `ceil`
    /// `3 + 1/10^50` is 3, and it stops at 2^64.) `None` when that is too long too.
    fn rounded(&self, name: &str, piece: &Piece) -> Option<i128> {
        let told = super::asked(&format!("({}) to 40 sf", piece.text), self.until)?;
        let told = told.trim_start_matches(super::ABOUT);
        let near = told.split('.').next()?;
        // (So far from `i128::MAX` that one more fits.)
        let mut floor: i128 = near
            .parse()
            .ok()
            .filter(|n: &i128| n.abs() < i128::MAX / 2)?;
        // It is cut towards 0, and fend may have raised it.
        let mut side = self.side(piece, &floor.to_string())?;
        if side < 0 {
            (floor, side) = (floor - 1, 1);
        }
        Some(match name {
            "floor" => floor,
            "ceil" => floor + i128::from(side > 0),
            _ => {
                let half = self.side(piece, &format!("{floor} + 1/2"))?;
                floor + i128::from(half > 0 || (half == 0 && floor >= 0))
            }
        })
    }

    /// For what there is of whole numbers only, `(log2(64))!`: the one that it can only be.
    fn settled(&self, piece: Piece) -> Piece {
        if self.too_much || piece.unit || piece.exact.is_some() {
            return piece;
        }
        let near = piece.value.round();
        let beside = (piece.value - near).abs() <= piece.off && near.abs() < WHOLE_MOST;
        let whole = match piece.inexact {
            true if beside && piece.off < NOISE => Some(near as i128),
            true => None,
            false => {
                let floor = self.rounded("floor", &piece);
                floor.filter(|n| self.side(&piece, &n.to_string()) == Some(0))
            }
        };
        whole.map_or(piece, |n| Piece::exact(Exact::from(n)))
    }

    fn in_degrees(&self) -> bool {
        let mut words = self.tokens.iter().filter_map(Token::word);
        words.any(|w| is(w, &DEGREES))
    }

    fn term(&mut self) -> Option<Piece> {
        let mut term = self.chosen()?;
        loop {
            // What they are together, and how far off, as a product.
            let product = |a: &Piece, b: &Piece| {
                let off = a.value.abs() * b.off + b.value.abs() * a.off;
                let exact = a.exact.zip(b.exact).and_then(|(a, b)| a.times(b));
                (a.value * b.value, off, exact)
            };
            let mut units = None;
            let (text, (value, off, exact), by) = if self.take('*') || self.takes("x") {
                let b = self.chosen()?;
                (format!("{} * {}", term.text, b.text), product(&term, &b), b)
            } else if self.take('/') {
                let b = self.chosen()?;
                let value = term.value / b.value;
                let off = (term.off + value.abs() * b.off) / b.value.abs();
                let exact = term.exact.zip(b.exact).and_then(|(a, b)| a.divided(b));
                let text = format!("{} / {}", term.text, b.text);
                if !b.units.is_empty() {
                    let one = if term.units.is_empty() {
                        "1"
                    } else {
                        &*term.units
                    };
                    units = Some(format!("({one}) / ({})", b.units));
                }
                (text, (value, off, exact), b)
            } else if self.take('%') || self.takes("mod") {
                // (However large the power, what is left of it is not.)
                self.too_much = term.power.map_or(self.too_much, |p| p.too_much);
                let b = self.chosen()?;
                term = self.left(term, b)?;
                continue;
            } else if term.percent && self.takes("of") {
                let of = self.chosen()?;
                let (value, off, exact) = product(&term, &of);
                let text = format!("{} * {}", term.text, of.text);
                term = Piece {
                    percent: of.percent,
                    units: times(&term.units, &of.units),
                    ..Piece::of(&term, &of, text, value, off).all(exact)
                };
                term = self.weighed(term);
                continue;
            } else if term.percent && self.takes("off") {
                let b = self.chosen()?;
                let left = Piece {
                    value: 1.0 - term.value,
                    exact: term.exact.and_then(|t| Exact::from(1).plus(t.minus())),
                    ..term.clone()
                };
                let text = format!("(1 - {}) * {}", term.text, b.text);
                (text, product(&left, &b), b)
            } else if !term.percent && self.begins_factor(self.at) {
                let b = self.chosen()?;
                (format!("{} * {}", term.text, b.text), product(&term, &b), b)
            } else {
                return Some(term);
            };
            let units = units.unwrap_or_else(|| times(&term.units, &by.units));
            let all = Piece::of(&term, &by, text, value, off).all(exact);
            term = self.weighed(Piece { units, ..all });
        }
    }

    /// `a mod b`, which there is of whole numbers from 0 on.
    fn left(&mut self, a: Piece, b: Piece) -> Option<Piece> {
        let whole = |p: &Piece| p.exact.and_then(Exact::whole);
        let (a, b) = (self.settled(a), self.settled(b));
        let of = whole(&b).filter(|of| *of > 0);
        // (Not without need, as fend answers in the base of the numbers.)
        let large = !a.fits() || a.inexact || a.size > SMALL_POWER;
        if let Some(power) = a.power.filter(|_| large) {
            if let Some(left) = of.and_then(|of| power_mod(power.base, power.by, of)) {
                return Some(Piece::exact(Exact::from(left)));
            }
            self.too_much |= !a.fits() || a.inexact;
        }
        // Of what is not known to the last digit nothing is known.
        if a.inexact || b.inexact {
            self.too_much |= !a.known() || !b.known();
            return self.too_much.then_some(a);
        }
        let text = format!("(({}) mod {})", a.text, b.text);
        let left = whole(&a)
            .filter(|a| *a >= 0)
            .zip(of)
            .map(|(a, of)| Exact::from(a % of));
        // (fend says what is wrong with the others.)
        let left = Piece::of(&a, &b, text, f64::NAN, f64::NAN).all(left);
        Some(self.weighed(left))
    }

    /// Whether what stands at `at` multiplies what is before it without a sign: `2(3 + 4)`, `2pi`.
    fn begins_factor(&self, at: usize) -> bool {
        match self.kind(at) {
            Some(Sign('(')) => true,
            Some(Word(w)) => is(w, &CONSTANTS) || is(w, &FUNCTIONS),
            _ => false,
        }
    }

    /// `5 choose 2`, which goes before a product.
    fn chosen(&mut self) -> Option<Piece> {
        let mut piece = self.power()?;
        loop {
            let word = self.word().unwrap_or_default();
            let named = CHOICES.iter().find(|(w, _)| is(word, &[w]));
            let Some((_, operator)) = named else {
                return Some(piece);
            };
            self.at += 1;
            let of = self.power()?;
            let (n, r) = (self.settled(piece), self.settled(of));
            piece = self.weighed(chosen(&n, operator, &r)?);
        }
    }

    fn takes(&mut self, word: &str) -> bool {
        let there = self.word().is_some_and(|w| w.eq_ignore_ascii_case(word));
        self.at += usize::from(there);
        there
    }

    fn power(&mut self) -> Option<Piece> {
        self.depth += 1;
        if self.depth > DEEPEST {
            return None;
        }
        let power = if self.take('-') {
            let of = self.power()?;
            Piece {
                text: format!("(-{})", of.text),
                value: -of.value,
                exact: of.exact.map(Exact::minus),
                degrees: of.degrees.map(Exact::minus),
                power: None,
                ..of
            }
        } else if self.take('+') {
            self.power()?
        } else {
            let base = self.postfix()?;
            match self.take('^') {
                true => {
                    let by = self.power()?;
                    self.raised(base, by)?
                }
                false => base,
            }
        };
        self.depth -= 1;
        Some(power)
    }

    /// `base ^ by`. In full where that is not too long, and to the digits of a machine's own number
    /// otherwise: fend takes `2^0.1234` for the 5000th root of 2^617.
    fn raised(&mut self, base: Piece, by: Piece) -> Option<Piece> {
        let by = match by.unit {
            // (Degrees, which are a number too.)
            true if by.known() => Piece::about(by.value, by.off),
            true => self.without_unit(&by)?,
            false => by,
        };
        // (Not without need: `(0xff + 1)^2` has its answer in the base of what it is of.)
        let heavy = base.size * by.value.abs() > SMALL_POWER;
        let base = if heavy { base.short() } else { base };
        // (By `8/8` fend takes no power of what is below 0.)
        let by = by.exact.map_or(by, Piece::exact);
        // (`0^0` is left to fend.)
        let whole = |p: &Piece| p.exact.and_then(Exact::whole).filter(|n| *n >= 0);
        let power = whole(&base).zip(whole(&by)).filter(|p| *p != (0, 0));
        let power = power.map(|(base, by)| Power {
            base,
            by: by.unsigned_abs(),
            too_much: self.too_much,
        });
        let fraction = by.exact.map(Exact::parts);
        let one = base.exact == Some(Exact::from(1)) && by.known();
        let nothing = by.exact == Some(Exact::from(0)) && base.known() && base.value != 0.0;
        if one || (nothing && !base.unit) {
            return Some(Piece::exact(Exact::from(1)));
        }
        let exact = base.exact.zip(fraction).and_then(|(base, (over, under))| {
            let nth = u32::try_from(under).ok().filter(|n| *n <= ROOT_MOST)?;
            if nth == 1 {
                return base.power(over);
            }
            // (`(-8)^(1/3)` has three roots, of which this would be one; `cbrt` says which.)
            let root = base.root(nth).filter(|_| base.value() >= 0.0)?;
            root.power(over)
        });
        if let (Some(e), Some((_, 2..))) = (exact, fraction) {
            return Some(Piece::exact(e));
        }
        let text = format!("(({})^({}))", base.text, by.text);
        let value = base.value.powf(by.value);
        let full = match value == 0.0 && base.value != 0.0 {
            true => f64::NAN,
            false => value,
        };
        let grows = base.value.abs().ln();
        // Of its size.
        let off = match base.value == 0.0 && base.off == 0.0 {
            true => 0.0,
            false => by.value.abs() * base.off / base.value.abs() + grows.abs() * by.off,
        };
        let here = base.here && base.known() && !base.unit;
        let root = fraction.map(|(_, under)| under as f64);
        let root = root.filter(|q| *q <= f64::from(ROOT_MOST) && !here);
        let size = root.map(|q| match q {
            1.0 => by.value.abs() * base.size,
            // (Of which it takes 50 to find a root.)
            _ => 4.0 * ((by.value * q).abs() * base.size + 60.0 * q),
        });
        let whole = by.value.fract() == 0.0;
        // Up to where fend may do it. (Of digits that are not all right no more come out so.)
        let most = match value.is_normal() && base.known() && !base.unit {
            true if base.inexact => SMALL_POWER,
            true => LARGEST_POWER,
            false => LARGEST,
        };
        let piece = match size.filter(|s| *s <= most) {
            Some(size) => Piece {
                unit: base.unit,
                inexact: base.inexact || root != Some(1.0),
                here: base.here || by.here,
                units: match &*base.units {
                    "" => String::new(),
                    units => format!("({units})^({})", by.text),
                },
                loose: by.value.abs() * base.loose()
                    + if root == Some(1.0) { 0.0 } else { 3.0 * OFF },
                ..Piece::new(text, full, off * full.abs(), size.max(1.0))
            },
            None if base.value == 0.0 && by.value > 0.0 => base,
            None if base.value < 0.0 && !whole => {
                self.unreal = true;
                base
            }
            None if base.unit || !base.known() || !by.known() || base.value == 0.0 => {
                self.too_much = true;
                base
            }
            None if value.is_normal() => Piece::about(value, off * value.abs()),
            // Past what a machine's own numbers hold: a power of one they do.
            None => {
                let part = base.value.abs().powf(by.value / PARTS);
                let sign = if value.is_sign_negative() { "-" } else { "" };
                let size = PARTS * sized_here(part);
                self.too_much |= !part.is_normal();
                Piece {
                    inexact: true,
                    here: true,
                    loose: off.max(1e-12),
                    ..Piece::new(
                        format!("({sign}(({part:e})^{PARTS}))"),
                        f64::NAN,
                        f64::NAN,
                        size,
                    )
                }
            }
        };
        let piece = piece.all(exact);
        Some(self.weighed(Piece { power, ..piece }))
    }

    /// How much `piece` is when its units leave none, as in `8 h / 6 h`; `None` when one is left.
    fn without_unit(&mut self, piece: &Piece) -> Option<Piece> {
        if self.too_much {
            return Some(piece.clone());
        }
        let told = super::asked(&format!("({}) to fraction", piece.text), self.until);
        // (It had no time.)
        self.too_much |= told.is_none() && Instant::now() >= self.until;
        if self.too_much {
            return Some(piece.clone());
        }
        let told = told?;
        let number = told.strip_prefix(super::ABOUT);
        let (over, under) = number
            .unwrap_or(&told)
            .split_once('/')
            .unwrap_or((&told, "1"));
        let exact = |n: &str| Exact::decimal(n, 0);
        let fraction = exact(over).zip(exact(under));
        let fraction = fraction.and_then(|(a, b)| a.divided(b));
        let about = piece.inexact || piece.here || number.is_some();
        match fraction.filter(|_| !about) {
            Some(e) => Some(Piece::exact(e)),
            None => {
                let part = |n: &str| n.parse::<f64>().ok();
                let value = part(over)? / part(under)?;
                let off = (piece.loose() + 8.0 * OFF) * value.abs();
                Some(Piece::about(value, off))
            }
        }
    }

    fn postfix(&mut self) -> Option<Piece> {
        let mut piece = self.atom()?;
        loop {
            if self.take('!') {
                piece = self.settled(piece);
                let n = piece.value;
                self.too_much |= !piece.unit && (!piece.known() || n >= WHOLE_MOST);
                let whole = piece.exact.and_then(Exact::whole);
                if !self.too_much && whole.is_none_or(|n| n < 0) {
                    return None;
                }
                let text = format!("({}!)", piece.text);
                // (Stirling's formula, from above.)
                let size = n * (n.max(2.0).log2() - LOG2_E) + n.max(2.0).log2() + 2.0;
                let all = (1..=whole.unwrap_or(i128::MAX).min(35))
                    .map(|k| Some(Exact::from(k)))
                    .reduce(|a, b| a?.times(b?));
                let all = all.unwrap_or(Some(Exact::from(1)));
                let all = all.filter(|_| whole.is_some_and(|n| n <= 35));
                piece =
                    Piece::new(text, factorial(n), n * OFF * factorial(n), size.max(1.0)).all(all);
                piece = self.weighed(piece);
            } else if matches!(self.kind(self.at), Some(Sign('%'))) && !self.divides()? {
                self.at += 1;
                if piece.percent {
                    return None;
                }
                piece = Piece {
                    text: format!("({}/100)", piece.text),
                    percent: true,
                    size: piece.size + 100f64.log2(),
                    value: piece.value / 100.0,
                    off: piece.off / 100.0 + OFF * piece.value.abs() / 100.0,
                    exact: piece.exact.and_then(|e| e.divided(Exact::from(100))),
                    degrees: None,
                    power: None,
                    ..piece
                };
            } else {
                return Some(piece);
            }
        }
    }

    /// Whether the `%` that comes next is what is left of a division, as in `10 % 3`, and not the
    /// percentage of `20% 350`. `None` for `17 % -5`, which may be either.
    fn divides(&self) -> Option<bool> {
        let Some([a, b]) = self.tokens.get(self.at..self.at + 2) else {
            return Some(false);
        };
        if matches!(b.kind, Sign('+' | '-')) {
            let after = self.tokens.get(self.at + 2);
            let signs = a.spaced && b.spaced && after.is_some_and(|t| !t.spaced);
            return (!signs).then_some(false);
        }
        let factor = matches!(b.kind, Number(_)) || self.begins_factor(self.at + 1);
        Some(factor && a.spaced == b.spaced)
    }

    fn atom(&mut self) -> Option<Piece> {
        match self.kind(self.at)? {
            Sign('(') => {
                let sum = self.bracketed()?;
                self.with_unit(sum)
            }
            Sign(_) => None,
            Number(n) => {
                self.at += 1;
                self.quantity(n)
            }
            Word(w) if is(w, &FUNCTIONS) => self.function(&w.to_ascii_lowercase()),
            Word(w) if is(w, &CONSTANTS) => {
                self.at += 1;
                self.with_unit(constant(w))
            }
            // `km/h to mph`.
            Word(_) if self.is_unit(self.at) => {
                let unit = self.unit()?;
                let one = Piece::new("1".into(), 1.0, 0.0, 1.0);
                self.in_unit(one.all(Some(Exact::from(1))), &unit)
            }
            Word(_) => None,
        }
    }

    /// What stands in brackets, in brackets. The last one may still have to be typed.
    fn bracketed(&mut self) -> Option<Piece> {
        self.at += 1;
        let sum = self.sum()?;
        let closed = self.take(')') || self.at == self.tokens.len();
        closed.then(|| Piece {
            text: format!("({})", sum.text),
            ..sum
        })
    }

    /// `(2 + 3) kg`.
    fn with_unit(&mut self, piece: Piece) -> Option<Piece> {
        match self.is_unit(self.at) {
            true => {
                let unit = self.unit()?;
                self.in_unit(piece, &unit)
            }
            false => Some(piece),
        }
    }

    /// So many of a unit.
    fn in_unit(&mut self, piece: Piece, unit: &str) -> Option<Piece> {
        let angle = is(unit, &DEGREES);
        let radians = if angle { PI / 180.0 } else { 1.0 };
        let units = match angle {
            true => piece.units.clone(),
            false => times(&piece.units, &format!("(1 {unit})")),
        };
        let piece = Piece {
            text: format!("({} {unit})", piece.text),
            percent: false,
            unit: true,
            size: piece.size + UNIT,
            value: piece.value * radians,
            units,
            off: (piece.off + 2.0 * OFF * piece.value.abs()) * radians,
            exact: None,
            degrees: piece.exact.filter(|_| angle),
            power: None,
            ..piece
        };
        Some(self.weighed(piece))
    }

    fn function(&mut self, name: &str) -> Option<Piece> {
        self.at += 1;
        let from = self.at;
        let of = match self.kind(from)? {
            Sign('(') => self.bracketed()?,
            _ => {
                let mut of = self.power()?;
                // `sin 2pi`; but `sin pi/2` may be either.
                while let Some(w) = self.word().filter(|w| is(w, &CONSTANTS)) {
                    self.at += 1;
                    let (a, b) = (&of, &constant(w));
                    let text = format!("{} * {}", a.text, b.text);
                    let off = a.value.abs() * b.off + b.value.abs() * a.off;
                    of = Piece::of(a, b, text, a.value * b.value, off);
                }
                let next = self.tokens.get(self.at);
                if next.is_some_and(|t| !t.spaced && matches!(t.kind, Sign('/' | '*'))) {
                    return None;
                }
                Piece {
                    text: format!("({})", of.text),
                    ..of
                }
            }
        };
        let says = |t: &Token| t.word().is_some_and(|w| !is(w, &FUNCTIONS));
        if OF_ANGLES.contains(&name) && !self.tokens[from..self.at].iter().any(says) {
            self.radians = true;
        }
        let piece = self.called(name, of)?;
        Some(self.weighed(piece))
    }

    /// `name(of)`: in full where that is a short fraction, roots by fend, and the others here. fend
    /// cannot tell `exp(0.5)`, takes `sin(1e-12)` to 8 digits, and stops at 2^64 without a word.
    fn called(&mut self, name: &str, of: Piece) -> Option<Piece> {
        if name == "exp" {
            return self.raised(constant("e"), of);
        }
        if let Some(e) = of.degrees.filter(|_| is(name, &OF_ANGLES)) {
            let turned = e.turned().filter(|t| *t != e && e.value().abs() > 1e6);
            if let Some(turned) = turned {
                let of = self.in_unit(Piece::exact(turned), "°")?;
                let text = format!("({})", of.text);
                return self.called(name, Piece { text, ..of });
            }
            if let Some(told) = plain_angle(name, e) {
                self.unreal |= told.is_none();
                return Some(told.map_or(of, Piece::exact));
            }
        }
        // Of `1 day / 7 h` fend's functions take the 1/7, of whatever units.
        let mut of = of;
        if !of.units.is_empty() && !matches!(name, "sqrt" | "cbrt" | "abs") {
            if let Some(number) = self.without_unit(&of) {
                of = Piece {
                    text: format!("({})", number.text),
                    ..number
                };
            }
        }
        if let Some(e) = of.exact.and_then(|e| plain(name, e)) {
            // (As it is written: `round(0xff)`.)
            let same = of.exact == Some(e);
            let of = Piece {
                percent: false,
                ..of
            };
            return Some(if same { of } else { Piece::exact(e) });
        }
        let text = format!("{name}{}", of.text);
        let to_whole = is(name, &TO_WHOLES);
        if to_whole && !of.inexact && !of.unit {
            if self.too_much {
                return Some(of);
            }
            let Some(whole) = self.rounded(name, &of) else {
                self.too_much = true;
                return Some(of);
            };
            return Some(Piece::exact(Exact::from(whole)));
        }
        let by_fend = |value: f64, off: f64, size: f64| Piece {
            inexact: of.inexact,
            here: of.here,
            ..Piece::new(text.clone(), value, off, size)
        };
        if !of.known() || (of.unit && to_whole) {
            // Of a unit, or of what is past a machine's own numbers: fend can take a root or a
            // logarithm of that, though not to as many digits.
            let any = matches!(name, "sqrt" | "cbrt" | "abs") || is(name, &LOGARITHMS);
            // (Nor is there an angle in so many degrees that not all are known.)
            let angle = is(name, &OF_ANGLES) && (of.inexact || of.size > F64_MOST);
            self.too_much |= (!of.unit || angle) && !any;
            if is(name, &LOGARITHMS) && !of.unit && !self.too_much {
                let told = super::asked(&text, self.until);
                let told = told.and_then(|t| t.trim_start_matches(super::ABOUT).parse().ok());
                if let Some(value) = told.filter(|v: &f64| v.is_finite()) {
                    return Some(Piece::about(value, of.loose + 1e-13 * value.abs()));
                }
            }
            self.calls.push(text.clone());
            let root = match name {
                "sqrt" => of.value.sqrt(),
                "cbrt" => of.value.cbrt(),
                "abs" => of.value.abs(),
                _ => f64::NAN,
            };
            let off = (of.loose() + 3.0 * OFF) * root.abs();
            return Some(Piece {
                unit: of.unit,
                units: match &*of.units {
                    "" => String::new(),
                    units if name == "abs" => units.into(),
                    units => format!("{name}({units})"),
                },
                inexact: of.inexact || !(to_whole || name == "abs"),
                here: of.here || (!of.unit && is(name, &LOGARITHMS)),
                loose: match is(name, &LOGARITHMS) {
                    true => of.loose().max(1e-12),
                    false => of.loose() + 3.0 * OFF,
                },
                ..by_fend(root, off, of.size + 3.0 * UNIT)
            });
        }
        let mut x = of.value;
        match name {
            // (Of a number that long only fend can tell whether it is 0, or a little to a side.)
            "sqrt" if x.abs() <= of.off && !of.inexact => {
                return Some(Piece {
                    inexact: true,
                    ..by_fend(f64::NAN, f64::NAN, of.size + 200.0)
                });
            }
            "sqrt" if x < 0.0 => {
                self.unreal |= -x > of.off;
                self.too_much = true;
            }
            // (Beside 1, such as the `sin(1)^2 + cos(1)^2` that comes out above it.)
            "asin" | "acos" if x.abs() > 1.0 && x.abs() - 1.0 <= of.off => x = x.signum(),
            _ => {}
        }
        match name {
            "abs" => return Some(by_fend(x.abs(), of.off, of.size)),
            // The numbers fend goes through.
            "fib" => return Some(by_fend(f64::NAN, f64::NAN, x.abs())),
            _ if to_whole => {
                self.too_much |= x.abs() >= WHOLE_MOST;
                if self.too_much {
                    return Some(of);
                }
                // Where one whole number gives way to the next.
                let point = match name {
                    "round" => x.floor() + 0.5,
                    _ => x.round(),
                };
                let side = if (x - point).abs() > of.off {
                    if x < point {
                        -1
                    } else {
                        1
                    }
                } else if of.off < NOISE {
                    0
                } else if of.here {
                    self.too_much = true;
                    0
                } else {
                    // (fend has more digits of a root than a machine.)
                    return Some(Piece {
                        inexact: false,
                        ..by_fend(work_out(name, x), 1.0, of.size)
                    });
                };
                let whole = match name {
                    "floor" => point - if side < 0 { 1.0 } else { 0.0 },
                    "ceil" => point + if side > 0 { 1.0 } else { 0.0 },
                    _ if side == 0 => point + 0.5 * point.signum(),
                    _ => point + 0.5 * f64::from(side),
                };
                return Some(Piece::exact(Exact::from(whole as i128)));
            }
            "sqrt" | "cbrt" => {
                let value = work_out(name, x);
                let off = match x == 0.0 {
                    true => work_out(name, of.off),
                    false => of.off / x.abs() * value.abs() + 3.0 * OFF * value.abs(),
                };
                let text = match name == "cbrt" && x < 0.0 {
                    true => format!("(-cbrt(-{}))", of.text),
                    false => text,
                };
                return Some(Piece {
                    inexact: true,
                    here: of.here,
                    ..Piece::new(text, value, off, of.size + 200.0)
                });
            }
            _ => {}
        }
        // As far off as it is over the numbers that `of` may be.
        let (value, by) = (work_out(name, x), of.off);
        let off = (work_out(name, x + by) - work_out(name, x - by)).abs() / 2.0;
        // (Beside the end of what it is of, such as 1 for `acos`, one of them is no number.)
        let off = if off.is_finite() { off } else { by.sqrt() };
        if is(name, &OF_ANGLES) {
            self.too_much |= by > 1e-3;
            // (`tan(pi/2)`; that of `acos(1e-20)` is only too large to tell.)
            let beside = name == "tan" && by < 1e-3 && x.cos().abs() <= by;
            self.unreal |= beside && !of.inexact;
            self.too_much |= beside;
            // `sin pi` is 0, and so is that of any number that small to fend.
            let plain = (1e-4..1e4).contains(&value.abs()) || value.abs() < 1e3 * off;
            if plain && of.size < F64_MOST {
                return Some(Piece {
                    inexact: true,
                    ..by_fend(value, off, 130.0)
                });
            }
        }
        // The logarithm of what is nearly nothing may be anything.
        self.too_much |= is(name, &LOGARITHMS) && of.inexact && of.sure() == 0;
        // (`ln(0)`; but `sinh(1000)` is only too large.)
        let grows = matches!(name, "sinh" | "cosh");
        let none = value.is_nan() || (value.is_infinite() && !grows);
        // (`atanh(tanh(27))`: of a number that is 1 to a machine, and a little less.)
        let beside = of.inexact
            && [x - by, x + by]
                .iter()
                .any(|x| work_out(name, *x).is_finite());
        self.unreal |= none && !beside;
        self.too_much |= !value.is_finite();
        Some(Piece::about(value, off))
    }

    /// `n` and its unit, if it has one: `5 km/h`, `1 1/2 cups`, `6 ft 2 in`.
    fn quantity(&mut self, n: &str) -> Option<Piece> {
        let (mut value, mut size) = sized(n);
        let mut exact = in_full(n);
        let mut n = n.to_string();
        let first = self.at - 1;
        let whole = |n: &str| n.bytes().all(|b| b.is_ascii_digit());
        // The two numbers of a fraction written without spaces, the first of them at `at`.
        let fraction = |at: usize| match self.tokens.get(at..at + 3)? {
            [Token {
                kind: Number(a), ..
            }, Token {
                kind: Sign('/'),
                spaced: false,
            }, Token {
                kind: Number(b),
                spaced: false,
            }] if whole(a) && whole(b) => Some(format!("{a}/{b}")),
            _ => None,
        };
        // (The space of `10 500/3` may stand between the thousands.)
        let proper = |f: &str| {
            let (a, b) = f.split_once('/').unwrap_or_default();
            a.len() < 3 && a.parse::<u32>().ok() < b.parse().ok()
        };
        let divided = first > 0 && matches!(self.kind(first - 1), Some(Sign('/')));
        // `100/2 1/2` may be anything.
        if divided && !self.tokens[first].spaced && fraction(self.at).is_some() {
            return None;
        }
        if let Some(f) = fraction(self.at).filter(|f| whole(&n) && proper(f)) {
            let (a, b) = f.split_once('/')?;
            let ((a, _), (b, _)) = (sized(a), sized(b));
            (value, size) = (value + a / b, size + 2.0 * b.log2());
            let part = Exact::decimal(f.split_once('/')?.0, 0)
                .zip(Exact::decimal(f.split_once('/')?.1, 0))
                .and_then(|(a, b)| a.divided(b));
            exact = exact.zip(part).and_then(|(n, part)| n.plus(part));
            n = format!("({n} + {f})");
            self.at += 3;
        } else if let Some(f) = fraction(first).filter(|_| !divided && self.is_unit(first + 3)) {
            let (b, bits) = sized(f.split_once('/')?.1);
            (value, size) = (value / b, size + bits);
            let by = Exact::decimal(f.split_once('/')?.1, 0);
            exact = exact.zip(by).and_then(|(n, by)| n.divided(by));
            n = format!("({f})");
            self.at += 2;
        }
        let number = self.weighed(Piece::new(n, value, 0.0, size).all(exact));
        if !self.is_unit(self.at) {
            return Some(number);
        }
        let mut before = self.word()?;
        let unit = self.unit()?;
        let mut piece = self.in_unit(number, &unit)?;
        while let Some(Number(n)) = self.kind(self.at) {
            self.at += 1;
            let word = self.word().unwrap_or_default();
            let unit = if self.is_unit(self.at) {
                // The minutes of `1h 30m`, not metres.
                if word == "m" && is(before, &["h", "hr", "hrs", "hour", "hours"]) {
                    self.at += 1;
                    "min".into()
                } else {
                    self.unit()?
                }
            } else if before == "'" {
                "inches".into()
            } else {
                return None;
            };
            before = word;
            let (value, size) = sized(n);
            let number = Piece::new(n.clone(), value, 0.0, size).all(in_full(n));
            let more = self.in_unit(number, &unit)?;
            let text = format!("({} + {})", piece.text, more.text);
            let more = self.alike(&piece, more);
            let (value, off) = (piece.value + more.value, piece.off + more.off);
            piece = self.weighed(Piece::of(&piece, &more, text, value, off));
        }
        Some(piece)
    }

    /// Whether the token at `at` is a unit, or may be one: fend knows which there are.
    fn is_unit(&self, at: usize) -> bool {
        let Some(w) = self.tokens.get(at).and_then(Token::word) else {
            return false;
        };
        if w.eq_ignore_ascii_case("in") {
            // Inches after a number when nothing comes that it could be turned into: `5 in to cm`,
            // but `255 in hex`.
            let ends = match self.kind(at + 1) {
                None => true,
                Some(Sign(s)) => *s != '(',
                Some(Word(w)) => is(w, &INTO),
                Some(Number(_)) => false,
            };
            return match at.checked_sub(1).and_then(|at| self.kind(at)) {
                Some(Number(_)) => ends,
                Some(Sign('/')) => true,
                Some(Word(w)) => is(w, &["per", "square", "sq", "cubic"]),
                _ => false,
            };
        }
        // (`i` is the root of -1.)
        let operator = is(w, &WORDS) || is(w, &["of", "off", "x", "per", "i"]);
        !(operator || is(w, &INTO) || is(w, &FUNCTIONS) || is(w, &CONSTANTS))
    }

    /// The unit that comes next: `km/h`, `square feet`, `kg m / s^2`.
    fn unit(&mut self) -> Option<String> {
        let mut unit = self.unit_word()?;
        let mut divided = false;
        loop {
            let per = matches!(self.kind(self.at), Some(Sign('/')))
                || self.word().is_some_and(|w| is(w, &["per"]));
            if per && self.is_unit(self.at + 1) {
                self.at += 1;
                unit = format!("{unit} / {}", self.unit_word()?);
                divided = true;
            } else if self.is_unit(self.at) {
                // `J/g K`: over both, or over the first?
                let one = ["square", "cubic", "light"]
                    .iter()
                    .any(|w| unit.ends_with(w));
                if divided && !one {
                    return None;
                }
                unit = format!("{unit} {}", self.unit_word()?);
            } else {
                return Some(unit);
            }
        }
    }

    fn unit_word(&mut self) -> Option<String> {
        let word = self.word()?;
        let next = self.tokens.get(self.at + 1).and_then(Token::word);
        self.at += 1;
        // To fend these are dice.
        let sides = word.strip_prefix(['d', 'D']).unwrap_or_default();
        if sides.starts_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        let next = next.unwrap_or_default();
        let of_two = |(first, second, _): &&(&str, [&str; 2], &str)| {
            word.eq_ignore_ascii_case(first) && is(next, second)
        };
        let (length, power) = word.split_at(word.len() - usize::from(word.ends_with(['2', '3'])));
        let mut unit = if let Some((.., name)) = OF_TWO_WORDS.iter().find(of_two) {
            self.at += 1;
            name.to_string()
        } else if let Some(t) = temperature(next).filter(|_| is(word, &DEGREES)) {
            self.at += 1;
            t.into()
        } else if let Some(t) = temperature(word).filter(|_| self.temperatures) {
            t.into()
        } else if !power.is_empty() && LENGTHS.contains(&length) {
            format!("{}^{power}", renamed(length).unwrap_or(length))
        } else {
            renamed(word).unwrap_or(word).into()
        };
        if self.take('^') {
            // `sin 30°^2`: of the angle, or of its sine?
            if is(word, &DEGREES) {
                return None;
            }
            unit = format!("{unit}^{}", self.exponent()?);
        }
        Some(unit)
    }

    /// The power of a unit, and not of its number: `2`, `-1` or `(-1)`.
    fn exponent(&mut self) -> Option<String> {
        let bracket = self.take('(');
        let sign = if self.take('-') { "-" } else { "" };
        let Number(n) = self.kind(self.at)? else {
            return None;
        };
        self.at += 1;
        // (Of a unit fend works out every power, `ft^-12345` too.)
        let (power, size) = sized(n);
        self.too_much |= power > UNIT_POWER || size > SMALL_POWER;
        if (bracket && !self.take(')')) || matches!(self.kind(self.at), Some(Sign('^'))) {
            return None;
        }
        Some(format!("{sign}{n}"))
    }

    /// What the answer is turned into: a unit or a base, for fend; or so many digits.
    fn target(&mut self) -> Option<Option<String>> {
        match self.kind(self.at)? {
            Sign('%') => {
                self.at += 1;
                Some(Some("%".into()))
            }
            Sign(_) => None,
            Number(n) => {
                let how = self.tokens.get(self.at + 1)?.word()?;
                self.at += 2;
                let n = n.parse().ok().filter(|n| *n <= DIGITS_MOST)?;
                self.digits = Some(match &*how.to_lowercase() {
                    "dp" => Digits::Decimals(n),
                    "sf" if n > 0 => Digits::Significant(n),
                    _ => return None,
                });
                Some(None)
            }
            Word(w) if is(w, &["base"]) => {
                let Number(n) = self.kind(self.at + 1)? else {
                    return None;
                };
                self.at += 2;
                Some(Some(format!("base {n}")))
            }
            Word(w) if is(w, &["in"]) || self.is_unit(self.at) => self.unit().map(Some),
            Word(_) => None,
        }
    }
}
