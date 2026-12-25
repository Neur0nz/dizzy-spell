//! The instructions of a content stream that text depends on.
//!
//! hayro-syntax reads every kind of instruction, and an array twice, once to find its end and
//! once for what it holds. That was a fifth of the time over the pdf.js test files, once
//! nothing prepared the fonts and pages to be drawn (2026-12-22). [`Ops`] reads what nearly
//! every PDF is made of in one pass: plain numbers, names, strings, and arrays of numbers and
//! strings. At the first instruction it is not sure of (an inline image, a number like `1-2`,
//! an operator inside an array) it gives the rest of the stream to hayro-syntax, which knows
//! how other readers take such files. An instruction does not depend on the ones before it, so
//! the two read the same (`tests::reads_what_hayro_reads`).

use std::ops::Range;

use hayro_syntax::content::ops::TypedInstruction;
use hayro_syntax::content::TypedIter;
use hayro_syntax::object::{FromBytes, Name, Object, String};
use memchr::{memchr2, memchr3};

/// How many operands an instruction may have: hayro's limit.
const MOST_OPERANDS: usize = 33;

pub(super) struct Ops<'c> {
    data: &'c [u8],
    at: usize,
    operands: Vec<Operand<'c>>,
    /// The items of the instruction's arrays, one after the other.
    items: Vec<Item<'c>>,
    /// The strings that are not in the content as they read: hex, or with escapes.
    decoded: Vec<u8>,
    /// Reads the rest, once something unusual was met.
    hayro: Option<TypedIter<'c>>,
}

#[derive(Clone)]
enum Operand<'c> {
    Number(f64),
    /// As written, without the slash.
    Name(&'c [u8]),
    String(Bytes<'c>),
    /// Of [`Ops::items`].
    Array(Range<usize>),
    /// Without an entry for a layer: nothing that text depends on.
    Dict,
}

/// A string's bytes: in the content, or in [`Ops::decoded`].
#[derive(Clone)]
enum Bytes<'c> {
    Here(&'c [u8]),
    Decoded(Range<usize>),
}

enum Item<'c> {
    Number(f32),
    String(Bytes<'c>),
}

/// An instruction. The names are those of the PDF operators in the comments.
pub(super) enum Op<'o, 'c> {
    /// `q`
    Save,
    /// `Q`
    Restore,
    /// `BT`
    BeginText,
    /// `Tm`
    Matrix([f64; 6]),
    /// `cm`
    Transform([f64; 6]),
    /// `Tf`
    Font(Name<'c>, f32),
    /// `Tj`
    Show(&'o [u8]),
    /// `TJ`
    ShowAll(Items<'o, 'c>),
    /// `'`
    NextLineShow(&'o [u8]),
    /// `"`: word space, character space, text.
    SpacedShow(f32, f32, &'o [u8]),
    /// `Td`
    NextLine(f64, f64),
    /// `TD`
    NextLineLeading(f64, f64),
    /// `T*`
    NextLineByLeading,
    /// `Tz`
    Scale(f32),
    /// `TL`
    Leading(f32),
    /// `Tc`
    CharSpace(f32),
    /// `Tw`
    WordSpace(f32),
    /// `Ts`
    Rise(f32),
    /// `gs`
    GraphicsState(Name<'c>),
    /// `Do`
    XObject(Name<'c>),
    /// `BMC`, or `BDC` with properties that name no layer.
    BeginMarked,
    /// `BDC`
    BeginMarkedWith(Object<'c>),
    /// `EMC`
    EndMarked,
    /// Anything else.
    Other,
}

/// The strings of a `TJ` and the numbers between them.
pub(super) struct Items<'o, 'c> {
    items: &'o [Item<'c>],
    decoded: &'o [u8],
}

pub(super) enum Piece<'o> {
    Move(f32),
    Text(&'o [u8]),
}

impl<'o> Items<'o, '_> {
    pub fn iter(&self) -> impl Iterator<Item = Piece<'o>> + use<'_, 'o> {
        let (items, decoded) = (self.items, self.decoded);
        items.iter().map(move |i| match i {
            Item::Number(n) => Piece::Move(*n),
            Item::String(s) => Piece::Text(s.of(decoded)),
        })
    }
}

impl<'c> Bytes<'c> {
    fn of<'o>(&'o self, decoded: &'o [u8]) -> &'o [u8] {
        match self {
            Bytes::Here(b) => b,
            Bytes::Decoded(r) => &decoded[r.clone()],
        }
    }
}

/// Whether the byte separates tokens, as white space (`SPACE`) or a mark of its own, or belongs
/// to a name, number or operator (0).
const CLASS: [u8; 256] = {
    let mut t = [0; 256];
    let (mut i, spaces, marks) = (0, b"\0\t\n\x0C\r ", b"()<>[]{}/%");
    while i < spaces.len() {
        t[spaces[i] as usize] = SPACE;
        i += 1;
    }
    i = 0;
    while i < marks.len() {
        t[marks[i] as usize] = MARK;
        i += 1;
    }
    t
};
const SPACE: u8 = 1;
const MARK: u8 = 2;

/// The value of a hex digit; 16 for any other byte.
const HEX: [u8; 256] = {
    let mut t = [16; 256];
    let mut i = 0;
    while i < 16 {
        t[b"0123456789abcdef"[i] as usize] = i as u8;
        t[b"0123456789ABCDEF"[i] as usize] = i as u8;
        i += 1;
    }
    t
};

const POWERS: [f64; 16] = [
    1.0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15,
];

impl<'c> Ops<'c> {
    pub fn new(data: &'c [u8]) -> Self {
        Ops {
            data,
            at: 0,
            operands: Vec::new(),
            items: Vec::new(),
            decoded: Vec::new(),
            hayro: None,
        }
    }

    /// The next instruction. `None` at the end, and at a broken path, where hayro stops too:
    /// what follows is most likely not content.
    pub fn next(&mut self) -> Option<Op<'_, 'c>> {
        if self.hayro.is_none() {
            self.operands.clear();
            self.items.clear();
            self.decoded.clear();
            let start = self.at;
            match self.instruction() {
                Some(Some(operator)) => return self.op(operator),
                Some(None) => return None,
                None => self.hayro = Some(TypedIter::new(&self.data[start..])),
            }
        }
        self.items.clear();
        let op = self.hayro.as_mut()?.next()?;
        Some(by_hayro(op, &mut self.items, &mut self.decoded))
    }

    fn peek(&self) -> Option<u8> {
        self.data.get(self.at).copied()
    }

    /// Reads operands up to an operator, and returns that: `Some(None)` at the end of the
    /// content. `None` leaves the instruction to hayro, as do the functions it calls.
    #[inline]
    fn instruction(&mut self) -> Option<Option<&'c [u8]>> {
        loop {
            self.space();
            let Some(first) = self.peek() else {
                return Some(None);
            };
            let operand = match first {
                b'0'..=b'9' | b'.' | b'-' | b'+' => Operand::Number(self.number()?),
                b'/' => Operand::Name(self.name()?),
                b'(' => Operand::String(self.literal()?),
                b'<' if self.data.get(self.at + 1) == Some(&b'<') => {
                    self.dict(0)?;
                    self.space();
                    if self.data[self.at..].starts_with(b"stream") {
                        return None;
                    }
                    Operand::Dict
                }
                b'<' => Operand::String(self.hex()?),
                b'[' => Operand::Array(self.array()?),
                _ => {
                    let operator = self.word();
                    if operator.is_empty() || operator == b"BI" || operator.contains(&b'#') {
                        return None;
                    }
                    return Some(Some(operator));
                }
            };
            if self.operands.len() == MOST_OPERANDS {
                return None;
            }
            self.operands.push(operand);
        }
    }

    /// Passes over white space and comments.
    #[inline]
    fn space(&mut self) {
        while let Some(b) = self.peek() {
            if CLASS[b as usize] == SPACE {
                self.at += 1;
            } else if b == b'%' {
                let tail = &self.data[self.at..];
                self.at += tail
                    .iter()
                    .position(|b| matches!(b, b'\r' | b'\n'))
                    .unwrap_or(tail.len());
            } else {
                return;
            }
        }
    }

    /// The bytes up to the next white space or mark.
    #[inline]
    fn word(&mut self) -> &'c [u8] {
        let tail = &self.data[self.at..];
        let n = tail
            .iter()
            .position(|b| CLASS[*b as usize] != 0)
            .unwrap_or(tail.len());
        self.at += n;
        &tail[..n]
    }

    /// A number of up to 15 digits, which a double holds exactly.
    #[inline]
    fn number(&mut self) -> Option<f64> {
        let mut at = self.at;
        let negative = self.data[at] == b'-';
        at += (negative || self.data[at] == b'+') as usize;
        let (mut value, mut digits, mut dot) = (0u64, 0, None);
        let end = loop {
            let Some(&b) = self.data.get(at) else {
                break at;
            };
            let d = b.wrapping_sub(b'0');
            if d < 10 {
                value = value.wrapping_mul(10).wrapping_add(d as u64);
                digits += 1;
            } else if b == b'.' && dot.is_none() {
                dot = Some(digits);
            } else if CLASS[b as usize] != 0 {
                break at;
            } else {
                return None;
            }
            at += 1;
        };
        if digits == 0 || digits > 15 {
            return None;
        }
        self.at = end;
        let value = value as f64;
        let value = dot.map_or(value, |d| value / POWERS[digits - d]);
        Some(if negative { -value } else { value })
    }

    #[inline]
    fn name(&mut self) -> Option<&'c [u8]> {
        self.at += 1;
        Some(self.word())
    }

    /// The bytes from a `(` to the `)` that matches it.
    fn quoted(&mut self) -> Option<&'c [u8]> {
        let start = self.at + 1;
        let (mut at, mut depth) = (start, 1);
        loop {
            match *self.data.get(at)? {
                b'\\' => at += 1,
                b'(' => depth += 1,
                b')' => depth -= 1,
                _ => {}
            }
            at += 1;
            if depth == 0 {
                break;
            }
        }
        // Past the end after a backslash: hayro takes no string from that.
        let s = self.data.get(start..at - 1)?;
        self.at = at;
        Some(s)
    }

    #[inline]
    fn literal(&mut self) -> Option<Bytes<'c>> {
        let start = self.at + 1;
        let tail = &self.data[start..];
        let end = memchr3(b')', b'(', b'\\', tail)?;
        if tail[end] == b')' && memchr2(b'\r', b'\n', &tail[..end]).is_none() {
            self.at = start + end + 1;
            return Some(Bytes::Here(&tail[..end]));
        }
        let s = self.quoted()?;
        if !s.iter().any(|b| matches!(b, b'\\' | b'\r' | b'\n')) {
            return Some(Bytes::Here(s));
        }
        let start = self.decoded.len();
        unescape(s, &mut self.decoded);
        Some(Bytes::Decoded(start..self.decoded.len()))
    }

    #[inline]
    fn hex(&mut self) -> Option<Bytes<'c>> {
        let open = self.at;
        let tail = &self.data[open + 1..];
        let start = self.decoded.len();
        let mut n = 0;
        for [high, low] in tail.as_chunks().0 {
            let (high, low) = (HEX[*high as usize], HEX[*low as usize]);
            if (high | low) & 16 != 0 {
                break;
            }
            self.decoded.push(high << 4 | low);
            n += 2;
        }
        match tail.get(n..)? {
            [b'>', ..] => {}
            // A digit is missing: it is a zero.
            [d, b'>', ..] if HEX[*d as usize] < 16 => {
                self.decoded.push(HEX[*d as usize] << 4);
                n += 1;
            }
            // White space between the digits.
            tail => {
                let is_hex = |b: &u8| HEX[*b as usize] < 16 || CLASS[*b as usize] == SPACE;
                n += tail.iter().position(|b| !is_hex(b))?;
                let written = &self.data[open..=open + 1 + n];
                self.decoded.truncate(start);
                self.decoded
                    .extend_from_slice(&String::from_bytes(written)?);
            }
        }
        self.at = open + n + 2;
        Some(Bytes::Decoded(start..self.decoded.len()))
    }

    /// An array of numbers and strings.
    #[inline]
    fn array(&mut self) -> Option<Range<usize>> {
        self.at += 1;
        let start = self.items.len();
        loop {
            self.space();
            let item = match self.peek()? {
                b']' => {
                    self.at += 1;
                    return Some(start..self.items.len());
                }
                b'(' => Item::String(self.literal()?),
                b'<' if self.data.get(self.at + 1) != Some(&b'<') => Item::String(self.hex()?),
                b'0'..=b'9' | b'.' | b'-' | b'+' => Item::Number(self.number()? as f32),
                _ => return None,
            };
            self.items.push(item);
        }
    }

    /// Passes over the dictionary of a `BDC`: a structure number, a language, a replacement
    /// text. One that may name a layer is left to hayro.
    fn dict(&mut self, depth: u32) -> Option<()> {
        self.at += 2;
        loop {
            self.space();
            match self.peek()? {
                b'/' => {
                    let key = self.name()?;
                    if key == b"OC" || key.contains(&b'#') {
                        return None;
                    }
                }
                b'>' if self.data.get(self.at + 1) == Some(&b'>') => {
                    self.at += 2;
                    return Some(());
                }
                _ => return None,
            }
            self.space();
            self.value(depth)?;
        }
    }

    fn value(&mut self, depth: u32) -> Option<()> {
        // Deeper than any that a content stream needs.
        if depth > 4 {
            return None;
        }
        match self.peek()? {
            b'0'..=b'9' | b'.' | b'-' | b'+' => self.number().map(|_| ()),
            b'/' => self.name().map(|_| ()),
            b'(' => self.quoted().map(|_| ()),
            b'<' if self.data.get(self.at + 1) == Some(&b'<') => self.dict(depth + 1),
            b'<' => self.hex().map(|_| ()),
            b'[' => {
                self.at += 1;
                loop {
                    self.space();
                    if self.peek()? == b']' {
                        self.at += 1;
                        return Some(());
                    }
                    self.value(depth + 1)?;
                }
            }
            _ => None,
        }
    }

    /// The last `N` operands, if they are numbers. Extra ones before them are ignored, here and
    /// below, as hayro does.
    #[inline]
    fn numbers<const N: usize>(&self) -> Option<[f64; N]> {
        let last = self.operands.last_chunk::<N>()?;
        let mut n = [0.0; N];
        for (n, o) in n.iter_mut().zip(last) {
            let Operand::Number(v) = o else {
                return None;
            };
            *n = *v;
        }
        Some(n)
    }

    fn number_op<'o>(&self, op: fn(f32) -> Op<'o, 'c>) -> Op<'o, 'c> {
        self.numbers().map_or(Op::Other, |[n]| op(n as f32))
    }

    fn string(&self) -> Option<&[u8]> {
        match self.operands.last()? {
            Operand::String(s) => Some(s.of(&self.decoded)),
            _ => None,
        }
    }

    fn last_name(&self) -> Option<Name<'c>> {
        match self.operands.last()? {
            Operand::Name(n) => Name::new(n),
            _ => None,
        }
    }

    /// `None` for a path without its numbers.
    #[inline]
    fn op(&self, operator: &[u8]) -> Option<Op<'_, 'c>> {
        let path = |ok: bool| ok.then_some(Op::Other);
        Some(match operator {
            b"m" | b"l" => return path(self.numbers::<2>().is_some()),
            b"re" | b"v" | b"y" => return path(self.numbers::<4>().is_some()),
            b"c" => return path(self.numbers::<6>().is_some()),
            b"q" => Op::Save,
            b"Q" => Op::Restore,
            b"BT" => Op::BeginText,
            b"T*" => Op::NextLineByLeading,
            b"EMC" => Op::EndMarked,
            b"Tj" => self.string().map_or(Op::Other, Op::Show),
            b"'" => self.string().map_or(Op::Other, Op::NextLineShow),
            b"TJ" => match self.operands.last() {
                Some(Operand::Array(items)) => Op::ShowAll(Items {
                    items: &self.items[items.clone()],
                    decoded: &self.decoded,
                }),
                _ => Op::Other,
            },
            b"\"" => match self.operands.last_chunk() {
                Some([Operand::Number(word), Operand::Number(char), Operand::String(s)]) => {
                    Op::SpacedShow(*word as f32, *char as f32, s.of(&self.decoded))
                }
                _ => Op::Other,
            },
            b"Td" => self
                .numbers()
                .map_or(Op::Other, |[x, y]| Op::NextLine(x, y)),
            b"TD" => self
                .numbers()
                .map_or(Op::Other, |[x, y]| Op::NextLineLeading(x, y)),
            b"Tm" => self.numbers().map_or(Op::Other, Op::Matrix),
            b"cm" => self.numbers().map_or(Op::Other, Op::Transform),
            b"Tf" => match self.operands.last_chunk() {
                Some([Operand::Name(font), Operand::Number(size)]) => {
                    Name::new(font).map_or(Op::Other, |font| Op::Font(font, *size as f32))
                }
                _ => Op::Other,
            },
            b"Tc" => self.number_op(Op::CharSpace),
            b"Tw" => self.number_op(Op::WordSpace),
            b"Tz" => self.number_op(Op::Scale),
            b"TL" => self.number_op(Op::Leading),
            b"Ts" => self.number_op(Op::Rise),
            b"gs" => self.last_name().map_or(Op::Other, Op::GraphicsState),
            b"Do" => self.last_name().map_or(Op::Other, Op::XObject),
            b"BMC" => match self.last_name() {
                Some(_) => Op::BeginMarked,
                None => Op::Other,
            },
            b"BDC" => match self.operands.last_chunk() {
                Some([Operand::Name(_), Operand::Name(n)]) => {
                    Name::new(n).map_or(Op::Other, |n| Op::BeginMarkedWith(Object::Name(n)))
                }
                Some([Operand::Name(_), _]) => Op::BeginMarked,
                _ => Op::Other,
            },
            _ => Op::Other,
        })
    }
}

/// Adds the bytes that a string written between parentheses stands for to `out`.
fn unescape(mut s: &[u8], out: &mut Vec<u8>) {
    let octal = |b: &u8| matches!(b, b'0'..=b'7');
    while let Some(n) = s.iter().position(|b| matches!(b, b'\\' | b'\r' | b'\n')) {
        out.extend_from_slice(&s[..n]);
        s = match &s[n..] {
            // A line's end is one character, however it is written, and none after a backslash.
            [b'\\', b'\r', b'\n', rest @ ..] | [b'\\', b'\r' | b'\n', rest @ ..] => rest,
            [b'\r', b'\n', rest @ ..] | [b'\r' | b'\n', rest @ ..] => {
                out.push(b'\n');
                rest
            }
            [_, digits @ ..] if digits.first().is_some_and(octal) => {
                let n = digits.iter().take(3).take_while(|b| octal(b)).count();
                let code = digits[..n].iter().fold(0, |v, b| v * 8 + (b - b'0') as u32);
                out.extend(u8::try_from(code));
                &digits[n..]
            }
            [_, b, rest @ ..] => {
                out.push(match b {
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    b'b' => 8,
                    b'f' => 12,
                    b => *b,
                });
                rest
            }
            [..] => &[],
        };
    }
    out.extend_from_slice(s);
}

/// The same instruction as hayro reads it.
fn by_hayro<'o, 'c>(
    op: TypedInstruction<'_, 'c>,
    items: &'o mut Vec<Item<'c>>,
    decoded: &'o mut Vec<u8>,
) -> Op<'o, 'c> {
    use TypedInstruction as T;
    decoded.clear();
    let mut keep = |s: &[u8]| {
        let start = decoded.len();
        decoded.extend_from_slice(s);
        start..decoded.len()
    };
    match op {
        T::SaveState(_) => Op::Save,
        T::RestoreState(_) => Op::Restore,
        T::Transform(m) => Op::Transform([m.0, m.1, m.2, m.3, m.4, m.5].map(|n| n.as_f64())),
        T::BeginText(_) => Op::BeginText,
        T::SetTextMatrix(m) => Op::Matrix([m.0, m.1, m.2, m.3, m.4, m.5].map(|n| n.as_f64())),
        T::TextFont(t) => Op::Font(t.0.clone(), t.1.as_f32()),
        T::ShowText(s) => {
            let s = keep(s.0);
            Op::Show(&decoded[s])
        }
        T::NextLineAndShowText(s) => {
            let s = keep(s.0);
            Op::NextLineShow(&decoded[s])
        }
        T::ShowTextWithParameters(t) => {
            let s = keep(t.2);
            Op::SpacedShow(t.0.as_f32(), t.1.as_f32(), &decoded[s])
        }
        T::ShowTexts(all) => {
            for item in all.0.iter::<Object<'_>>() {
                match item {
                    Object::Number(n) => items.push(Item::Number(n.as_f32())),
                    Object::String(s) => items.push(Item::String(Bytes::Decoded(keep(&s)))),
                    _ => {}
                }
            }
            Op::ShowAll(Items { items, decoded })
        }
        T::NextLine(n) => Op::NextLine(n.0.as_f64(), n.1.as_f64()),
        T::NextLineAndSetLeading(n) => Op::NextLineLeading(n.0.as_f64(), n.1.as_f64()),
        T::NextLineUsingLeading(_) => Op::NextLineByLeading,
        T::HorizontalScaling(n) => Op::Scale(n.0.as_f32()),
        T::TextLeading(n) => Op::Leading(n.0.as_f32()),
        T::CharacterSpacing(n) => Op::CharSpace(n.0.as_f32()),
        T::WordSpacing(n) => Op::WordSpace(n.0.as_f32()),
        T::TextRise(n) => Op::Rise(n.0.as_f32()),
        T::SetGraphicsState(gs) => Op::GraphicsState(gs.0.clone()),
        T::XObject(x) => Op::XObject(x.0.clone()),
        T::BeginMarkedContent(_) => Op::BeginMarked,
        T::BeginMarkedContentWithProperties(p) => Op::BeginMarkedWith(p.1.clone()),
        T::EndMarkedContent(_) => Op::EndMarked,
        _ => Op::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The instructions of `data`, and how many of them were read here.
    fn read(ops: &mut Ops<'_>) -> (Vec<std::string::String>, usize) {
        let (mut all, mut here) = (Vec::new(), 0);
        while let Some(op) = ops.next() {
            all.push(written(op));
            here += ops.hayro.is_none() as usize;
        }
        (all, here)
    }

    fn written(op: Op<'_, '_>) -> std::string::String {
        // An integer zero has no sign.
        let n = |n: f32| n + 0.0;
        let d = |n: f64| n + 0.0;
        match op {
            Op::Save => "q".into(),
            Op::Restore => "Q".into(),
            Op::BeginText => "BT".into(),
            Op::Matrix(m) => format!("{:?} Tm", m.map(d)),
            Op::Font(f, size) => format!("{f:?} {} Tf", n(size)),
            Op::Show(s) => format!("{s:?} Tj"),
            Op::ShowAll(items) => {
                let mut all = std::string::String::new();
                for i in items.iter() {
                    all += &match i {
                        Piece::Move(by) => format!("{} ", n(by)),
                        Piece::Text(s) => format!("{s:?} "),
                    };
                }
                all + "TJ"
            }
            Op::NextLineShow(s) => format!("{s:?} '"),
            Op::SpacedShow(w, c, s) => format!("{} {} {s:?} \"", n(w), n(c)),
            Op::NextLine(x, y) => format!("{} {} Td", d(x), d(y)),
            Op::NextLineLeading(x, y) => format!("{} {} TD", d(x), d(y)),
            Op::NextLineByLeading => "T*".into(),
            Op::Scale(v) => format!("{} Tz", n(v)),
            Op::Leading(v) => format!("{} TL", n(v)),
            Op::CharSpace(v) => format!("{} Tc", n(v)),
            Op::WordSpace(v) => format!("{} Tw", n(v)),
            Op::Rise(v) => format!("{} Ts", n(v)),
            Op::GraphicsState(g) => format!("{g:?} gs"),
            Op::XObject(x) => format!("{x:?} Do"),
            Op::EndMarked => "EMC".into(),
            Op::Other => "other".into(),
            Op::BeginMarked => "BDC".into(),
            Op::BeginMarkedWith(Object::Name(n)) => format!("{n:?} BDC"),
            // What `Layers::begin_marked` looks for.
            Op::BeginMarkedWith(Object::Dict(d)) if d.contains_key(b"OC".as_slice()) => {
                format!("{d:?} BDC")
            }
            Op::BeginMarkedWith(_) => "BDC".into(),
            Op::Transform(m) => format!("cm {m:?}"),
        }
    }

    /// Reads `data` both ways and compares. Returns how many instructions there were, and how
    /// many of them were read here.
    fn compare(data: &[u8]) -> (usize, usize) {
        let mut hayro = Ops::new(data);
        hayro.hayro = Some(TypedIter::new(data));
        let (want, _) = read(&mut hayro);
        let (got, here) = read(&mut Ops::new(data));
        assert_eq!(
            got,
            want,
            "{:?}",
            std::string::String::from_utf8_lossy(data)
        );
        (got.len(), here)
    }

    #[test]
    fn reads_every_text_instruction() {
        let data = b"q BT /F1 12 Tf 1 0 0 1 72.5 -.5 Tm 0 -14 Td 0 -14.25 TD T* 90 Tz 14 TL .1 Tc\n\
            2 Tw 3 Ts (a\\(b\\)\\101) Tj <4142> Tj [(x (y) z) -250.5 <4142 4> 12] TJ (next) ' 1 2 (sp) \"\n\
            /GS0 gs /X0 Do /Span <</Lang (en-US)/MCID 0/K [1 /A <41>]>> BDC EMC /Artifact BMC EMC\n\
            /OC /MC0 BDC EMC % comment\n0.5 g 1 0 0 RG 0 0 m 1 1 l 0 0 1 1 2 2 c h f* [3 2] 0 d ET Q";
        let (all, here) = compare(data);
        assert_eq!(all, here);
    }

    /// Instructions of every kind, whole, damaged, and with operands of the wrong kinds.
    #[test]
    fn reads_what_hayro_reads() {
        const TOKENS: &[&str] = &[
            "0",
            "1",
            "-1",
            "+2",
            ".5",
            "-.25",
            "12.",
            "3.14159",
            "123456789012345",
            "1234567890123456",
            "0.000000000000001",
            "-",
            "+",
            ".",
            "--5",
            "1-2",
            "1.2.3",
            "4a",
            "/F1",
            "/",
            "/A#42",
            "/OC",
            "/MC0",
            "/a.b-c",
            "(text)",
            "()",
            "(a(b)c)",
            "(\\))",
            "(\\101\\12\\7x)",
            "(a\\\nb)",
            "(\\777\\18\\1)",
            "(a\\\r\nb\\\rc\\b\\f)",
            "(a\r\nb\rc)",
            "(\\n\\r\\t\\q)",
            "(open",
            ")",
            "<48656C>",
            "<4>",
            "<>",
            "<48 65\n6>",
            "<4G>",
            "<48",
            "[",
            "]",
            "[(a)-20(b)]",
            "[<41>1.5(c)]",
            "[]",
            "[/N 1]",
            "[(a) Tj]",
            "[1 0 R]",
            "<</MCID 1>>",
            "<</Lang(en)/A[1/B]>>",
            "<</OC 5 0 R>>",
            "<</A true>>",
            "<</A <</B<41>>> >>",
            "<<",
            ">>",
            "<</A 1>>stream",
            "{",
            "}",
            "% note\n",
            "true",
            "null",
            "q",
            "Q",
            "BT",
            "ET",
            "Tm",
            "cm",
            "Tf",
            "Tj",
            "TJ",
            "'",
            "\"",
            "Td",
            "TD",
            "T*",
            "Tz",
            "TL",
            "Tc",
            "gs",
            "Do",
            "BMC",
            "BDC",
            "EMC",
            "m",
            "re",
            "c",
            "rg",
            "BI /W 1 /H 1 ID x EI",
        ];
        const WHOLE: &[&str] = &[
            "/F1 12 Tf",
            "(some text) Tj",
            "[(a)-20(b) 3<43>]TJ",
            "(a\\)b\\\\) Tj",
            "(a(b\\(c)\\101\\12\\7x\\n) Tj",
            "(a\\\r\nb\rc\r\nd) Tj",
            "<48656C6c> Tj",
            "<48 65\n6> Tj",
            "<4> Tj",
            "[(\\))2(\\()<4 1>]TJ",
            "1 0 0 1 72 720 Tm",
            "0.24 0 0 -.24 18 774 cm",
            "12 -14.4 Td",
            "0 -1.2 TD",
            "T*",
            "(line)'",
            "1 .5(line)\"",
            "/P<</MCID 3>>BDC",
            "EMC",
            "q",
            "Q",
            "10 20 m",
            "0 0 5.5 7 re",
            "/Im0 Do",
        ];
        let mut rng = testkit::Rng(7);
        let mut here = 0;
        for _ in 0..testkit::scaled(20_000) {
            let mut data = Vec::new();
            for _ in 0..1 + rng.below(12) {
                let odd = rng.below(4) == 0;
                let token: &str = if odd {
                    rng.pick(TOKENS)
                } else {
                    rng.pick(WHOLE)
                };
                data.extend(token.bytes());
                data.extend(rng.pick(&["", " ", " ", "\n", "\r\n", "\0"]).bytes());
            }
            if rng.below(4) == 0 {
                let at = rng.below(data.len() as u64) as usize;
                data[at] = rng.next() as u8;
            }
            here += compare(&data).1;
        }
        // It would also pass if everything were left to hayro.
        assert!(here > testkit::scaled(20_000), "{here} read here");
    }
}
