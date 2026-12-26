//! The result list over any number of rows: which rows exist, which are fetched, where the
//! list is scrolled, and which row is selected. Nothing here touches the engine or iced: the
//! window asks `next_fetch` what to fetch, hands the rows back with `put`, and builds only the
//! rows `visible` names.
//!
//! The scroll position is kept in `f64` pixels of the whole list, so a list of millions of
//! rows scrolls by the pixel and places every row exactly. (iced's scrollable keeps its
//! offset in `f32`, which can no longer tell rows apart a few million rows down.) Fetched rows
//! are kept a page at a time, the most recently used pages only, so memory stays flat however
//! far the list is scrolled.

use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::columns::{row_height, ROW_LEAST};
use crate::data::Item;
use crate::tokens as tk;

/// Rows per page: the unit of fetching and of keeping.
pub const PAGE: usize = 128;
/// Pages kept at most, the least recently used going first: about 6,000 rows.
const KEEP: usize = 48;
/// Rows fetched beyond each edge of the view, so that scrolling a little shows rows at once.
const AHEAD: usize = 48;
/// Pages asked for in one fetch at most.
const FETCH_PAGES: usize = 4;
/// Rows whose lines are read at a time (`List::next_quotes`).
const QUOTES_READ: usize = 8;
/// Files the group "Inside files" shows below names that match, before it is asked for all.
const INSIDE_FEW: usize = 3;
/// The same where no name matches.
pub const INSIDE_ALONE: usize = 10;
/// The most it shows when it is.
pub const INSIDE_MOST: usize = 1000;
/// Pixels one line of a mouse wheel scrolls, as iced's own scrollable does.
pub const LINE: f64 = 60.0;
/// The scrollbar's thumb is never shorter than this, so a million rows still leave something
/// to grab.
pub const THUMB_MIN: f32 = 24.0;
/// The list keeps room for so many rows, or as many times that as a high view needs
/// (`List::slots`): more than the rows of a 4K screen that lies on its side.
const SLOTS: usize = 128;

/// What to do with the selection when a run's rows come in.
#[derive(Debug, Clone)]
pub struct Keep {
    /// The selected entry, to find again.
    pub path: PathBuf,
    /// Where it was.
    pub index: usize,
    /// Whether it was on screen: then the list scrolls along with it.
    pub shown: bool,
}

pub struct List {
    /// Rows of the current run. Exact once `exact`; until then, the rows known so far plus a
    /// page when the last page fetched was full.
    pub total: usize,
    exact: bool,
    /// Whether the current run has said anything about its rows yet.
    started: bool,
    /// Whether the previous run had no rows, for a new query whose run has said nothing yet:
    /// "No matches" stays up while typing on, rather than a blank list for a frame.
    was_empty: bool,
    pages: HashMap<usize, Arc<[Item]>>,
    /// The previous run's pages, shown where the current run has nothing yet, so that a re-run
    /// does not blank the list.
    stale: HashMap<usize, Arc<[Item]>>,
    used: VecDeque<usize>,
    /// Pixels of the list above the top of the view, padding and what stands over the rows
    /// included.
    pub scroll: f64,
    /// The height of what stands over the rows and scrolls with them, such as the top hits
    /// (`set_above`).
    above: f64,
    /// The view's height in pixels.
    pub height: f32,
    pub selected: usize,
    /// The selected row, kept while its page is dropped or the run changes.
    held: Option<(usize, Item)>,
    /// Rows being fetched.
    pub fetching: Option<Range<usize>>,
    /// The selection to find again in the current run.
    pub keep: Option<Keep>,
    /// The height of a one-line row, with a mouse: `set_row` changes it in place.
    pub row: f32,
    /// The row whose bottom edge is being dragged, and how high it is meanwhile (`drag_row`).
    dragged: Option<(usize, f32)>,
    /// Whether the selected row is tall: its folder shows under it, for want of room beside it
    /// (`set_tall`).
    pub tall: bool,
    /// Whether every row is tall, as one with a second line is: a touch screen's rows, big
    /// enough for a finger. `tall` then adds nothing.
    pub touch: bool,
    /// The height of a row on a touch screen: `TOUCH.row_tall`, taller with large text and where
    /// the person asked for it, and a one-line row's in a window the soft keyboard leaves short.
    /// `set_touch_row` changes it in place.
    pub touch_row: f32,
    /// Whether every row is tall to show a line of the file's text under it (a search inside
    /// files). `tall` then adds nothing.
    pub quotes: bool,
    /// Whether the rows to come of the run just begun have, once they are here
    /// (`expect_quotes`).
    quotes_due: Option<bool>,
    /// Whether lines are being read (`next_quotes`).
    reading_quotes: bool,
    /// Whether the run may still give rows past a short fetch: a search inside files still
    /// reading. A short fetch then ends nothing; its last page is asked for again
    /// (`partial`), and the fetches go on past the known rows.
    pub growing: bool,
    /// The page a short fetch of a growing run ended in, asked for again until it fills.
    partial: Option<usize>,
    /// The rows a growing run has given so far: no fetch starts past the page they end in,
    /// and a short fetch never takes the total below them.
    grown: usize,
    /// Whether the pointer is over the scrollbar's lane: the thumb widens and darkens.
    pub bar_over: bool,
    /// The scrollbar: while dragging, how far below the thumb's top it was grabbed.
    pub drag: Option<f32>,
    /// While dragging: the pointer's height in the window and the scroll position when it was
    /// first seen moving, so a drag goes on wherever the pointer goes.
    anchor: Option<(f32, f64)>,
    /// The group "Inside files": files known to hold the words, below the exact rows and behind
    /// a header row. The first of them, and how many there are.
    inside: Vec<Item>,
    inside_total: usize,
    /// Whether the group shows more than its first few rows.
    inside_all: bool,
    /// Whether the current run's group is still to come (`expect_inside`). Until it is here, the
    /// previous run's stays, as the similar section does.
    inside_due: bool,
    /// Whether the group showed when the current run started.
    held_inside: bool,
    /// A new query started: `inside_all` goes once its group comes.
    forget_all: bool,
    /// Where in the group the selection is, if it is there: it stays on it wherever other rows
    /// push it.
    in_group: Option<InGroup>,
    /// The group's rows whose lines are being read (`next_inside_quotes`).
    reading_inside: Option<Range<usize>>,
    /// The similar results of the current query (entries that match its words only loosely:
    /// letters in order, typos, folder words likewise), best first: a section below the exact
    /// rows and the files that hold the words, behind a header row.
    pub similar: Vec<Item>,
    /// Whether the person opened or closed the section; until then it is open only when the
    /// exact list is empty.
    similar_open: Option<bool>,
    /// Whether the current run's similar results have come. Until they have, and the exact
    /// rows are counted, the previous run's section stays as it was (`held_section`), so a
    /// re-run or the next letter typed does not take the section away for a few frames (and,
    /// with no exact rows, put "No matches" up in its place).
    similar_came: bool,
    /// Whether the section showed when the current run started, and was open.
    held_section: bool,
    held_open: bool,
    /// A new query started: the person's open or closed goes once its similar results come.
    forget_open: bool,
    /// The group whose other copies show under its row (`open_copies`), when copies are
    /// merged.
    open: Option<Opened>,
    /// Whether the last line offers to look for the words inside files (`has_offer`), and
    /// whether it is the row selected: then it stays so wherever a re-run's rows push it.
    offer: bool,
    on_offer: bool,
    /// Whether that line showed when the current run started.
    held_offer: bool,
}

/// An opened group of copies: its row in the exact list, the path that row had when it was
/// opened, and the group's other copies, shown as rows under it. A re-run keeps it open while
/// that row stays where it was, its copies shown until the run's own are read
/// (`stale_copies`, `refresh_copies`).
#[derive(Debug, Clone)]
struct Opened {
    at: usize,
    path: PathBuf,
    copies: Vec<Item>,
    /// Whether `copies` are the current run's: a re-run may have trashed, moved or added one.
    current: bool,
}

/// A place in the group "Inside files".
#[derive(Debug, Clone, PartialEq)]
enum InGroup {
    Header,
    File(PathBuf),
}

/// What a place in the list holds.
#[derive(Debug, Clone, Copy)]
pub enum Slot<'a> {
    /// A row of the exact list, a file that holds the words, or a similar result.
    Item(&'a Item),
    /// The header of the files that hold the words.
    Inside,
    /// The similar section's header.
    Header,
    /// The last line: look for the words inside files.
    Offer,
    /// A row not fetched yet.
    Missing,
}

impl Default for List {
    fn default() -> Self {
        List {
            total: 0,
            exact: false,
            started: false,
            was_empty: false,
            pages: HashMap::new(),
            stale: HashMap::new(),
            used: VecDeque::new(),
            scroll: 0.0,
            above: 0.0,
            height: 600.0,
            selected: 0,
            held: None,
            fetching: None,
            keep: None,
            row: tk::ROW,
            dragged: None,
            tall: false,
            touch: false,
            touch_row: TOUCH_TALL,
            quotes: false,
            quotes_due: None,
            reading_quotes: false,
            growing: false,
            partial: None,
            grown: 0,
            bar_over: false,
            drag: None,
            anchor: None,
            inside: Vec::new(),
            inside_total: 0,
            inside_all: false,
            inside_due: false,
            held_inside: false,
            forget_all: false,
            in_group: None,
            reading_inside: None,
            similar: Vec::new(),
            similar_open: None,
            similar_came: false,
            held_section: false,
            held_open: false,
            forget_open: false,
            open: None,
            offer: false,
            on_offer: false,
            held_offer: false,
        }
    }
}

const PAD: f64 = tk::LIST_PAD as f64;
/// A row on a touch screen, name over folder.
const TOUCH_TALL: f32 = tk::TOUCH.row_tall;

/// What a list shows (`List::outline`).
#[derive(Debug, PartialEq)]
pub struct Outline {
    /// The rows in view, from row `first`: none where one is yet to be read.
    rows: Vec<Option<Item>>,
    first: usize,
    selected: usize,
    count: usize,
    total: usize,
    scroll: f64,
    above: f64,
    /// The similar section's header, its rows, and whether it is open.
    header: Option<usize>,
    similar: (usize, bool),
    /// The number of files in the group "Inside files".
    inside: Option<usize>,
    offer: bool,
    /// Whether nothing is known yet, and whether there is nothing.
    blank: (bool, bool),
}

impl List {
    /// The height of a row that is neither the tall selected one nor the dragged one.
    fn pitch(&self) -> f64 {
        if self.all_tall() {
            self.tall_height() as f64
        } else {
            self.row as f64
        }
    }

    /// What the rows higher than others, the files that hold the words, the tall selected one and
    /// the dragged one, add to where row `i` starts when they are before it.
    fn extra(&self, i: usize) -> f64 {
        let quoted = self.tall_height() as f64 - self.pitch();
        let over = |r: usize| match r < i {
            true if self.inside_at(r).is_some() => {
                self.row_height(r) as f64 - self.pitch() - quoted
            }
            true => self.row_height(r) as f64 - self.pitch(),
            false => 0.0,
        };
        let group = self
            .inside_rows()
            .min(i.saturating_sub(self.group_at() + 1));
        let group = group as f64 * quoted;
        match self.dragged {
            Some((r, _)) if r != self.selected => group + over(r) + over(self.selected),
            _ => group + over(self.selected),
        }
    }

    /// A tall row: a finger's on a touch screen, else high enough for two lines.
    pub fn tall_height(&self) -> f32 {
        if self.touch {
            self.touch_row
        } else {
            tk::ROW_TALL.max(self.row)
        }
    }

    /// Whether every row is tall (`touch`, `quotes`).
    fn all_tall(&self) -> bool {
        self.touch || self.quotes
    }

    /// Whether the rows of the run that starts are to have a line of text under them. The rows
    /// before it, which show until it brings some, keep the height they have.
    pub fn expect_quotes(&mut self, quotes: bool) {
        self.quotes_due = Some(quotes);
        if self.row_count() == 0 {
            self.take_quotes();
        }
    }

    fn take_quotes(&mut self) {
        self.quotes = self.quotes_due.take().unwrap_or(self.quotes);
    }

    /// A new run starts: its rows come later. What shows stays until they do; `scroll_top`
    /// for a new query, which starts at its first row.
    pub fn restart(&mut self, scroll_top: bool) {
        self.held_open = self.section_open();
        self.held_section = self.has_section();
        self.held_inside = self.has_inside();
        self.held_offer = self.has_offer();
        self.was_empty = self.is_empty();
        self.similar_came = false;
        self.inside_due = false;
        if !self.pages.is_empty() {
            self.stale = std::mem::take(&mut self.pages);
        }
        self.used.clear();
        self.fetching = None;
        self.reading_quotes = false;
        self.exact = false;
        self.partial = None;
        self.grown = 0;
        if scroll_top {
            // A new query: nothing is known of its rows yet. A re-run keeps the old total as
            // a floor until its own is known, so its first rows never shrink the list under
            // the view.
            self.started = false;
            self.scroll = 0.0;
            self.selected = 0;
            self.dragged = None;
            self.on_offer = false;
            self.in_group = None;
            self.held = None;
            self.keep = None;
            self.open = None;
            // The previous query's sections stay until this one's come.
            self.reading_inside = None;
            self.forget_open = true;
            self.forget_all = true;
        } else if let Some(o) = &mut self.open {
            o.current = false;
        }
    }

    /// No run's rows any more, for a window that shows something else in their place: the next
    /// run starts from a blank list, not from rows, or a "No matches", of long ago.
    pub fn forget(&mut self) {
        *self = List {
            height: self.height,
            row: self.row,
            tall: self.tall,
            touch: self.touch,
            touch_row: self.touch_row,
            ..List::default()
        };
    }

    /// What it shows now: two that are equal are drawn the same.
    pub fn outline(&self) -> Outline {
        let (a, b) = self.shown();
        Outline {
            rows: (a..b).map(|i| self.get(i).cloned()).collect(),
            first: a,
            selected: self.selected,
            count: self.row_count(),
            total: self.total,
            scroll: self.scroll,
            above: self.above,
            header: self.has_section().then(|| self.header_at()),
            similar: (self.similar.len(), self.section_open()),
            inside: self.has_inside().then_some(self.inside_total),
            offer: self.has_offer(),
            blank: (self.is_blank(), self.is_empty()),
        }
    }

    /// Whether there is nothing to show and nothing known yet, not even that there are no rows:
    /// before the first rows of a window, or of a search begun after `forget`.
    pub fn is_blank(&self) -> bool {
        !self.started && !self.was_empty && self.row_count() == 0
    }

    /// The current run's files that hold the words are still to come (`set_inside`). Without
    /// this, those that show stay for it.
    pub fn expect_inside(&mut self) {
        self.inside_due = true;
        self.reading_inside = None;
    }

    /// Whether they came, and are these.
    pub fn shows_inside(&self, items: &[Item]) -> bool {
        let same = |(a, b): (&Item, &Item)| a.row == b.row;
        !self.inside_due
            && !self.forget_all
            && self.inside.len() == items.len()
            && self.inside.iter().zip(items).all(same)
    }

    /// Whether they are known, though there may be none.
    pub fn inside_known(&self) -> bool {
        !self.inside_due
    }

    /// Whether the group of files that hold the words shows: once it is known and the exact
    /// list's length is, as `has_section`.
    pub fn has_inside(&self) -> bool {
        !self.inside.is_empty() && (self.held_inside || (self.exact && !self.inside_due))
    }

    /// How many files hold the words.
    pub fn inside_total(&self) -> usize {
        self.inside_total
    }

    /// How many of them to have at hand (`set_inside`).
    pub fn inside_wanted(&self) -> usize {
        match self.inside_all && !self.forget_all {
            true => INSIDE_MOST,
            false => INSIDE_ALONE,
        }
    }

    /// The files of the current run that hold the words, which replace any before: the first
    /// `inside_wanted`, of `total`.
    pub fn set_inside(&mut self, items: Vec<Item>, total: usize) {
        // What is below the group moves with it. (The first row of all is where a new search
        // starts.)
        let similar = self.selected.checked_sub(self.header_at());
        let similar = similar.filter(|_| self.has_section() && self.selected > 0);
        let rows = self.inside_rows();
        let was = std::mem::replace(&mut self.inside, items);
        if !self.forget_all {
            // The same search again: the lines of files that did not change are the same too.
            let read = was.into_iter().filter(|it| !it.quote_due);
            let read: HashMap<PathBuf, Item> = read.map(|it| (it.row.path.clone(), it)).collect();
            for item in &mut self.inside {
                let same = read.get(&item.row.path);
                let same = same.filter(|was| {
                    (was.row.size, was.row.modified) == (item.row.size, item.row.modified)
                });
                if let Some(was) = same {
                    (item.quote, item.quote_due) = (was.quote.clone(), false);
                    item.quote_hits.clone_from(&was.quote_hits);
                }
            }
        }
        self.inside_total = total;
        self.inside_due = false;
        self.reading_inside = None;
        if std::mem::take(&mut self.forget_all) || self.inside.is_empty() {
            self.inside_all = false;
        }
        if self.inside.is_empty() {
            self.in_group = None;
        }
        if let Some(k) = similar {
            self.selected = self.header_at() + k;
        }
        self.keep_drag(rows);
        self.clamp();
    }

    /// The group had `rows` rows until now. Where it has more or fewer, the rows in it and below
    /// it are others: a drag of one of them ends.
    fn keep_drag(&mut self, rows: usize) {
        if self.inside_rows() != rows {
            let above = self.group_at();
            self.dragged = self.dragged.filter(|&(i, _)| i < above);
        }
    }

    /// The rows to add (`add_inside`) for the group to show as many as it may, if it is to and
    /// they are not here.
    pub fn inside_missing(&self) -> Option<Range<usize>> {
        let missing = self.inside.len()..self.inside_total.min(self.inside_wanted());
        (!missing.is_empty() && !self.inside_due).then_some(missing)
    }

    /// The group's rows from `offset` on, if they are the next.
    pub fn add_inside(&mut self, offset: usize, items: Vec<Item>) {
        if offset == self.inside.len() {
            let rows = self.inside_rows();
            self.inside.extend(items);
            self.keep_drag(rows);
            self.clamp();
        }
    }

    /// Whether there are more files than the group shows at first.
    pub fn inside_opens(&self) -> bool {
        self.inside_total > self.inside_few() && !self.inside_due
    }

    /// Whether it shows them.
    pub fn inside_open(&self) -> bool {
        self.inside_all
    }

    /// Show more files that hold the words, or the first few again. The selection stays on the
    /// header when it was past those.
    pub fn toggle_inside(&mut self) {
        if !self.has_inside() || !self.inside_opens() {
            return;
        }
        let rows = self.inside_rows();
        self.inside_all = !self.inside_all;
        self.keep_drag(rows);
        if let Some(InGroup::File(_)) = self.in_group {
            if self.inside_at(self.selected).is_none() {
                self.select(self.group_at());
            }
        }
        self.clamp();
    }

    /// How many files the group shows before it is asked for more: fewer below names.
    fn inside_few(&self) -> usize {
        match self.total {
            0 => INSIDE_ALONE,
            _ => INSIDE_FEW,
        }
    }

    /// The rows of the group, without its header.
    fn inside_rows(&self) -> usize {
        match (self.has_inside(), self.inside_all) {
            (false, _) => 0,
            (_, true) => self.inside.len(),
            (_, false) => self.inside.len().min(self.inside_few()),
        }
    }

    /// Where the group's header goes: after the exact rows and any opened copies.
    pub fn group_at(&self) -> usize {
        self.total + self.opened()
    }

    /// Whether row `i` is that header.
    pub fn is_inside_header(&self, i: usize) -> bool {
        self.has_inside() && i == self.group_at()
    }

    /// Which of the group's files row `i` is, if it is one.
    pub fn inside_at(&self, i: usize) -> Option<usize> {
        let k = i.checked_sub(self.group_at() + 1)?;
        (k < self.inside_rows()).then_some(k)
    }

    /// The group's rows shown whose lines to read next, as `next_quotes`.
    pub fn next_inside_quotes(&mut self) -> Option<Range<usize>> {
        if self.reading_inside.is_some() || self.inside_due || !self.has_inside() {
            return None;
        }
        let (a, b) = self.shown();
        let at = |i: usize| {
            i.saturating_sub(self.group_at() + 1)
                .min(self.inside_rows())
        };
        let (a, b) = (at(a), at(b));
        let first = (a..b).find(|&k| self.inside[k].quote_due)?;
        let read = first..b.min(first + QUOTES_READ);
        self.reading_inside = Some(read.clone());
        Some(read)
    }

    /// Lines read for the group's rows, by their places in it. After the `last`, a row that was
    /// to have one and got none stays without.
    pub fn put_inside_quotes(&mut self, lines: Vec<(usize, String)>, last: bool, words: &[String]) {
        for (k, line) in lines {
            if let Some(item) = self.inside.get_mut(k) {
                item.quoted(Some(line), words);
            }
        }
        for k in self.reading_inside.take_if(|_| last).into_iter().flatten() {
            if let Some(item) = self.inside.get_mut(k).filter(|it| it.quote_due) {
                item.quoted(None, words);
            }
        }
    }

    /// Whether the similar section shows: it has rows, and the exact list's length is known,
    /// so the header has its place. Until the current run has said both, it shows as it did
    /// when the run started.
    pub fn has_section(&self) -> bool {
        if self.exact && self.similar_came {
            !self.similar.is_empty()
        } else {
            self.held_section && !self.similar.is_empty()
        }
    }

    /// Whether the similar section is open: as the person left it, else when nothing is above
    /// it.
    pub fn section_open(&self) -> bool {
        self.similar_open.unwrap_or(match self.inside_due {
            true => self.held_section && self.held_open,
            false => self.total == 0 && !self.has_inside(),
        })
    }

    /// Open the similar section, or close it. The selection stays on the header when it was
    /// inside.
    pub fn toggle_section(&mut self) {
        if !self.has_section() {
            return;
        }
        let open = !self.section_open();
        self.similar_open = Some(open);
        self.forget_open = false;
        if !open && self.selected > self.header_at() {
            self.selected = self.header_at();
            self.held = None;
        }
        self.clamp();
    }

    /// The similar results of the current run, which replace any before.
    pub fn set_similar(&mut self, items: Vec<Item>) {
        self.similar = items;
        self.similar_came = true;
        if std::mem::take(&mut self.forget_open) || self.similar.is_empty() {
            self.similar_open = None;
        }
        self.clamp();
    }

    /// The rows the list lays out: the exact rows, then the files that hold the words and the
    /// similar results, each behind a header when there are any, then the offer to look inside
    /// files.
    pub fn row_count(&self) -> usize {
        self.results() + usize::from(self.has_offer())
    }

    /// The rows before the offer.
    fn results(&self) -> usize {
        if !self.has_section() {
            return self.header_at();
        }
        self.header_at()
            + 1
            + if self.section_open() {
                self.similar.len()
            } else {
                0
            }
    }

    /// Whether the offer to look inside files is the last line: below results whose number is
    /// known, so that it has its place. With none, the empty state offers it.
    pub fn has_offer(&self) -> bool {
        self.offer && self.results() > 0 && (self.exact || self.held_offer)
    }

    /// Offer to look for the words inside files, or no longer.
    pub fn set_offer(&mut self, offer: bool) {
        self.offer = offer;
        self.on_offer &= offer;
        self.clamp();
    }

    /// Whether row `i` is that offer.
    pub fn is_offer(&self, i: usize) -> bool {
        self.has_offer() && i == self.results()
    }

    /// Whether row `i` is the similar section's header.
    pub fn is_header(&self, i: usize) -> bool {
        self.has_section() && i == self.header_at()
    }

    /// Rows the opened group's copies add under it.
    fn opened(&self) -> usize {
        self.open.as_ref().map_or(0, |o| o.copies.len())
    }

    /// Where the similar section's header goes: after the files that hold the words.
    fn header_at(&self) -> usize {
        self.group_at() + usize::from(self.has_inside()) + self.inside_rows()
    }

    /// The opened copy at list row `i`, if it is one.
    fn copy_at(&self, i: usize) -> Option<&Item> {
        let o = self.open.as_ref()?;
        i.checked_sub(o.at + 1).and_then(|k| o.copies.get(k))
    }

    /// The row of the run (as the engine numbers them, `Handle::copies`) that list row `i` is,
    /// or, for an opened copy, that it shows under. Rows past the exact list keep their place
    /// after it.
    pub fn exact_index(&self, i: usize) -> usize {
        match &self.open {
            Some(o) if i > o.at + o.copies.len() => i - o.copies.len(),
            Some(o) if i > o.at => o.at,
            _ => i,
        }
    }

    /// The rows of the run that list rows `a..b` are or show under.
    fn exact_range(&self, a: usize, b: usize) -> (usize, usize) {
        let a = self.exact_index(a);
        (
            a,
            if b > 0 {
                self.exact_index(b - 1) + 1
            } else {
                a
            }
            .max(a),
        )
    }

    /// The list row of row `j` of the run.
    fn list_index(&self, j: usize) -> usize {
        match &self.open {
            Some(o) if j > o.at => j + o.copies.len(),
            _ => j,
        }
    }

    /// The list row of the opened group, if one is open.
    pub fn open_at(&self) -> Option<usize> {
        self.open.as_ref().map(|o| o.at)
    }

    /// Whether list row `i` is one of an opened group's other copies.
    pub fn is_copy(&self, i: usize) -> bool {
        self.copy_at(i).is_some()
    }

    /// Show `copies`, the other copies of the group at list row `i` (or of the group an
    /// opened copy at `i` shows under), as rows under it; any group open before closes. The
    /// selection stays on the row it was on.
    pub fn open_copies(&mut self, i: usize, copies: Vec<Item>) {
        let j = self.exact_index(i);
        self.close_copies();
        let Some(group) = self.fresh(j).map(|it| it.row.path.clone()) else {
            return;
        };
        if copies.is_empty() {
            return;
        }
        self.dragged = None;
        let k = copies.len();
        let copies = copies
            .into_iter()
            .map(|it| Item { copy: true, ..it })
            .collect();
        self.open = Some(Opened {
            at: j,
            path: group,
            copies,
            current: true,
        });
        let to = |i: usize| if i > j { i + k } else { i };
        self.selected = to(self.selected);
        if let Some((h, _)) = &mut self.held {
            *h = to(*h);
        }
        if let Some(keep) = &mut self.keep {
            keep.index = to(keep.index);
        }
        self.clamp();
    }

    /// Show `copies` as the other copies of the group at row `at` of the run, whose row has
    /// `path` (`open_copies`), if that row is still there.
    pub fn show_copies(&mut self, at: usize, path: &Path, copies: Vec<Item>) {
        let i = self.list_index(at);
        if self.fresh(i).is_some_and(|it| it.row.path == path) {
            self.open_copies(i, copies);
        }
    }

    /// The opened group, as row of the run and path, when a re-run has its row where it was
    /// but its copies are still the last run's: read them again (`Handle::copies`) and give
    /// them to `refresh_copies`.
    pub fn stale_copies(&self) -> Option<(usize, PathBuf)> {
        let o = self.open.as_ref().filter(|o| !o.current)?;
        self.fresh(o.at)
            .filter(|it| it.row.path == o.path)
            .map(|_| (o.at, o.path.clone()))
    }

    /// The current run's other copies of the group open at row `at` of the run, whose row
    /// has `path` (`stale_copies`): they replace the last run's in place, the selection staying
    /// on its copy where that copy still is, and the view on the rows it showed. A selection
    /// whose copy is gone goes where a re-run's kept selection does (`find_kept`: the row now
    /// at its place), or, with none kept, to the group's row. With none left the group closes. Nothing happens if that group was
    /// closed or another opened meanwhile. Returns whether a kept selection was settled by
    /// them.
    pub fn refresh_copies(&mut self, at: usize, path: &Path, copies: Vec<Item>) -> bool {
        if !self
            .open
            .as_ref()
            .is_some_and(|o| o.at == at && o.path == path && !o.current)
        {
            return false;
        }
        if copies.is_empty() {
            self.close_copies();
        } else {
            let (old, new) = (self.opened(), copies.len());
            self.dragged = self.dragged.filter(|_| new == old);
            let pitch = self.pitch();
            // The rows past the copies move by their change, and the view with them where the
            // rows that come or go are above its top.
            if new < old {
                let gone = (old - new) as f64 * pitch;
                self.scroll -= (self.scroll - self.top(at + 1 + new)).clamp(0.0, gone);
            } else if self.scroll >= self.top(at + 1 + old) {
                self.scroll += (new - old) as f64 * pitch;
            }
            let picked = self.copy_at(self.selected).map(|it| it.row.path.clone());
            let copies: Vec<Item> = copies
                .into_iter()
                .map(|it| Item { copy: true, ..it })
                .collect();
            let again = picked
                .as_ref()
                .map(|p| copies.iter().position(|it| &it.row.path == p));
            // Past the copies, a row moves by their change; among them, it stays among them.
            let to = |i: usize| {
                if i > at + old {
                    i - old + new
                } else {
                    i.min(at + new)
                }
            };
            self.selected = match again {
                Some(Some(c)) => at + 1 + c,
                // The selected copy is gone: its group's row.
                Some(None) => at,
                None => to(self.selected),
            };
            self.held = None;
            if let Some(keep) = &mut self.keep {
                keep.index = to(keep.index);
            }
            if let Some(o) = &mut self.open {
                o.copies = copies;
                o.current = true;
            }
        }
        let settled = self.find_kept();
        self.clamp();
        if let Some(item) = self.get(self.selected).cloned() {
            self.held = Some((self.selected, item));
        }
        settled
    }

    /// Close the opened group, if any: a selection on one of its copies goes to its row, and
    /// the view stays on the rows it showed.
    pub fn close_copies(&mut self) {
        let Some(at) = self.open_at() else {
            return;
        };
        self.dragged = None;
        let k = self.opened();
        // The copies' height above the top of the view, which goes with them.
        let above = (self.scroll - self.top(at + 1)).clamp(0.0, k as f64 * self.pitch());
        let to = |i: usize| if i > at + k { i - k } else { i.min(at) };
        self.selected = to(self.selected);
        self.held = self.held.take().map(|(i, item)| (to(i), item));
        if let Some(keep) = &mut self.keep {
            keep.index = to(keep.index);
        }
        self.open = None;
        if self.held.as_ref().is_some_and(|(i, _)| *i != self.selected) {
            self.held = None;
        }
        if let Some(item) = self.get(self.selected).cloned() {
            self.held = Some((self.selected, item));
        }
        self.scroll -= above;
        self.clamp();
    }

    /// Close the opened group when the run no longer has its row where it was.
    fn check_open(&mut self) {
        let Some(o) = &self.open else {
            return;
        };
        let moved = self.fresh(o.at).is_some_and(|it| it.row.path != o.path);
        let gone = self.exact && o.at >= self.total;
        if moved || gone {
            self.close_copies();
        }
    }

    /// Whether row `i` is a result, and not a line about them.
    fn is_result(&self, i: usize) -> bool {
        !self.is_inside_header(i) && !self.is_header(i) && !self.is_offer(i)
    }

    /// Whether row `i` is a line with nothing to do on it, which the selection passes over.
    pub fn is_idle(&self, i: usize) -> bool {
        self.is_inside_header(i) && !self.inside_opens()
    }

    /// What place `i` holds.
    pub fn slot(&self, i: usize) -> Slot<'_> {
        if self.is_inside_header(i) {
            Slot::Inside
        } else if self.is_header(i) {
            Slot::Header
        } else if self.is_offer(i) {
            Slot::Offer
        } else {
            self.get(i).map_or(Slot::Missing, Slot::Item)
        }
    }

    /// Whether the current run's similar results are known, though there may be none.
    pub fn similar_known(&self) -> bool {
        self.similar_came
    }

    /// Whether the current run has no rows at all; until it says, whether the previous one
    /// had none.
    pub fn is_empty(&self) -> bool {
        if self.started {
            let some = self.total > 0 || self.has_section() || self.has_inside();
            !some && (!self.inside_due || self.was_empty)
        } else {
            self.was_empty
        }
    }

    /// The row at `i`, if fetched (or, until the current run's rows are in, the previous
    /// run's).
    pub fn get(&self, i: usize) -> Option<&Item> {
        if let Some(copy) = self.copy_at(i) {
            return Some(copy);
        }
        if let Some(k) = self.inside_at(i) {
            return self.inside.get(k);
        }
        if i >= self.group_at() {
            let k = i.checked_sub(self.header_at() + 1)?;
            let open = self.has_section() && self.section_open();
            return self.similar.get(k).filter(|_| open);
        }
        let i = self.exact_index(i);
        let (p, at) = (i / PAGE, i % PAGE);
        self.pages
            .get(&p)
            .or_else(|| self.stale.get(&p))
            .and_then(|page| page.get(at))
    }

    /// Row `i` of the current run, if fetched: never the previous run's (see `get`).
    pub fn fresh(&self, i: usize) -> Option<&Item> {
        if let Some(copy) = self.copy_at(i) {
            return Some(copy);
        }
        let i = self.exact_index(i);
        if i >= self.total {
            return None;
        }
        self.pages
            .get(&(i / PAGE))
            .and_then(|page| page.get(i % PAGE))
    }

    /// The selected row: fetched, or as it was when last seen.
    pub fn selected_item(&self) -> Option<&Item> {
        if self.row_count() == 0 || !self.is_result(self.selected) {
            return None;
        }
        self.get(self.selected).or(match &self.held {
            Some((i, item)) if *i == self.selected => Some(item),
            _ => None,
        })
    }

    /// Whether the selection is on a result that is still to be fetched.
    pub fn selection_to_come(&self) -> bool {
        self.row_count() > 0 && self.is_result(self.selected) && self.selected_item().is_none()
    }

    /// The exact number of rows of the current run, from the counts.
    pub fn set_total(&mut self, n: usize) {
        self.take_quotes();
        self.total = n;
        self.exact = true;
        self.started = true;
        self.check_open();
        self.find_kept();
        self.clamp();
    }

    /// Rows `offset..` of the current run, `asked` rows having been asked for. Returns whether
    /// a kept selection was settled by them.
    pub fn put(&mut self, offset: usize, items: Vec<Item>, asked: usize) -> bool {
        self.take_quotes();
        let came = items.len();
        let end = offset + came;
        // A fetch that covered the partial page settles it, or leaves it partial below.
        if self
            .partial
            .is_some_and(|p| (offset / PAGE..=end / PAGE).contains(&p))
        {
            self.partial = None;
        }
        if came > 0 {
            self.grown = self.grown.max(end);
        }
        if came < asked && self.growing {
            // The rows so far, which only grow: more may come, into the page they end in and
            // after it. A fetch that found nothing past them says nothing of the rows before.
            // (No floor from a run before: a growing run's own rows are the list.)
            self.total = self.grown;
            self.exact = false;
            self.partial = Some(self.grown / PAGE);
        } else if came < asked {
            // The end of the run (a fetch begun before the counts said less ends sooner).
            self.total = if self.exact { self.total.min(end) } else { end };
            self.exact = true;
        } else if !self.exact {
            let floor = if self.started { self.total } else { 0 };
            self.total = floor.max(end + PAGE);
        }
        self.started = true;
        let mut items = items.into_iter();
        let mut at = offset;
        while at < end {
            let n = (PAGE - at % PAGE).min(end - at);
            let page: Vec<Item> = items.by_ref().take(n).collect();
            // Fetches start on a page; a partial page is the last one.
            if at.is_multiple_of(PAGE) {
                self.keep_page(at / PAGE, page.into());
            }
            at += n;
        }
        if self.fetching.as_ref().is_some_and(|r| r.start == offset) {
            self.fetching = None;
        }
        self.check_open();
        let settled = self.find_kept();
        self.clamp();
        if let Some(item) = self.get(self.selected).cloned() {
            self.held = Some((self.selected, item));
        }
        // The previous run's rows go once the view shows only the current run's.
        let (a, b) = self.shown();
        let (a, b) = self.exact_range(a, b);
        if (a / PAGE..=b.saturating_sub(1) / PAGE).all(|p| self.pages.contains_key(&p)) {
            self.stale.clear();
        }
        settled
    }

    fn keep_page(&mut self, p: usize, page: Arc<[Item]>) {
        self.pages.insert(p, page);
        self.touch(p);
        while self.used.len() > KEEP {
            if let Some(old) = self.used.pop_front() {
                self.pages.remove(&old);
            }
        }
    }

    fn touch(&mut self, p: usize) {
        if let Some(i) = self.used.iter().position(|&q| q == p) {
            self.used.remove(i);
        }
        self.used.push_back(p);
    }

    /// Look for the kept selection in the current run's rows. Until it is found it is looked
    /// for in every page that comes; once the rows where it was, the view's rows and the first
    /// page are all in without it, the row now at its place is selected and the view stays.
    /// Returns whether it was settled now.
    fn find_kept(&mut self) -> bool {
        let Some(keep) = &self.keep else {
            return false;
        };
        // The last run's copies may hold a copy this run no longer has.
        let open = self.open.as_ref().filter(|o| o.current);
        let copy = open.and_then(|o| {
            o.copies
                .iter()
                .position(|it| it.row.path == keep.path)
                .map(|k| o.at + 1 + k)
        });
        let found = copy.or_else(|| {
            self.pages.iter().find_map(|(&p, page)| {
                page.iter()
                    .position(|it| it.row.path == keep.path)
                    .map(|at| self.list_index(p * PAGE + at))
            })
        });
        match found {
            Some(j) => {
                if keep.shown {
                    self.scroll += (j as f64 - keep.index as f64) * self.pitch();
                    // The row held is the one now under the pointer.
                    self.dragged = self
                        .dragged
                        .map(|(i, h)| ((i + j).saturating_sub(keep.index), h));
                }
                self.selected = j;
            }
            // A copy was selected: it is looked for among the run's copies once they are read.
            None if self.is_copy(keep.index) && open.is_none() => return false,
            None => {
                let (a, b) = self.shown();
                let (a, b) = self.exact_range(a, b);
                let loaded = |r: Range<usize>| {
                    let r = r.start.min(self.total)..r.end.min(self.total);
                    r.is_empty()
                        || (r.start / PAGE..=(r.end - 1) / PAGE)
                            .all(|p| self.pages.contains_key(&p))
                };
                let index = self.exact_index(keep.index);
                let around = index.saturating_sub(PAGE / 2)..index + PAGE / 2;
                let ended = self.exact && index >= self.total;
                if !(ended || (loaded(around) && loaded(a..b) && loaded(0..1))) {
                    return false;
                }
                self.selected = keep.index;
            }
        }
        self.keep = None;
        true
    }

    fn clamp(&mut self) {
        if self.on_offer && self.has_offer() {
            self.selected = self.results();
        } else if self.in_group.is_some() && self.has_inside() {
            let rows = &self.inside[..self.inside_rows()];
            let at = match self.in_group.as_ref() {
                Some(InGroup::File(p)) => rows.iter().position(|it| &it.row.path == p),
                _ => Some(0),
            };
            let header = self.in_group == Some(InGroup::Header) && self.inside_opens();
            self.selected = self.group_at() + usize::from(!header) + at.unwrap_or(0);
            self.note_place();
        } else if self.started {
            self.selected = self.selected.min(self.row_count().saturating_sub(1));
            // With no names, the first file is what is found, not the line above it.
            let known = self.exact && !self.inside_due;
            if self.total == 0 && self.selected == 0 && known && self.has_inside() {
                self.selected = 1;
                self.note_place();
            }
        }
        if self.started {
            let rows = self.row_count();
            self.dragged = self.dragged.filter(|&(i, _)| i < rows);
        }
        if self.dragged.is_none() {
            self.scroll = self.scroll.clamp(0.0, self.max_scroll());
        }
    }

    /// Keep in mind where in the group the selection is.
    fn note_place(&mut self) {
        let file = self.inside_at(self.selected).map(|k| &self.inside[k]);
        self.in_group = match file {
            Some(item) => Some(InGroup::File(item.row.path.clone())),
            None if self.is_inside_header(self.selected) => Some(InGroup::Header),
            None => None,
        };
    }

    /// The height in pixels of all that scrolls: what stands over the rows, and the rows.
    pub fn content_height(&self) -> f64 {
        self.above + self.rows_height()
    }

    /// The rows' height in pixels: padding, rows, and what a tall or dragged row adds.
    pub fn rows_height(&self) -> f64 {
        let n = self.row_count();
        // A line that is no result is never tall, but the list keeps the room of the tall row
        // while the selection passes over it.
        let kept = if self.tall && !self.is_result(self.selected) {
            self.tall_height() as f64 - self.pitch()
        } else {
            0.0
        };
        2.0 * PAD + n as f64 * self.pitch() + self.extra(n) + kept
    }

    pub fn max_scroll(&self) -> f64 {
        (self.content_height() - self.height as f64).max(0.0)
    }

    /// Where row `i` starts, in pixels of the whole list.
    pub fn top(&self, i: usize) -> f64 {
        self.above + PAD + i as f64 * self.pitch() + self.extra(i)
    }

    pub fn row_height(&self, i: usize) -> f32 {
        match self.dragged {
            Some((r, h)) if r == i => h,
            _ if self.all_tall() || self.inside_at(i).is_some() => self.tall_height(),
            _ if self.tall && i == self.selected && self.is_result(i) => self.tall_height(),
            _ => self.row,
        }
    }

    /// The bottom edge of a row is dragged: `row` is which one, and how high that makes it. It
    /// alone is so high until `set_row` gives every row the height, or `None` gives the drag up.
    /// The list does not scroll meanwhile, not even where the shorter row leaves the list's end
    /// above the view's bottom (`clamp`): the edge would slip from under the pointer. Where the
    /// rows change so that no row, or another, is there now, the drag ends (`dragged`).
    pub fn drag_row(&mut self, row: Option<(usize, f32)>) {
        self.dragged = row.map(|(i, h)| (i, row_height(h)));
        if row.is_none() {
            self.clamp();
        }
    }

    /// The row being dragged, and how high it is. Its number follows a re-run that scrolls the
    /// list to stay with the selection.
    pub fn dragged(&self) -> Option<(usize, f32)> {
        self.dragged
    }

    /// The height of what stands over the rows.
    pub fn above(&self) -> f64 {
        self.above
    }

    /// Whether any of what stands over the rows is in view.
    pub fn above_shows(&self) -> bool {
        self.scroll < self.above
    }

    /// What stands over the rows is `h` high from now on. Where it is out of view, the rows stay
    /// where they are on screen; where it is not, it does, and the rows below it move. While the
    /// mouse has hold of one of its rows (`held`) nothing scrolls, as in `drag_row`.
    pub fn set_above(&mut self, h: f64, held: bool) {
        let was = std::mem::replace(&mut self.above, h);
        if held || was == h {
            return;
        }
        if self.scroll > 0.0 && self.scroll >= was {
            self.scroll += h - was;
        } else {
            self.scroll = self.scroll.min(h);
        }
        self.scroll = self.scroll.clamp(0.0, self.max_scroll());
    }

    /// The row that keeps its place on screen as heights change, and how far below the view's top
    /// it starts: the dragged one, else the selected one if it shows, else the first that does.
    /// None at the top, which stays where it is: rows made higher would take the best matches out
    /// of sight. None either where neither of the two shows and what stands over the rows does.
    pub fn held_row(&self) -> Option<(usize, f64)> {
        let (a, b) = self.shown();
        let selected = Some(self.selected).filter(|i| (a..b).contains(i));
        let first = (!self.above_shows()).then_some(a);
        let row = self.dragged.map(|(i, _)| i).or(selected).or(first)?;
        (self.scroll > 0.0).then(|| (row, self.top(row) - self.scroll))
    }

    /// Scroll so that `held_row` is where it was, as far as the list's ends allow.
    pub fn put_back(&mut self, (row, y): (usize, f64)) {
        self.scroll = (self.top(row) - y).clamp(0.0, self.max_scroll());
    }

    /// Every row is `h` high from now on. One row keeps its place on screen (`held_row`).
    pub fn set_row(&mut self, h: f32) {
        self.set_heights(row_height(h), self.touch_row);
    }

    /// As `set_row`, on a touch screen.
    pub fn set_touch_row(&mut self, h: f32) {
        self.set_heights(self.row, h);
    }

    fn set_heights(&mut self, row: f32, touch_row: f32) {
        let held = self.held_row();
        (self.row, self.touch_row) = (row, touch_row);
        self.dragged = None;
        match held {
            Some(held) => self.put_back(held),
            None => self.clamp(),
        }
    }

    /// Whether the selected row is tall from now on. If it showed to its end, it still does; if
    /// it is above the view, what shows stays.
    pub fn set_tall(&mut self, tall: bool) {
        self.dragged = None;
        let end = |l: &List| l.top(l.selected) + l.row_height(l.selected) as f64;
        let (was, bottom) = (end(self), self.scroll + self.height as f64);
        self.tall = tall;
        if was <= self.scroll {
            self.scroll += end(self) - was;
        } else if was <= bottom {
            self.scroll += (end(self) - bottom).max(0.0);
        }
        self.clamp();
    }

    /// The rows the view shows, partly or wholly.
    pub fn shown(&self) -> (usize, usize) {
        let len = self.row_count();
        if len == 0 {
            return (0, 0);
        }
        // Were every row `pitch` high; then up or down past those that are not.
        let from = ((self.scroll - self.above - PAD) / self.pitch())
            .floor()
            .max(0.0) as usize;
        let mut a = from.min(len - 1);
        while a > 0 && self.top(a) > self.scroll {
            a -= 1;
        }
        while a + 1 < len && self.top(a) + self.row_height(a) as f64 <= self.scroll {
            a += 1;
        }
        let bottom = self.scroll + self.height as f64;
        let mut b = a;
        let most = self.slots();
        while b < len && self.top(b) < bottom && b - a < most {
            b += 1;
        }
        (a, b)
    }

    /// How many slots the window keeps rows in, at least one for each row the view can show: row
    /// `i` sits in slot `i % slots`, and keeps it while it stays on screen, so its text is not
    /// laid out again as the list scrolls. Counted for the lowest rows there are and in steps, so
    /// that no row changes its slot as rows are made lower, nor as the window is resized but
    /// where its list gets higher than some 3,000 px.
    pub fn slots(&self) -> usize {
        // One more, where the first and the last row show in part.
        let most = (self.height / ROW_LEAST).ceil() as usize + 1;
        most.min(64 * SLOTS).next_multiple_of(SLOTS)
    }

    /// Scroll by `dy` pixels.
    pub fn scroll_by(&mut self, dy: f64) {
        self.scroll = (self.scroll + dy).clamp(0.0, self.max_scroll());
    }

    /// Scroll so that the selected row shows whole.
    pub fn reveal(&mut self) {
        let top = self.top(self.selected) - PAD;
        let bottom = self.top(self.selected) + self.row_height(self.selected) as f64 + PAD;
        self.reveal_part(top, bottom);
    }

    /// Scroll so that what is from `top` to `bottom`, in pixels of all that scrolls, shows whole.
    pub fn reveal_part(&mut self, top: f64, bottom: f64) {
        if top < self.scroll {
            self.scroll = top.max(0.0);
        } else if bottom > self.scroll + self.height as f64 {
            self.scroll = bottom - self.height as f64;
        }
        self.scroll = self.scroll.clamp(0.0, self.max_scroll());
    }

    /// Select row `i`, or the last row there is.
    pub fn select(&mut self, i: usize) {
        self.selected = i.min(self.row_count().saturating_sub(1));
        self.on_offer = self.is_offer(self.selected);
        self.note_place();
        if let Some(item) = self.get(self.selected).cloned() {
            self.held = Some((self.selected, item));
        }
        self.keep = None;
    }

    /// Rows a page key moves: a view's worth, less one so that a row stays in sight.
    pub fn page_rows(&self) -> usize {
        ((self.height as f64 / self.pitch()).floor() as usize)
            .saturating_sub(1)
            .max(1)
    }

    /// The rows shown whose lines to read next (`Item::quote_due`), if any and if none are
    /// being read: a few, so that the first ones show soon.
    pub fn next_quotes(&mut self) -> Option<Range<usize>> {
        if !self.quotes || self.reading_quotes {
            return None;
        }
        let (a, b) = self.shown();
        let (a, b) = self.exact_range(a, b);
        let due = |i: &usize| {
            let page = self.pages.get(&(i / PAGE));
            page.and_then(|p| p.get(i % PAGE))
                .is_some_and(|it| it.quote_due)
        };
        let first = (a..b).find(due)?;
        self.reading_quotes = true;
        Some(first..b.min(first + QUOTES_READ))
    }

    /// The lines read for the current run's rows from `offset` on, which show `words`. One not
    /// known by now, as reading ended early, is left empty.
    pub fn put_quotes(&mut self, offset: usize, lines: Vec<Option<String>>, words: &[String]) {
        self.reading_quotes = false;
        for (i, line) in (offset..).zip(lines) {
            let page = self.pages.get_mut(&(i / PAGE)).map(Arc::make_mut);
            if let Some(item) = page.and_then(|p| p.get_mut(i % PAGE)) {
                item.quoted(line, words);
            }
        }
    }

    /// The rows to fetch next, if any and if nothing is being fetched: first where a kept
    /// selection was, then what the view shows, then rows just beyond it. A fetch starts on a
    /// page and covers at most `FETCH_PAGES` pages.
    pub fn next_fetch(&mut self) -> Option<Range<usize>> {
        if self.fetching.is_some() {
            return None;
        }
        let (a, b) = self.shown();
        // In the run's rows: the opened copies are not fetched.
        let (a, b) = self.exact_range(a, b);
        // Before a run's first rows, the view's own rows (the total is not known yet); while
        // it grows, past its rows so far.
        let limit = if self.started && !self.growing {
            self.total
        } else {
            usize::MAX
        };
        // A growing run's rows past those so far come from the page they end in, so no fetch
        // starts past it (one where a kept selection was would find nothing there).
        let frontier = (self.started && self.growing).then(|| self.grown / PAGE * PAGE);
        let mut wanted: Vec<Range<usize>> = Vec::new();
        if let Some(k) = &self.keep {
            let index = self.exact_index(k.index);
            wanted.push(index.saturating_sub(PAGE / 2)..index + PAGE / 2);
        }
        let keeping = self.keep.is_some();
        let b = if self.started { b } else { b.max(a + 1) };
        wanted.push(a..b.max(a + 1));
        // A kept selection that moved far, such as a file just saved in the newest-first order,
        // is most likely at the top.
        if keeping {
            wanted.push(0..1);
        }
        wanted.push(a.saturating_sub(AHEAD)..b + AHEAD);
        for w in wanted {
            let start = frontier.map_or(w.start, |f| w.start.min(f));
            let w = start..w.end.min(limit);
            if w.is_empty() {
                continue;
            }
            let missing: Vec<usize> = (w.start / PAGE..=(w.end - 1) / PAGE)
                .filter(|p| !self.pages.contains_key(p) || self.partial == Some(*p))
                .collect();
            let Some(&first) = missing.first() else {
                for p in w.start / PAGE..=(w.end - 1) / PAGE {
                    self.touch(p);
                }
                continue;
            };
            let mut last = first;
            while last + 1 - first < FETCH_PAGES && missing.contains(&(last + 1)) {
                last += 1;
            }
            let range = first * PAGE..(last + 1) * PAGE;
            self.fetching = Some(range.clone());
            return Some(range);
        }
        None
    }

    /// The scrollbar's thumb: its top and height in a lane `height` tall, when the list is
    /// taller than the view.
    pub fn thumb(&self) -> Option<(f32, f32)> {
        let h = self.height as f64;
        let content = self.content_height();
        if content <= h + 0.5 {
            return None;
        }
        let len = (h * h / content).max(THUMB_MIN as f64).min(h);
        // (Past its end, while a row is dragged smaller there.)
        let top = (self.scroll / self.max_scroll()).min(1.0) * (h - len);
        Some((top as f32, len as f32))
    }

    /// The pointer pressed the scrollbar's lane at `y`: on the thumb it is grabbed where it
    /// is; elsewhere the thumb jumps to centre on the pointer first.
    pub fn bar_press(&mut self, y: f32) {
        let Some((top, len)) = self.thumb() else {
            return;
        };
        let grab = if y >= top && y <= top + len {
            y - top
        } else {
            len / 2.0
        };
        self.drag = Some(grab);
        self.anchor = None;
        let room = (self.height - len) as f64;
        if room > 0.0 {
            let at = ((y - grab) as f64 / room).clamp(0.0, 1.0);
            self.scroll = at * self.max_scroll();
        }
    }

    /// The pointer, dragging the thumb, is at height `y` of the window: the thumb moves by as
    /// much as the pointer did.
    pub fn bar_drag(&mut self, y: f32) {
        let (Some(_), Some((_, len))) = (self.drag, self.thumb()) else {
            return;
        };
        let Some((y0, scroll0)) = self.anchor else {
            self.anchor = Some((y, self.scroll));
            return;
        };
        let room = (self.height - len) as f64;
        if room <= 0.0 {
            return;
        }
        let moved = (y - y0) as f64 / room * self.max_scroll();
        self.scroll = (scroll0 + moved).clamp(0.0, self.max_scroll());
    }

    pub fn bar_release(&mut self) {
        self.drag = None;
        self.anchor = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::Row;
    use proptest::prelude::*;

    const ROW: f64 = tk::ROW as f64;
    const EXTRA: f64 = (tk::ROW_TALL - tk::ROW) as f64;

    fn item(i: usize) -> Item {
        let p = PathBuf::from(format!("/r/{i}"));
        Item::new(
            Row {
                name: format!("{i}"),
                folder: PathBuf::from("/r"),
                path: p,
                is_dir: false,
                size: 0,
                folder_total: false,
                modified: 0,
                ext: String::new(),
                created: None,
                accessed: None,
                owner: None,
                flags: None,
            },
            &[],
        )
    }

    fn items(r: Range<usize>) -> Vec<Item> {
        r.map(item).collect()
    }

    /// Files `n..` that hold the words, their lines still to be read.
    fn holding(r: Range<usize>) -> Vec<Item> {
        r.map(|i| Item {
            quote: Some(String::new()),
            quote_due: true,
            ..item(1000 + i)
        })
        .collect()
    }

    fn known(names: usize, inside: usize, total: usize) -> List {
        let mut l = List {
            height: 300.0,
            ..List::default()
        };
        l.restart(true);
        l.expect_inside();
        l.put(0, items(0..names), PAGE);
        l.set_similar(items(500..503));
        l.set_inside(holding(0..inside), total);
        l
    }

    fn name(l: &List, i: usize) -> Option<&str> {
        l.get(i).map(|it| it.name.as_str())
    }

    /// Below names, a few files behind a header that shows all of them, and then the close
    /// matches; every row has its place and height.
    #[test]
    fn files_that_hold_the_words_follow_the_names() {
        let mut l = known(2, 10, 47);
        l.set_offer(true);
        assert_eq!(l.row_count(), 2 + 1 + 3 + 1 + 1);
        assert!(l.is_inside_header(2) && l.is_header(6) && l.is_offer(7));
        assert_eq!(
            [3, 5, 6].map(|i| name(&l, i)),
            [Some("1000"), Some("1002"), None]
        );
        assert!(l.get(2).is_none() && matches!(l.slot(2), Slot::Inside));
        let tall = tk::ROW_TALL as f64;
        assert_eq!(l.top(4) - l.top(3), tall);
        assert_eq!(l.top(7) - l.top(6), ROW);
        assert_eq!(l.content_height(), l.top(7) + ROW + PAD);
        // All of them: those at hand, then the rest.
        assert!(l.inside_opens() && l.inside_missing().is_none());
        l.toggle_inside();
        assert_eq!(
            (l.inside_missing(), l.inside_wanted()),
            (Some(10..47), INSIDE_MOST)
        );
        l.add_inside(10, holding(10..47));
        l.add_inside(10, holding(10..47));
        assert_eq!(l.row_count(), 2 + 1 + 47 + 1 + 1);
        assert_eq!(l.inside_missing(), None);
        // A selection past the first few goes to the header as they close, and one on a close
        // match stays on it.
        l.select(20);
        l.toggle_inside();
        assert_eq!((l.selected, l.row_count()), (2, 8));
        l.toggle_section();
        l.select(8);
        assert_eq!(name(&l, 8), Some("501"));
        l.set_inside(holding(0..1), 1);
        assert_eq!((l.selected, name(&l, 6)), (6, Some("501")));
        assert!(!l.inside_opens() && l.is_idle(2) && !l.is_idle(3));
    }

    /// With no names, the files are the results: more of them, the first one selected, and the
    /// close matches stay closed. Without files, those open.
    #[test]
    fn files_that_hold_the_words_stand_in_for_names() {
        let l = known(0, 10, 47);
        assert_eq!(l.row_count(), 1 + 10 + 1);
        assert_eq!(
            (l.selected, l.selected_item().unwrap().name.as_str()),
            (1, "1000")
        );
        assert!(!l.is_empty() && !l.section_open());
        let l = known(0, 0, 0);
        assert!(!l.has_inside() && l.section_open());
        assert_eq!((l.selected, l.row_count()), (0, 4));
    }

    /// Until a run's files are known, the last run's stay, and "No matches" waits for them.
    #[test]
    fn the_last_files_stay_until_the_next_are_known() {
        let mut l = known(1, 3, 3);
        l.restart(true);
        l.expect_inside();
        l.put(0, Vec::new(), PAGE);
        assert!(l.has_inside() && !l.is_empty() && !l.inside_opens());
        l.set_similar(Vec::new());
        l.set_inside(Vec::new(), 0);
        assert!(l.is_empty() && l.row_count() == 0);
        // It goes from no matches to no matches, not by way of a blank list.
        l.restart(true);
        l.expect_inside();
        assert!(l.is_empty());
        l.put(0, Vec::new(), PAGE);
        l.set_similar(Vec::new());
        assert!(l.is_empty());
        // From names to nothing, a blank list is right.
        l.set_inside(Vec::new(), 0);
        l.restart(true);
        l.expect_inside();
        l.put(0, items(0..1), PAGE);
        l.set_inside(Vec::new(), 0);
        l.restart(true);
        l.expect_inside();
        l.put(0, Vec::new(), PAGE);
        l.set_similar(Vec::new());
        assert!(!l.is_empty() && l.row_count() == 0);
    }

    /// A re-run keeps the selection on its file wherever names and other files push it, and the
    /// lines read for files that did not change.
    #[test]
    fn a_file_that_holds_the_words_stays_selected_over_a_rerun() {
        let mut l = known(1, 3, 3);
        assert_eq!(l.next_inside_quotes(), Some(0..3));
        assert_eq!(l.next_inside_quotes(), None, "being read");
        // Each shows once it is read, the others when all are.
        l.put_inside_quotes(vec![(1, "a line".into())], false, &["line".into()]);
        assert_eq!(l.get(3).unwrap().quote_hits, [(2, 6)]);
        assert_eq!(l.next_inside_quotes(), None, "being read");
        l.put_inside_quotes(vec![(0, "a line".into())], true, &["line".into()]);
        assert_eq!(l.next_inside_quotes(), None, "one gave none");
        l.select(3);
        assert_eq!(l.selected_item().unwrap().name, "1001");
        l.restart(false);
        l.expect_inside();
        l.put(0, items(0..4), PAGE);
        assert_eq!(l.selected_item().unwrap().name, "1001");
        let mut now = holding(0..3);
        now.rotate_left(1);
        now[2].row.size = 7;
        l.set_inside(now, 3);
        assert_eq!(
            (l.selected, l.selected_item().unwrap().name.as_str()),
            (5, "1001")
        );
        let due: Vec<bool> = (5..8).map(|i| l.get(i).unwrap().quote_due).collect();
        assert_eq!(due, [false, false, true]);
        // Gone, it hands the selection to the first that is left.
        l.restart(false);
        l.expect_inside();
        l.set_total(4);
        l.set_inside(holding(2..3), 1);
        assert_eq!(l.selected_item().unwrap().name, "1002");
    }

    /// The offer to look inside files is the last line, after an open similar section, and
    /// keeps its place until the next run's rows are known; an empty list has none.
    #[test]
    fn the_offer_is_the_last_line() {
        let mut l = filled(3, 600.0);
        l.set_offer(true);
        assert_eq!((l.row_count(), l.is_offer(3)), (4, true));
        assert!(matches!(l.slot(3), Slot::Offer) && matches!(l.slot(2), Slot::Item(_)));
        l.set_similar(items(10..12));
        assert!(l.is_header(3) && l.is_offer(4));
        l.toggle_section();
        assert_eq!((l.row_count(), l.is_offer(6)), (7, true));
        l.select(usize::MAX);
        assert!(l.is_offer(l.selected) && l.selected_item().is_none());
        // A re-run that finds more leaves it selected, not the row that takes its place.
        l.restart(false);
        l.put(0, items(0..5), PAGE);
        l.set_similar(items(10..12));
        assert_eq!((l.selected, l.is_offer(8)), (8, true));
        l.restart(true);
        assert!(l.has_offer(), "until the new rows are known");
        l.set_similar(Vec::new());
        l.put(0, Vec::new(), PAGE);
        assert!(l.is_empty() && l.row_count() == 0);
    }

    /// Lines are read for the rows in view that miss theirs, a few at a time.
    #[test]
    fn lines_are_read_for_the_rows_in_view() {
        let mut l = filled(300, 600.0);
        assert_eq!(l.next_quotes(), None, "not a search inside files");
        l.quotes = true;
        assert_eq!(l.next_quotes(), None, "none is missing");
        let due = |r: Range<usize>| -> Vec<Item> {
            let due = |i| Item {
                quote: Some(String::new()),
                quote_due: i != 1,
                ..item(i)
            };
            r.map(due).collect()
        };
        l.put(0, due(0..PAGE), PAGE);
        l.put(PAGE, due(PAGE..2 * PAGE), PAGE);
        let shown = l.shown().1;
        assert!(shown > 8 && shown < 16, "{shown}");
        assert_eq!(l.next_quotes(), Some(0..8));
        assert_eq!(l.next_quotes(), None, "one read at a time");
        l.put_quotes(0, (0..8).map(|i| Some(i.to_string())).collect(), &[]);
        assert_eq!(l.get(7).unwrap().quote.as_deref(), Some("7"));
        assert_eq!(l.next_quotes(), Some(8..shown));
        // Read no further, as the file is gone: not asked for again.
        l.put_quotes(8, vec![None; shown - 8], &[]);
        assert_eq!(l.next_quotes(), None);
        l.scroll_by(1e9);
        l.put(2 * PAGE, due(2 * PAGE..300), PAGE);
        let (a, b) = l.shown();
        assert_eq!((l.next_quotes(), b), (Some(a..a + 8), 300));
        l.restart(false);
        l.put(0, due(0..PAGE), PAGE);
        l.scroll_by(-1e9);
        assert_eq!(l.next_quotes(), Some(0..8), "the last run's come no more");
    }

    /// A list of `n` rows with every fetch answered.
    fn filled(n: usize, height: f32) -> List {
        let mut l = List {
            height,
            ..List::default()
        };
        l.set_total(n);
        fill(&mut l, n);
        l
    }

    fn fill(l: &mut List, n: usize) {
        while let Some(r) = l.next_fetch() {
            let asked = r.len();
            let got = r.start..r.end.min(n);
            l.put(r.start, items(got), asked);
        }
    }

    /// A 4K screen on its side holds 90 of the lowest rows, one that stands 160.
    #[test]
    fn every_row_in_view_has_a_slot_of_its_own_that_a_resize_leaves_it() {
        let mut l = filled(5_000, 600.0);
        l.set_row(ROW_LEAST);
        let mut most = 0;
        for height in (100..8_000).step_by(7).map(|h| h as f32) {
            l.height = height;
            for scroll in [0.0, 1_000.0, 1_003.0, l.max_scroll()] {
                l.scroll = scroll;
                let (a, b) = l.shown();
                let end = l.top(b - 1) + l.row_height(b - 1) as f64;
                let filled = end >= scroll + f64::from(height) || b == l.row_count();
                assert!(filled, "{height} from {scroll}: rows {a}..{b}");
                assert!(b - a <= l.slots(), "{height} from {scroll}: rows {a}..{b}");
                most = most.max(b - a);
            }
            if height < 3_000.0 {
                assert_eq!(l.slots(), SLOTS, "{height}");
            }
        }
        assert!(most > 2 * SLOTS, "{most}");
    }

    #[test]
    fn the_similar_section_follows_the_exact_rows_closed_unless_they_are_none() {
        let mut l = filled(3, 600.0);
        l.set_similar(items(100..105));
        assert!(l.has_section());
        assert!(!l.section_open(), "closed below exact rows");
        assert_eq!(l.row_count(), 4, "the header alone");
        assert!(matches!(l.slot(3), Slot::Header));
        assert!(l.get(3).is_none() && l.get(4).is_none());
        // Keyboard: down from the last exact row reaches the header, which has no item.
        l.select(10);
        assert_eq!(l.selected, 3);
        assert!(l.selected_item().is_none());
        l.toggle_section();
        assert!(l.section_open());
        assert_eq!(l.row_count(), 9);
        assert_eq!(l.get(4).unwrap().row.name, "100");
        l.select(8);
        assert_eq!(l.selected_item().unwrap().row.name, "104");
        assert_eq!(l.shown(), (0, 9));
        // Closing it with the selection inside puts the selection on the header.
        l.toggle_section();
        assert_eq!(l.selected, 3);
        assert_eq!(l.row_count(), 4);

        // An empty exact list opens it at once.
        let mut l = List::default();
        l.set_total(0);
        assert!(l.is_empty());
        l.set_similar(items(7..9));
        assert!(!l.is_empty());
        assert!(l.section_open());
        assert!(matches!(l.slot(0), Slot::Header));
        assert_eq!(l.get(1).unwrap().row.name, "7");
        assert_eq!(l.row_count(), 3);
        // A new query keeps it up until its own similar results come, then forgets it.
        l.restart(true);
        assert!(
            l.has_section() && !l.is_empty(),
            "no blank or No matches frame"
        );
        assert_eq!(l.row_count(), 3);
        l.put(0, Vec::new(), PAGE);
        assert!(l.has_section() && !l.is_empty());
        l.set_similar(Vec::new());
        assert!(!l.has_section() && l.is_empty());
    }

    #[test]
    fn a_rerun_keeps_the_similar_section_up_whatever_comes_first() {
        let mut l = filled(3, 600.0);
        l.set_similar(items(100..105));
        l.toggle_section();
        assert_eq!(l.row_count(), 9);
        // The index changed: the run starts again, its counts and similar results to come.
        l.restart(false);
        assert_eq!(l.row_count(), 9, "the section stays while the run starts");
        l.set_similar(items(100..104));
        assert_eq!(
            l.row_count(),
            8,
            "the new similar rows, below the rows known so far"
        );
        fill(&mut l, 3);
        assert_eq!(l.row_count(), 8);
        assert!(l.section_open(), "a re-run keeps it as the person left it");
        l.restart(false);
        l.set_total(3);
        assert_eq!(l.row_count(), 8, "counted before the similar results come");
        l.set_similar(Vec::new());
        assert_eq!(l.row_count(), 3);

        // Only similar rows: the list never shows No matches between runs.
        let mut l = List::default();
        l.set_total(0);
        l.set_similar(items(7..9));
        for scroll_top in [false, true] {
            l.restart(scroll_top);
            assert!(!l.is_empty());
            l.put(0, Vec::new(), PAGE);
            assert!(
                !l.is_empty(),
                "the empty exact list alone does not empty it"
            );
            assert_eq!(l.row_count(), 3);
            l.set_similar(items(7..9));
            assert!(l.section_open());
            assert_eq!(l.row_count(), 3);
        }
    }

    #[test]
    fn no_section_until_the_exact_rows_are_counted() {
        let mut l = List::default();
        l.restart(true);
        l.set_similar(items(0..2));
        assert!(!l.has_section());
        assert_eq!(l.row_count(), 0);
        l.set_total(1);
        assert!(l.has_section());
        assert_eq!(l.row_count(), 2);
    }

    #[test]
    fn only_rows_near_the_view_are_fetched() {
        let mut l = List::default();
        l.set_total(5_000_000);
        let r = l.next_fetch().unwrap();
        assert_eq!(r, 0..PAGE);
        assert!(l.next_fetch().is_none(), "one fetch at a time");
        l.put(0, items(r.clone()), r.len());
        fill(&mut l, 5_000_000);
        assert!(l.pages.len() <= 2, "{}", l.pages.len());
        // Half way down: the rows there and around them, nothing in between.
        l.scroll = l.max_scroll() / 2.0;
        fill(&mut l, 5_000_000);
        let (a, b) = l.shown();
        for i in a..b {
            assert_eq!(l.get(i).unwrap().row.name, i.to_string());
        }
        assert!(l.pages.len() <= 6, "{}", l.pages.len());
    }

    #[test]
    fn every_row_is_placed_exactly_millions_down() {
        let mut l = filled(10_000_000, 600.0);
        l.scroll = l.max_scroll();
        fill(&mut l, 10_000_000);
        let (a, b) = l.shown();
        assert_eq!(b, 10_000_000);
        // The last row ends where the list's padding starts.
        assert_eq!(l.top(b - 1) + ROW + PAD, l.content_height(), "{a}..{b}");
        // A pixel of scrolling moves the rows by exactly a pixel.
        let before = l.top(a) - l.scroll;
        l.scroll_by(-1.0);
        assert_eq!(l.top(a) - l.scroll, before + 1.0);
    }

    #[test]
    fn kept_pages_stay_few_however_far_the_list_scrolls() {
        let mut l = filled(1_000_000, 800.0);
        for k in 0..200 {
            l.scroll = l.max_scroll() * k as f64 / 200.0;
            fill(&mut l, 1_000_000);
        }
        assert!(l.pages.len() <= KEEP);
    }

    #[test]
    fn a_short_page_ends_the_run() {
        let mut l = List::default();
        let r = l.next_fetch().unwrap();
        l.put(r.start, items(0..30), r.len());
        assert_eq!(l.total, 30);
        assert!(l.next_fetch().is_none());
        assert_eq!(l.content_height(), 2.0 * PAD + 30.0 * ROW);
    }

    #[test]
    fn a_growing_run_asks_again_for_its_short_page_until_it_ends() {
        // A view tall enough for every row here.
        let mut l = List {
            growing: true,
            height: 20_000.0,
            ..List::default()
        };
        let r = l.next_fetch().unwrap();
        assert_eq!(r.start, 0);
        l.put(0, Vec::new(), r.len());
        assert_eq!(l.total, 0);
        // Nothing yet, but the run goes on: asked again.
        let r = l.next_fetch().unwrap();
        assert_eq!(r.start, 0);
        l.put(0, items(0..5), r.len());
        assert_eq!(l.total, 5);
        assert!(l.get(4).is_some());
        let r = l.next_fetch().unwrap();
        assert_eq!(r, 0..PAGE, "the short page again");
        l.put(0, items(0..PAGE), r.len());
        assert!(l.total >= PAGE);
        let r = l.next_fetch().unwrap();
        assert_eq!(r.start, PAGE, "past the rows so far");
        l.put(PAGE, items(PAGE..PAGE + 3), r.len());
        assert_eq!(l.total, PAGE + 3);
        let r = l.next_fetch().unwrap();
        assert_eq!(
            r.start, PAGE,
            "the full page stays, the short one is asked again"
        );
        // The run ends: the next short page is its end.
        l.growing = false;
        l.put(PAGE, items(PAGE..PAGE + 7), r.len());
        assert_eq!(l.total, PAGE + 7);
        assert!(l.next_fetch().is_none());
    }

    #[test]
    fn a_list_that_forgets_starts_blank_and_fits_its_window_as_before() {
        for (n, scroll) in [(0, 0.0), (PAGE, 500.0)] {
            let mut l = List {
                height: 321.0,
                touch: true,
                touch_row: 77.0,
                row: 36.0,
                ..List::default()
            };
            assert!(l.is_blank(), "before any run");
            let r = l.next_fetch().unwrap();
            l.put(0, items(0..n), r.len());
            l.set_similar(items(0..2));
            l.scroll_by(scroll);
            l.restart(true);
            assert!(
                !l.is_blank(),
                "the last run's rows, or that it had none, still show"
            );
            l.forget();
            // The next query is not taken for one after a query with no rows.
            l.restart(true);
            assert!(l.is_blank() && !l.is_empty() && !l.has_section());
            assert!(l.get(0).is_none() && l.selected_item().is_none());
            assert_eq!((l.scroll, l.height, l.touch_row), (0.0, 321.0, 77.0));
            assert!(l.touch && l.row == 36.0);
            assert_eq!(l.next_fetch().unwrap().start, 0);
        }
    }

    #[test]
    fn a_growing_run_never_fetches_past_its_short_page_nor_forgets_its_rows() {
        let mut l = List {
            growing: true,
            height: 20_000.0,
            ..List::default()
        };
        let r = l.next_fetch().unwrap();
        l.put(0, items(0..10), r.len());
        assert_eq!(l.total, 10);
        // A fetch past the rows so far (one begun for a kept selection, say) that finds
        // nothing there says nothing about the rows before it.
        l.fetching = Some(3 * PAGE..4 * PAGE);
        l.put(3 * PAGE, Vec::new(), PAGE);
        assert_eq!(l.total, 10);
        assert!(l.get(9).is_some());
        let r = l.next_fetch().unwrap();
        assert_eq!(r.start, 0, "the short page is asked for again");
        // A selection kept far down asks from the short page, not from where it was.
        l.fetching = None;
        l.keep = Some(Keep {
            path: PathBuf::from("/gone"),
            index: 3 * PAGE + 5,
            shown: true,
        });
        let r = l.next_fetch().unwrap();
        assert_eq!(r.start, 0);
    }

    #[test]
    fn rows_keep_their_height_until_the_next_runs_are_here() {
        let mut l = filled(20, 600.0);
        let one = l.row_height(3);
        l.restart(true);
        l.expect_quotes(true);
        assert_eq!(l.row_height(3), one, "the rows of the search before");
        l.put(0, items(0..20), 20);
        assert_eq!(l.row_height(3), l.tall_height());
        // And back, with nothing found.
        l.restart(true);
        l.expect_quotes(false);
        assert_eq!(l.row_height(3), l.tall_height());
        l.set_total(0);
        assert!(!l.quotes);
        // With no rows to keep, at once.
        l.expect_quotes(true);
        assert!(l.quotes);
    }

    #[test]
    fn rows_with_quotes_are_all_tall() {
        let mut l = filled(10, 600.0);
        let short = l.content_height();
        l.quotes = true;
        assert_eq!(l.row_height(3), tk::ROW_TALL);
        assert_eq!(l.content_height(), 2.0 * PAD + 10.0 * tk::ROW_TALL as f64);
        assert!(l.content_height() > short);
        // Higher rows have the room already.
        l.set_row(56.0);
        assert_eq!((l.row_height(3), l.pitch()), (56.0, 56.0));
    }

    #[test]
    fn a_full_page_promises_more_until_the_counts_say() {
        let mut l = List::default();
        let r = l.next_fetch().unwrap();
        l.put(r.start, items(r.clone()), r.len());
        assert!(l.total > PAGE);
        l.set_total(PAGE + 5);
        assert_eq!(l.total, PAGE + 5);
    }

    #[test]
    fn the_selection_is_found_again_where_it_moved() {
        let mut l = filled(1000, 600.0);
        l.select(500);
        l.reveal();
        let at = l.top(500) - l.scroll;
        // A re-run where two rows came in above it.
        l.keep = Some(Keep {
            path: PathBuf::from("/r/500"),
            index: 500,
            shown: true,
        });
        l.restart(false);
        l.set_total(1002);
        while let Some(r) = l.next_fetch() {
            let shifted: Vec<Item> = r
                .clone()
                .map(|i| if i < 2 { item(9_000 + i) } else { item(i - 2) })
                .collect();
            let asked = r.len();
            l.put(r.start, shifted, asked);
        }
        assert_eq!(l.selected, 502);
        assert_eq!(l.selected_item().unwrap().row.name, "500");
        // It stays where it was on screen.
        assert_eq!(l.top(502) - l.scroll, at);
    }

    #[test]
    fn a_selection_that_went_keeps_its_place() {
        let mut l = filled(1000, 600.0);
        l.select(500);
        l.keep = Some(Keep {
            path: PathBuf::from("/gone"),
            index: 500,
            shown: true,
        });
        l.restart(false);
        l.set_total(999);
        fill(&mut l, 999);
        assert_eq!(l.selected, 500);
        assert!(l.keep.is_none());
    }

    #[test]
    fn no_matches_stays_until_the_next_run_says_otherwise() {
        let mut l = filled(0, 600.0);
        l.set_total(0);
        assert!(l.is_empty());
        l.restart(true);
        assert!(l.is_empty(), "no blank frame between two empty runs");
        l.put(0, items(0..3), PAGE);
        assert!(!l.is_empty());
        l.restart(true);
        assert!(!l.is_empty(), "rows stay while the next run starts");
    }

    #[test]
    fn the_previous_runs_rows_show_until_the_new_ones_come() {
        let mut l = filled(1000, 600.0);
        l.restart(false);
        assert_eq!(l.get(3).unwrap().row.name, "3");
        fill(&mut l, 1000);
        assert!(l.stale.is_empty());
    }

    #[test]
    fn the_thumb_follows_the_scroll_and_drags_back() {
        let mut l = filled(1_000_000, 500.0);
        let (top, len) = l.thumb().unwrap();
        assert_eq!((top, len), (0.0, THUMB_MIN));
        // Grab it in the middle and drag it to the bottom, and beyond: the pointer may leave
        // the list.
        l.bar_press(top + len / 2.0);
        l.bar_drag(100.0);
        l.bar_drag(100.0 + 500.0 - len);
        assert_eq!(l.scroll, l.max_scroll());
        l.bar_drag(2000.0);
        assert_eq!(l.scroll, l.max_scroll());
        l.bar_drag(-2000.0);
        assert_eq!(l.scroll, 0.0);
        // A press below the thumb centres it there.
        l.bar_release();
        l.bar_press(250.0);
        let (top, len) = l.thumb().unwrap();
        assert!((top + len / 2.0 - 250.0).abs() < 0.01, "{top} {len}");
    }

    #[test]
    fn a_tall_selected_row_pushes_the_rows_below_it() {
        let mut l = filled(100, 300.0);
        l.tall = true;
        l.select(10);
        assert_eq!(l.top(10), PAD + 10.0 * ROW);
        assert_eq!(l.top(11), PAD + 11.0 * ROW + EXTRA);
        l.select(90);
        l.reveal();
        let bottom = l.top(90) + tk::ROW_TALL as f64 + PAD;
        assert_eq!(l.scroll + 300.0, bottom);
        // The next row peeks into the bottom padding.
        let (_, b) = l.shown();
        assert_eq!(b, 92);
    }

    #[test]
    fn on_a_touch_screen_every_row_is_tall_and_the_selection_adds_nothing() {
        let tall = TOUCH_TALL as f64;
        let mut l = filled(100, 300.0);
        l.touch = true;
        l.tall = true;
        l.select(10);
        assert_eq!(l.top(10), PAD + 10.0 * tall);
        assert_eq!(l.top(11), PAD + 11.0 * tall);
        assert_eq!(l.row_height(3), TOUCH_TALL);
        assert_eq!(l.content_height(), 2.0 * PAD + 100.0 * tall);
        assert_eq!(l.page_rows(), (300.0 / tall) as usize - 1);
        // The height set for a mouse is not a finger's.
        l.scroll = 1000.0;
        l.set_row(72.0);
        assert_eq!(
            (l.scroll, l.row_height(3), l.top(11)),
            (1000.0, TOUCH_TALL, PAD + 11.0 * tall)
        );
        // That one changes as the other does: the first row that shows keeps its place.
        let (first, _) = l.shown();
        let at = l.top(first) - l.scroll;
        l.set_touch_row(TOUCH_TALL + 24.0);
        assert_eq!(l.row_height(3), TOUCH_TALL + 24.0);
        assert_eq!((l.shown().0, l.top(first) - l.scroll), (first, at));
        l.set_touch_row(TOUCH_TALL);
        assert_eq!(l.scroll, 1000.0);
        l.select(90);
        l.reveal();
        assert_eq!(l.scroll + 300.0, l.top(90) + tall + PAD);
        let (a, b) = l.shown();
        assert!(l.top(a) <= l.scroll && l.top(a) + tall > l.scroll, "{a}");
        assert!(l.top(b - 1) < l.scroll + 300.0, "{b}");
    }

    /// What stands over the rows scrolls with them: the rows start under it, and the view may show
    /// it alone, some of it, or none.
    #[test]
    fn what_stands_over_the_rows_scrolls_with_them() {
        let mut l = filled(100, 300.0);
        let alone = l.content_height();
        l.set_above(400.0, false);
        assert_eq!((l.scroll, l.top(0)), (0.0, 400.0 + PAD));
        assert_eq!(
            (l.content_height(), l.rows_height()),
            (alone + 400.0, alone)
        );
        assert!(l.above_shows());
        assert_eq!(l.shown(), (0, 0), "no row is in view");
        l.scroll_by(200.0);
        let rows = ((500.0 - 400.0 - PAD) / ROW).ceil() as usize;
        assert_eq!(l.shown(), (0, rows));
        l.scroll_by(200.0);
        assert!(!l.above_shows());
        assert_eq!(l.shown().0, 0);
        l.scroll_by(1e9);
        assert_eq!(l.scroll, alone + 400.0 - 300.0);
        assert_eq!(l.shown().1, 100);
        // The scrollbar goes over all of it.
        let (top, len) = l.thumb().unwrap();
        assert!((top + len - 300.0).abs() < 0.01);
        l.bar_press(0.0);
        assert_eq!(l.scroll, 0.0);
    }

    /// A re-run, or the first top hits after some scrolling, changes what stands over the rows:
    /// rows that fill the view stay where they are.
    #[test]
    fn rows_in_view_stay_as_what_is_above_them_changes() {
        let mut l = filled(100, 300.0);
        l.scroll = 500.0;
        let at = |l: &List| l.top(20) - l.scroll;
        let was = at(&l);
        for h in [180.0, 60.0, 0.0, 240.0] {
            l.set_above(h, false);
            assert_eq!(at(&l), was, "{h}");
        }
        // Some of it in view: it stays, and the rows move.
        l.scroll = 100.0;
        l.set_above(300.0, false);
        assert_eq!(l.scroll, 100.0);
        // Less of it than was scrolled past: the rows start at the top of the view.
        l.set_above(80.0, false);
        assert_eq!(l.scroll, 80.0);
        // At the top it comes into view, whatever was there.
        l.scroll = 0.0;
        l.set_above(0.0, false);
        l.set_above(200.0, false);
        assert_eq!(l.scroll, 0.0);
        // The mouse has hold of a part of it: not even the list's end moves.
        l.scroll = l.max_scroll();
        let end = l.scroll;
        l.set_above(150.0, true);
        assert_eq!(l.scroll, end);
    }

    /// Thirty rows with the copies of row 5 open under it, then the similar section and the
    /// offer to look inside files: 40 list rows, the header the 34th.
    fn mixed() -> List {
        let mut l = filled(30, 200.0);
        l.set_similar(items(100..105));
        l.toggle_section();
        l.open_copies(5, copies_of(5, 3));
        l.set_offer(true);
        assert!(l.is_header(33) && l.is_offer(39) && l.row_count() == 40);
        l
    }

    proptest! {
        #![proptest_config(testkit::config(1000))]

        /// Whatever the rows' height, and whichever row is tall or dragged, each row starts
        /// where the one before it ends, and the rows shown are those the view covers.
        #[test]
        fn rows_stand_one_under_the_other_and_the_view_shows_those_it_covers(
            row in 20.0..80.0f32,
            selected in 0..40usize,
            dragged in prop::option::of((0..40usize, 20.0..80.0f32)),
            (tall, quotes) in any::<(bool, bool)>(),
            at in 0.0..=1.0f64,
        ) {
            let mut l = mixed();
            (l.tall, l.quotes) = (tall, quotes);
            l.set_row(row);
            l.select(selected);
            l.drag_row(dragged);
            let n = l.row_count();
            prop_assert_eq!(l.top(0), PAD);
            for i in 0..n {
                prop_assert_eq!(l.top(i + 1) - l.top(i), l.row_height(i) as f64, "row {}", i);
            }
            let tallest = if tall && l.is_result(selected) { l.tall_height() } else { l.pitch() as f32 };
            if dragged.is_none_or(|(i, _)| i != selected) {
                prop_assert_eq!(l.row_height(selected), tallest);
            }
            // A line that is no result is not tall, but the list is as long as if it were.
            let kept = if tall && !l.is_result(selected) { l.tall_height() as f64 - l.pitch() } else { 0.0 };
            prop_assert_eq!(l.content_height(), l.top(n) + kept + PAD);

            l.scroll = l.max_scroll() * at;
            let (a, b) = l.shown();
            let bottom = l.scroll + l.height as f64;
            prop_assert!(a == 0 || l.top(a) <= l.scroll);
            prop_assert!(l.top(a + 1) > l.scroll, "row {} is above the view", a);
            prop_assert!(l.top(b - 1) < bottom, "row {} is below the view", b - 1);
            prop_assert!(b == n || l.top(b) >= bottom);
        }
    }

    #[test]
    fn a_new_row_height_keeps_the_anchor_in_place() {
        let on_screen = |l: &List, i: usize| l.top(i) - l.scroll;
        for h in [24.0, 36.0, 44.0, 72.0] {
            // The dragged row, whatever is selected.
            let mut l = filled(1000, 600.0);
            l.tall = true;
            l.select(500);
            l.reveal();
            l.scroll_by(100.5);
            let was = on_screen(&l, 510);
            l.drag_row(Some((510, h)));
            assert_eq!((l.row_height(510), l.row_height(511)), (h, tk::ROW));
            assert_eq!(on_screen(&l, 510), was, "while it is dragged");
            l.set_row(h);
            assert_eq!((l.row, l.row_height(511)), (h, h));
            assert_eq!(on_screen(&l, 510), was, "{h}");
            // The selected row while it shows.
            let was = on_screen(&l, 500);
            assert!((0.0..600.0).contains(&was));
            l.set_row(tk::ROW);
            assert_eq!(on_screen(&l, 500), was, "{h}");
            // Else the first that shows, though it is cut.
            l.select(3);
            let (first, _) = l.shown();
            let was = on_screen(&l, first);
            assert!(was < 0.0);
            l.set_row(h);
            assert_eq!(on_screen(&l, first), was, "{h}");
        }
        // Dragged and given up, all is as it was.
        let mut l = filled(1000, 600.0);
        l.scroll = l.max_scroll();
        let was = (l.scroll, l.content_height());
        l.drag_row(Some((999, 24.0)));
        assert_eq!(l.scroll, was.0, "the edge stays under the pointer");
        l.drag_row(None);
        assert_eq!((l.scroll, l.content_height()), was);
    }

    /// What comes in while a row's edge is held clamps the scroll, and must not pull the row from
    /// under the pointer where its smaller height has left the list too short for that scroll.
    #[test]
    fn nothing_scrolls_the_list_under_a_dragged_row() {
        let mut l = filled(1000, 600.0);
        l.scroll = l.max_scroll();
        let was = (l.scroll, l.top(995));
        l.drag_row(Some((995, 24.0)));
        assert!(l.scroll > l.max_scroll());
        l.put(7 * PAGE, items(7 * PAGE..1000), PAGE);
        l.set_total(1000);
        l.set_similar(Vec::new());
        assert_eq!((l.scroll, l.top(995)), was);
        // The thumb stays in its lane.
        let (top, len) = l.thumb().unwrap();
        assert!(top + len <= l.height);
        // Let go, the list ends at the view's bottom again.
        l.set_row(24.0);
        assert_eq!(l.scroll, l.max_scroll());
    }

    #[test]
    fn a_dragged_row_keeps_its_place_through_a_rerun_and_goes_with_a_new_query() {
        let mut l = filled(1000, 600.0);
        l.select(500);
        l.reveal();
        l.scroll_by(200.0);
        l.drag_row(Some((510, 40.0)));
        let place = |l: &List| l.top(l.dragged().unwrap().0) - l.scroll;
        let was = place(&l);
        // Two rows came in above the selection: the list scrolls by them to stay with it, and
        // the row now under the pointer is the one held.
        l.keep = Some(Keep {
            path: PathBuf::from("/r/500"),
            index: 500,
            shown: true,
        });
        l.restart(false);
        l.set_total(1002);
        while let Some(r) = l.next_fetch() {
            let from = |i: usize| i.checked_sub(2).map_or(item(9_000 + i), item);
            l.put(r.start, r.clone().map(from).collect(), r.len());
        }
        assert_eq!(l.dragged(), Some((512, 40.0)));
        assert_eq!(place(&l), was);
        // Fewer rows than its number: there is no such row any more.
        l.restart(false);
        l.set_total(512);
        assert_eq!(l.dragged(), None);
        let mut l = filled(1000, 600.0);
        l.drag_row(Some((3, 40.0)));
        l.restart(true);
        assert_eq!(l.dragged(), None, "another query's rows");
    }

    /// The rows after an opened group move as its copies come and go.
    #[test]
    fn copies_that_come_or_go_end_the_drag_of_a_row() {
        let group = |l: &mut List| {
            l.drag_row(Some((8, 40.0)));
            l.open_copies(5, copies_of(5, 3));
        };
        let mut l = filled(100, 600.0);
        group(&mut l);
        assert_eq!((l.opened(), l.dragged()), (3, None));
        l.drag_row(Some((8, 40.0)));
        l.close_copies();
        assert_eq!(l.dragged(), None);
        // As many as there were, and nothing moves.
        for (n, dragged) in [(3, Some((8, 40.0))), (4, None)] {
            let mut l = filled(100, 600.0);
            group(&mut l);
            l.drag_row(Some((8, 40.0)));
            l.restart(false);
            l.set_total(100);
            fill(&mut l, 100);
            let (at, path) = l.stale_copies().unwrap();
            l.refresh_copies(at, &path, copies_of(5, n));
            assert_eq!(l.dragged(), dragged, "{n} copies");
        }
    }

    /// Files that hold the words come later than the names, and push down what is below them.
    #[test]
    fn a_group_of_another_length_ends_the_drag_of_a_row_in_it_or_below_it() {
        // Two names, the header and three of ten files, then the similar section.
        for (row, more, dragged) in [(1, 1, true), (4, 1, false), (7, 1, false), (4, 10, true)] {
            let mut l = known(2, 10, 47);
            l.drag_row(Some((row, 50.0)));
            l.restart(false);
            l.expect_inside();
            l.put(0, items(0..2), PAGE);
            l.set_inside(holding(0..more), more);
            assert_eq!(l.dragged().is_some(), dragged, "row {row}, {more} files");
            let mut l = known(2, 10, 47);
            l.drag_row(Some((row, 50.0)));
            l.toggle_inside();
            assert_eq!(l.dragged().is_some(), row < 2, "row {row}");
        }
    }

    #[test]
    fn a_new_row_height_scrolls_no_further_than_the_lists_ends() {
        // At the top, smaller rows cannot pull the anchor's place down with them.
        let mut l = filled(100, 300.0);
        l.select(8);
        l.set_row(24.0);
        assert_eq!(l.scroll, 0.0);
        // Nor do higher ones scroll the first out of sight.
        l.set_row(56.0);
        assert_eq!(l.scroll, 0.0);
        // At the end, neither.
        let mut l = filled(100, 300.0);
        l.select(99);
        l.reveal();
        l.set_row(24.0);
        assert_eq!(l.scroll, l.max_scroll());
        l.set_row(72.0);
        assert_eq!(l.top(99) - l.scroll, 300.0 - PAD - 24.0);
        // A list that no longer fills its view starts at its top.
        let mut l = filled(5, 300.0);
        l.set_row(72.0);
        l.scroll = l.max_scroll();
        assert!(l.scroll > 0.0);
        l.set_row(24.0);
        assert_eq!(l.scroll, 0.0);
        // Out of bounds, or between two pixels.
        l.set_row(500.0);
        assert_eq!(l.row, 72.0);
        l.set_row(30.4);
        assert_eq!(l.row, 30.0);
    }

    /// A sort or a narrower window can take the folder's column away under a selection that
    /// stays: its row gets taller where it is.
    #[test]
    fn a_selected_row_that_gets_tall_stays_whole_and_moves_nothing_above_it() {
        let mut l = filled(100, 300.0);
        // The last row that shows whole.
        l.select(9);
        l.reveal();
        let bottom = |l: &List| l.top(9) + l.row_height(9) as f64 - l.scroll;
        assert!(bottom(&l) <= 300.0 && bottom(&l) + EXTRA > 300.0);
        l.set_tall(true);
        assert_eq!(bottom(&l), 300.0);
        // Out of sight above, it pushes nothing.
        l.scroll = l.top(40);
        for tall in [false, true] {
            l.set_tall(tall);
            assert_eq!(l.top(40), l.scroll);
        }
        // In the middle of the view, only what is under it moves.
        l.scroll = l.top(5);
        l.set_tall(false);
        assert_eq!(l.top(5), l.scroll);
    }

    /// Copies of row `i`, named by where they are.
    fn copies_of(i: usize, n: usize) -> Vec<Item> {
        (0..n)
            .map(|k| {
                let mut it = item(i);
                it.row.path = PathBuf::from(format!("/copy{k}/{i}"));
                it
            })
            .collect()
    }

    fn path(l: &List, i: usize) -> String {
        l.get(i).unwrap().row.path.display().to_string()
    }

    #[test]
    fn an_opened_group_shows_its_copies_under_its_row() {
        let mut l = filled(1000, 600.0);
        l.select(9);
        l.open_copies(5, copies_of(5, 2));
        assert_eq!(l.open_at(), Some(5));
        assert_eq!(l.row_count(), 1002);
        assert_eq!(path(&l, 5), "/r/5");
        assert_eq!(path(&l, 6), "/copy0/5");
        assert_eq!(path(&l, 7), "/copy1/5");
        assert_eq!(path(&l, 8), "/r/6");
        assert!(l.get(6).unwrap().copy && !l.get(5).unwrap().copy);
        assert!(l.is_copy(7) && !l.is_copy(8) && !l.is_copy(5));
        assert_eq!(l.exact_index(7), 5);
        assert_eq!(l.exact_index(8), 6);
        assert!(l.get(1002).is_none());
        // The selection stays on its row, two further down now.
        assert_eq!(l.selected, 11);
        assert_eq!(l.selected_item().unwrap().row.name, "9");
        // The copies are not fetched: nothing is missing.
        assert_eq!(l.next_fetch(), None);
        // Opening a copy's row opens its group again; another group closes this one.
        l.open_copies(7, copies_of(5, 3));
        assert_eq!(l.row_count(), 1003);
        // List row 20 is the run's row 17, under the three copies.
        l.open_copies(20, copies_of(17, 1));
        assert_eq!(l.open_at(), Some(17));
        assert_eq!(path(&l, 18), "/copy0/17");
        assert_eq!(l.selected_item().unwrap().row.name, "9");
    }

    #[test]
    fn closing_a_group_brings_a_selected_copy_back_to_its_row() {
        let mut l = filled(1000, 600.0);
        l.open_copies(5, copies_of(5, 3));
        l.select(7);
        assert_eq!(path(&l, l.selected), "/copy1/5");
        l.close_copies();
        assert_eq!(l.open_at(), None);
        assert_eq!(l.row_count(), 1000);
        assert_eq!(l.selected, 5);
        assert_eq!(l.selected_item().unwrap().row.name, "5");
        // Below the copies, the selection moves up with its row.
        l.open_copies(5, copies_of(5, 3));
        l.select(20);
        l.close_copies();
        assert_eq!(l.selected_item().unwrap().row.name, "17");
    }

    #[test]
    fn closing_copies_above_the_view_keeps_its_rows_in_place() {
        let mut l = filled(1000, 600.0);
        l.open_copies(2, copies_of(2, 10));
        l.scroll = l.top(30) - PAD;
        let first = l.get(l.shown().0).unwrap().row.path.clone();
        l.close_copies();
        assert_eq!(l.get(l.shown().0).unwrap().row.path, first);
    }

    #[test]
    fn a_rerun_keeps_a_group_open_while_its_row_stays() {
        let mut l = filled(1000, 600.0);
        l.open_copies(5, copies_of(5, 2));
        // A copy is selected, and found again among the copies.
        l.select(6);
        l.keep = Some(Keep {
            path: PathBuf::from("/copy0/5"),
            index: 6,
            shown: true,
        });
        l.restart(false);
        fill(&mut l, 1000);
        l.set_total(1000);
        assert_eq!(l.open_at(), Some(5));
        // Not settled on the last run's copies: they are read again first.
        assert!(l.keep.is_some());
        let (at, group) = l.stale_copies().unwrap();
        assert_eq!((at, group.to_str().unwrap()), (5, "/r/5"));
        assert!(l.refresh_copies(at, &group, copies_of(5, 2)));
        assert_eq!(l.stale_copies(), None);
        assert_eq!(l.selected, 6);
        assert!(l.keep.is_none());
        // A new run with another row there closes it.
        l.restart(false);
        let mut moved = items(0..PAGE);
        moved[5].row.path = PathBuf::from("/r/other");
        l.put(0, moved, PAGE);
        assert_eq!(l.open_at(), None);
        assert_eq!(l.row_count(), 1000);
        // So does a new query.
        l.open_copies(3, copies_of(3, 1));
        l.restart(true);
        assert_eq!(l.open_at(), None);
    }

    #[test]
    fn the_similar_section_follows_the_opened_copies() {
        let mut l = filled(10, 600.0);
        l.set_similar(vec![item(100), item(101)]);
        l.toggle_section();
        l.open_copies(2, copies_of(2, 3));
        assert!(l.is_header(13));
        assert_eq!(l.row_count(), 16);
        assert_eq!(l.get(14).unwrap().row.name, "100");
        l.select(15);
        l.toggle_section();
        assert_eq!(l.selected, 13);
    }

    /// `copies_of(i, n)` without the copies at `gone`.
    fn copies_but(i: usize, n: usize, gone: &[usize]) -> Vec<Item> {
        copies_of(i, n)
            .into_iter()
            .enumerate()
            .filter(|(k, _)| !gone.contains(k))
            .map(|(_, it)| it)
            .collect()
    }

    /// A re-run that keeps the selection on `path`, at list row `index`, with its rows in.
    fn rerun(l: &mut List, path: &str, index: usize) {
        l.keep = Some(Keep {
            path: PathBuf::from(path),
            index,
            shown: true,
        });
        l.restart(false);
        fill(l, 1000);
        l.set_total(1000);
    }

    #[test]
    fn a_rerun_reads_an_open_groups_copies_again() {
        // Three copies open under row 5; the selected one is trashed, and the re-run finds
        // two.
        let mut l = filled(1000, 600.0);
        l.open_copies(5, copies_of(5, 3));
        l.select(7);
        assert_eq!(path(&l, 7), "/copy1/5");
        rerun(&mut l, "/copy1/5", 7);
        // The trashed copy still shows until the run's copies come, but is not found there.
        assert_eq!(path(&l, 7), "/copy1/5");
        assert!(l.keep.is_some());
        let (at, group) = l.stale_copies().unwrap();
        assert!(l.refresh_copies(at, &group, copies_but(5, 3, &[1])));
        assert_eq!(l.open_at(), Some(5));
        assert_eq!(l.row_count(), 1002);
        assert_eq!(path(&l, 6), "/copy0/5");
        assert_eq!(path(&l, 7), "/copy2/5");
        assert_eq!(path(&l, 8), "/r/6");
        // The row now at its place, as for any row a re-run no longer has.
        assert_eq!(l.selected, 7);
        assert!(l.keep.is_none());
        assert_eq!(
            l.held.as_ref().unwrap().1.row.path,
            PathBuf::from("/copy2/5")
        );
        // A copy that stays is selected where it is now; one more copy, and rows below move.
        l.select(7);
        rerun(&mut l, "/copy2/5", 7);
        let mut more = copies_of(5, 3);
        more.insert(0, copies_of(5, 4).pop().unwrap());
        assert!(l.refresh_copies(5, &group, more));
        assert_eq!(l.row_count(), 1004);
        assert_eq!(path(&l, l.selected), "/copy2/5");
        assert_eq!(l.selected, 9);
    }

    #[test]
    fn a_rerun_without_other_copies_closes_the_group() {
        let mut l = filled(1000, 600.0);
        l.open_copies(5, copies_of(5, 2));
        l.select(20);
        rerun(&mut l, "/r/18", 20);
        // A selection off the copies is found without them.
        assert!(l.keep.is_none());
        assert_eq!(l.selected, 20);
        let (at, group) = l.stale_copies().unwrap();
        l.refresh_copies(at, &group, Vec::new());
        assert_eq!(l.open_at(), None);
        assert_eq!(l.row_count(), 1000);
        assert_eq!(l.selected_item().unwrap().row.name, "18");
    }

    #[test]
    fn copies_read_again_for_a_group_closed_meanwhile_change_nothing() {
        let mut l = filled(1000, 600.0);
        l.open_copies(5, copies_of(5, 2));
        rerun(&mut l, "/r/0", 0);
        let (at, group) = l.stale_copies().unwrap();
        l.close_copies();
        assert!(!l.refresh_copies(at, &group, copies_of(5, 2)));
        assert_eq!(l.open_at(), None);
        // Nor for another group opened meanwhile.
        l.open_copies(9, copies_of(9, 1));
        assert!(!l.refresh_copies(at, &group, copies_of(5, 2)));
        assert_eq!(l.open_at(), Some(9));
        assert_eq!(l.row_count(), 1001);
    }

    #[test]
    fn fewer_copies_above_the_view_keep_its_rows_in_place() {
        let mut l = filled(1000, 600.0);
        l.open_copies(2, copies_of(2, 10));
        l.scroll = l.top(30) - PAD;
        let first = l.get(l.shown().0).unwrap().row.path.clone();
        rerun(&mut l, "/r/0", 0);
        let (at, group) = l.stale_copies().unwrap();
        l.refresh_copies(at, &group, copies_of(2, 4));
        assert_eq!(l.get(l.shown().0).unwrap().row.path, first);
        rerun(&mut l, "/r/0", 0);
        l.refresh_copies(at, &group, copies_of(2, 12));
        assert_eq!(l.get(l.shown().0).unwrap().row.path, first);
    }

    #[test]
    fn the_first_rows_copies_stand_for_it() {
        let mut l = filled(10, 600.0);
        l.open_copies(0, copies_of(0, 3));
        assert_eq!(
            (1..=3).map(|i| l.exact_index(i)).collect::<Vec<_>>(),
            [0; 3]
        );
        assert_eq!(l.exact_index(4), 1);
        assert_eq!(path(&l, 2), "/copy1/0");
    }

    #[test]
    fn opening_a_group_moves_a_kept_selection_below_it() {
        let mut l = filled(1000, 600.0);
        l.select(9);
        l.keep = Some(Keep {
            path: PathBuf::from("/r/9"),
            index: 9,
            shown: true,
        });
        l.open_copies(5, copies_of(5, 2));
        assert_eq!(l.keep.as_ref().unwrap().index, 11);
        assert_eq!(l.selected, 11);
        l.close_copies();
        assert_eq!(l.keep.as_ref().unwrap().index, 9);
    }
}
