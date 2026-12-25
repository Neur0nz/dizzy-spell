//! What the entries in memory are kept in: a vector that grows a page at a time, and the
//! optional attributes.

use crate::attr::Attrs;

/// Entries per page of `Pages`.
pub(super) const PAGE: usize = 1 << 16;

/// A vector in pages of `PAGE` elements.
pub(super) struct Pages<T> {
    pages: Vec<Vec<T>>,
    len: usize,
    /// Empty pages kept by `clear_keeping` for the next elements.
    free: Vec<Vec<T>>,
}

impl<T> Default for Pages<T> {
    fn default() -> Pages<T> {
        Pages {
            pages: Vec::new(),
            len: 0,
            free: Vec::new(),
        }
    }
}

impl<T> Pages<T> {
    pub(super) fn len(&self) -> usize {
        self.len
    }

    pub(super) fn push(&mut self, value: T) {
        if self.len.is_multiple_of(PAGE) {
            let page = self.free.pop().unwrap_or_else(|| Vec::with_capacity(PAGE));
            self.pages.push(page);
        }
        self.pages.last_mut().expect("a page with room").push(value);
        self.len += 1;
    }

    #[inline]
    pub(super) fn get(&self, i: usize) -> &T {
        &self.pages[i / PAGE][i % PAGE]
    }

    pub(super) fn get_mut(&mut self, i: usize) -> &mut T {
        &mut self.pages[i / PAGE][i % PAGE]
    }

    /// Set element `i`, at or past the end, with default values up to it.
    fn set(&mut self, i: usize, value: T)
    where
        T: Default,
    {
        while self.len < i {
            self.push(T::default());
        }
        self.push(value);
    }

    /// Elements `a..b`, in order.
    pub(super) fn range(&self, a: usize, b: usize) -> impl Iterator<Item = &T> + '_ {
        (a..b).map(move |i| self.get(i))
    }

    /// Empty, keeping up to `pages` of its pages (and those kept before) for the next
    /// elements, so that refilling it takes no fresh allocations and page faults for them.
    pub(super) fn clear_keeping(&mut self, pages: usize) {
        for mut page in self.pages.drain(..) {
            if self.free.len() < pages {
                page.clear();
                self.free.push(page);
            }
        }
        self.free.truncate(pages);
        self.len = 0;
    }

    /// Pages kept empty by `clear_keeping`.
    pub(super) fn free_pages(&self) -> usize {
        self.free.len()
    }

    /// Let go of the pages kept by `clear_keeping`.
    pub(super) fn drop_free(&mut self) {
        self.free = Vec::new();
    }
}

/// The optional attributes of the entries in memory, by their place in `FirstIndex::added`:
/// the flags in one list, the rest in another, each as long as its last known value needs. So
/// an index that is told of online-only files alone keeps a byte an entry, not 24, and one
/// that is told nothing keeps nothing.
#[derive(Default)]
pub(super) struct Extras {
    flags: Pages<u8>,
    rest: Pages<Attrs>,
}

impl Extras {
    pub(super) fn set(&mut self, i: usize, x: &Attrs) {
        if x.flags != 0 {
            self.flags.set(i, x.flags);
        }
        let rest = Attrs { flags: 0, ..*x };
        if rest != Attrs::default() {
            self.rest.set(i, rest);
        }
    }

    pub(super) fn get(&self, i: usize) -> Attrs {
        let mut x = Attrs::default();
        if i < self.rest.len() {
            x = *self.rest.get(i);
        }
        if i < self.flags.len() {
            x.flags = *self.flags.get(i);
        }
        x
    }

    pub(super) fn is_empty(&self) -> bool {
        self.flags.len() == 0 && self.rest.len() == 0
    }

    pub(super) fn bytes(&self) -> usize {
        self.flags.len() + self.rest.len() * size_of::<Attrs>()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::{BuildOptions, ROOT};
    use crate::first::FirstIndex;

    /// Attributes are read back as given, the unknown ones between them too, and flags alone
    /// are kept in a byte an entry.
    #[test]
    fn known_flags_alone_take_a_byte_an_entry() {
        let mut x = Extras::default();
        let online = Attrs {
            flags: Attrs::ONLINE,
            ..Attrs::default()
        };
        x.set(3, &Attrs::default());
        assert!(x.is_empty());
        x.set(PAGE + 1, &online);
        assert_eq!(x.bytes(), PAGE + 2);
        let owned = Attrs { owner: 7, ..online };
        x.set(PAGE + 4, &owned);
        x.set(PAGE + 5, &Attrs { owner: 8, ..owned });
        for i in 0..PAGE + 9 {
            let want = match i.checked_sub(PAGE) {
                Some(1) => online,
                Some(4) => owned,
                Some(5) => Attrs { owner: 8, ..owned },
                _ => Attrs::default(),
            };
            assert_eq!(x.get(i), want, "{i}");
        }
    }

    /// The pages a spill empties are kept for the next chunk, one chunk's worth, and let go
    /// before a build.
    #[test]
    fn spilling_keeps_one_chunk_of_pages_for_the_next() {
        let mut pages = Pages::default();
        for i in 0..3 * PAGE + 1 {
            pages.push(i as u32);
        }
        let kept: Vec<*const u32> = pages.pages[..2].iter().map(|p| p.as_ptr()).collect();
        pages.clear_keeping(2);
        assert_eq!((pages.len(), pages.free_pages()), (0, 2));
        for i in 0..PAGE + 1 {
            pages.push(i as u32 + 7);
        }
        let reused: Vec<*const u32> = pages.pages.iter().map(|p| p.as_ptr()).collect();
        assert!(reused.iter().all(|p| kept.contains(p)), "kept pages reused");
        assert_eq!((pages.free_pages(), *pages.get(PAGE)), (0, PAGE as u32 + 7));
        pages.clear_keeping(1);
        assert_eq!(pages.free_pages(), 1);

        let mut first = FirstIndex::with_chunks(4000, usize::MAX);
        first.spill_for_test(12_000, 4096, usize::MAX, None);
        for i in 0..4500 {
            first
                .add_file(ROOT, format!("file {i}").as_bytes(), 0, 0)
                .unwrap();
        }
        assert!(first.spilled > 4000, "spilled after each seal");
        assert_eq!(first.added.free_pages(), 0, "the kept page in use");
        first.seal();
        first.spill_past(first.allowance());
        assert_eq!((first.added.len(), first.added.free_pages()), (0, 1));
        let s = first.snapshot(&BuildOptions::default()).unwrap();
        assert_eq!(s.base.rows, 4500);
        assert_eq!(first.added.free_pages(), 0, "let go before the build");
    }
}
