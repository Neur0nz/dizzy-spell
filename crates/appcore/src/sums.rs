//! Answers to sums typed in the query: arithmetic, units, trigonometry, dice and dates. `fend`
//! does the long arithmetic and the units, from what [`read`] makes of the text: the reader keeps
//! from it what it would never end, and works out most functions itself, as it can tell how many of
//! their digits are right. This decides what is a sum and what is a file's name, and does the dice
//! and the dates itself: fend 1.5.9 cannot be told the date, and works out the odds of every total
//! before it rolls, which for `1000d1000` takes over a minute that nothing interrupts.
//!
//! Only a clear sum is answered while files are searched too ([`clear`]), as Enter then copies the
//! answer rather than opening a file: `2024-05`, `24/12` and `sin 30` are names. An `=` in front
//! has anything worked out ([`forced`]).

use std::hash::{BuildHasher, Hasher, RandomState};
use std::time::{Duration, Instant};

use chrono::{Datelike, Days, Months, NaiveDate};
use read::{is, Digits, Read, DEGREES, FUNCTIONS, INTO, OF_ANGLES, WORDS};

mod exact;
mod read;

/// What forces an answer, as the query's first character.
pub const FORCE: char = '=';

/// The longest text read as a sum, in bytes.
const LONGEST: usize = 200;
/// The longest answer: past this it is cut, and no use to anyone.
const LONGEST_ANSWER: usize = 2_000;
const DICE_MOST: u32 = 100;
const WHAT_DICE: &str = "Up to 100 dice are rolled at once, such as 2d6 + 3 or d20.";
const SIDES_MOST: u32 = 1_000_000;
/// The dice named one by one beside their total.
const DICE_NAMED: usize = 12;

/// How long an answer may take: the window waits for it. Nearly all take well under a
/// millisecond; `9^9^9` would take for ever. (An unoptimized build is slower, and its tests run
/// beside others.)
const WITHIN: Duration = match cfg!(any(test, debug_assertions, target_family = "wasm")) {
    true => Duration::from_secs(2),
    false => Duration::from_millis(25),
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    /// As it is shown: "≈ 158.7328287731 lbs", "9,460,730 km".
    pub shown: String,
    /// As it is copied: without the "≈" or the thousands' commas.
    pub copied: String,
    /// What else to say of it: each die, or how an angle was read.
    pub note: Option<String>,
    /// Dice were rolled: another roll gives another answer.
    pub rolled: bool,
}

impl Answer {
    fn plain(text: String) -> Answer {
        Answer {
            shown: text.clone(),
            copied: text,
            note: None,
            rolled: false,
        }
    }
}

/// The answer to `text`, if it is clearly a sum and not the name of a file.
pub fn clear(text: &str) -> Option<Answer> {
    let text = text.trim();
    if !is_clear(text) {
        return None;
    }
    let answer = forced(text).ok()?;
    // Nothing was worked out.
    (answer.copied != text).then_some(answer)
}

/// The answer to what follows an `=`, or why there is none.
pub fn forced(text: &str) -> Result<Answer, String> {
    forced_within(text, WITHIN)
}

/// [`forced`] with more time than the window has, for tests that run beside others.
#[doc(hidden)]
pub fn forced_within(text: &str, within: Duration) -> Result<Answer, String> {
    let today = chrono::Local::now().date_naive();
    answer_on(text, today, &mut random, within)
}

fn answer_on(
    text: &str,
    today: NaiveDate,
    random: &mut dyn FnMut() -> u64,
    within: Duration,
) -> Result<Answer, String> {
    let text = text.trim();
    if text.len() > LONGEST {
        return Err("That is too long to work out here.".into());
    }
    if let Some(rolls) = dice(text) {
        return roll(&rolls?, random);
    }
    if names_dice(text) {
        return Err(WHAT_DICE.into());
    }
    if let Some(date) = dates(text, today) {
        return date.map(Answer::plain);
    }
    if text.contains(['$', '€', '£', '¥', '₪']) {
        return Err(NO_CURRENCIES.into());
    }
    if !commas_group(text) {
        return Err("Write decimals with a dot: 1.5, not 1,5.".into());
    }
    let until = Instant::now() + within;
    let mut read = read::read(text, until).ok_or(NOT_YET)?;
    if read.unreal {
        return Err(why_not(NOT_REAL));
    }
    if read.too_much {
        return Err(TOO_MUCH.into());
    }
    let mut told = fend(&read, within);
    // A small letter where fend wants a capital one, or the other way round (`72 KG`).
    if matches!(&told, Err(e) if e.starts_with(UNKNOWN)) {
        let small = read::read(&text.to_lowercase(), until);
        if let Some(small) = small.filter(|s| !s.unreal && !s.too_much) {
            if let Ok(answer) = fend(&small, within) {
                (read, told) = (small, Ok(answer));
            }
        }
    }
    let told = told.map_err(|e| why_not(&e))?;
    if told.is_empty() || told.contains(['\n', '\\', '{']) {
        return Err(NOT_YET.into());
    }
    if read.in_a_base && (read.about || told.starts_with(ABOUT)) {
        return Err("Only an exact number is written in another base.".into());
    }
    let mut answer = shaped(&told, &read);
    // (Asked of what is shown: `1.5^1740` has 1,740 decimals, of which ten are.)
    if answer.shown.len() > LONGEST_ANSWER {
        return Err("The answer is too long to show.".into());
    }
    answer.note = read.note.map(String::from);
    Ok(answer)
}

/// How fend begins an answer that is not exact.
const ABOUT: &str = "approx. ";
/// The digits it is asked for, to round them here. It raises the wrong one when zeros stand before
/// its cut: to it `10.007 to 2 dp` is 11, and `1000 / 965` ends in 944 where 94301 is right. (Asked
/// for no number of them it also looks for digits that recur, which takes 150 ms for the interest
/// of a 30 year loan, `(1 + 0.05/12)^360`, and 1.4 ms with one.)
const FULL: usize = 40;
/// The decimals shown when none were asked for, of a number that has more than `LONG`.
const DECIMALS: usize = 10;
const LONG: usize = 12;
/// The zeros after the dot from which a number is written as `6.7e-11`.
const SMALL: usize = 6;

const NO_CURRENCIES: &str = "Currencies are left out: their rates come from the internet.";
const TOO_MUCH: &str = "That is too much to work out here.";
const NOT_YET: &str = "This is not a sum yet.";
const UNKNOWN: &str = "unknown identifier";

/// fend's own words for why it has no answer, as the window says them.
fn why_not(e: &str) -> String {
    if let Some(name) = e.strip_prefix(UNKNOWN) {
        let name = name.trim().trim_matches('\'');
        return format!("“{name}” is no unit or function it knows.");
    }
    if e.contains("exchange rates") {
        return NO_CURRENCIES.into();
    }
    if e.contains("incompatible") {
        return "These units do not go together.".into();
    }
    if e.contains("division by zero") || e.contains("modulo by zero") {
        return "Nothing can be divided by zero.".into();
    }
    if e == NOT_REAL {
        return "It has no real number for an answer.".into();
    }
    if e == INTERRUPTED {
        return TOO_MUCH.into();
    }
    NOT_YET.into()
}

const INTERRUPTED: &str = "interrupted";

struct Until(Instant);

impl fend_core::Interrupt for Until {
    fn should_interrupt(&self) -> bool {
        Instant::now() >= self.0
    }
}

/// What `ask` is told by fend. On a thread of its own, left behind should it neither end nor
/// heed the time it was given, so that no sum holds up the window or takes it down.
fn on_a_thread(
    within: Duration,
    ask: impl FnOnce(&mut dyn FnMut(&str) -> Told) -> Told + Send + 'static,
) -> Told {
    let (tell, told) = std::sync::mpsc::channel();
    let until = Until(Instant::now() + within);
    let work = move || {
        let mut context = fend_core::Context::new();
        let _ = tell.send(ask(&mut |text| {
            let answer = fend_core::evaluate_with_interrupt(text, &mut context, &until)?;
            let answer = answer.get_main_result().trim().to_string();
            match is_imaginary(&answer) {
                true => Err(NOT_REAL.into()),
                false => Ok(answer),
            }
        }));
    };
    match cfg!(target_family = "wasm") {
        // A page in a browser has one thread.
        true => work(),
        false => drop(oskit::spawn("sum", work)),
    }
    let told = told.recv_timeout(2 * within);
    told.unwrap_or_else(|_| Err(INTERRUPTED.into()))
}

/// An answer in fend's words, or what is wrong.
type Told = Result<String, String>;

/// fend's answer to a part of a sum, if it has one.
fn asked(text: &str, until: Instant) -> Option<String> {
    let within = until.checked_duration_since(Instant::now())?;
    let text = text.to_string();
    on_a_thread(within, move |ask| ask(&text)).ok()
}

/// fend's answer to what was read.
fn fend(read: &Read, within: Duration) -> Told {
    let (text, calls) = (read.text.clone(), read.calls.clone());
    let as_it_comes = read.in_a_base || read.written;
    on_a_thread(within, move |ask| {
        // fend's functions stop at the largest number a machine has, and say nothing of it.
        for call in &calls {
            if ask(call)?.contains("1844674407370955161") {
                return Err(INTERRUPTED.into());
            }
        }
        if as_it_comes {
            return ask(&text);
        }
        // The digits of an answer that is not exact: before the dot, and from the first that is
        // no zero to the last.
        let digits = |told: &str| {
            let number = told.trim_start_matches(ABOUT).trim_start_matches('-');
            let number = number.split([' ', '°', '%']).next().unwrap_or_default();
            let whole = number.split('.').next().unwrap_or_default().len();
            (whole, number.replace('.', "").trim_matches('0').len())
        };
        let mut full = ask(&format!("{text} to {FULL} sf"))?;
        if !full.starts_with(ABOUT) {
            return Ok(full);
        }
        let (whole, mut said) = digits(&full);
        let mut enough = FULL / 2;
        if whole >= FULL {
            enough = whole + DECIMALS + 2;
            full = ask(&format!("{text} to {enough} sf"))?;
            said = digits(&full).1;
        }
        // With only a few digits, the others are zeros and the cut may have been wrong again;
        // then the shorter answer is right, as the digits after it are zeros too. (It takes
        // 10 ms where there are hundreds.)
        match said < enough {
            true => ask(&text),
            false => Ok(full),
        }
    })
}

const NOT_REAL: &str = "no real number";

/// Whether fend's answer has the root of -1 in it: `0 + 2i`.
fn is_imaginary(told: &str) -> bool {
    told.split_whitespace().any(|w| {
        w.strip_suffix('i').is_some_and(|n| {
            n.chars()
                .all(|c| c.is_ascii_digit() || c == '.' || c == '-')
        })
    })
}

/// fend's answer made ready to show: rounded where it is not exact, "≈" for its "approx.", and
/// commas between the thousands of a decimal number.
fn shaped(told: &str, read: &Read) -> Answer {
    let (mut about, rest) = match told.strip_prefix(ABOUT) {
        Some(rest) => (true, rest),
        None => (read.about, told),
    };
    let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
    let (mut sign, number) = match rest.strip_prefix('-') {
        Some(number) => ("-", number),
        None => ("", rest),
    };
    let (whole, after) = number.split_at(digits(number));
    let fraction = after.strip_prefix('.').unwrap_or_default();
    let fraction = &fraction[..digits(fraction)];
    let dot = usize::from(!fraction.is_empty());
    let unit = &after[dot + fraction.len()..];
    // A decimal number, and not the `0.00(3)`, the `3/8` or the `1.50a` that were asked for.
    let decimal =
        !read.in_a_base && !read.written && (unit.is_empty() || unit.starts_with([' ', '°', '%']));
    let (mut whole, mut fraction) = (whole.to_string(), fraction.to_string());
    let mut power = String::new();
    if decimal && (about || read.digits.is_some() || fraction.len() > LONG) {
        let first = |n: &str| n.bytes().position(|d| d != b'0');
        let zeros = first(&fraction).filter(|_| first(&whole).is_none());
        // The decimals that so many digits are.
        let significant = |whole: &str, fraction: &str, n: usize| {
            let before = first(&format!("{whole}{fraction}")).unwrap_or(0);
            (before + n) as i64 - whole.len() as i64
        };
        let places = match read.digits {
            Some(Digits::Decimals(n)) => n as i64,
            Some(Digits::Significant(n)) => significant(&whole, &fraction, n),
            None => {
                if let Some(zeros) = zeros.filter(|z| *z >= SMALL && !read.leaves_noise) {
                    // As the number before the power of ten.
                    fraction.drain(..zeros);
                    whole = fraction.remove(0).into();
                    let nines = || rounded(&whole, &fraction, DECIMALS as i64).0 == "10";
                    power = format!("e-{}", zeros + usize::from(!nines()));
                    if nines() {
                        (about, whole, fraction) = (true, "1".into(), String::new());
                    }
                }
                DECIMALS as i64
            }
        };
        let sure = read.sure.filter(|_| about);
        let sure = sure.map_or(i64::MAX, |n| significant(&whole, &fraction, n));
        let places = places.min(sure);
        let cut;
        (whole, fraction, cut) = match read.sure {
            Some(0) if about => ("0".into(), String::new(), true),
            _ => rounded(&whole, &fraction, places),
        };
        about |= cut;
        if first(&whole).is_none() && fraction.is_empty() {
            sign = "";
        }
    }
    let point = if fraction.is_empty() { "" } else { "." };
    let grouped = match decimal {
        true => thousands(&whole),
        false => whole.clone(),
    };
    let about = if about { "≈ " } else { "" };
    Answer {
        shown: format!("{about}{sign}{grouped}{point}{fraction}{power}{unit}"),
        copied: format!("{sign}{whole}{point}{fraction}{power}{unit}"),
        note: None,
        rolled: false,
    }
}

/// The number `whole.fraction` with so many decimals (for -2, in hundreds), no zeros at its end,
/// and whether anything was cut off.
fn rounded(whole: &str, fraction: &str, places: i64) -> (String, String, bool) {
    let mut digits: Vec<u8> = whole.bytes().chain(fraction.bytes()).collect();
    let mut point = whole.len();
    let keep = usize::try_from(point as i64 + places).unwrap_or(0);
    let mut cut = false;
    if keep < digits.len() {
        cut = digits[keep..].iter().any(|d| *d != b'0');
        let up = digits[keep] >= b'5';
        digits.truncate(keep);
        if up {
            let nines = digits.iter().rev().take_while(|d| **d == b'9').count();
            let last = digits.len() - nines;
            digits[last..].fill(b'0');
            match last.checked_sub(1) {
                Some(at) => digits[at] += 1,
                None => {
                    digits.insert(0, b'1');
                    point += 1;
                }
            }
        }
        digits.resize(digits.len().max(point), b'0');
    }
    let text = |d: &[u8]| String::from_utf8_lossy(d).into_owned();
    let fraction = text(&digits[point..]);
    (
        text(&digits[..point]),
        fraction.trim_end_matches('0').into(),
        cut,
    )
}

/// "21290" -> "21,290", of any length.
fn thousands(digits: &str) -> String {
    let mut out = String::with_capacity(digits.len() * 4 / 3);
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    out
}

// What is a sum.

fn is_clear(text: &str) -> bool {
    if text.is_empty() || text.len() > LONGEST {
        return false;
    }
    // What the search has a meaning for, and no sum does.
    if text.contains(['|', '?', '&', '#', '~', '_', '$', '[', ']']) {
        return false;
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    if words[0].eq_ignore_ascii_case("roll") {
        return words.len() > 1 && dice(text).is_some_and(|d| d.is_ok());
    }
    if words[0].eq_ignore_ascii_case("days") {
        return words.len() == 3 && is(words[1], &["until", "till", "to", "since"]);
    }
    if words.len() > 1 && date_start(words[0]).is_some() {
        // (`2024-05-01 - notes` is no date it can work with, and has no answer.) From one date to
        // another is what a folder is called.
        let written = |w: &str| date_start(w) == Some(None);
        return !(written(words[0]) && written(words[words.len() - 1]));
    }
    let called = |f: &str| {
        text.strip_prefix(f)
            .is_some_and(|rest| rest.starts_with('('))
    };
    if FUNCTIONS.iter().any(|f| called(f)) {
        return true;
    }
    let degrees = |w: &&str| w.contains('°') || is(w, &DEGREES);
    if OF_ANGLES.contains(&words[0]) && words.iter().any(degrees) {
        return true;
    }
    let starts = text
        .starts_with(|c: char| c.is_ascii_digit() || matches!(c, '.' | '(' | '-' | '−'))
        || matches!(words[0], "pi" | "π");
    let digits = |w: &str| w.contains(|c: char| c.is_ascii_digit());
    if !starts || !(digits(text) || text.contains("pi") || text.contains('π')) {
        return false;
    }
    if zero_first(text) || may_be_years(text) {
        return false;
    }
    let between = |i: usize| i > 0 && i + 1 < words.len();
    words.iter().enumerate().any(|(i, w)| match *w {
        "+" | "-" | "−" | "*" | "×" | "·" | "/" | "÷" | "^" | "**" => between(i),
        "of" | "off" => between(i) && text[..offset(text, w)].trim_end().ends_with('%'),
        w if is(w, &WORDS) => between(i) && digits(words[i - 1]) && digits(words[i + 1]),
        w if is(w, &INTO) => between(i) && !words[i + 1].bytes().all(|b| b.is_ascii_digit()),
        w => joined(w),
    })
}

/// Where the part `w` of `text` begins.
fn offset(text: &str, w: &str) -> usize {
    w.as_ptr() as usize - text.as_ptr() as usize
}

/// Whether `word` is a sum written without spaces: `12*34`, `(2+3)/4`, `100/7`. One with only a
/// `-` is a name, and so is a `/` between what may be the parts of a date.
fn joined(word: &str) -> bool {
    let operand = |c: char| c.is_ascii_digit() || matches!(c, '(' | ')' | '.' | '%' | 'π');
    let mut chars = word.char_indices().peekable();
    let mut before = None;
    while let Some((at, c)) = chars.next() {
        let after = chars.peek().map(|(_, c)| *c);
        let amid = before.is_some_and(operand)
            && after.is_some_and(|c| operand(c) || matches!(c, '-' | '−'));
        match c {
            '+' | '*' | '×' | '·' | '÷' | '^' if amid => return true,
            '/' if amid && !may_be_date(&word[..at], &word[at + 1..]) => return true,
            _ => {}
        }
        before = Some(c);
    }
    false
}

/// Whether `a/b` may be a day and a month, a month and a year, or a folder in another.
fn may_be_date(a: &str, b: &str) -> bool {
    let (Ok(a), Ok(b)) = (a.parse::<u32>(), b.parse::<u32>()) else {
        // More than two numbers with a slash between them.
        let days = a.contains('-') && !a.contains('(');
        return days || a.contains('/') || b.contains('/');
    };
    (a <= 31 && b <= 31) || is_year(a) || is_year(b)
}

fn is_year(n: u32) -> bool {
    (1900..2100).contains(&n)
}

/// Whether `text` is days, months and years with only a `-` or a `/` between them, spaces or none:
/// `12 - 10 - 2024`, `2023/24 - 2024/25`. `10 - 4` may be a date too, and is far more often a sum.
fn may_be_years(text: &str) -> bool {
    // `24.12 - 31.12`, `2024.05 - 2024.06`.
    let month = |day: &str| {
        let (day, month) = day.trim().split_once('.')?;
        let day: u32 = day.parse().ok()?;
        let fits = month.len() == 2 && (1..=12).contains(&month.parse::<u32>().ok()?);
        (fits && ((1..=31).contains(&day) || is_year(day))).then_some(())
    };
    if text.contains('.') && text.split(['-', '−']).all(|day| month(day).is_some()) {
        return true;
    }
    let parts: Option<Vec<u32>> = text
        .split(['-', '−', '/'])
        .map(|n| n.trim().parse().ok())
        .collect();
    parts.is_some_and(|parts| {
        let year = parts.iter().any(|n| is_year(*n));
        (year || parts.len() > 2) && parts.iter().all(|n| *n <= 31 || is_year(*n))
    })
}

/// Whether a number starts with a zero that says nothing, as the parts of dates and phone numbers
/// do and those of sums do not.
fn zero_first(text: &str) -> bool {
    let mut before = ' ';
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        let number = !(before.is_alphanumeric() || matches!(before, '.' | ','));
        if c == '0' && number && chars.peek().is_some_and(char::is_ascii_digit) {
            return true;
        }
        before = c;
    }
    false
}

/// Whether every comma stands between thousands. fend leaves them all out, and would read `1,5`
/// as fifteen.
fn commas_group(text: &str) -> bool {
    let mut numbers = text.split(|c: char| !(c.is_ascii_digit() || c == ',' || c == '.'));
    numbers.all(|n| {
        let mut parts = n.split('.').next().unwrap_or_default().split(',');
        let first = parts.next().unwrap_or_default().len();
        let mut more = parts.peekable();
        let grouped = more.peek().is_none() || (1..=3).contains(&first);
        let fraction = n.split_once('.').is_some_and(|(_, f)| f.contains(','));
        grouped && more.all(|p| p.len() == 3) && !fraction
    })
}

// Dice.

/// A part of a roll: this many dice of so many sides, or a number; added or taken away.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Part {
    Dice { n: u32, sides: u32, plus: bool },
    Number(i64),
}

/// The dice of `roll 2d6 + 3`, `roll d20` or `2d6`; an error for more than are rolled here.
/// `None` when it is no roll.
fn dice(text: &str) -> Option<Result<Vec<Part>, String>> {
    let text = text.trim().to_ascii_lowercase();
    let text = text.strip_prefix("roll ").unwrap_or(&text);
    let mut parts = Vec::new();
    let mut plus = true;
    let text: String = text.split_whitespace().collect();
    for piece in text.split_inclusive(['+', '-']) {
        let (piece, next) = match piece.strip_suffix(['+', '-']) {
            Some(p) => (p, Some(piece.ends_with('+'))),
            None => (piece, None),
        };
        let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let part = match piece.split_once('d') {
            Some((n, sides)) if (n.is_empty() || digits(n)) && digits(sides) => {
                let n = if n.is_empty() { Ok(1) } else { n.parse() };
                let (n, sides) = (n.unwrap_or(u32::MAX), sides.parse().unwrap_or(u32::MAX));
                Part::Dice { n, sides, plus }
            }
            None if digits(piece) => {
                let n: i64 = piece.parse::<u32>().ok()?.into();
                Part::Number(if plus { n } else { -n })
            }
            _ => return None,
        };
        parts.push(part);
        plus = next.unwrap_or(true);
    }
    let count = |p: &Part| match p {
        Part::Dice { n, .. } => u64::from(*n),
        Part::Number(_) => 0,
    };
    let any = |p: &Part| matches!(p, Part::Dice { .. });
    if !parts.iter().any(any) || text.ends_with(['+', '-']) {
        return None;
    }
    let fair = |p: &Part| match p {
        Part::Dice { n, sides, .. } => *n > 0 && (1..=SIDES_MOST).contains(sides),
        Part::Number(_) => true,
    };
    if parts.iter().map(count).sum::<u64>() > DICE_MOST.into() || !parts.iter().all(fair) {
        return Some(Err(WHAT_DICE.into()));
    }
    Some(Ok(parts))
}

/// Whether there are dice anywhere in `text`, which fend must not get (see the top of the file).
fn names_dice(text: &str) -> bool {
    let hexadecimal = |c: char| c.is_ascii_hexdigit() || c == 'x';
    let text = text.to_ascii_lowercase();
    text.match_indices('d').any(|(at, _)| {
        let before = &text[..at];
        let word = &before[before.trim_end_matches(hexadecimal).len()..];
        let sides = text[at + 1..].starts_with(|c: char| c.is_ascii_digit());
        sides && !word.starts_with("0x") && !before.ends_with(char::is_alphabetic)
    })
}

fn roll(parts: &[Part], random: &mut dyn FnMut() -> u64) -> Result<Answer, String> {
    let mut total = 0i64;
    let mut came = Vec::new();
    for part in parts {
        match *part {
            Part::Number(n) => total += n,
            Part::Dice { n, sides, plus } => {
                for _ in 0..n {
                    let side = (random() % u64::from(sides)) as i64 + 1;
                    total += if plus { side } else { -side };
                    came.push(side.to_string());
                }
            }
        }
    }
    let named = came.len() <= DICE_NAMED && (came.len() > 1 || parts.len() > 1);
    let total = total.to_string();
    Ok(Answer {
        note: named.then(|| format!("rolled {}", came.join(", "))),
        rolled: true,
        ..Answer::plain(total)
    })
}

/// A number nobody can tell beforehand: the standard library seeds its hash maps with one from
/// the system.
fn random() -> u64 {
    RandomState::new().build_hasher().finish()
}

// Dates.

fn date_start(word: &str) -> Option<Option<i64>> {
    Some(match word.to_ascii_lowercase().as_str() {
        "today" => Some(0),
        "tomorrow" => Some(1),
        "yesterday" => Some(-1),
        w if w.len() == 10 && w.parse::<NaiveDate>().is_ok() => None,
        _ => return None,
    })
}

fn date_of(word: &str, today: NaiveDate) -> Option<NaiveDate> {
    match date_start(word)? {
        Some(by) => moved(today, by, "day"),
        None => word.parse().ok(),
    }
}

/// `date` and `n` units later, or earlier.
fn moved(date: NaiveDate, n: i64, unit: &str) -> Option<NaiveDate> {
    let (by, back) = (n.unsigned_abs(), n < 0);
    let days = |by: u64| match back {
        true => date.checked_sub_days(Days::new(by)),
        false => date.checked_add_days(Days::new(by)),
    };
    let months = |by: u64| {
        let by = Months::new(u32::try_from(by).ok()?);
        match back {
            true => date.checked_sub_months(by),
            false => date.checked_add_months(by),
        }
    };
    let to = match unit.to_ascii_lowercase().trim_end_matches('s') {
        "day" => days(by),
        "week" => days(by.checked_mul(7)?),
        "month" => months(by),
        "year" => months(by.checked_mul(12)?),
        _ => None,
    };
    to.filter(|d| (1..=9999).contains(&d.year()))
}

/// The days between two dates, or a date some days, weeks, months or years from one:
/// `today + 3 weeks`, `2027-01-01 - today`, `days until 2027-01-01`. `None` when it is about no
/// date.
fn dates(text: &str, today: NaiveDate) -> Option<Result<String, String>> {
    let words: Vec<&str> = text.split_whitespace().collect();
    let between = |from: NaiveDate, to: NaiveDate| {
        let days = (to - from).num_days();
        let s = if days.abs() == 1 { "" } else { "s" };
        format!("{days} day{s}")
    };
    let not_yet = || Some(Err(NOT_YET.to_string()));
    if words
        .first()
        .is_some_and(|w| w.eq_ignore_ascii_case("days"))
    {
        let [_, how, date] = words.as_slice() else {
            return None;
        };
        let date = date_of(date, today);
        return match (how.to_ascii_lowercase().as_str(), date) {
            ("until" | "till" | "to", Some(date)) => Some(Ok(between(today, date))),
            ("since", Some(date)) => Some(Ok(between(date, today))),
            _ => None,
        };
    }
    let mut date = date_of(words.first()?, today)?;
    let mut rest = &words[1..];
    if let ["-" | "−", other] = rest {
        if let Some(other) = date_of(other, today) {
            return Some(Ok(between(other, date)));
        }
    }
    while let [sign @ ("+" | "-" | "−"), n, unit, more @ ..] = rest {
        let n = n.parse::<u32>().ok().map(i64::from);
        let by = n.map(|n| if *sign == "+" { n } else { -n });
        let Some(to) = by.and_then(|by| moved(date, by, unit)) else {
            return not_yet();
        };
        (date, rest) = (to, more);
    }
    match rest {
        [] => Some(Ok(date.format("%A, %-d %B %Y").to_string())),
        _ => not_yet(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn on() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, 24).unwrap()
    }

    /// The answer to `=text`, with every die showing its third side.
    fn told(text: &str) -> Result<Answer, String> {
        answer_on(text, on(), &mut || 2, WITHIN)
    }

    #[track_caller]
    fn says(cases: &[(&str, &str)]) {
        for (text, shown) in cases {
            let answer = told(text).map(|a| a.shown);
            assert_eq!(answer.as_deref(), Ok(*shown), "{text}");
        }
    }

    #[test]
    fn sums_and_functions() {
        says(&[
            ("12*34", "408"),
            ("(2+3)/4", "1.25"),
            ("0.1 + 0.2", "0.3"),
            ("1/3", "≈ 0.3333333333"),
            ("2^10", "1,024"),
            ("-7 * 1000", "-7,000"),
            ("1,234 + 5", "1,239"),
            ("10 choose 3", "120"),
            ("15 mod 4", "3"),
            ("sqrt(2)", "≈ 1.4142135624"),
            ("5!", "120"),
            ("log 100", "≈ 2"),
            ("255 to hex", "ff"),
            ("255 in binary", "11111111"),
            ("0xff to decimal", "255"),
            ("0.375 to fraction", "3/8"),
            ("3.1416 to fraction", "3927/1250"),
            ("1/300 to float", "0.00(3)"),
            ("1.31494140625 to hex", "1.50a"),
            ("3.14159 to 2 dp", "≈ 3.14"),
            ("100 to base 7", "202"),
            ("2024 to roman", "MMXXIV"),
            ("2^3^2", "512"),
            ("-2^2", "-4"),
            ("2²", "4"),
            ("2**3", "8"),
            ("2(3+4)", "14"),
            ("3x4 + 1", "13"),
            ("√16 + 1", "5"),
            ("(1+2", "3"),
            ("1e3 + 1", "1,001"),
            ("2^64", "18,446,744,073,709,551,616"),
            ("2 * 5 choose 2", "20"),
            ("17 % (5 + 2) + 1", "4"),
            ("1 1/2 + 1", "2.5"),
        ]);
        // The space of thousands, or a fraction after a whole?
        for text in ["10 500/3", "1 200/4", "100/2 1/2"] {
            assert!(told(text).is_err(), "{text}");
        }
        // Taking away or what is left of a division?
        assert!(told("17 % -5 + 1").is_err());
    }

    #[test]
    fn answers_are_rounded_where_they_are_cut() {
        says(&[
            ("10.007 to 2 dp", "≈ 10.01"),
            ("0.006 to 2 dp", "≈ 0.01"),
            ("0.004 to 2 dp", "≈ 0"),
            ("-0.004 to 2 dp", "≈ 0"),
            ("9.996 to 2 dp", "≈ 10"),
            ("99.5 to 0 dp", "≈ 100"),
            ("1.5 to 2 dp", "1.5"),
            ("10.07 to 3 sf", "≈ 10.1"),
            ("0.0012345 to 2 sf", "≈ 0.0012"),
            ("12345 to 2 sf", "≈ 12,000"),
            ("99999 to 2 sf", "≈ 100,000"),
            ("19.99 * 1.0508 to 2 dp", "≈ 21.01"),
            ("1000 / 965", "≈ 1.0362694301"),
            ("4 m to ft", "≈ 13.1233595801 ft"),
            ("sqrt(9.0000000004)", "≈ 3.0000000001"),
            ("5 + 1/15000000000", "≈ 5.0000000001"),
            ("2/3 to %", "≈ 66.6666666667%"),
            // Too small for ten decimals.
            ("1 / 15000000000", "≈ 6.6666666667e-11"),
            ("10 m to au", "≈ 6.6845871223e-11 au"),
            ("-1 / 3e20", "≈ -3.3333333333e-21"),
            ("exp(-50)", "≈ 1.928749848e-22"),
            // But the last digits of a root are no number.
            ("sqrt(2) * sqrt(2) - 2", "≈ 0"),
            ("cos 90°", "0"),
            // The interest of a loan, well within the time there is.
            ("1000 * (1 + 0.05/12)^(12*30)", "≈ 4,467.7443140061"),
            ("1.05^30", "≈ 4.3219423752"),
            ("2^200 - 2^200 + 1.5", "1.5"),
            ("-2 + sqrt(2)^2", "≈ 0"),
            ("sqrt(2)^2 + -2", "≈ 0"),
            ("-3 + log(1000)", "≈ 0"),
            ("(5 - 2) * 10^-12 / 7", "≈ 4.2857142857e-13"),
            ("1.6e-19 * 3e6 * sin(60°)", "≈ 4.1569219382e-13"),
            // Where all of the 40 digits but the first are zeros.
            ("1 + e^-90", "≈ 1"),
            ("7.25 + 1/1.5e39", "≈ 7.25"),
            (
                "10^41 + 1/3",
                "≈ 100,000,000,000,000,000,000,000,000,000,000,000,000,000.3333333333",
            ),
        ]);
        let one = told("99999999/100000000 to 3 dp").unwrap();
        assert_eq!((&*one.shown, &*one.copied), ("≈ 1", "1"));
    }

    #[test]
    fn percents_are_those_of_a_shop() {
        says(&[
            ("20% of 350", "70"),
            ("350 + 20%", "420"),
            ("350 - 20%", "280"),
            ("100 * 2 + 20%", "240"),
            ("15% off 200", "170"),
            ("80 kg - 10%", "72 kg"),
            ("80 kg - 10% to lb", "≈ 158.7328287731 lbs"),
            ("350 + 20% + 10", "430"),
            ("(100 + 20%) * 2", "240"),
            ("100 + 10% + 10%", "121"),
            ("100 - 10% - 10%", "81"),
            ("100 + 20% of 50", "110"),
            // Beside no sum they are hundredths, and among themselves percents.
            ("100 / 20%", "500"),
            ("200 * 15%", "30"),
            ("10% + 5", "5.1"),
            ("50% + 10%", "60%"),
            ("50% of 50%", "25%"),
            ("1/4 to %", "25%"),
            ("10 % 3", "1"),
            ("200 + 5 percent", "210"),
            ("5 percent of 200", "10"),
        ]);
        assert!(told("20% 350").is_err() && told("1 of 3").is_err());
    }

    #[test]
    fn units_as_people_write_them() {
        says(&[
            ("72 kg to lb", "≈ 158.7328287731 lbs"),
            ("72 KG to LB", "≈ 158.7328287731 lbs"),
            ("72kg in lb", "≈ 158.7328287731 lbs"),
            ("5 miles into km", "8.04672 km"),
            ("5 ft in cm", "152.4 cm"),
            ("5 in to cm", "12.7 cm"),
            ("5in to cm", "12.7 cm"),
            ("5 in in cm", "12.7 cm"),
            ("10 cm to in", "≈ 3.937007874 inches"),
            ("6 ft 2 in to cm", "187.96 cm"),
            ("5'10\" to cm", "177.8 cm"),
            ("100 f to c", "≈ 37.7777777778 °C"),
            ("30c to f", "86 °F"),
            ("20 °C to K", "293.15 K"),
            ("2 gb to mb", "2,000 MB"),
            ("100 mbps to MB/s", "12.5 MB / s"),
            ("1 light year to km", "9,460,730,472,580.8 km"),
            ("20 degrees celsius to fahrenheit", "68 °F"),
            ("20 degrees c to f", "68 °F"),
            ("10 deg f in c", "≈ -12.2222222222 °C"),
            ("70 celsius to f", "158 °F"),
            ("20 c + 5 c", "25 °C"),
            ("100 mb/s to gb/s", "0.1 GB / s"),
            ("100 mbps to mb/s", "12.5 MB / s"),
            ("4 gib to gb", "4.294967296 GB"),
            ("5 GB to gib", "≈ 4.6566128731 GiB"),
            ("1 pb to tb", "1,000 TB"),
            ("100 km / 2 h", "50 km / h"),
            ("700 mb / 10 s", "70 MB / s"),
            ("5 l / 100 km", "0.05 l / km"),
            ("10 gb / 100 mb/s to s", "100 s"),
            ("100 km per hour to mph", "≈ 62.1371192237 mph"),
            ("km/h to m/s", "≈ 0.2777777778 m / s"),
            ("5 square meters to square feet", "≈ 53.8195520835 feet^2"),
            ("5 m2 to ft2", "≈ 53.8195520835 ft^2"),
            ("3 fluid ounces to ml", "88.7205886875 ml"),
            ("1/2 in to mm", "12.7 mm"),
            ("12\" to cm", "30.48 cm"),
            ("1 1/2 cups to ml", "354.88235475 ml"),
            ("1d 12h to hours", "36 hours"),
            ("1h 30m to min", "90 mins"),
            ("-10 f to c", "≈ -23.3333333333 °C"),
            ("(2+3) kg to g", "5,000 g"),
            ("1h30m to min", "90 mins"),
            ("3 fl oz to ml", "88.7205886875 ml"),
            ("5 mv to v", "0.005 V"),
            ("500 ML to L", "0.5 L"),
            ("500 mw to w", "0.5 W"),
            ("5 mhz to khz", "5,000 kHz"),
            ("20 c / 2", "10 °C"),
            ("5 c to km/s", "1,498,962.29 km / s"),
            // A power is the unit's alone.
            ("50 s^-1 to Hz", "50 Hz"),
            ("5 m^-1 * 2 m", "10"),
            ("5 m^(2) * 3", "15 m^2"),
            ("1/2/4 kg", "0.125 kg^-1"),
            ("2 J per square inch to J/m^2", "≈ 3,100.0062000124 J / m^2"),
        ]);
        assert_eq!(told("2 GB to MB").unwrap().copied, "2000 MB");
        assert_eq!(told("1/3").unwrap().copied, "0.3333333333");
    }

    #[test]
    fn angles_are_in_degrees_where_they_say_so() {
        says(&[
            ("sin 30°", "0.5"),
            ("cos 60 deg", "0.5"),
            ("sin(30°)", "0.5"),
            ("tan(45 deg)", "1"),
            ("sin(pi/2)", "1"),
            ("asin(0.5) to degrees", "≈ 30 degrees"),
            ("2 * sin 30°", "1"),
            ("1 + cos 60°", "1.5"),
            ("sin 30° + cos 60°", "1"),
            ("sin pi", "0"),
        ]);
        // Of a half, or half of it?
        assert!(told("sin pi/2").is_err() && told("sin 30°^2").is_err());
        // The one in degrees, the other in radians.
        assert!(told("sin(30° + 60)").is_err() && told("sin(2 * 30° + 30°)").is_ok());
        let note = |text: &str| told(text).unwrap().note;
        assert!(note("sin 30").unwrap().contains("radians"));
        assert!(note("asin(1)").unwrap().contains("to degrees"));
        assert!(note("2 * cos(1)").is_some() && note("sin(30 + 60)").is_some());
        for text in [
            "sin 30°",
            "sin(30 deg)",
            "sin(pi/2)",
            "asin(1) to deg",
            "sinh(1)",
        ] {
            assert_eq!(note(text), None, "{text}");
        }
    }

    #[test]
    fn dice() {
        says(&[
            ("roll d20", "3"),
            ("roll 2d6 + 1", "7"),
            ("2d6", "6"),
            ("Roll 2d6 - 1d4", "3"),
        ]);
        let note = |text: &str| told(text).unwrap().note;
        assert_eq!(note("roll 2d6 + 1").as_deref(), Some("rolled 3, 3"));
        assert_eq!(note("roll d20"), None);
        assert!(told("roll d6").unwrap().rolled && !told("1+1").unwrap().rolled);
        for text in ["roll 1000d1000", "roll 0d6", "2d0", "99999999999d6"] {
            assert!(told(text).unwrap_err().contains("dice"), "{text}");
        }
        // Nor are those that are no plain roll left to fend, which would not end.
        for text in [
            "roll 2d6 +",
            "1000d1000 * 2",
            "mean(1000d1000)",
            "2 * d20",
            ".0x1d6m + d6",
        ] {
            assert!(told(text).unwrap_err().contains("dice"), "{text}");
        }
        assert_eq!(told("0x1d5 to decimal").unwrap().copied, "469");
        // Every side comes, and no other.
        let mut sides = [0; 6];
        for _ in 0..600 {
            sides[forced("roll d6").unwrap().copied.parse::<usize>().unwrap() - 1] += 1;
        }
        assert!(sides.iter().all(|n| *n > 0), "{sides:?}");
    }

    #[test]
    fn dates() {
        says(&[
            ("today", "Thursday, 24 December 2026"),
            ("today + 3 weeks", "Thursday, 14 January 2027"),
            ("tomorrow - 1 year", "Thursday, 25 December 2025"),
            ("2024-01-31 + 1 month", "Thursday, 29 February 2024"),
            ("2024-01-31 + 1 month + 1 day", "Friday, 1 March 2024"),
            ("days until 2027-01-01", "8 days"),
            ("days since yesterday", "1 day"),
            ("2027-01-01 - today", "8 days"),
        ]);
        for text in ["today + 99999999 years", "today +", "today + 3 apples"] {
            assert!(told(text).is_err(), "{text}");
        }
    }

    #[test]
    fn why_there_is_no_answer() {
        for (text, why) in [
            ("5 +", "not a sum yet"),
            ("", "not a sum yet"),
            ("sin", "not a sum yet"),
            ("100 usd to eur", "Currencies"),
            ("5 kg to m", "do not go together"),
            ("5 / 0", "zero"),
            ("5 frobs to cm", "“frobs”"),
            // A metric one, or an American?
            ("5 tons to kg", "“tons”"),
            ("$100 to eur", "Currencies"),
            ("1,5 + 2", "with a dot"),
            ("2000!", "too long to show"),
            // Where fend stops at the largest number a machine has.
            ("sinh(1000)", "too much"),
            ("floor(1e40/7)", "too much"),
            ("floor(sqrt(2)*1e20)", "too much"),
            // What a power that is left out by a division does not undo.
            ("floor(sqrt(2)*1e20) + 7^5000 mod 5", "too much"),
            ("floor(1e40/7)^100 mod 7", "too much"),
            ("7^floor(1e40/7) mod 5", "too much"),
            ("-floor(-1e40/7)", "too much"),
            ("sqrt(-8)", "no real number"),
            ("(-8)^(1/3)", "no real number"),
            ("ln(0)", "no real number"),
            // Which fend would take seconds over that nothing interrupts.
            ("99^99^-99999", "too much"),
            ("1e-99999", "too much"),
            ("0.1 + 1e9^-12345", "too much"),
            // No digit of it is right.
            ("sin(1e25)", "too much"),
            ("tan(acos(1e-20))", "too much"),
            ("sin(exp(800))", "too much"),
            ("sin(2^exp(30))", "too much"),
            ("tan(1e25)", "too much"),
            ("atanh(tanh(27))", "too much"),
            ("atanh(2)", "no real number"),
            ("ln(sqrt(2)^2 - 2 + 1e-20)", "too much"),
            ("(sqrt(-1))^-1", "no real number"),
            ("4.18 J/g K", "not a sum yet"),
            ("1/3 to hex", "exact"),
            ("x: x + 1", "not a sum yet"),
            // Which nothing would stop once begun.
            ("1 << 1000000000", "not a sum yet"),
        ] {
            let e = told(text).expect_err(text);
            assert!(e.contains(why), "{text}: {e}");
        }
        assert!(told(&"(".repeat(100)).is_err() && told(&"1+".repeat(200)).is_err());
    }

    #[test]
    fn powers_that_are_no_short_fractions_are_worked_out_too() {
        says(&[
            ("exp(0.5)", "≈ 1.6487212707"),
            ("2^0.1234", "≈ 1.0892989913"),
            ("e^-0.693", "≈ 0.5000735957"),
            ("2^pi", "≈ 8.8249778271"),
            ("1.0001^10000", "≈ 2.7181459268"),
            ("(-1.0001)^10001", "≈ -2.7184177414"),
            // Past the largest number of a machine, and the smallest.
            ("0.5^1234.5 * 2^1234", "≈ 0.7071067812"),
            ("10000 choose 2", "49,995,000"),
            ("1000000 permute 2", "999,999,000,000"),
            ("5 choose 5", "1"),
            ("cbrt(-8)", "-2"),
            ("log(200!)", "≈ 374.89688864"),
            ("0^2.345", "0"),
        ]);
        // With more decimals than an answer may be long, of which ten are shown.
        let long = told("1.5^1740").unwrap().shown;
        assert!(long.starts_with("≈ 2,504,902,100,228,595,"), "{long}");
        assert!(long.ends_with(".2850118995"), "{long}");
    }

    #[test]
    fn short_fractions_are_exact_to_the_end() {
        says(&[
            // A machine's own numbers are a little to a side of these.
            ("sqrt(0.3 - 0.1*3)", "0"),
            ("sqrt(1.1^2 - 1.21)", "0"),
            ("sqrt(4.4^2 - 4*1.21*4)", "0"),
            ("acos(0.1*3/0.3)", "0"),
            ("floor(0.3/0.1)", "3"),
            ("floor(4.35*100)", "435"),
            ("ln(floor(0.3/0.1))", "≈ 1.0986122887"),
            ("(0.3/0.1)!", "6"),
            ("sqrt(1e20) - 1e10", "0"),
            ("floor(1e16)", "10,000,000,000,000,000"),
            ("round(2^60)", "1,152,921,504,606,846,976"),
            ("round(-2.5)", "-3"),
            ("exp(-(100-100)^2/(2*15^2))", "1"),
            ("sin(0^2 + 1)", "≈ 0.8414709848"),
            ("5^sqrt(0)", "1"),
            ("2^fib(5)", "32"),
            ("sin(30°)^2 + cos(30°)^2 - 1", "≈ 0"),
            ("sqrt(1 - sin(90°)^2)", "0"),
            ("tan(45°)", "1"),
            // Of what is not exact, the whole number it can only be.
            ("floor(ln(8)/ln(2))", "3"),
            ("floor(ln(1000)/ln(10))", "3"),
            ("ceil(log(125)/log(5))", "3"),
            ("floor(sqrt(50)) mod 4", "3"),
            ("(log2(8))!", "6"),
            ("log2(8) mod 2", "1"),
            ("1^-5.2650 mod 27", "1"),
            ("(3 - 5)^(8/8)", "-2"),
            ("(e + 1e6)^-2", "≈ 9.9999456346e-13"),
            ("floor(9.5°)", "9°"),
            ("round(0xff)", "0xff"),
            ("(0xff + 1)^2 mod 9", "0x7"),
            ("0xff choose 2", "0x7e81"),
            ("(3 choose 3)!", "1"),
            ("abs(-20%)", "0.2"),
            ("cos(1e20)", "≈ 0.7639704044"),
            ("sin(1e20°)", "≈ -0.984807753"),
            ("floor(abs(-1e10^0.5))", "100,000"),
        ]);
    }

    #[test]
    fn whole_numbers_beside_roots_and_powers() {
        says(&[
            ("ceil(243.35^4.9)", "≈ 492,644,476,467"),
            ("floor(7442^3.1)", "≈ 1,005,166,401,745"),
            ("floor(sqrt(5)*1e15)", "≈ 2,236,067,977,499,789"),
        ]);
    }

    #[test]
    fn digits_of_units_are_those_that_are_right() {
        says(&[
            ("1e6 m * sin(298.4)", "≈ 51,279.59029 m"),
            ("1000 km * tan(89°)", "≈ 57,289.96163076 km"),
            ("(52 choose 26)*sin(75.4)", "≈ 880,906,492,800"),
            ("1 kg * exp(20) * 3 - 1455495586 kg", "≈ 0.2294 kg"),
            ("10 N * cos(pi/4) + 5 N * cos(pi/2)", "≈ 7.0710678119 N"),
            ("1/3 m + 2 m * tan(pi)", "≈ 0.3333333333 m"),
            ("10 N / 3 + 5 N * cos(30° + 60°)", "≈ 3.3333333333 N"),
            ("1 km * sin(1) + 5 m", "≈ 0.8464709848 km"),
            ("sqrt(2 m^2) + 1 ft", "≈ 1.7190135624 m"),
            ("floor(1 day / 7 h)", "3"),
            ("floor(9.7 kg)", "9 kg"),
            ("ln(1 km / 1 m)", "≈ 6.907755279"),
            ("2 sin(1) - 0.05^1100", "≈ 1.6829419696"),
            ("0.31472^208 + cos(4.75^2.9)", "≈ -0.8238026453"),
        ]);
    }

    #[test]
    fn long_sums_that_people_work_with() {
        let loan = "300000*(0.06375/12)*(1+0.06375/12)^360/((1+0.06375/12)^360-1)";
        let other = "200000*0.004375*(1.004375^360)/(1.004375^360-1)";
        let loans = "250000*0.00541667*1.00541667^360/(1.00541667^360-1) \
                     - 250000*0.00479167*1.00479167^360/(1.00479167^360-1)";
        let years = "1.00407412^360+1.00327374^360+1.00246627^360+1.00165158^360";
        says(&[
            (loan, "≈ 1,871.6096964874"),
            (other, "≈ 1,104.4074042838"),
            ("(1 + 0.06375/12)^3000", "≈ 8,002,906.5597"),
            ("3^20000 / 3^19990", "59,049"),
            ("3000!/2998!", "8,997,000"),
            ("2790^2753 mod 3233", "65"),
            ("(10-3)^5500 mod 10", "1"),
            ("7^1000000000000 mod 13", "9"),
            ("2^100000 mod 7", "2"),
            // Units that leave none.
            ("100*0.5^(8 h/6 h)", "≈ 39.6850262992"),
            ("e^(-10 min / 5 min)", "≈ 0.1353352832"),
            ("2^(6 h / 2 h)", "8"),
            // Whole numbers of whole ones that are too long to work out here.
            ("floor(52!/51!)", "52"),
            ("floor(50!/(48!*2!))", "1,225"),
            ("round((52 choose 26)/1000)", "495,918,532,948"),
            ("round(100*(60 choose 30)*0.5^60)", "10"),
            ("(40!/38!) choose 2", "1,216,020"),
            ("floor(3 - 1/10^50)", "2"),
            ("ceil(3 + 1/10^50)", "4"),
            ("round(5/2 - 1/10^50)", "2"),
            ("ceil(pi/pi)", "1"),
            ("round(1000000*1.1^200)", "189,905,276,460,462"),
            ("round(100*2.2^40)", "4,976,307,776,169,513"),
            ("floor(3.3^30)", "3,592,677,187,515,959"),
            ("floor(-3.3^30)", "-3,592,677,187,515,960"),
            ("round(100*(1 - 365!/(342!*365^23)))", "51"),
            ("floor(log10(2^10000)) + 1", "3,011"),
            ("floor(log10(1000!)) + 1", "2,568"),
            ("floor(200!/198!)", "39,800"),
            ("floor(60!/50!)", "273,589,847,231,500,800"),
            // Several long powers at once.
            (loans, "≈ 121.23794001"),
            (years, "≈ 11.8039576818"),
        ]);
        for text in [
            "e^1000 mod 7",
            "0.5s^-11e-999999",
            "7^1000000000000",
            "°C light year^-12345",
            "2^(9^9^9 h/h)",
        ] {
            assert_eq!(told(text).unwrap_err(), TOO_MUCH, "{text}");
        }
        for text in ["tan(90°)", "tan(pi/2)", "sqrt(0.1*3 - 0.4)"] {
            assert_eq!(told(text).unwrap_err(), why_not(NOT_REAL), "{text}");
        }
        assert_eq!(told("2^(6 h / 2 km)").unwrap_err(), NOT_YET);
    }

    #[test]
    fn digits_that_are_not_right_are_not_shown() {
        says(&[
            ("sin(1) * 1e12", "≈ 841,470,984,807.897"),
            ("sin 1 to 20 sf", "≈ 0.841470984807897"),
            (
                "e^100",
                "≈ 26,881,171,418,160,000,000,000,000,000,000,000,000,000,000",
            ),
            ("atan(1e-15)", "≈ 1e-15"),
            ("sinh(1e-12)", "≈ 1e-12"),
            ("ln(1.0000001)", "≈ 9.9999995e-8"),
            ("0.0000002586 + e", "≈ 2.7182820871"),
            ("ln(phi)", "≈ 0.4812118251"),
            ("9.99999999999e-10 * 1 + 0/3", "≈ 1e-9"),
        ]);
    }

    #[test]
    fn a_sum_without_end_is_given_up() {
        let began = Instant::now();
        assert!(told("9^9^9").unwrap_err().contains("too much"));
        assert!(began.elapsed() < 3 * WITHIN);
    }

    #[test]
    fn clear_sums_are_answered_beside_the_files() {
        for text in [
            "72 kg to lb",
            "20% of 350",
            "350 + 20%",
            "15% off 200",
            "12*34",
            "2+2",
            "100/7",
            "10 / 4",
            "10 - 4",
            "(1+2)*3",
            "sqrt(2)",
            "sin 30°",
            "sin(1)",
            "pi * 2",
            "10 choose 3",
            "255 to hex",
            "5 in to cm",
            "roll 2d6",
            "today + 3 days",
            "days until 2027-01-01",
            "5'10\" to cm",
            "100 / 20%",
            "sin 30° + cos 60°",
            "24 / 12",
            "2024 * 12",
            "2024-05-01 - today",
        ] {
            assert!(clear(text).is_some(), "{text}");
        }
    }

    #[test]
    fn names_of_files_are_no_sums() {
        for text in [
            "",
            "cat",
            "2024",
            "2024-05",
            "2024-05-01",
            "2024 - 05",
            "2024 - 2025",
            "2019 - 2020 - 2021",
            "2023/24 - 2024/25",
            "24 / 12 / 2024",
            "10 - 12 - 2024",
            "12 / 2024",
            "24.12 - 31.12",
            "2024.05 - 2024.06",
            "2024-12/100",
            "+49 - 30 - 1234",
            "2024-05-01 - 2024-06-01",
            "24/12",
            "2024/05",
            "24/12/2026",
            "10-4",
            "03-555 12",
            "054 + 1",
            "today",
            "sin 30",
            "log 2024",
            "log (1)",
            "roll call",
            "2d6",
            "1920x1080",
            "report 3",
            "3 days to go",
            "2024 in review",
            "7 days in a week",
            "10 to 5",
            "24 to 7",
            "1 of 3",
            "C++ 11",
            "7+",
            "+972 54 123",
            "notes + draft 2",
            "3 - final",
            "v1.2 - 3",
            "5 kg",
            "100 usd to eur",
            "days gone by",
            "days per week",
            "days year",
            "2 pm - 3 pm",
            "9am - 5pm",
            "*2",
            "size:>1mb 2",
            "a|b 2 + 2",
        ] {
            assert_eq!(clear(text), None, "{text}");
        }
    }

    #[test]
    fn no_text_takes_it_down() {
        // Each on the small stack of the main thread on Windows, or less.
        for text in [
            "((((((((((((((((((((((((((((((((1",
            "2^2^2^2^2^2^2^2",
            "é + 1°",
            "5'10\"\"",
        ]
        .map(String::from)
        .into_iter()
        .chain(["-".repeat(199) + "1", "!".repeat(200), "1".repeat(200)])
        {
            let _ = (forced(&text), clear(&text));
        }
    }
}
