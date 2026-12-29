//! What the preview pane shows of a file, read and decoded off the interface thread.
//!
//! One way in: `Previews::read(ask, seq)` gives a `Preview`, read on a worker thread, or nothing
//! when the person has moved on before it started. Around every loader it keeps:
//!
//! - **Stale work dropped.** Each selection carries a sequence number. A heavy kind (see
//!   `Kind::heavy`) waits `SETTLE` first and gives up if a newer selection came; the window
//!   drops any result whose number is not the current one.
//! - **A few at once.** Reads take turns (`turns`), so that files that never answer or take
//!   long do not take the threads search needs.
//! - **A cache** of the last `CACHE_ENTRIES` previews, keyed by path, size, modified time,
//!   depth, theme and words found, so that going back to a file is instant.
//! - **No crash from a file.** A loader that panics shows the plain facts instead.
//! - **A memory bound.** Rendered PDF pages are big, and so are long sheets; the cache drops the
//!   oldest previews once it holds more than `CACHE_BYTES`, and all but the one shown while no
//!   pane shows it (`Previews::let_go`).
//!
//! A file that a search inside files found starts at the first match of its words
//! (`Ask::finding`): its loader reads on until that is in what it read, and `Preview::at` says
//! where. The views mark the matches (`found::Find`).
//!
//! To add a format: a `Kind` (picked in `Kind::of`), a `Body` variant, a loader in
//! `load.rs`, and a drawing arm in `view::preview_body`. Loaders read at most what the pane
//! can show (`Ask::depth` lines or rows, the pane's width in pixels) and say with `more`
//! whether scrolling further would show more.

use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use dizzy_preview::pdf::PageText;
use iced::widget::markdown;
use iced::Color;

use crate::found::{At, Find};
use crate::textfile::TextFile;

mod colour;
mod load;
mod places;
pub(crate) mod turns;

pub(crate) use colour::syntax_for;
#[cfg(test)]
pub(crate) use colour::theme;
pub use load::on_paper;
pub(crate) use load::read_text;
pub use places::{Found, Places};
use turns::Turns;

/// Lines (or rows) read for a first look; scrolling to the end asks for `DEEPER` times more.
pub const FIRST_DEPTH: usize = 200;
pub const DEEPER: usize = 4;
/// The most lines any preview reads.
pub const MAX_DEPTH: usize = 5_000;
/// How long a heavy kind waits for the selection to stand still before it starts.
pub const SETTLE: Duration = Duration::from_millis(60);
const CACHE_ENTRIES: usize = 32;
/// Picture sizes go in steps of this many pixels.
const PICTURE_STEP: u32 = 240;
/// The most bytes of previews the cache keeps (`Body::weight`; the shown one is always kept).
const CACHE_BYTES: usize = 96 << 20;
/// PDF pages are drawn at least this many pixels wide and scaled to the pane: sharp on a pane
/// up to 900 px of a 1x screen or 450 of a 2x one, at 4.2 MB a letter page. A pane with more
/// pixels than that asks for wider pages (`Ask::sized`).
pub const PAGE_WIDTH: u32 = 900;
/// Wider pages go in steps of this many pixels, up to `PAGE_WIDEST`.
const PAGE_STEP: u32 = 300;
const PAGE_WIDEST: u32 = 2100;
/// PDF pages drawn for a first look, and the most a preview holds: those around the view.
pub const FIRST_PAGES: usize = 2;
pub const MAX_PAGES: usize = 24;
/// Lines of a text file read at a time as it scrolls (`lines::View` asks for them).
pub const WINDOW: usize = 1_000;
/// A text file past this many bytes waits `SETTLE` too: its lines are counted first.
const HEAVY_TEXT: u64 = 8 << 20;
/// Text files whose lines and colours are kept.
const FILES: usize = 4;
/// Files read at a time, and the threads that take, with those that do not answer (`turns`).
const AT_ONCE: usize = 4;
const THREADS: usize = 16;
/// How long a file keeps others waiting: longer than nearly any on a disk that answers takes. A
/// large photo or eight pages of a PDF take up to a second.
const OVERDUE: Duration = Duration::from_secs(2);

/// What the window asks to see.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Ask {
    pub path: PathBuf,
    pub size: u64,
    pub modified: i64,
    /// Lines or rows wanted; of a PDF, pages.
    pub depth: usize,
    /// Colours follow the theme.
    pub dark: bool,
    /// For pictures, the most pixels on a side worth decoding, and for a PDF how wide its
    /// pages are worth drawing (see `Ask::sized`); 0 for every other kind, so that resizing the pane does not miss the cache for text.
    pub px: u32,
    /// Which part of the file: a workbook's sheet (`None`: the first visible one).
    pub part: Option<usize>,
    /// For a text file, the first line of the window read (`depth` lines from there); of a PDF,
    /// the first page.
    pub from: usize,
    /// A folder: the preview lists what it holds.
    pub dir: bool,
    /// The words that found the file, which are marked in it.
    pub find: Find,
    /// Start where the first of them is, wherever that is, rather than as the fields above say.
    pub seek: bool,
}

impl Ask {
    pub fn new(path: PathBuf, size: u64, modified: i64, dark: bool) -> Self {
        Ask {
            path,
            size,
            modified,
            depth: FIRST_DEPTH,
            dark,
            px: 0,
            part: None,
            from: 0,
            dir: false,
            find: Find::default(),
            seek: false,
        }
    }

    /// Of a file that these words found: what is shown starts at the first of them.
    pub fn finding(mut self, find: Find) -> Self {
        self.seek = !find.is_empty();
        self.find = find;
        self
    }

    /// A folder, whose preview is what it holds, whatever its name looks like.
    pub fn folder(mut self, dir: bool) -> Self {
        self.dir = dir;
        self
    }

    /// How it is previewed.
    pub fn kind(&self) -> Kind {
        if self.dir {
            Kind::Folder
        } else {
            Kind::of(&self.path)
        }
    }

    /// For a picture, decode for a pane `pane` logical pixels wide. Twice that covers a
    /// display at 200 %; the steps of `PICTURE_STEP` keep a drag of the pane's edge from
    /// decoding the file again at every pixel. 420 px gives 960, which a 4000 px JPEG reaches
    /// at a quarter of its size (the cheapest of jpeg-decoder's scaled decodes).
    ///
    /// For a PDF, whose pages are text, the pane's own pixels on a display of `scale`, in
    /// steps from `PAGE_WIDTH` up.
    pub fn sized(mut self, pane: f32, scale: f32) -> Self {
        match self.kind() {
            Kind::Picture => {
                let want = (pane.max(1.0) * 2.0) as u32;
                self.px = want.div_ceil(PICTURE_STEP).clamp(2, 2048 / PICTURE_STEP) * PICTURE_STEP;
            }
            Kind::Pdf => {
                let want = (pane.max(1.0) * scale).ceil() as u32;
                self.px = want.div_ceil(PAGE_STEP).saturating_mul(PAGE_STEP);
                self.px = self.px.clamp(PAGE_WIDTH, PAGE_WIDEST);
                self.depth = FIRST_PAGES;
            }
            _ => {}
        }
        self
    }

    /// Which file it is of, as it is now.
    pub(crate) fn file(&self) -> FileKey {
        (self.path.clone(), self.size, self.modified)
    }

    /// Lines `from..from + WINDOW` of a text file.
    pub fn window(&self, from: usize) -> Self {
        Ask {
            from,
            depth: WINDOW,
            seek: false,
            ..self.clone()
        }
    }

    /// Pages `first..=last` of a PDF.
    pub fn pages(&self, first: usize, last: usize) -> Self {
        Ask {
            from: first,
            depth: (last + 1).saturating_sub(first).clamp(1, MAX_PAGES),
            seek: false,
            ..self.clone()
        }
    }

    /// Whether loading costs enough that it waits for the selection to stand still: by its
    /// kind, or a text file big enough that counting its lines takes a moment.
    pub fn heavy(&self) -> bool {
        self.kind().heavy() || (!self.dir && self.size > HEAVY_TEXT)
    }

    /// The same file, `DEEPER` times further.
    pub fn deeper(&self) -> Self {
        Ask {
            depth: (self.depth * DEEPER).min(MAX_DEPTH),
            ..self.clone()
        }
    }
}

#[derive(Debug, Clone)]
pub struct Preview {
    /// What was asked for. Where that was to start at a match, what brings the same again.
    pub ask: Ask,
    /// What was asked for, as it was.
    pub asked: Ask,
    pub body: Body,
    /// Whether the file holds more than was read: scrolling to the end asks for more.
    pub more: bool,
    /// Where the first match is, when it was asked for (`Ask::seek`) and is in `body`.
    pub at: Option<At>,
}

#[cfg(test)]
impl Preview {
    pub fn of(ask: Ask, body: Body) -> Preview {
        Preview {
            asked: ask.clone(),
            ask,
            body,
            more: false,
            at: None,
        }
    }
}

/// A run of text in one colour, made safe to lay out (`data::shown`). Weights and slants of
/// themes are left out: the pane has one mono face.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub text: String,
    /// `None` = the pane's ink.
    pub color: Option<Color>,
}

#[derive(Debug, Clone)]
pub enum Body {
    /// Nothing to show beyond the facts (a song, a disk image, a program).
    None,
    /// A window of a text file's lines (plain, coloured code, or a hex dump).
    Lines(Arc<Lines>),
    Markdown(Markdown),
    /// A picture: the image itself scaled to the pane, or the system's thumbnail of a video
    /// or a photo format we do not decode (`pictures`).
    Picture(Picture),
    /// A workbook's sheet or a CSV file, laid out as a grid.
    Sheet(Arc<crate::sheets::Sheet>),
    /// Nothing to show, and why (password protected, damaged, too big, empty).
    Note(String),
    Pages(Pages),
    /// A word-processor document or a slide deck as headings, paragraphs, lists and rows.
    Doc(Vec<Block>),
    /// What an archive holds; `total` when known.
    Listing {
        entries: Vec<Entry>,
        total: Option<usize>,
    },
}

/// Lines `start..start + lines.len()` of a text file of `total` lines. The pane draws only
/// the ones in view and asks for another window as it scrolls (`textfile`).
#[derive(Debug, Clone, PartialEq)]
pub struct Lines {
    pub total: usize,
    pub start: usize,
    /// Each line's runs; an empty line has none.
    pub lines: Vec<Vec<Run>>,
    /// Characters in the longest line of the file (an upper bound), for how far it scrolls
    /// sideways.
    pub widest: usize,
    /// The file goes on past `total` lines, which are all the pane shows.
    pub capped: bool,
    /// Shown without colours while the grammar catches up (the window asks again).
    pub grey: bool,
    /// The bytes of a file that is no text.
    pub hex: bool,
}

/// The text of a line.
pub fn text_of(line: &[Run]) -> String {
    line.iter().map(|r| r.text.as_str()).collect()
}

impl Lines {
    /// Whether line `i` is in this window.
    pub fn has(&self, i: usize) -> bool {
        i >= self.start && i < self.start + self.lines.len()
    }
}

#[derive(Debug, Clone)]
pub struct Picture {
    pub handle: iced::widget::image::Handle,
    /// Pixels in `handle`.
    pub width: u32,
    pub height: u32,
    /// The file's own size, when we decoded it.
    pub full: Option<(u32, u32)>,
    /// From the system's thumbnails (a video's poster frame, a HEIC photo).
    pub system: bool,
}

/// Markdown as iced lays it out, parsed on the worker: a long one takes a while. Each item keeps
/// the spans it was last drawn with and is not made for two threads at once, so the window takes
/// the items out to draw them, and puts them back when it shows something else.
#[derive(Debug, Clone)]
pub struct Markdown {
    items: Arc<Mutex<Vec<markdown::Item>>>,
    bytes: usize,
}

impl Markdown {
    pub fn take(&self) -> Vec<markdown::Item> {
        std::mem::take(&mut *self.items.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn put_back(&self, items: Vec<markdown::Item>) {
        *self.items.lock().unwrap_or_else(PoisonError::into_inner) = items;
    }
}

impl Body {
    /// Whether it is text that words can be found in.
    pub fn is_text(&self) -> bool {
        match self {
            Body::Lines(l) => !l.hex,
            Body::Markdown(_) | Body::Sheet(_) | Body::Pages(_) | Body::Doc(_) => true,
            Body::None | Body::Picture(_) | Body::Note(_) | Body::Listing { .. } => false,
        }
    }

    /// About how many bytes it holds, for the cache's bound: the pixels, and for the rest what
    /// there may be hundreds of thousands of (runs, cells, names).
    fn weight(&self) -> usize {
        fn pixels(width: u32, height: u32) -> usize {
            width as usize * height as usize * 4
        }
        /// `items`, and what each `holds` beside.
        fn all<T>(items: &[T], holds: impl Fn(&T) -> usize) -> usize {
            size_of_val(items) + items.iter().map(holds).sum::<usize>()
        }
        match self {
            Body::None => 0,
            Body::Note(why) => why.len(),
            Body::Picture(p) => pixels(p.width, p.height),
            Body::Pages(p) => {
                size_of_val(&*p.ends) + p.drawn.iter().map(Page::weight).sum::<usize>()
            }
            Body::Lines(l) => all(&l.lines, |runs| all(runs, |r| r.text.len())),
            Body::Markdown(md) => md.bytes,
            Body::Sheet(s) => {
                let d = &s.drawn;
                all(&d.cells, |c| c.text.len())
                    + all(&d.row_names, String::len)
                    + size_of_val(&*d.ys)
                    + size_of_val(&*d.looks)
            }
            Body::Doc(blocks) => all(blocks, |b| all(&b.runs, |r| r.text.len())),
            Body::Listing { entries, .. } => {
                let file = |e: &Entry| e.file.as_ref().map_or(0, |f| f.as_os_str().len());
                all(entries, |e| e.path.len() + e.size.len() + file(e))
            }
        }
    }
}

/// The pages of a PDF: how high each is, and those around the view drawn. The pane shows the
/// others as blank paper and asks for them as they come into view.
#[derive(Debug, Clone)]
pub struct Pages {
    /// Where each page ends when they stand one under another, all shown equally wide: in that
    /// width.
    pub ends: Arc<[f32]>,
    /// In their order.
    pub drawn: Vec<Page>,
}

impl Pages {
    pub fn total(&self) -> usize {
        self.ends.len()
    }

    /// How high page `i` is, in widths.
    pub fn height(&self, i: usize) -> f32 {
        self.ends[i] - i.checked_sub(1).map_or(0.0, |i| self.ends[i])
    }

    pub fn page(&self, i: usize) -> Option<&Page> {
        let at = self.drawn.binary_search_by_key(&i, |p| p.index).ok()?;
        Some(&self.drawn[at])
    }

    /// Whether all of pages `first..=last` are drawn.
    pub fn has(&self, first: usize, last: usize) -> bool {
        (first..=last).all(|i| self.page(i).is_some())
    }
}

#[derive(Debug, Clone)]
pub struct Page {
    pub index: usize,
    /// Nothing for a page that cannot be drawn.
    pub image: Option<iced::widget::image::Handle>,
    pub width: u32,
    pub height: u32,
    /// Where the words found are, in parts of the page's width and height.
    pub marks: Arc<[iced::Rectangle]>,
    /// Its text, to select. None on a touch screen, where a finger only scrolls.
    pub text: Option<Arc<PageText>>,
}

impl Page {
    fn weight(&self) -> usize {
        let text = self.text.as_ref().map_or(0, |text| text.weight());
        self.width as usize * self.height as usize * 4 + size_of_val(&*self.marks) + text
    }
}

pub use dizzy_preview::doc::Kind as BlockKind;

/// What stands between the cells in a table row of a document, which is a line of text.
pub const CELLS: &str = "  │  ";

/// A block of a document, its text made safe to lay out.
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub kind: BlockKind,
    pub runs: Vec<DocRun>,
}

impl Block {
    pub fn text(&self) -> String {
        self.runs.iter().map(|r| r.text.as_str()).collect()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DocRun {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// The path inside the archive, made safe to lay out.
    pub path: String,
    pub dir: bool,
    /// "12 KB", empty for folders.
    pub size: String,
    /// Unix seconds: worded as it is drawn, or one of yesterday would still say "Today".
    pub modified: Option<i64>,
    /// The file or folder itself, where it is one on the disk.
    pub file: Option<PathBuf>,
}

/// How a file is previewed, from its name (and later its first bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    Code,
    Markdown,
    /// Photos, images and videos (`pictures::kind`).
    Picture,
    /// .xlsx .xls .xlsb .ods
    Workbook,
    /// .csv .tsv
    Csv,
    Pdf,
    Doc(dizzy_preview::doc::Format),
    Archive(dizzy_preview::archive::Format),
    /// A folder: what it holds, folders first (`Ask::folder`; never from a name).
    Folder,
}

impl Kind {
    pub fn of(path: &Path) -> Kind {
        let ext = path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default();
        if crate::pictures::kind(path) != crate::pictures::Kind::Other {
            return Kind::Picture;
        }
        if crate::sheets::is_workbook(path) {
            return Kind::Workbook;
        }
        if crate::sheets::is_csv(path) {
            return Kind::Csv;
        }
        match dizzy_preview::kind(path) {
            Some(dizzy_preview::Kind::Pdf) => return Kind::Pdf,
            Some(dizzy_preview::Kind::Doc(f)) => return Kind::Doc(f),
            Some(dizzy_preview::Kind::Archive(f)) => return Kind::Archive(f),
            _ => {}
        }
        match ext.as_str() {
            "md" | "markdown" | "mdown" | "mkd" => Kind::Markdown,
            "" | "txt" | "text" | "log" => Kind::Text,
            _ if syntax_for(path).is_some() => Kind::Code,
            _ => Kind::Text,
        }
    }

    /// Whether what it shows is known to go in the pane's box before it is read. A name that says
    /// nothing may be a program's, which has an icon there and no box.
    pub fn boxed(self) -> bool {
        self != Kind::Text
    }

    /// Whether a file like that may be text that words can be found in.
    pub fn is_text(self) -> bool {
        !matches!(self, Kind::Picture | Kind::Archive(_) | Kind::Folder)
    }

    /// Whether loading costs enough that it waits for the selection to stand still.
    pub fn heavy(self) -> bool {
        matches!(
            self,
            Kind::Picture | Kind::Workbook | Kind::Pdf | Kind::Archive(_) | Kind::Folder
        )
    }
}

/// A text file as it was when it was read: its path, size and time of change.
type FileKey = (PathBuf, u64, i64);
/// What is known of a text file, once it has been read.
type FileSlot = Arc<Mutex<Option<TextFile>>>;

type Wanted = (u64, Option<(FileKey, Find)>);

/// The turns of all reads. One for every window: they share the threads.
static TURNS: Turns = Turns::new(AT_ONCE, THREADS, OVERDUE);

/// The loader shared by every worker of a window.
pub struct Previews {
    cache: Mutex<VecDeque<Arc<Preview>>>,
    /// The text files read last, newest first: their line index and colours. A file's own
    /// lock may be held for as long as its lines are read and coloured.
    files: Mutex<VecDeque<(FileKey, FileSlot)>>,
    /// The PDF selected, once its pages were drawn (`document`).
    document: Mutex<Option<(FileKey, Arc<dizzy_preview::pdf::Document>)>>,
    /// The sequence number of the newest selection, its file and the words marked in it.
    wanted: Mutex<Wanted>,
    /// The number of the newest look for the words of the find line, and what it read (`places`).
    look: AtomicU64,
    texts: Mutex<places::Texts>,
    /// Whether a file broke a decoder when search read inside it (`inside::broke`).
    broke: fn(&Path) -> bool,
}

impl Default for Previews {
    fn default() -> Self {
        Previews {
            cache: Mutex::default(),
            files: Mutex::default(),
            document: Mutex::default(),
            wanted: Mutex::default(),
            look: AtomicU64::default(),
            texts: Mutex::default(),
            broke: crate::inside::broke,
        }
    }
}

impl Previews {
    /// Note the newest selection, before its load is started.
    pub fn want(&self, seq: u64, ask: Option<&Ask>) {
        let file = ask.map(Ask::file);
        let mut open = self.document.lock().unwrap_or_else(PoisonError::into_inner);
        if open.as_ref().map(|(of, _)| of) != file.as_ref() {
            *open = None;
            self.forget_texts();
        }
        drop(open);
        *self.newest() = (seq, file.zip(ask.map(|a| a.find.clone())));
    }

    fn newest(&self) -> MutexGuard<'_, Wanted> {
        self.wanted.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn stale(&self, seq: u64) -> bool {
        self.newest().0 != seq
    }

    /// Whether the newest selection is another file than `ask`'s, or this one changed.
    fn moved_on(&self, ask: &Ask) -> bool {
        !matches!(&self.newest().1, Some((file, _)) if *file == ask.file())
    }

    /// Whether it is that, or this one with other words to look for.
    fn words_moved_on(&self, ask: &Ask) -> bool {
        !matches!(&self.newest().1, Some((file, find)) if *file == ask.file() && *find == ask.find)
    }

    /// From the cache, without reading anything. It is then the last to be dropped from it.
    pub fn cached(&self, ask: &Ask) -> Option<Arc<Preview>> {
        let mut cache = self.cache.lock().ok()?;
        let at = cache
            .iter()
            .position(|p| p.ask == *ask || p.asked == *ask)?;
        let p = cache.remove(at)?;
        cache.push_front(p.clone());
        Some(p)
    }

    /// What the cache has of the file `ask` is for, whatever was asked of it.
    fn latest_of(&self, ask: &Ask) -> Option<Arc<Preview>> {
        let cache = self.cache.lock().ok()?;
        cache.iter().find(|p| p.ask.file() == ask.file()).cloned()
    }

    /// The preview `ask` wants, read on another thread when it is its turn; nothing when
    /// selection `seq` is no longer the newest by then.
    pub async fn read(self: Arc<Self>, ask: Ask, seq: u64) -> Option<Arc<Preview>> {
        if ask.heavy() {
            tokio::time::sleep(SETTLE).await;
        }
        let previews = self.clone();
        TURNS
            .take(move || self.stale(seq), move || previews.load(ask, seq))
            .await
    }

    /// `read`, on this thread and at once.
    fn load(&self, ask: Ask, seq: u64) -> Option<Arc<Preview>> {
        if let Some(p) = self.cached(&ask) {
            return Some(p);
        }
        if self.stale(seq) {
            return None;
        }
        let mut now = Ask {
            seek: false,
            ..ask.clone()
        };
        let read = || self.load_body(&mut now, ask.seek);
        let (body, more, at) =
            catch_unwind(AssertUnwindSafe(read)).unwrap_or(Some((Body::None, false, None)))?;
        let p = Arc::new(Preview {
            ask: now,
            asked: ask,
            body,
            more,
            at,
        });
        // A window still catching up on colours is asked for again; it is not kept.
        let grey = matches!(&p.body, Body::Lines(l) if l.grey);
        if !grey {
            self.keep(p.clone());
        }
        Some(p)
    }

    /// Put `p` in the cache, in place of any other of its file, and drop the oldest past the
    /// cache's bounds.
    fn keep(&self, p: Arc<Preview>) {
        let Ok(mut cache) = self.cache.lock() else {
            return;
        };
        let (mut entries, mut bytes) = (1, p.body.weight());
        let (keep, gone): (VecDeque<_>, VecDeque<_>) = cache.drain(..).partition(|q| {
            if q.ask.path == p.ask.path {
                return false;
            }
            entries += 1;
            bytes += q.body.weight();
            entries <= CACHE_ENTRIES && bytes <= CACHE_BYTES
        });
        *cache = keep;
        cache.push_front(p);
        // What goes is dropped after the lock is let go: the window's thread looks in here, and
        // a long sheet is hundreds of thousands of strings.
        drop(cache);
        drop(gone);
    }

    /// What is at `path` changed, though nothing `Ask` tells it by may have: read it again when
    /// it is asked for.
    pub fn forget(&self, path: &Path) {
        if let Ok(mut cache) = self.cache.lock() {
            cache.retain(|p| p.ask.path != path);
        }
    }

    /// Take out of the cache all but `shown`: no pane shows, so nobody goes back to another
    /// file. What came out is the caller's to drop, off the window's thread: it takes a moment.
    pub fn let_go(&self, shown: Option<&Arc<Preview>>) -> VecDeque<Arc<Preview>> {
        let shown_file = shown.map(|p| p.ask.file());
        if let Ok(mut files) = self.files.lock() {
            files.retain(|(file, _)| Some(file) == shown_file.as_ref());
        }
        if let Ok(mut open) = self.document.lock() {
            *open = None;
        }
        self.forget_texts();
        let Ok(mut cache) = self.cache.lock() else {
            return VecDeque::new();
        };
        let (keep, gone): (VecDeque<_>, VecDeque<_>) = cache
            .drain(..)
            .partition(|p| shown.is_some_and(|s| Arc::ptr_eq(s, p)));
        *cache = keep;
        gone
    }
}

impl Drop for Previews {
    /// The window went (closed, or the summon window put away, which a fresh one replaces) and
    /// its previews with it: what they took goes back to the system.
    fn drop(&mut self) {
        engine::ask_for_trim();
    }
}

/// For the window crate's allocation test (`tests/alloc_budget.rs`), whose counting allocator
/// needs a test binary of its own, so it reaches the preview from outside the crate.
#[doc(hidden)]
pub mod testing {
    use std::path::Path;

    /// Colour the first lines of `path` as its preview does. Whether it had a grammar and came
    /// out in colour.
    pub fn colour(path: &Path) -> bool {
        let Some(syntax) = super::syntax_for(path) else {
            return false;
        };
        let Ok(Some(index)) = crate::textfile::Index::build(path, || false) else {
            return false;
        };
        let Ok(lines) = index.read(path, 0, super::MAX_DEPTH) else {
            return false;
        };
        let colours = crate::textfile::Colours::new(syntax, super::colour::theme(false));
        let (_, got, _) = super::colour::colour_lines(colours, (0, Vec::new()), lines, 0);
        got.is_some()
    }

    /// Whether `path` previews as code: what the window asks of every selected row.
    pub fn is_code(path: &Path) -> bool {
        super::Kind::of(path) == super::Kind::Code
    }

    /// Decode the picture `path` as its preview does, to fit `max` pixels a side. Whether it
    /// could be.
    pub fn picture(path: &Path, max: u32) -> bool {
        crate::pictures::decode::decode(path, crate::pictures::For::Preview(max), &|| false).is_ok()
    }

    /// Let the grammars go now, as `GRAMMARS_IDLE` without a preview does, and return once
    /// they are gone.
    pub fn release_grammars() {
        super::colour::colouring().release();
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    impl Previews {
        /// Select what `ask` is for, and load it.
        pub(crate) fn show(&self, ask: Ask) -> Arc<Preview> {
            self.want(0, Some(&ask));
            self.load(ask, 0).unwrap()
        }
    }

    fn ask(p: &Path) -> Ask {
        let m = std::fs::metadata(p).unwrap();
        Ask::new(p.to_path_buf(), m.len(), 0, false)
    }

    #[test]
    fn pdf_pages_are_drawn_for_the_panes_pixels() {
        let px = |pane, scale| {
            Ask::new(PathBuf::from("a.pdf"), 1, 0, false)
                .sized(pane, scale)
                .px
        };
        // The pane as it opens, up to a 200 % display: the least width, so nothing is drawn
        // again as the window moves between them.
        assert_eq!((px(420.0, 1.0), px(420.0, 2.0)), (900, 900));
        assert_eq!(px(700.0, 1.5), 1200);
        assert_eq!(px(700.0, 2.0), 1500);
        assert_eq!(px(3000.0, 3.0), PAGE_WIDEST);
    }

    #[test]
    fn pictures_load_scaled_to_the_pane() {
        let d = testkit::TempDir::new();
        let f = d.join("wide.png");
        image::RgbImage::from_pixel(3000, 1000, image::Rgb([10, 200, 30]))
            .save(&f)
            .unwrap();
        assert_eq!(Kind::of(&f), Kind::Picture);
        assert!(Kind::Picture.heavy());
        let a = ask(&f).sized(420.0, 1.0);
        assert_eq!(a.px, 960);
        let p = Previews::default().show(a);
        let Body::Picture(pic) = &p.body else {
            panic!("not a picture: {:?}", p.body)
        };
        assert_eq!((pic.width, pic.height), (960, 320));
        assert_eq!(pic.full, Some((3000, 1000)));
        assert!(!pic.system && !p.more);
        // Text never carries a picture size, so a pane resize keeps its cache entry.
        assert_eq!(
            Ask::new(d.join("a.rs"), 1, 0, false).sized(800.0, 1.0).px,
            0
        );
        // A broken image says so.
        let bad = d.join("bad.png");
        std::fs::write(&bad, b"\x89PNG\r\n\x1a\nnope").unwrap();
        let p = Previews::default().show(ask(&bad).sized(420.0, 1.0));
        assert_eq!(why(&p), "This picture cannot be read");
    }

    #[test]
    fn kinds_follow_the_name() {
        assert_eq!(Kind::of(Path::new("a/README.md")), Kind::Markdown);
        assert_eq!(Kind::of(Path::new("main.rs")), Kind::Code);
        assert_eq!(Kind::of(Path::new("Cargo.toml")), Kind::Code);
        assert_eq!(Kind::of(Path::new("x.TS")), Kind::Code);
        assert_eq!(Kind::of(Path::new("notes.txt")), Kind::Text);
        assert_eq!(Kind::of(Path::new("data.weird")), Kind::Text);
    }

    fn why(p: &Preview) -> &str {
        match &p.body {
            Body::Note(why) => why,
            other => panic!("not a note: {other:?}"),
        }
    }

    fn lines_of(p: &Preview) -> &Lines {
        match &p.body {
            Body::Lines(l) => l,
            other => panic!("not lines: {other:?}"),
        }
    }

    fn texts(l: &Lines) -> Vec<String> {
        l.lines
            .iter()
            .map(|r| r.iter().map(|r| r.text.as_str()).collect())
            .collect()
    }

    #[test]
    fn code_is_highlighted_in_more_than_one_colour() {
        let d = testkit::TempDir::new();
        let f = d.join("a.rs");
        std::fs::write(&f, "fn main() {\n\tlet x = \"hi\"; // note\n}\n").unwrap();
        let p = Previews::default().show(ask(&f));
        let l = lines_of(&p);
        assert_eq!((l.total, l.lines.len(), l.grey), (3, 3, false));
        assert_eq!(texts(l)[1], "    let x = \"hi\"; // note");
        let colours: std::collections::HashSet<_> = l.lines[1]
            .iter()
            .map(|r| format!("{:?}", r.color))
            .collect();
        assert!(colours.len() > 1);
        assert!(!p.more);
    }

    #[test]
    fn long_files_know_their_length_and_read_any_window() {
        let d = testkit::TempDir::new();
        let f = d.join("a.txt");
        let s: String = (0..10_000).map(|i| format!("line {i}\n")).collect();
        std::fs::write(&f, s).unwrap();
        let pv = Previews::default();
        let first = pv.show(ask(&f));
        let l = lines_of(&first);
        // The whole length from the first look: the scrollbar never changes size.
        assert_eq!((l.total, l.start, l.lines.len()), (10_000, 0, FIRST_DEPTH));
        assert!(!first.more && !l.capped);
        let far = pv.show(first.ask.window(7_000));
        let l = lines_of(&far);
        assert_eq!((l.start, l.lines.len()), (7_000, WINDOW));
        assert_eq!(texts(l)[0], "line 7000");
        assert!(l.has(7_999) && !l.has(8_000));
        let end = pv.show(first.ask.window(9_900));
        assert_eq!(lines_of(&end).lines.len(), 100);
        // Reading the same file again reuses its index; the window is cached.
        assert!(pv.cached(&first.ask.window(9_900)).is_some());
    }

    #[test]
    fn colours_catch_up_on_a_far_window() {
        let d = testkit::TempDir::new();
        let f = d.join("a.rs");
        let s: String = (0..(crate::textfile::CATCH_UP * 2 + 500))
            .map(|i| format!("let x{i} = {i}; // n\n"))
            .collect();
        std::fs::write(&f, s).unwrap();
        let pv = Previews::default();
        let mut a = ask(&f).window(crate::textfile::CATCH_UP * 2 + 100);
        a.from = crate::textfile::CATCH_UP * 2 + 100;
        let mut rounds = 0;
        loop {
            rounds += 1;
            let p = pv.show(a.clone());
            let l = lines_of(&p);
            assert_eq!(texts(l)[0], format!("let x{} = {}; // n", a.from, a.from));
            if !l.grey {
                assert!(l.lines[0].iter().any(|r| r.color.is_some()));
                break;
            }
            // Grey windows are not cached, so the next read gets further.
            assert!(pv.cached(&a).is_none());
        }
        // One read for the uncoloured lines at once, two to catch up.
        assert_eq!(rounds, 3);
    }

    #[test]
    fn a_reload_of_the_same_file_keeps_its_window() {
        // The window asks with `from`; the cache keys on it.
        let a = Ask::new(PathBuf::from("/x.txt"), 1, 0, false);
        assert_ne!(a.window(64), a);
        assert_eq!(a.window(64).from, 64);
    }

    #[test]
    fn binary_files_show_hex_and_special_files_nothing() {
        let d = testkit::TempDir::new();
        let f = d.join("a.bin");
        std::fs::write(&f, b"ab\0cd").unwrap();
        let p = Previews::default().show(ask(&f));
        let hex = texts(lines_of(&p)).join("\n");
        assert!(hex.starts_with("00000000  61 62 00 63 64"), "{hex}");
        let empty = d.join("empty.bin");
        std::fs::write(&empty, b"").unwrap();
        let p = Previews::default().show(ask(&empty));
        assert_eq!(why(&p), "Empty file");
        // What a person knows as a song or a program shows its icon.
        for name in ["a.MP3", "a.exe", "a.iso", "a.msi", "a.7z"] {
            let f = d.join(name);
            std::fs::write(&f, b"ab\0cd").unwrap();
            let p = Previews::default().show(ask(&f));
            assert!(matches!(p.body, Body::None), "{name}: {:?}", p.body);
        }
        assert!(read_text(&d, FIRST_DEPTH).is_none());
        // Opening a FIFO with no writer blocks; the preview must not try.
        let fifo = d.join("pipe");
        let made = std::process::Command::new("mkfifo").arg(&fifo).status();
        if made.is_ok_and(|s| s.success()) {
            assert!(read_text(&fifo, FIRST_DEPTH).is_none());
        }
    }

    #[test]
    fn a_file_that_broke_a_decoder_is_not_decoded() {
        let d = testkit::TempDir::new();
        let f = d.join("a.pdf");
        std::fs::write(&f, b"%PDF-1.4 nothing").unwrap();
        let p = Previews::default().show(ask(&f));
        assert_eq!(why(&p), "This file cannot be read");
        let mut careful = Previews::default();
        careful.broke = |_| true;
        let p = careful.show(ask(&f));
        assert!(why(&p).starts_with("Not previewed"));
    }

    /// The pane shows the text that search inside files reads, whatever its encoding.
    #[cfg(not(target_os = "android"))]
    #[test]
    fn a_text_file_reads_as_search_reads_it() {
        let d = testkit::TempDir::new();
        let text = "name;שלום\r\nabc;Ċ\r\n\r\nlast;line";
        let utf16 = |s: &str, bytes: fn(u16) -> [u8; 2]| -> Vec<u8> {
            s.encode_utf16().flat_map(bytes).collect()
        };
        let latin = "name;caf\u{e9}\r\nabc;1\r\n\r\nlast;line";
        let files: [(&str, &str, Vec<u8>); 7] = [
            ("utf8", text, text.into()),
            ("utf8-mark", text, format!("\u{feff}{text}").into()),
            (
                "le-mark",
                text,
                utf16(&format!("\u{feff}{text}"), u16::to_le_bytes),
            ),
            (
                "be-mark",
                text,
                utf16(&format!("\u{feff}{text}"), u16::to_be_bytes),
            ),
            ("le", latin, utf16(latin, u16::to_le_bytes)),
            ("be", latin, utf16(latin, u16::to_be_bytes)),
            (
                "legacy",
                latin,
                latin.chars().map(|c| c as u32 as u8).collect(),
            ),
        ];
        for (name, text, bytes) in files {
            let f = d.join(format!("{name}.txt"));
            std::fs::write(&f, bytes).unwrap();
            let read = content::extract(&f, &content::Limits::default()).unwrap();
            assert_eq!(read.text, text, "{name}");
            let p = Previews::default().show(ask(&f));
            let shown: Vec<&str> = text.split("\r\n").collect();
            assert_eq!(texts(lines_of(&p)), shown, "{name}");
            assert_eq!(read_text(&f, 10).unwrap().0, text, "{name}");
        }
    }

    #[test]
    fn documents_archives_and_pdfs_get_their_own_kinds() {
        use dizzy_preview::{archive, doc};
        assert_eq!(Kind::of(Path::new("a.PDF")), Kind::Pdf);
        assert_eq!(Kind::of(Path::new("r.docx")), Kind::Doc(doc::Format::Docx));
        assert_eq!(Kind::of(Path::new("s.odp")), Kind::Doc(doc::Format::Odp));
        assert_eq!(
            Kind::of(Path::new("x.tar.gz")),
            Kind::Archive(archive::Format::TarGz)
        );
        assert!(Kind::Pdf.heavy() && !Kind::Doc(doc::Format::Docx).heavy());
    }

    #[test]
    fn folders_list_what_they_hold_folders_first() {
        let d = testkit::TempDir::new();
        // Named like a PDF, but a folder: it lists, never parses.
        let f = d.join("Taxes 2026.pdf");
        std::fs::create_dir_all(f.join("receipts")).unwrap();
        std::fs::write(f.join("b.pdf"), b"%PDF-1.4").unwrap();
        std::fs::write(f.join("A notes.txt"), b"hello").unwrap();
        let a = Ask::new(f.clone(), 0, 0, false).folder(true);
        assert_eq!(a.kind(), Kind::Folder);
        assert!(a.heavy());
        let p = Previews::default().show(a.clone());
        let Body::Listing { entries, total } = &p.body else {
            panic!("not a listing: {:?}", p.body);
        };
        assert_eq!(*total, Some(3));
        let names: Vec<_> = entries.iter().map(|e| (e.path.as_str(), e.dir)).collect();
        assert_eq!(
            names,
            [("receipts", true), ("A notes.txt", false), ("b.pdf", false)]
        );
        assert_eq!(entries[0].size, "");
        assert_eq!(entries[1].file, Some(f.join("A notes.txt")));
        assert!(!entries[1].size.is_empty() && entries[1].modified.is_some());
        assert!(!p.more);

        // Past the depth asked for, scrolling to the end reads further.
        let few = Ask {
            depth: 2,
            ..a.clone()
        };
        let p = Previews::default().show(few);
        assert!(matches!(&p.body, Body::Listing { entries, total: Some(3) } if entries.len() == 2));
        assert!(p.more);

        let empty = d.join("empty");
        std::fs::create_dir(&empty).unwrap();
        let p = Previews::default().show(Ask::new(empty, 0, 0, false).folder(true));
        assert!(matches!(&p.body, Body::Note(n) if n == "Empty folder"));
    }

    #[cfg(unix)]
    #[test]
    fn a_link_to_a_folder_lists_as_a_folder() {
        let d = testkit::TempDir::new();
        let f = d.join("in");
        std::fs::create_dir_all(f.join("real")).unwrap();
        std::fs::write(f.join("a.txt"), b"hello").unwrap();
        std::os::unix::fs::symlink(f.join("real"), f.join("to-folder")).unwrap();
        std::os::unix::fs::symlink(f.join("a.txt"), f.join("to-file")).unwrap();
        std::os::unix::fs::symlink(f.join("gone"), f.join("to-nothing")).unwrap();
        let p = Previews::default().show(Ask::new(f, 0, 0, false).folder(true));
        let Body::Listing { entries, .. } = &p.body else {
            panic!("not a listing: {:?}", p.body);
        };
        let names: Vec<_> = entries.iter().map(|e| (e.path.as_str(), e.dir)).collect();
        assert_eq!(
            names,
            [
                ("real", true),
                ("to-folder", true),
                ("a.txt", false),
                ("to-file", false),
                ("to-nothing", false)
            ]
        );
    }

    /// A zip of `n` small text files.
    fn zip_of(path: &Path, n: usize) {
        use std::io::Write;
        let mut z = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
        for i in 0..n {
            z.start_file(
                format!("f{i:04}.txt"),
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            z.write_all(b"hello").unwrap();
        }
        z.finish().unwrap();
    }

    #[test]
    fn archives_list_and_go_deeper() {
        let d = testkit::TempDir::new();
        let f = d.join("a.zip");
        zip_of(&f, 300);
        let pv = Previews::default();
        let first = pv.show(ask(&f));
        let Body::Listing { entries, total } = &first.body else {
            panic!("{:?}", first.body)
        };
        assert_eq!((entries.len(), *total), (FIRST_DEPTH, Some(300)));
        assert_eq!(
            (entries[0].path.as_str(), entries[0].size.as_str()),
            ("f0000.txt", "5 B")
        );
        assert!(first.more);
        let all = pv.show(first.ask.deeper());
        assert!(matches!(&all.body, Body::Listing { entries, .. } if entries.len() == 300));
        assert!(!all.more);
    }

    #[test]
    fn documents_read_as_blocks() {
        use std::io::Write;
        let d = testkit::TempDir::new();
        let f = d.join("a.docx");
        let mut z = zip::ZipWriter::new(std::fs::File::create(&f).unwrap());
        z.start_file(
            "word/document.xml",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        z.write_all(br#"<w:document xmlns:w="w"><w:body><w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>Plan</w:t></w:r></w:p><w:p><w:r><w:t>Body text</w:t></w:r></w:p></w:body></w:document>"#).unwrap();
        z.finish().unwrap();
        let p = Previews::default().show(ask(&f));
        let Body::Doc(blocks) = &p.body else {
            panic!("{:?}", p.body)
        };
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].kind, BlockKind::Heading(1));
        assert_eq!(blocks[1].runs[0].text, "Body text");
        // A broken one says so.
        std::fs::write(&f, b"PK not a zip").unwrap();
        let p = Previews::default().show(ask(&f));
        assert_eq!(why(&p), "This file cannot be read");
    }

    #[test]
    fn the_cache_drops_pages_past_its_bytes() {
        let pv = Previews::default();
        let big = |i: usize| {
            let (w, h) = (2000u32, 2000u32); // 16 MB of pixels
            let ask = Ask::new(PathBuf::from(format!("/p{i}.pdf")), 1, 0, false);
            let image = iced::widget::image::Handle::from_rgba(w, h, vec![0u8; 4]);
            let page = Page {
                index: 0,
                image: Some(image),
                width: w,
                height: h,
                marks: Arc::default(),
                text: None,
            };
            let pages = Pages {
                ends: [1.0].into(),
                drawn: vec![page],
            };
            Arc::new(Preview::of(ask, Body::Pages(pages)))
        };
        if let Ok(mut c) = pv.cache.lock() {
            for i in 0..10 {
                c.push_front(big(i));
            }
        }
        // A text preview goes through load and trims the cache on the way.
        let d = testkit::TempDir::new();
        let f = d.join("a.txt");
        std::fs::write(&f, "x\n").unwrap();
        pv.show(ask(&f));
        let held = pv
            .cache
            .lock()
            .unwrap()
            .iter()
            .map(|p| p.body.weight())
            .sum::<usize>();
        assert!(held <= CACHE_BYTES, "{held}");
        assert!(pv.cache.lock().unwrap().len() >= 6);
    }

    /// Every kind counts, not pictures alone: 32 sheets or long texts held hundreds of MB.
    #[test]
    fn the_cache_drops_text_past_its_bytes() {
        let text = |bytes: usize| "x".repeat(bytes);
        let run = |bytes| Run {
            text: text(bytes),
            color: None,
        };
        const MIB: usize = 1 << 20;
        let bodies = [
            Body::Note(text(MIB)),
            Body::Lines(Arc::new(Lines {
                total: 2,
                start: 0,
                lines: vec![vec![run(MIB / 2)], vec![run(MIB / 4), run(MIB / 4)]],
                widest: 0,
                capped: false,
                grey: false,
                hex: false,
            })),
            Body::Doc(vec![Block {
                kind: BlockKind::Paragraph,
                runs: vec![DocRun {
                    text: text(MIB),
                    bold: false,
                    italic: false,
                    underline: false,
                }],
            }]),
            Body::Listing {
                entries: vec![Entry {
                    path: text(MIB),
                    dir: false,
                    size: String::new(),
                    modified: None,
                    file: None,
                }],
                total: None,
            },
            Body::Sheet(Arc::new({
                let d = testkit::TempDir::new();
                let f = d.join("a.csv");
                // Short cells: the grid takes many times what the file does.
                std::fs::write(&f, "1,2,3,4,5,6,7,8\n".repeat(2_000)).unwrap();
                crate::sheets::csv(&f, MAX_DEPTH).unwrap().0
            })),
        ];
        for body in bodies {
            let weight = body.weight();
            assert!((MIB..2 * MIB).contains(&weight), "{weight}");
        }
        let pv = Previews::default();
        for i in 0..CACHE_ENTRIES {
            let ask = Ask::new(PathBuf::from(format!("/{i}")), 1, 0, false);
            pv.keep(Arc::new(Preview::of(ask, Body::Note(text(10 * MIB)))));
        }
        assert_eq!(pv.cache.lock().unwrap().len(), CACHE_BYTES / (10 * MIB));
    }

    #[test]
    fn previews_out_of_sight_are_let_go_but_for_the_one_shown() {
        let d = testkit::TempDir::new();
        let pv = Previews::default();
        let file = |name: &str| {
            let f = d.join(name);
            std::fs::write(&f, name).unwrap();
            ask(&f)
        };
        let (a, b) = (pv.show(file("a.txt")), pv.show(file("b.txt")));
        assert_eq!(pv.files.lock().unwrap().len(), 2);
        let gone = pv.let_go(Some(&a));
        assert!(gone.len() == 1 && Arc::ptr_eq(&gone[0], &b));
        assert!(pv.cached(&a.ask).is_some() && pv.cached(&b.ask).is_none());
        assert_eq!(pv.files.lock().unwrap().len(), 1);
        assert!(pv.let_go(Some(&a)).is_empty());
        assert_eq!(pv.let_go(None).len(), 1);
    }

    /// A PDF of `n` letter pages, each with a box on it.
    fn pdf_of(path: &Path, n: usize) {
        pdf_saying(path, n, |_| "");
    }

    /// The same, page `i` with the line `says(i)`.
    pub(crate) fn pdf_saying(path: &Path, n: usize, says: impl Fn(usize) -> &'static str) {
        let kids: String = (0..n).map(|i| format!("{} 0 R ", 3 + 2 * i)).collect();
        let mut parts = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            format!("<< /Type /Pages /Kids [{kids}] /Count {n} >>"),
        ];
        for i in 0..n {
            let at = 4 + 2 * i;
            parts.push(format!(
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {at} 0 R \
                 /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 \
                 /BaseFont /Helvetica >> >> >> >>"
            ));
            let line = says(i);
            let draws = format!(
                "100 100 200 {} re f BT /F1 12 Tf 72 400 Td ({line}) Tj ET",
                20 * (i + 1)
            );
            let len = draws.len();
            parts.push(format!("<< /Length {len} >>\nstream\n{draws}\nendstream"));
        }
        let mut out = String::from("%PDF-1.4\n");
        let mut table = String::new();
        for (i, part) in parts.iter().enumerate() {
            table += &format!("{:010} 00000 n \n", out.len());
            out += &format!("{} 0 obj\n{part}\nendobj\n", i + 1);
        }
        let (at, count) = (out.len(), parts.len() + 1);
        out += &format!("xref\n0 {count}\n0000000000 65535 f \n{table}");
        out += &format!("trailer\n<< /Size {count} /Root 1 0 R >>\nstartxref\n{at}\n%%EOF\n");
        std::fs::write(path, out).unwrap();
    }

    fn pages_of(p: &Preview) -> Vec<iced::advanced::image::Id> {
        match &p.body {
            Body::Pages(p) => p
                .drawn
                .iter()
                .map(|p| p.image.as_ref().unwrap().id())
                .collect(),
            other => panic!("not pages: {other:?}"),
        }
    }

    #[test]
    fn reading_on_in_a_pdf_keeps_the_pages_drawn() {
        let d = testkit::TempDir::new();
        let f = d.join("a.pdf");
        pdf_of(&f, 10);
        let pv = Previews::default();
        let first = pv.show(ask(&f).sized(420.0, 1.0));
        assert_eq!(pages_of(&first).len(), 2);
        let more = pv.show(first.ask.pages(1, 7));
        let (two, eight) = (pages_of(&first), pages_of(&more));
        assert_eq!(eight.len(), 8);
        assert_eq!(eight[..2], two, "the same pictures, not drawn again");
        let all = pv.show(more.ask.pages(8, 9));
        assert_eq!(pages_of(&all).len(), 10);
        assert_eq!(pages_of(&all)[..8], eight);
        // For a wider pane they are drawn again, all of them, and for a changed file.
        let wide = pv.show(first.ask.clone().sized(1200.0, 1.0));
        assert!(!pages_of(&wide).iter().any(|p| eight.contains(p)));
        let mut changed = more.ask.clone();
        changed.modified += 1;
        assert!(!pages_of(&pv.show(changed))
            .iter()
            .any(|p| eight.contains(p)));
    }

    fn found(f: &Path, words: &str) -> Ask {
        let find = Find::new(&[words.to_string()]);
        ask(f).sized(420.0, 1.0).finding(find)
    }

    /// A PDF starts at the page with the first match, however far down, with its neighbours, and
    /// says where on it the words are.
    #[test]
    fn a_pdf_starts_at_the_page_with_the_words() {
        let d = testkit::TempDir::new();
        let f = d.join("a.pdf");
        let says = |i| {
            if i == 37 {
                "The Annual  budget"
            } else {
                "nothing"
            }
        };
        pdf_saying(&f, 60, says);
        let pv = Previews::default();
        let p = pv.show(found(&f, "annual budget"));
        let Body::Pages(pages) = &p.body else {
            panic!("{:?}", p.body)
        };
        let drawn: Vec<usize> = pages.drawn.iter().map(|p| p.index).collect();
        assert_eq!((pages.total(), drawn), (60, vec![36, 37, 38]));
        let at = p.at.unwrap();
        assert_eq!(at.row, 37);
        assert!((0.47..0.5).contains(&at.part), "{at:?}");
        let marks = |i: usize| pages.page(i).unwrap().marks.len();
        assert_eq!([36, 37, 38].map(marks), [0, 1, 0]);
        // Asked again, it is at hand, and scrolling on draws others beside these.
        assert!(Arc::ptr_eq(
            &p,
            &pv.cached(&found(&f, "annual budget")).unwrap()
        ));
        let on = pv.show(p.ask.pages(38, 40));
        let Body::Pages(pages) = &on.body else {
            panic!("{:?}", on.body)
        };
        assert!(pages.has(36, 40) && on.at.is_none());
        // Without a match it starts at its top.
        let p = pv.show(found(&f, "absent"));
        assert_eq!((p.at, p.ask.from), (None, 0));
        // By name, it has no marks; by other words, others, on the same pictures.
        let plain = pv.show(p.ask.clone().finding(Find::default()).pages(37, 37));
        let again = pv.show(p.ask.clone().finding(Find::new(&["the".into()])));
        let page = |p: &Preview| match &p.body {
            Body::Pages(p) => p.page(37).unwrap().clone(),
            other => panic!("{other:?}"),
        };
        assert!(page(&plain).marks.is_empty() && page(&again).marks.len() == 1);
        let id = |p: &Preview| page(p).image.unwrap().id();
        assert_eq!(id(&plain), id(&again));
    }

    /// However far one scrolls in a PDF, the preview holds the pages around the view.
    #[test]
    fn a_long_pdf_holds_the_pages_around_the_view() {
        let d = testkit::TempDir::new();
        let f = d.join("a.pdf");
        pdf_of(&f, 80);
        let pv = Previews::default();
        let mut p = pv.show(ask(&f).sized(420.0, 1.0));
        for i in (4..80).step_by(4) {
            p = pv.show(p.ask.pages(i, (i + 3).min(79)));
        }
        let Body::Pages(pages) = &p.body else {
            panic!("{:?}", p.body)
        };
        assert!(pages.has(76, 79) && !pages.has(0, 0));
        assert!(pages.drawn.len() <= MAX_PAGES && p.body.weight() <= CACHE_BYTES);
        assert!(pages.drawn.is_sorted_by_key(|p| p.index));
    }

    /// A text file starts with the window its first match is in, wherever that is.
    #[test]
    fn a_long_text_starts_at_the_words() {
        let d = testkit::TempDir::new();
        let f = d.join("a.log");
        let line = |i: usize| match i {
            20 | 90_000 => "the annual\n".to_string(),
            90_001 => "Budget\n".to_string(),
            i => format!("{i} nothing here to be found, but a line to fill the file\n"),
        };
        std::fs::write(&f, (0..100_000).map(line).collect::<String>()).unwrap();
        let start = |words: &str| {
            let p = Previews::default().show(found(&f, words));
            let l = lines_of(&p);
            (p.at.map(|at| at.row), l.start, l.lines.len())
        };
        assert_eq!(start("annual"), (Some(20), 0, FIRST_DEPTH));
        // Over a line's end, past the first MiB.
        let from = (90_000 - WINDOW / 2) / 64 * 64;
        assert_eq!(start("annual budget"), (Some(90_000), from, WINDOW));
        assert_eq!(start("absent"), (None, 0, FIRST_DEPTH));
        // Past what is shown of a long line.
        let long = "x".repeat(5_000) + " annual\n";
        std::fs::write(&f, "nothing\n".repeat(3_000) + &long).unwrap();
        assert_eq!(start("annual").0, Some(3_000));
        // Typed on: the look for the words before stops, and says nothing.
        let pv = Previews::default();
        pv.want(1, Some(&found(&f, "annual budget")));
        assert!(pv.load_body(&mut found(&f, "annual"), true).is_none());
        assert!(pv
            .load_body(&mut found(&f, "annual budget"), true)
            .is_some());
    }

    /// The kinds that are read from their start are read on until the first match.
    #[test]
    fn documents_and_tables_are_read_on_to_the_words() {
        use std::io::Write;
        let d = testkit::TempDir::new();
        let at = |name: &str, words: &str| {
            let p = Previews::default().show(found(&d.join(name), words));
            p.at.map(|at| at.row)
        };
        let nothing = "nothing\n\n".repeat(900);
        let md = format!("{nothing}| a | b |\n|---|---|\n| 1 | *annual* budget |\n");
        std::fs::write(d.join("a.md"), md).unwrap();
        assert_eq!(at("a.md", "annual budget"), Some(900));
        assert_eq!(at("a.md", "absent"), None);
        std::fs::write(d.join("a.csv"), "1,2\n".repeat(900) + "3,Annual\n").unwrap();
        assert_eq!(at("a.csv", "annual"), Some(1801));
        let mut z = zip::ZipWriter::new(std::fs::File::create(d.join("a.docx")).unwrap());
        let options = zip::write::SimpleFileOptions::default();
        z.start_file("word/document.xml", options).unwrap();
        let para = |s: &str| format!("<w:p><w:r><w:t>{s}</w:t></w:r></w:p>");
        let body = para("nothing").repeat(900) + &para("the annual budget");
        let body = format!(r#"<w:document xmlns:w="w"><w:body>{body}</w:body></w:document>"#);
        z.write_all(body.as_bytes()).unwrap();
        z.finish().unwrap();
        assert_eq!(at("a.docx", "budget"), Some(900));
    }

    #[test]
    fn a_pdf_or_a_picture_passed_over_is_dropped_part_way() {
        let d = testkit::TempDir::new();
        let (doc, photo) = (d.join("a.pdf"), d.join("a.png"));
        pdf_of(&doc, 10);
        image::RgbImage::new(30, 20).save(&photo).unwrap();
        for f in [doc, photo] {
            let pv = Previews::default();
            let mut ask = ask(&f).sized(420.0, 1.0);
            pv.want(1, Some(&Ask::new(d.join("b.txt"), 1, 0, false)));
            assert!(pv.load_body(&mut ask, false).is_none());
            pv.want(2, Some(&ask));
            assert!(pv.load_body(&mut ask, false).is_some());
        }
    }

    #[test]
    fn markdown_nested_deep_shows_as_text() {
        let d = testkit::TempDir::new();
        let f = d.join("a.md");
        let list = |deep: usize| -> String {
            (0..deep)
                .map(|i| format!("{}- {i}\n", "  ".repeat(i)))
                .collect()
        };
        let quote = |deep: usize| format!("{} at the bottom\n", ">".repeat(deep));
        for text in [
            quote(10_000),
            quote(51),
            // A list in each quote in each list...
            format!("{}end\n", "> - ".repeat(5_000)),
            format!("{}end\n", "- ".repeat(5_000)),
            list(150),
            // Deep only past what is fine.
            format!("# Title\n\n{}\n{}", quote(3), quote(60)),
        ] {
            std::fs::write(&f, &text).unwrap();
            let p = Previews::default().show(ask(&f));
            let shown = texts(lines_of(&p));
            let whole: Vec<String> = text.lines().map(crate::textfile::tidy).collect();
            assert_eq!(shown, whole);
        }
        for text in [quote(50), list(50), quote(3), "a > b\n".repeat(100)] {
            std::fs::write(&f, &text).unwrap();
            let p = Previews::default().show(ask(&f));
            assert!(matches!(p.body, Body::Markdown(_)), "{text}");
        }
    }

    /// Too deep only far down, the file turns to text as it is read further, and is text
    /// wherever it is scrolled to from then on.
    #[test]
    fn markdown_that_turned_to_text_stays_text() {
        let d = testkit::TempDir::new();
        let f = d.join("a.md");
        let text = format!(
            "{}{} deep\n{}",
            "line\n\n".repeat(1_000),
            ">".repeat(60),
            "line\n\n".repeat(2_000)
        );
        std::fs::write(&f, text).unwrap();
        let pv = Previews::default();
        let mut p = pv.show(ask(&f));
        assert!(matches!(p.body, Body::Markdown(_)));
        while matches!(p.body, Body::Markdown(_)) {
            assert!(p.more);
            p = pv.show(p.ask.deeper());
        }
        assert_eq!(lines_of(&p).total, 6_001);
        for from in [0, 3_000, 0] {
            assert_eq!(lines_of(&pv.show(p.ask.window(from))).start, from);
        }
    }

    #[test]
    fn markdown_is_parsed() {
        let d = testkit::TempDir::new();
        let f = d.join("a.md");
        std::fs::write(&f, "# Title\n\nSome *text*.\n\n- one\n- two\n").unwrap();
        let p = Previews::default().show(ask(&f));
        let Body::Markdown(md) = &p.body else {
            panic!()
        };
        let items = md.take();
        assert_eq!(items.len(), 3);
        // Taken to be drawn; put back, they are there for the next time.
        assert!(md.take().is_empty());
        md.put_back(items);
        assert_eq!(md.take().len(), 3);
    }

    #[test]
    fn a_busy_text_file_does_not_hold_up_another() {
        let d = testkit::TempDir::new();
        let (a, b) = (d.join("a.txt"), d.join("b.txt"));
        std::fs::write(&a, "slow\n").unwrap();
        std::fs::write(&b, "quick\n").unwrap();
        let pv = Arc::new(Previews::default());
        // `a` is being read or coloured.
        let file = pv.text_file(&ask(&a)).ok().unwrap();
        let _held = file.lock().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let ask = ask(&b);
        pv.want(1, Some(&ask));
        std::thread::spawn(move || tx.send(pv.load(ask, 1).is_some()));
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Ok(true));
    }

    #[test]
    fn reading_a_long_file_stops_when_another_is_selected_only() {
        let d = testkit::TempDir::new();
        let f = d.join("a.txt");
        std::fs::write(&f, "line\n".repeat(100)).unwrap();
        let ask = ask(&f);
        let other = Ask::new(d.join("b.txt"), 1, 0, false);
        let pv = Previews::default();
        let window = || Some(pv.load_body(&mut ask.clone(), false)?.0);
        // Stopped: nothing half read is kept, and it is not taken for a binary file.
        pv.want(1, Some(&other));
        assert!(window().is_none());
        // Asked for again, as when the index changes: read to its end.
        for seq in [2, 3] {
            pv.want(seq, Some(&ask));
            assert!(matches!(window(), Some(Body::Lines(l)) if l.total == 100));
        }
    }

    #[test]
    fn a_read_gives_the_newest_selection_only() {
        let d = testkit::TempDir::new();
        let f = d.join("a.csv");
        std::fs::write(&f, "a,b\n").unwrap();
        let pv = Arc::new(Previews::default());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        pv.want(2, Some(&ask(&f)));
        assert!(rt.block_on(pv.clone().read(ask(&f), 1)).is_none());
        assert!(rt.block_on(pv.clone().read(ask(&f), 2)).is_some());
        assert!(pv.cached(&ask(&f)).is_some());
    }

    #[test]
    fn a_newer_selection_drops_the_work_and_the_cache_answers() {
        let d = testkit::TempDir::new();
        let f = d.join("a.txt");
        std::fs::write(&f, "hello\n").unwrap();
        let pv = Previews::default();
        pv.want(2, Some(&ask(&f)));
        assert!(pv.load(ask(&f), 1).is_none());
        let p = pv.load(ask(&f), 2).unwrap();
        // Cached now: even a stale ask gets it, for free.
        assert!(Arc::ptr_eq(&p, &pv.load(ask(&f), 1).unwrap()));
        // A changed file is a different ask.
        let mut changed = ask(&f);
        changed.modified = 5;
        assert!(pv.cached(&changed).is_none());
    }
}
