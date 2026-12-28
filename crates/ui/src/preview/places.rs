//! Every match of the find line's words in the file the pane shows.
//!
//! A text file and a PDF are looked through whole, wherever the pane is in them. Of a document, a
//! table and Markdown the pane shows what was read, from the start: that is read as far as the
//! pane shows any (`MAX_DEPTH`), and comes with the matches in it.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};

use iced::Rectangle;

use super::load::{in_block, markdown};
use super::{text_of, Ask, Body, FileKey, Preview, Previews, MAX_DEPTH, SETTLE, TURNS};
use crate::found::{At, Find};
use crate::select::Selected;
use crate::textfile::Index;

/// No more matches than these are told apart: of a letter there may be millions.
pub const MOST: usize = 10_000;
/// The most bytes of a PDF's text kept while its file is selected, so that the next letter typed
/// finds it read: it takes about 2 ms a page.
const KEEP_TEXT: usize = 32 << 20;

/// About how long a line of a file shown in hex is.
const HEX_WIDE: usize = 80;

/// Where the matches are, in their order.
#[derive(Debug, Clone, Default)]
pub struct Places {
    pub at: Vec<At>,
    /// There are more than those.
    pub more: bool,
    /// On a PDF's pages: the boxes of each match, by its place in `at`.
    boxes: Vec<(usize, Rectangle)>,
}

impl Places {
    pub const fn none() -> Places {
        Places {
            at: Vec::new(),
            more: false,
            boxes: Vec::new(),
        }
    }

    #[cfg(test)]
    pub fn of(at: Vec<At>) -> Places {
        Places {
            at,
            ..Places::none()
        }
    }

    /// The boxes of the matches on a PDF's page, in parts of its size, each with which match of
    /// the page it is of.
    pub fn on_page(&self, page: usize) -> impl Iterator<Item = (Rectangle, usize)> + '_ {
        let first = self.at.partition_point(|at| at.row < page);
        let end = self.at.partition_point(|at| at.row <= page);
        let from = self.boxes.partition_point(|b| b.0 < first);
        let boxes = self.boxes[from..].iter().take_while(move |b| b.0 < end);
        boxes.map(move |&(i, spot)| (spot, i - first))
    }

    /// Keep no more than `MOST`.
    fn cut(mut self) -> Self {
        self.more |= self.at.len() > MOST;
        self.at.truncate(MOST);
        self.at.shrink_to_fit();
        let most = self.at.len();
        self.boxes.retain(|b| b.0 < most);
        self
    }
}

/// What a look found.
#[derive(Debug, Clone, Default)]
pub struct Found {
    pub places: Places,
    /// The file shown further, where not all of what it can show was.
    pub deeper: Option<Arc<Preview>>,
}

/// The text of the pages of one PDF, as far as it was read and there is room.
#[derive(Default)]
pub(super) struct Texts {
    of: Option<FileKey>,
    pages: HashMap<usize, Arc<dizzy_preview::pdf::PageText>>,
    bytes: usize,
}

impl Previews {
    /// Look `look` is the newest: one before it is given up.
    pub fn look(&self, look: u64) {
        self.look.store(look, Ordering::Relaxed);
    }

    /// What `find` finds in the file `shown` is of, read on another thread; in one that cannot be
    /// read, none. Nothing when it was given up, for a newer look or selection than `seq`.
    pub async fn places(
        self: Arc<Self>,
        shown: Arc<Preview>,
        find: Find,
        look: u64,
        seq: u64,
    ) -> Option<Found> {
        if shown.ask.heavy() {
            tokio::time::sleep(SETTLE).await;
        }
        let (previews, gone) = (self.clone(), self.clone());
        let stale = move || gone.look.load(Ordering::Relaxed) != look;
        TURNS
            .take(stale, move || {
                let look = || previews.find_all(&shown, &find, look, seq);
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(look))
                    .unwrap_or_else(|_| Some(Found::default()))
            })
            .await
    }

    /// `places`, on this thread and at once.
    pub(super) fn find_all(
        &self,
        shown: &Arc<Preview>,
        find: &Find,
        look: u64,
        seq: u64,
    ) -> Option<Found> {
        let stopped = || self.look.load(Ordering::Relaxed) != look;
        let ask = &shown.ask;
        let mut places = Places::default();
        let mut deeper = None;
        match &shown.body {
            Body::Lines(_) => {
                let index = self.index_of(ask, &stopped);
                let all = |index: Index| index.all(&ask.path, find, MOST + 1, stopped).ok();
                let part = 0.0;
                let found = index.and_then(all).into_iter().flatten();
                let at = found.map(|(row, nth)| At { row, part, nth });
                places.at = at.collect();
            }
            Body::Pages(_) => self.in_pages(ask, find, &stopped, &mut places),
            _ => {
                if shown.more {
                    let ask = Ask {
                        depth: MAX_DEPTH,
                        ..ask.clone()
                    };
                    deeper = Some(self.load(ask, seq)?);
                }
                let shown = deeper.as_ref().unwrap_or(shown);
                places.at = in_body(shown, find, &stopped);
            }
        }
        let places = places.cut();
        (!stopped()).then_some(Found { places, deeper })
    }

    /// Where the lines of the text file `ask` is for start. The file itself is let go: it may
    /// take a second to look through, and its lines are read as the pane is scrolled meanwhile.
    fn index_of(&self, ask: &Ask, stopped: &dyn Fn() -> bool) -> Option<Index> {
        let slot = self.text_file(ask).ok()?;
        let index = slot.lock().ok()?.as_ref().map(|file| file.index.clone());
        index.or_else(|| Index::build(&ask.path, stopped).ok()?)
    }

    /// What is `selected` of the lines or pages of `shown`, as its file has them, or, where that is over
    /// `most` bytes or cannot be read, words that say so. For another thread: it reads the file.
    pub fn copied(
        &self,
        shown: &Preview,
        selected: Selected,
        most: usize,
    ) -> Result<String, &'static str> {
        const UNREAD: &str = "The file could not be read";
        const MUCH: &str = "That is too much text to copy at once";
        let (path, Selected { from, to, .. }) = (&shown.ask.path, selected);
        let lines = match &shown.body {
            Body::Lines(lines) => lines,
            Body::Pages(_) => {
                let doc = self.document(&shown.ask).map_err(|_| UNREAD)?;
                let (mut pages, mut bytes) = (Vec::new(), 0);
                for row in from.row..=to.row.min(doc.pages().saturating_sub(1)) {
                    let page = self.page_text(&shown.ask, &doc, row);
                    let page = page.map(|p| p.text[..p.end()].to_string());
                    let page = page.unwrap_or_default();
                    bytes += page.len();
                    if bytes > most {
                        return Err(MUCH);
                    }
                    pages.push((row, 0, page));
                }
                return Ok(selected.of(pages.into_iter()));
            }
            _ => return Err(UNREAD),
        };
        if lines.hex {
            let rows = to.row - from.row + 1;
            if rows.saturating_mul(HEX_WIDE) > most {
                return Err(MUCH);
            }
            let read = dizzy_preview::hex::read(path, from.row as u64, rows);
            let read = read.map_err(|_| UNREAD)?;
            let rows = read.lines().enumerate();
            return Ok(selected.of(rows.map(|(i, line)| (from.row + i, 0, line))));
        }
        if let Some(index) = self.index_of(&shown.ask, &|| false) {
            let (from, to) = ((from.row, from.at), (to.row, to.at));
            let text = index.between(path, from, to, most);
            return text.map_err(|_| UNREAD)?.ok_or(MUCH);
        }
        let held = (lines.start..).zip(&lines.lines);
        Ok(selected.of(held.map(|(row, line)| (row, 0, text_of(line)))))
    }

    fn in_pages(&self, ask: &Ask, find: &Find, stopped: &dyn Fn() -> bool, places: &mut Places) {
        let Ok(doc) = self.document(ask) else {
            return;
        };
        for row in 0..doc.pages() {
            if stopped() || places.at.len() > MOST {
                break;
            }
            let Some(page) = self.page_text(ask, &doc, row) else {
                continue;
            };
            if find.first(&page.text).is_none() {
                continue;
            }
            for (nth, (from, to)) in find.all(&page.text).into_iter().enumerate() {
                let spots = page.spots(from, to);
                let part = spots.first().map_or(0.0, |s| s.y);
                let boxes = spots.into_iter().map(super::load::on_paper);
                places.boxes.extend(boxes.map(|b| (places.at.len(), b)));
                places.at.push(At { row, part, nth });
            }
        }
    }

    pub(super) fn page_text(
        &self,
        ask: &Ask,
        doc: &dizzy_preview::pdf::Document,
        page: usize,
    ) -> Option<Arc<dizzy_preview::pdf::PageText>> {
        let texts = || self.texts.lock().unwrap_or_else(PoisonError::into_inner);
        let file = ask.file();
        let mut kept = texts();
        if kept.of.as_ref() != Some(&file) {
            *kept = Texts {
                of: Some(file),
                ..Texts::default()
            };
        }
        if let Some(text) = kept.pages.get(&page) {
            return Some(text.clone());
        }
        drop(kept);
        let text = Arc::new(doc.text(page).ok()?);
        let mut kept = texts();
        if kept.of == Some(ask.file()) && kept.bytes + text.weight() <= KEEP_TEXT {
            kept.bytes += text.weight();
            kept.pages.insert(page, text.clone());
        }
        Some(text)
    }

    pub(super) fn forget_texts(&self) {
        *self.texts.lock().unwrap_or_else(PoisonError::into_inner) = Texts::default();
    }
}

/// The matches in what a preview read from the start shows.
fn in_body(shown: &Preview, find: &Find, stopped: &dyn Fn() -> bool) -> Vec<At> {
    match &shown.body {
        Body::Doc(blocks) => (0..blocks.len())
            .take_while(|_| !stopped())
            .flat_map(|i| in_block(blocks, i, find))
            .take(MOST + 1)
            .collect(),
        Body::Sheet(sheet) => {
            let cells = sheet.drawn.cells.iter().enumerate();
            let cells = cells.take_while(|_| !stopped());
            let found = cells.flat_map(|(row, cell)| {
                let hits = 0..find.all(&cell.text).len();
                let part = 0.0;
                hits.map(move |nth| At { row, part, nth })
            });
            found.take(MOST + 1).collect()
        }
        // The window has the items of the one it shows.
        Body::Markdown(_) => match markdown(&shown.ask) {
            Some((Body::Markdown(md), _)) => crate::view::all_in_markdown(&md.take(), find)
                .take_while(|_| !stopped())
                .take(MOST + 1)
                .collect(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}
