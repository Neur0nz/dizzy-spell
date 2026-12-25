//! Where matching rows go: the window, or the best rows so far.

/// A collected row as the sink keeps it, ordered by sort key and then place.
pub(super) trait Packed: Ord + Copy + Send {
    fn pack(key: u64, place: u128, hit: u64) -> Self;
    fn key(&self) -> u64;
}

/// Any row of any source: its sort key, its place and its handle.
pub(super) type Wide = (u64, u128, u64);

impl Packed for Wide {
    #[inline]
    fn pack(key: u64, place: u128, hit: u64) -> Wide {
        (key, place, hit)
    }

    #[inline]
    fn key(&self) -> u64 {
        self.0
    }
}

/// A base row of an index with no runs, with tree order from the order map: its sort key and
/// the high half of its place, which holds its tree index and from which its handle is found
/// again. Half the size of `Wide`, which is what keeping the best rows moves and compares.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Compact(pub(super) u64, pub(super) u64);

impl Packed for Compact {
    #[inline]
    fn pack(key: u64, place: u128, _hit: u64) -> Compact {
        Compact(key, (place >> 64) as u64)
    }

    #[inline]
    fn key(&self) -> u64 {
        self.0
    }
}

/// The smallest `keep` of the rows pushed, by `(key, place)`. Rows gather unsorted, and each
/// time a quarter more than `keep` are held, a selection drops those past the first `keep` and
/// finds the worst kept, which later rows have to beat. A window deep in a long list keeps
/// hundreds of thousands of rows, where a heap's steps miss the cache: at 1M entries by date,
/// 100 rows at offset 400,000 took 300 ms with a heap and take 19 ms.
pub(super) struct Best<I> {
    rows: Vec<I>,
    keep: usize,
    /// The last of the best `keep` rows when they were last cut to size: none before `keep`
    /// rows have come.
    worst: Option<I>,
}

impl<I: Packed> Best<I> {
    pub(super) fn new(keep: usize) -> Best<I> {
        Best {
            rows: Vec::new(),
            keep,
            worst: None,
        }
    }

    #[inline]
    fn push(&mut self, item: I) {
        let room = match self.worst {
            Some(worst) if item >= worst => return,
            Some(_) => self.keep.saturating_add(self.keep / 4 + 1),
            None => self.keep,
        };
        self.rows.push(item);
        if self.rows.len() >= room {
            self.cut();
        }
    }

    fn cut(&mut self) {
        if let Some(last) = self.keep.checked_sub(1) {
            self.worst = Some(*self.rows.select_nth_unstable(last).1);
        }
        self.rows.truncate(self.keep);
        // All it will ever hold, instead of the double that growing by a row would take.
        self.rows.reserve_exact(self.keep / 4 + 1);
    }
}

/// Where matching rows go.
pub(super) enum Collect<I> {
    /// Rows arrive in the order asked for: the window is the handles after the skipped ones.
    Window(Vec<u64>),
    /// Rows arrive in any order: keep the best `Sink::keep`.
    Best(Best<I>),
    /// Rows arrive in any order: keep them all and sort at the end.
    Everything(Vec<I>),
}

pub(super) struct Sink<I> {
    pub(super) collect: Collect<I>,
    skip: usize,
    limit: usize,
    /// `skip + limit`: how many rows from the front of the order decide the window.
    keep: usize,
    /// True when the total is known without counting rows, or is not wanted. Then a
    /// `Collect::Window` stops taking rows once it is full, and rows that cannot be in the
    /// window need not be looked at.
    pub(super) can_stop: bool,
    /// Matching rows seen so far. The total, unless `can_stop`.
    pub(super) seen: u64,
}

impl<I: Packed> Sink<I> {
    pub(super) fn new(collect: Collect<I>, skip: usize, limit: usize, can_stop: bool) -> Sink<I> {
        Sink {
            collect,
            skip,
            limit,
            keep: skip.saturating_add(limit),
            can_stop,
            seen: 0,
        }
    }

    /// True when no further row can change the answer.
    pub(super) fn done(&self) -> bool {
        self.can_stop
            && match &self.collect {
                Collect::Window(w) => w.len() >= self.limit,
                Collect::Best(_) => self.keep == 0,
                Collect::Everything(_) => false,
            }
    }

    /// True when a matching row has to be offered and not only counted.
    pub(super) fn wants_rows(&self) -> bool {
        match &self.collect {
            Collect::Window(w) => w.len() < self.limit,
            Collect::Best(_) => self.keep > 0,
            Collect::Everything(_) => true,
        }
    }

    /// Whether a row with this key could enter the window. False only when the best rows are
    /// kept and the key is worse than the worst of them (`bound`); a row with an equal key may
    /// still enter on a smaller place.
    #[inline]
    pub(super) fn would_take(&self, key: u64) -> bool {
        self.bound().is_none_or(|bound| key <= bound)
    }

    /// Matching rows that are not offered because they cannot be in the window.
    pub(super) fn count(&mut self, n: u64) {
        self.seen += n;
    }

    /// A matching row: its sort key, its place, and its handle.
    pub(super) fn offer(&mut self, key: u64, place: u128, hit: u64) {
        self.seen += 1;
        match &mut self.collect {
            Collect::Window(w) => {
                if self.seen > self.skip as u64 && w.len() < self.limit {
                    w.push(hit);
                }
            }
            Collect::Best(best) => best.push(I::pack(key, place, hit)),
            Collect::Everything(all) => all.push(I::pack(key, place, hit)),
        }
    }

    /// An empty sink that collects as this one does, for one lane of a walk split across
    /// threads.
    pub(super) fn lane(&self) -> Sink<I> {
        let collect = match &self.collect {
            Collect::Window(_) => Collect::Window(Vec::new()),
            Collect::Best(_) => Collect::Best(Best::new(self.keep)),
            Collect::Everything(_) => Collect::Everything(Vec::new()),
        };
        Sink::new(collect, self.skip, self.limit, self.can_stop)
    }

    /// Take in what a lane's sink (from `lane`) collected: its count, and its rows as if each
    /// had been offered here. Only for a sink that collects by key, or that takes no more rows
    /// (then the lane took none either and only counted). Equivalence: the best `keep` rows of
    /// a union are among the best `keep` of each part, and the count is the sum.
    pub(super) fn absorb(&mut self, lane: Sink<I>) {
        self.seen += lane.seen;
        match (&mut self.collect, lane.collect) {
            (Collect::Best(best), Collect::Best(more)) => {
                more.rows.into_iter().for_each(|item| best.push(item));
            }
            (Collect::Everything(all), Collect::Everything(more)) => all.extend(more),
            (Collect::Window(_), Collect::Window(more)) => {
                debug_assert!(more.is_empty(), "a lane of a full window only counts");
            }
            _ => unreachable!("a lane collects as its sink does"),
        }
    }

    /// With `Collect::Best` once `keep` rows have come: the key of the worst row kept, as of the
    /// last cut. A row with a larger key cannot enter. One with an equal key can enter only on
    /// a smaller place.
    #[inline]
    pub(super) fn bound(&self) -> Option<u64> {
        match &self.collect {
            Collect::Best(best) => best.worst.map(|worst| worst.key()),
            _ => None,
        }
    }

    /// The window, as handles. `hit` finds a kept row's handle.
    pub(super) fn finish(self, hit: impl Fn(&I) -> u64) -> Vec<u64> {
        let mut rows = match self.collect {
            Collect::Window(w) => return w,
            Collect::Best(best) => best.rows,
            Collect::Everything(all) => all,
        };
        // Selected down to the window first: only its own rows are sorted.
        if self.keep < rows.len() {
            rows.select_nth_unstable(self.keep);
            rows.truncate(self.keep);
        }
        if self.skip >= rows.len() {
            return Vec::new();
        }
        rows.select_nth_unstable(self.skip);
        let window = &mut rows[self.skip..];
        window.sort_unstable();
        window.iter().map(hit).collect()
    }
}
