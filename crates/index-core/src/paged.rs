//! An array of `u32` values that is either in RAM or a section of a saved file read through the
//! pager (`crate::pager`). The row side of a segment (its name IDs and its name-to-entries
//! lists) is kept in these, so that the same segment code reads either.
//!
//! Reading one value from disk costs a cache lookup; loops over many rows in about ascending
//! order use a `Cursor`, which keeps the page it last read. In RAM both are a slice index.

use crate::packed::{EliasFano, Framed};
use crate::pager::{value, values, Frame, OnDisk, PER_PAGE};
use std::borrow::Cow;
use std::sync::Arc;

/// An array of `u32` values: in RAM, or a section of a saved file read through the pager. In
/// the packed profile (`BuildOptions::packed`) an array in RAM is held in a packed form:
/// fixed width, or Elias-Fano for one that does not decrease.
#[derive(Clone)]
pub(crate) enum U32s {
    Ram(Vec<u32>),
    Disk(OnDisk),
    Fixed(Framed),
    Ef(EliasFano),
}

impl Default for U32s {
    fn default() -> U32s {
        U32s::Ram(Vec::new())
    }
}

impl From<Vec<u32>> for U32s {
    fn from(v: Vec<u32>) -> U32s {
        U32s::Ram(v)
    }
}

impl PartialEq for U32s {
    fn eq(&self, other: &U32s) -> bool {
        self.load() == other.load()
    }
}

impl Eq for U32s {}

impl PartialEq<Vec<u32>> for U32s {
    fn eq(&self, other: &Vec<u32>) -> bool {
        *self.load() == **other
    }
}

impl std::fmt::Debug for U32s {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            U32s::Ram(v) => v.fmt(f),
            U32s::Disk(d) => write!(f, "OnDisk({} values at {})", d.len, d.at),
            U32s::Fixed(_) | U32s::Ef(_) => self.load().fmt(f),
        }
    }
}

impl U32s {
    #[inline]
    pub(crate) fn len(&self) -> usize {
        match self {
            U32s::Ram(v) => v.len(),
            U32s::Disk(d) => d.len,
            U32s::Fixed(p) => p.len(),
            U32s::Ef(e) => e.len(),
        }
    }

    /// The values when they are in RAM as a plain vector.
    #[inline]
    pub(crate) fn ram(&self) -> Option<&[u32]> {
        match self {
            U32s::Ram(v) => Some(v),
            _ => None,
        }
    }

    /// The `i`-th value. Panics past the end, as a slice does.
    #[inline]
    pub(crate) fn get(&self, i: usize) -> u32 {
        match self {
            U32s::Ram(v) => v[i],
            U32s::Disk(d) => {
                assert!(i < d.len, "index {i} out of range for {} values", d.len);
                value(&d.page(i / PER_PAGE), i % PER_PAGE)
            }
            U32s::Fixed(p) => p.get(i),
            U32s::Ef(e) => e.get(i),
        }
    }

    /// Values `a..b`: borrowed when in RAM, read through the cache when on disk.
    pub(crate) fn range(&self, a: usize, b: usize) -> Cow<'_, [u32]> {
        match self {
            U32s::Ram(v) => Cow::Borrowed(&v[a..b]),
            U32s::Disk(d) => {
                assert!(a <= b && b <= d.len, "range {a}..{b} out of {}", d.len);
                let mut out = Vec::with_capacity(b - a);
                let mut i = a;
                while i < b {
                    let (p, o) = (i / PER_PAGE, i % PER_PAGE);
                    let n = (b - i).min(PER_PAGE - o);
                    out.extend(values(&d.page(p)).skip(o).take(n));
                    i += n;
                }
                Cow::Owned(out)
            }
            U32s::Fixed(p) => Cow::Owned((a..b).map(|i| p.get(i)).collect()),
            U32s::Ef(e) => {
                let mut out = Vec::with_capacity(b.saturating_sub(a));
                e.for_range(a, b, |x| out.push(x));
                Cow::Owned(out)
            }
        }
    }

    /// Values `a..b` for a sweep that reads each once (a save): as `range`, except that values
    /// on disk from the start of a page are read without going through the cache, so that a
    /// sweep does not fill it.
    pub(crate) fn sweep(&self, a: usize, b: usize) -> Cow<'_, [u32]> {
        match self {
            U32s::Disk(d) if a.is_multiple_of(PER_PAGE) && a <= b && b <= d.len => {
                Cow::Owned(d.file.read_all(
                    d.at + (a / PER_PAGE * crate::pages::PAGE) as u64,
                    b - a,
                    d.max,
                ))
            }
            _ => self.range(a, b),
        }
    }

    /// Every value: borrowed when in RAM; when on disk read whole, every page checked, and
    /// not cached (a sweep: merge, audit, save).
    pub(crate) fn load(&self) -> Cow<'_, [u32]> {
        match self {
            U32s::Ram(v) => Cow::Borrowed(v),
            U32s::Disk(d) => Cow::Owned(d.file.read_all(d.at, d.len, d.max)),
            U32s::Fixed(_) | U32s::Ef(_) => self.range(0, self.len()),
        }
    }

    /// The values in RAM in a packed form: Elias-Fano when `ascending` and they do not
    /// decrease, else fixed width. Values on disk, or packed already, stay as they are.
    pub(crate) fn pack(&mut self, ascending: bool) {
        if let U32s::Ram(v) = self {
            *self = if ascending && v.windows(2).all(|w| w[0] <= w[1]) {
                U32s::Ef(EliasFano::new(v))
            } else {
                U32s::Fixed(Framed::new(v))
            };
        }
    }

    /// The values when they are in RAM at a fixed width (the packed profile's form for
    /// values in no order).
    #[inline]
    pub(crate) fn fixed(&self) -> Option<&Framed> {
        match self {
            U32s::Fixed(p) => Some(p),
            _ => None,
        }
    }

    /// Whether `pack` would leave these as they are.
    pub(crate) fn is_packed(&self) -> bool {
        !matches!(self, U32s::Ram(_))
    }

    /// A reader for many values in about ascending order: it keeps the last page it read.
    #[inline]
    pub(crate) fn cursor(&self) -> Cursor<'_> {
        Cursor {
            ram: self.ram(),
            fixed: self.fixed(),
            of: self,
            page: usize::MAX,
            frame: None,
        }
    }

    /// Whether a page read through the pager failed its checksum or its bounds (and was
    /// handed out clamped). False in RAM.
    pub(crate) fn damaged(&self) -> bool {
        match self {
            U32s::Disk(d) => d.file.damaged(),
            _ => false,
        }
    }

    /// Heap bytes held in RAM.
    pub(crate) fn bytes(&self) -> usize {
        match self {
            U32s::Ram(v) => v.len() * 4,
            U32s::Disk(_) => 0,
            U32s::Fixed(p) => p.bytes(),
            U32s::Ef(e) => e.bytes(),
        }
    }

    /// Heap bytes allocated in RAM beyond `bytes`.
    pub(crate) fn spare(&self) -> usize {
        match self {
            U32s::Ram(v) => crate::par::spare(v),
            _ => 0,
        }
    }

    /// Adds the values held in RAM to `s`, for prefaulting.
    pub(crate) fn sections<'a>(&'a self, name: &'static str, s: &mut crate::pages::Sections<'a>) {
        match self {
            U32s::Ram(v) => s.push(name, v),
            U32s::Disk(_) => {}
            U32s::Fixed(p) => p.sections(name, s),
            U32s::Ef(e) => e.sections(name, s),
        }
    }

    /// The section on disk, when the values are read through the pager.
    pub(crate) fn disk(&self) -> Option<&OnDisk> {
        match self {
            U32s::Disk(d) => Some(d),
            _ => None,
        }
    }

    /// Whether the values are read through the pager.
    #[cfg(test)]
    pub(crate) fn on_disk(&self) -> bool {
        matches!(self, U32s::Disk(_))
    }

    /// The vector, for code that edits a segment built in RAM (tests). A packed one is
    /// decoded first.
    #[cfg(test)]
    pub(crate) fn vec_mut(&mut self) -> &mut Vec<u32> {
        if matches!(self, U32s::Fixed(_) | U32s::Ef(_)) {
            *self = U32s::Ram(self.load().into_owned());
        }
        match self {
            U32s::Ram(v) => v,
            _ => panic!("values on disk are read-only"),
        }
    }
}

/// See `U32s::cursor`.
pub(crate) struct Cursor<'a> {
    /// The values when in RAM: a get is then one slice index, as before paging.
    ram: Option<&'a [u32]>,
    /// The values when packed at a fixed width: a get is then a word read and a shift.
    fixed: Option<&'a Framed>,
    of: &'a U32s,
    page: usize,
    frame: Option<Arc<Frame>>,
}

impl<'a> Cursor<'a> {
    /// The values when in RAM, for a loop that indexes them directly.
    #[inline]
    pub(crate) fn ram(&self) -> Option<&'a [u32]> {
        self.ram
    }

    #[inline]
    pub(crate) fn get(&mut self, i: usize) -> u32 {
        if let Some(v) = self.ram {
            return v[i];
        }
        if let Some(f) = self.fixed {
            return f.get(i);
        }
        self.read_disk(i)
    }

    #[inline(never)]
    fn read_disk(&mut self, i: usize) -> u32 {
        match self.of {
            U32s::Ram(v) => v[i],
            U32s::Fixed(_) | U32s::Ef(_) => self.of.get(i),
            U32s::Disk(d) => {
                assert!(i < d.len, "index {i} out of range for {} values", d.len);
                let p = i / PER_PAGE;
                if p != self.page || self.frame.is_none() {
                    self.frame = Some(d.page(p));
                    self.page = p;
                }
                value(self.frame.as_ref().expect("just read"), i % PER_PAGE)
            }
        }
    }
}
