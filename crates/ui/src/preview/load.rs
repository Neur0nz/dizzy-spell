//! One loader for each kind of file: what it shows, read and decoded.

use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::colour::{colour_lines, syntax_for, theme};
use super::{
    Ask, Block, BlockKind, Body, DocRun, Entry, FileSlot, Kind, Lines, Markdown, Page, Pages,
    Picture, Preview, Previews, Run, CACHE_BYTES, FILES, FIRST_DEPTH, MAX_DEPTH, MAX_PAGES,
    PAGE_WIDTH, WINDOW,
};
use crate::found::{At, Find};
use crate::textfile::{self, TextFile};
use dizzy_preview::pdf::{Document, PageText};

/// Pixels decoded for a picture when the window did not say (`Ask::sized`).
const PICTURE_DEFAULT: u32 = 960;
/// The most bytes read of a text file shown from its start.
const MAX_BYTES: u64 = 1 << 20;

/// What to show, and whether the file holds more than was read.
type Loaded = (Body, bool);

/// Only the plain facts.
const NOTHING: Loaded = (Body::None, false);

/// Nothing to show, and why.
fn note(why: &str) -> Loaded {
    (Body::Note(why.into()), false)
}

impl Previews {
    /// What `ask` shows, and with `seek` where the first match of its words is: `ask` is then
    /// changed to what has it. Nothing when it was given up part way.
    pub(super) fn load_body(&self, ask: &mut Ask, seek: bool) -> Option<(Body, bool, Option<At>)> {
        // The kinds that need not be read from their start go to the match.
        let mut at = None;
        if seek && ask.kind() == Kind::Workbook && !(self.broke)(&ask.path) {
            self.find_sheet(ask);
        }
        loop {
            let (body, more) = self.shown(ask, seek, &mut at)?;
            if !seek {
                return Some((body, more, None));
            }
            // It may have stopped short of the match, which these words are to start at when
            // they come again.
            if self.words_moved_on(ask) {
                return None;
            }
            at = at.or_else(|| first_match(&body, &ask.find));
            // The others are read on until it comes, or to the end.
            let on = more && ask.depth < MAX_DEPTH && ask.kind() != Kind::Workbook;
            if at.is_some() || !on {
                return Some((body, more, at));
            }
            *ask = ask.deeper();
        }
    }

    /// What `ask` shows and, for a text with `seek`, `at` which line the first match is.
    fn shown(&self, ask: &mut Ask, seek: bool, at: &mut Option<At>) -> Option<Loaded> {
        let kind = ask.kind();
        if kind != Kind::Folder
            && std::fs::metadata(&ask.path).is_ok_and(|m| m.is_file() && m.len() == 0)
        {
            return Some(note("Empty file"));
        }
        Some(match kind {
            Kind::Text | Kind::Code => self.text(ask, seek, at)?,
            // These decoders run in the window's process, where nothing stops one that never
            // ends or fills the memory.
            Kind::Pdf | Kind::Doc(_) | Kind::Workbook if (self.broke)(&ask.path) => {
                note("Not previewed: a search inside this file failed on it")
            }
            // Read as text once, as it nests too deep further down, it stays text: the start
            // alone, asked for again while scrolling, may not.
            Kind::Markdown if self.has_text(ask) => self.text(ask, seek, at)?,
            Kind::Markdown => match markdown(ask) {
                Some(shown) => shown,
                None => self.text(ask, seek, at)?,
            },
            Kind::Picture => picture(ask, &|| self.moved_on(ask))?,
            Kind::Workbook => decoded(workbook(ask)),
            Kind::Csv => csv(ask),
            Kind::Pdf => decoded(self.pdf(ask, seek).transpose()?),
            Kind::Doc(format) => decoded(document(ask, format)),
            Kind::Archive(format) => decoded(listing(ask, format)),
            Kind::Folder => folder(ask),
        })
    }
}

/// Where the first match in what `body` shows is.
fn first_match(body: &Body, find: &Find) -> Option<At> {
    match body {
        Body::Sheet(s) => {
            let row = first_text(s.drawn.cells.iter().map(|c| c.text.as_str()), find)?;
            let (part, nth) = (0.0, 0);
            Some(At { row, part, nth })
        }
        Body::Pages(p) => p.drawn.iter().find_map(|p| {
            let marks = p.marks.iter().map(|m| m.y);
            let part = marks.min_by(f32::total_cmp)?;
            let (row, nth) = (p.index, 0);
            Some(At { row, part, nth })
        }),
        Body::Doc(blocks) => (0..blocks.len()).find_map(|i| in_block(blocks, i, find).next()),
        Body::Markdown(md) => {
            let items = md.items.lock().unwrap_or_else(PoisonError::into_inner);
            let first = crate::view::all_in_markdown(&items, find).next();
            first
        }
        _ => None,
    }
}

/// Where the matches in block `row` of a document are.
pub(super) fn in_block(
    blocks: &[Block],
    row: usize,
    find: &Find,
) -> impl Iterator<Item = At> + use<> {
    let text = blocks[row].text();
    let found = find.all(&text).into_iter().enumerate();
    found.map(move |(nth, (from, _))| {
        let part = from as f32 / text.len() as f32;
        At { row, part, nth }
    })
}

/// The first of `texts` with a match. They are looked through as one, which for many short ones
/// is much the faster, with what no word holds between them.
fn first_text<'a>(texts: impl Iterator<Item = &'a str>, find: &Find) -> Option<usize> {
    let mut all = String::new();
    // Where each ends. Counting what is between them would not do: a cell may hold that too.
    let mut ends = Vec::new();
    for text in texts {
        all.push_str(text);
        all.push('\0');
        ends.push(all.len());
    }
    let at = find.first(&all)?;
    Some(ends.partition_point(|&end| end <= at))
}

#[cfg(test)]
#[test]
fn the_first_text_with_a_match_is_told_whatever_the_texts_hold() {
    let texts = ["AB\0\0", "", "an annual", "budget", "Annual  Budget"];
    let first = |words: &str| first_text(texts.into_iter(), &Find::new(&[words.into()]));
    assert_eq!(first("ab"), Some(0));
    assert_eq!(first("annual"), Some(2));
    assert_eq!(first("annual budget"), Some(4), "not over two of them");
    assert_eq!(first("absent"), None);
}

/// A text file's window could not be shown.
pub(super) enum NoLines {
    /// It is not text (it shows in hex), or cannot be read.
    NotText,
    /// Selection moved on while the file was read.
    Stopped,
}

impl From<std::io::Error> for NoLines {
    fn from(_: std::io::Error) -> NoLines {
        NoLines::NotText
    }
}

impl<T> From<std::sync::PoisonError<T>> for NoLines {
    fn from(_: std::sync::PoisonError<T>) -> NoLines {
        NoLines::NotText
    }
}

impl Previews {
    /// The place for the text file `ask` is for, empty until the first look at it has read it.
    pub(super) fn text_file(&self, ask: &Ask) -> Result<FileSlot, NoLines> {
        let key = ask.file();
        let mut files = self.files.lock()?;
        let entry = match files.iter().position(|(k, _)| *k == key) {
            Some(at) => files.remove(at).expect("just found"),
            None => {
                files.retain(|(k, _)| k.0 != key.0);
                (key, Arc::default())
            }
        };
        let file = entry.1.clone();
        files.push_front(entry);
        files.truncate(FILES);
        Ok(file)
    }

    /// Whether the file `ask` is for was read as text lately.
    fn has_text(&self, ask: &Ask) -> bool {
        let key = ask.file();
        let files = self.files.lock();
        files.is_ok_and(|files| files.iter().any(|(k, _)| *k == key))
    }

    /// A text file, or what stands for one that turns out not to be; nothing when it was given
    /// up part way.
    fn text(&self, ask: &mut Ask, seek: bool, at: &mut Option<At>) -> Option<Loaded> {
        match self.lines(ask, seek, at) {
            Ok(lines) => Some(lines),
            Err(NoLines::NotText) => Some(binary(ask)),
            Err(NoLines::Stopped) => None,
        }
    }

    /// A text file's window of lines; with `seek` the one around the first match, which is `at`.
    fn lines(&self, ask: &mut Ask, seek: bool, at: &mut Option<At>) -> Result<Loaded, NoLines> {
        if !std::fs::metadata(&ask.path)?.is_file() {
            return Err(NoLines::NotText);
        }
        // Asked for again meanwhile (the index changed), a file waits here for the look that
        // is under way.
        let file = self.text_file(ask)?;
        let mut file = file.lock()?;
        if file.is_none() {
            let index = textfile::Index::build(&ask.path, || self.moved_on(ask))?;
            *file = Some(TextFile {
                index: index.ok_or(NoLines::Stopped)?,
                colours: [None, None],
            });
        }
        let file = file.as_mut().expect("read above");
        let total = file.index.lines;
        if seek {
            let stopped = || self.words_moved_on(ask);
            let line = file.index.first(&ask.path, &ask.find, stopped)?;
            // Said here, as a line too long to show whole may not show it.
            *at = line.map(|row| At {
                row,
                part: 0.0,
                nth: 0,
            });
            // The first look has it, unless it is further down.
            if let Some(line) = line.filter(|&l| l + FIRST_DEPTH / 2 > ask.depth) {
                *ask = ask.window(line.saturating_sub(WINDOW / 2) / 64 * 64);
            }
        }
        let from = ask.from.min(total.saturating_sub(1));
        let mut raw = file.index.read(&ask.path, from, ask.depth)?;
        if from == 0 && raw.len() == total && raw.iter().all(|l| l.trim().is_empty()) {
            return Ok(note("Only blank lines"));
        }
        let mut grey = false;
        let coloured = match (ask.kind(), syntax_for(&ask.path)) {
            (Kind::Code, Some(syntax)) => {
                let TextFile { index, colours } = file;
                let slot = &mut colours[usize::from(ask.dark)];
                let mut c = slot
                    .take()
                    .unwrap_or_else(|| textfile::Colours::new(syntax, theme(ask.dark)));
                let lead = c.lead(from).and_then(|lead| {
                    let text = index.read(&ask.path, lead.start, lead.len()).ok()?;
                    Some((lead.start, text))
                });
                let got = match lead {
                    Some(lead) => {
                        let (back, got, lines) = colour_lines(c, lead, raw, from);
                        (c, raw) = (back, lines);
                        got
                    }
                    None => None,
                };
                *slot = Some(c);
                grey = got.is_none();
                got
            }
            _ => None,
        };
        let lines = coloured.unwrap_or_else(|| {
            raw.iter()
                .map(|l| textfile::plain_line(&textfile::tidy(l)))
                .collect()
        });
        let body = Lines {
            total,
            start: from,
            lines,
            widest: file.index.widest,
            capped: file.index.capped,
            grey,
            hex: false,
        };
        Ok((Body::Lines(Arc::new(body)), false))
    }
}

/// The first lines of a text file as `show` has them, given whether the file goes on.
fn first_lines(ask: &Ask, show: impl FnOnce(&[&str], bool) -> Loaded) -> Loaded {
    let Some((text, cut)) = read_text(&ask.path, ask.depth) else {
        return binary(ask);
    };
    let mut rest = text.lines();
    let lines: Vec<&str> = rest.by_ref().take(ask.depth).collect();
    if lines.iter().all(|l| l.trim().is_empty()) {
        return note("Only blank lines");
    }
    show(&lines, cut || rest.next().is_some())
}

/// How many lists and quotes of Markdown may lie one in another. Iced lays out, draws and drops
/// each inside the one around it, so a file of a few thousand `>` takes more stack than the
/// window's thread has (1 MiB on Windows), and the program ends.
const MAX_NESTING: usize = 50;

/// Markdown, laid out; nothing when it nests deeper than `MAX_NESTING`: it shows as text.
pub(super) fn markdown(ask: &Ask) -> Option<Loaded> {
    let mut deep = false;
    let shown = first_lines(ask, |lines, more| {
        let Some(md) = Markdown::parse(&lines.join("\n")) else {
            deep = true;
            return NOTHING;
        };
        (Body::Markdown(md), more && ask.depth < MAX_DEPTH)
    });
    (!deep).then_some(shown)
}

impl Markdown {
    fn parse(text: &str) -> Option<Markdown> {
        use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};
        // The parser iced reads it with, and what iced asks of it. It gives a flat list of
        // events, so depth costs it nothing.
        let events = Parser::new_ext(
            text,
            Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
                | Options::ENABLE_PLUSES_DELIMITED_METADATA_BLOCKS
                | Options::ENABLE_TABLES
                | Options::ENABLE_STRIKETHROUGH
                | Options::ENABLE_TASKLISTS,
        );
        let (mut depth, mut count) = (0, 0);
        for event in events {
            count += 1;
            match event {
                Event::Start(Tag::List(_) | Tag::BlockQuote(_)) => depth += 1,
                Event::End(TagEnd::List(_) | TagEnd::BlockQuote(_)) => depth -= 1,
                _ => {}
            }
            if depth > MAX_NESTING {
                return None;
            }
        }
        Some(Markdown {
            items: Arc::new(Mutex::new(iced::widget::markdown::parse(text).collect())),
            bytes: text.len() * 2 + count * EVENT_BYTES,
        })
    }
}

/// About what iced keeps for each event of the parser once it was drawn, beside its text.
const EVENT_BYTES: usize = 400;

fn workbook(ask: &Ask) -> dizzy_preview::Result<Loaded> {
    let (sheet, more) = crate::sheets::workbook(&ask.path, ask.part, ask.depth)?;
    Ok((Body::Sheet(Arc::new(sheet)), more && ask.depth < MAX_DEPTH))
}

fn csv(ask: &Ask) -> Loaded {
    if let Some((sheet, more)) = crate::sheets::csv(&ask.path, ask.depth) {
        return (Body::Sheet(Arc::new(sheet)), more && ask.depth < MAX_DEPTH);
    }
    // A file the grid could not read: its first lines as text.
    first_lines(ask, |lines, more| {
        let body = Lines {
            total: lines.len(),
            start: 0,
            widest: lines.iter().map(|l| l.chars().count()).max().unwrap_or(0),
            lines: lines
                .iter()
                .map(|l| textfile::plain_line(&textfile::tidy(l)))
                .collect(),
            capped: more,
            grey: false,
            hex: false,
        };
        (Body::Lines(Arc::new(body)), false)
    })
}

/// Nothing when `stopped`: the selection moved on before the file was decoded.
fn picture(ask: &Ask, stopped: &dyn Fn() -> bool) -> Option<Loaded> {
    let px = if ask.px == 0 { PICTURE_DEFAULT } else { ask.px };
    let who = crate::pictures::For::Preview(px);
    Some(
        match crate::pictures::picture_unless(&ask.path, who, stopped) {
            Some(p) if p.width > 0 && p.height > 0 => {
                let picture = Picture {
                    width: p.width,
                    height: p.height,
                    full: p.full,
                    system: p.source == crate::pictures::Source::System,
                    handle: iced::widget::image::Handle::from_rgba(p.width, p.height, p.rgba),
                };
                (Body::Picture(picture), false)
            }
            _ if stopped() => return None,
            _ if crate::pictures::kind(&ask.path) == crate::pictures::Kind::Image => {
                note("This picture cannot be read")
            }
            // The system has no picture of it.
            _ => NOTHING,
        },
    )
}

/// What a decoder gave, or what went wrong.
fn decoded(got: dizzy_preview::Result<Loaded>) -> Loaded {
    use dizzy_preview::Error;
    match got {
        Ok(loaded) => loaded,
        Err(Error::Encrypted) => note("Protected by a password"),
        Err(Error::TooBig) => note("Too big to preview"),
        Err(Error::Io(_) | Error::Broken(_)) => note("This file cannot be read"),
    }
}

/// How long a PDF or a workbook is searched for the first match before its preview shows from the
/// top: about 500 pages of text take a second.
const SEEK_FOR: Duration = Duration::from_millis(1_500);

/// A PDF of up to this many bytes stays in memory while it is the file selected.
const KEEP_OPEN: u64 = 64 << 20;

impl Previews {
    /// Make `ask` one for the sheet with the first match, as deep as that is.
    fn find_sheet(&self, ask: &mut Ask) {
        let began = Instant::now();
        let read = |tab| {
            let cols = crate::sheets::MAX_COLS;
            dizzy_preview::sheet::read(&ask.path, tab, MAX_DEPTH as u32, cols).ok()
        };
        // The sheet shown first, then the others in order.
        let Some(first) = read(ask.part) else { return };
        let (shown, sheets) = (first.sheet, first.sheets.len());
        let row = |g: &dizzy_preview::sheet::Grid| {
            let at = first_text(g.cells.iter().map(|c| c.text.as_str()), &ask.find)?;
            Some((g.sheet, g.cells[at].row as usize))
        };
        let others = || {
            (0..sheets)
                .filter(|&tab| tab != shown)
                .take_while(|_| began.elapsed() < SEEK_FOR && !self.words_moved_on(ask))
                .find_map(|tab| row(&read(Some(tab))?))
        };
        if let Some((sheet, row)) = row(&first).or_else(others) {
            ask.part = (sheet != shown).then_some(sheet).or(ask.part);
            while ask.depth <= row && ask.depth < MAX_DEPTH {
                *ask = ask.deeper();
            }
        }
    }

    /// The PDF `ask` is for: the one read last, unless that is another or a big one. Its pages
    /// are drawn as they come into view, and on a share each would else wait for all of the file.
    pub(super) fn document(&self, ask: &Ask) -> dizzy_preview::Result<Arc<Document>> {
        let kept = || self.document.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((_, doc)) = kept().as_ref().filter(|(file, _)| *file == ask.file()) {
            return Ok(doc.clone());
        }
        let doc = Arc::new(Document::open(&ask.path)?);
        if ask.size <= KEEP_OPEN && !self.moved_on(ask) {
            *kept() = Some((ask.file(), doc.clone()));
        }
        Ok(doc)
    }

    /// The pages `ask` is for, and those drawn before that are near them. Nothing when the
    /// selection moves on while they are drawn.
    fn pdf(&self, ask: &mut Ask, seek: bool) -> dizzy_preview::Result<Option<Loaded>> {
        let doc = self.document(ask)?;
        let total = doc.pages();
        if seek {
            let began = Instant::now();
            let found = (0..total)
                .take_while(|_| began.elapsed() < SEEK_FOR && !self.words_moved_on(ask))
                .find(|&i| {
                    let text = doc.text(i);
                    text.is_ok_and(|page| ask.find.first(&page.text).is_some())
                });
            if let Some(i) = found.filter(|&i| i > 0) {
                *ask = ask.pages(i - 1, i + 1);
            }
        }
        let from = ask.from.min(total.saturating_sub(1));
        let want = from..(from + ask.depth.clamp(1, MAX_PAGES)).min(total);
        // The pages shown are the same again: drawn a second time they would also be new
        // pictures to the renderer, which would upload them all once more.
        let before = self.latest_of(ask);
        let mut had: Vec<Page> = match before.as_deref() {
            Some(Preview {
                ask: before,
                body: Body::Pages(p),
                ..
            }) if before.px == ask.px => p.drawn.clone(),
            _ => Vec::new(),
        };
        let ends = match before.as_deref().map(|b| &b.body) {
            Some(Body::Pages(p)) => p.ends.clone(),
            _ => ends(&doc),
        };
        let same_words = before.is_some_and(|b| b.ask.find == ask.find);
        let text = |i: usize, wanted: bool| {
            let read = wanted.then(|| self.page_text(ask, &doc, i));
            read.flatten()
        };
        let mut drawn: Vec<Page> = Vec::with_capacity(want.len());
        for i in want.clone() {
            if self.moved_on(ask) {
                return Ok(None);
            }
            if let Some(at) = had.iter().position(|p| p.index == i) {
                drawn.push(had.swap_remove(at));
                continue;
            }
            let page = match doc.render(i, ask.px.max(PAGE_WIDTH)) {
                Ok(img) => Page {
                    index: i,
                    width: img.width,
                    height: img.height,
                    image: Some(iced::widget::image::Handle::from_rgba(
                        img.width, img.height, img.rgba,
                    )),
                    marks: marks(text(i, !ask.find.is_empty()), &ask.find),
                    text: text(i, !crate::system::touch()),
                },
                // A page that fails stays blank; the first one failing is an error.
                Err(e) if i == 0 => return Err(e),
                Err(_) => Page {
                    index: i,
                    width: 0,
                    height: 0,
                    image: None,
                    marks: Arc::default(),
                    text: None,
                },
            };
            drawn.push(page);
        }
        if !same_words {
            for page in drawn.iter_mut().chain(&mut had) {
                page.marks = marks(text(page.index, !ask.find.is_empty()), &ask.find);
            }
        }
        // The nearest of the others, for scrolling back, as far as there is room.
        had.sort_by_key(|p| p.index.abs_diff(want.start).min(p.index.abs_diff(want.end)));
        let mut bytes: usize = drawn.iter().map(Page::weight).sum();
        for page in had {
            bytes += page.weight();
            if drawn.len() == MAX_PAGES || bytes > CACHE_BYTES {
                break;
            }
            drawn.push(page);
        }
        drawn.sort_by_key(|p| p.index);
        let pages = Pages { ends, drawn };
        Ok(Some((Body::Pages(pages), false)))
    }
}

/// Where each page of `doc` ends (`Pages::ends`).
fn ends(doc: &Document) -> Arc<[f32]> {
    let mut end = 0.0;
    let ends = (0..doc.pages()).map(|i| {
        let high = doc.page_size(i).map_or(1.0, |(w, h)| h / w);
        end += if high.is_finite() {
            high.clamp(0.01, 1000.0)
        } else {
            1.0
        };
        end
    });
    ends.collect()
}

/// Where on the page of this text the words are.
fn marks(page: Option<Arc<PageText>>, find: &Find) -> Arc<[iced::Rectangle]> {
    let Some(page) = page else {
        return Arc::default();
    };
    let found = find.all(&page.text).into_iter();
    let spots = found.flat_map(|(from, to)| page.spots(from, to));
    spots.map(on_paper).collect()
}

pub fn on_paper(s: dizzy_preview::pdf::Spot) -> iced::Rectangle {
    iced::Rectangle {
        x: s.x,
        y: s.y,
        width: s.width,
        height: s.height,
    }
}

/// About 80 characters a line of depth: 16 thousand at first.
fn document(ask: &Ask, f: dizzy_preview::doc::Format) -> dizzy_preview::Result<Loaded> {
    let doc = dizzy_preview::doc::read(&ask.path, f, ask.depth * 80)?;
    if doc.blocks.is_empty() {
        return Ok(NOTHING);
    }
    let blocks = doc
        .blocks
        .into_iter()
        .map(|b| Block {
            runs: b
                .runs
                .into_iter()
                .map(|r| DocRun {
                    // Tabs split a table row's cells; elsewhere they are a gap. Either way they
                    // become text here, as `shown_lines` would draw a tab as a symbol.
                    text: crate::data::shown_lines(&r.text.replace(
                        '\t',
                        if b.kind == BlockKind::TableRow {
                            super::CELLS
                        } else {
                            "    "
                        },
                    ))
                    .into_owned(),
                    bold: r.bold,
                    italic: r.italic,
                    underline: r.underline,
                })
                .collect(),
            kind: b.kind,
        })
        .collect();
    Ok((Body::Doc(blocks), doc.cut_short && ask.depth < MAX_DEPTH))
}

/// An entry a line of depth.
fn listing(ask: &Ask, f: dizzy_preview::archive::Format) -> dizzy_preview::Result<Loaded> {
    use dizzy_preview::archive::When;
    let l = dizzy_preview::archive::list(&ask.path, f, 0, ask.depth)?;
    let read = l.entries.len();
    let entries = l
        .entries
        .into_iter()
        .map(|e| Entry {
            path: crate::data::shown(&e.path).into_owned(),
            dir: e.dir,
            size: if e.dir {
                String::new()
            } else {
                crate::data::size(e.size)
            },
            modified: e.modified.and_then(|when| match when {
                When::Unix(t) => Some(t),
                When::Local {
                    year,
                    month,
                    day,
                    hour,
                    minute,
                } => crate::data::unix_here(year.into(), [month, day, hour, minute]),
            }),
            file: None,
        })
        .collect();
    let more = match l.total {
        Some(t) => t > read,
        None => !l.cut_short && read == ask.depth,
    };
    Ok((
        Body::Listing {
            entries,
            total: l.total,
        },
        more && ask.depth < MAX_DEPTH,
    ))
}

/// The most names of a folder read to sort and count; past this it shows "N+ items".
const FOLDER_NAMES: usize = 100_000;

/// What a folder holds, folders first, then by name, a line an entry up to depth. The names
/// are all read, to sort and count them; only the lines shown are looked up for size and time.
fn folder(ask: &Ask) -> Loaded {
    let Ok(dir) = std::fs::read_dir(&ask.path) else {
        return (Body::Note("This folder can't be read".into()), false);
    };
    let mut names: Vec<(bool, String, std::fs::DirEntry)> = Vec::new();
    let mut capped = false;
    for e in dir.flatten() {
        if names.len() == FOLDER_NAMES {
            capped = true;
            break;
        }
        // A link to a folder counts as a folder, as the index has it. Only a link is looked
        // up: the type comes with the name, and a stat for each of 100,000 entries is slow
        // on Android's shared storage.
        let is_dir = match e.file_type() {
            Ok(t) => t.is_dir() || (t.is_symlink() && e.path().is_dir()),
            Err(_) => e.path().is_dir(),
        };
        let name = e.file_name().to_string_lossy().into_owned();
        names.push((is_dir, name, e));
    }
    if names.is_empty() {
        return (Body::Note("Empty folder".into()), false);
    }
    names.sort_by_cached_key(|(d, n, _)| (!d, n.to_lowercase()));
    let total = names.len();
    let entries = names
        .iter()
        .take(ask.depth)
        .map(|(is_dir, name, e)| {
            let meta = e.metadata().ok();
            let modified = meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64);
            Entry {
                path: crate::data::shown(name).into_owned(),
                dir: *is_dir,
                size: match meta {
                    Some(m) if !is_dir => crate::data::size(m.len()),
                    _ => String::new(),
                },
                modified,
                file: Some(e.path()),
            }
        })
        .collect();
    (
        Body::Listing {
            entries,
            total: (!capped).then_some(total),
        },
        total > ask.depth && ask.depth < MAX_DEPTH,
    )
}

/// A binary file nobody decodes: its facts alone where a person knows what it is (a song, a
/// program, an installer, a disk image), else its bytes.
fn binary(ask: &Ask) -> Loaded {
    use engine::SpaceKind::{self, Apps, Archives, Media};
    let ext = ask.path.extension().unwrap_or_default();
    let ext = ext.to_string_lossy().to_ascii_lowercase();
    match SpaceKind::of(ext.as_bytes()) {
        Media | Apps | Archives => NOTHING,
        _ => hex(ask),
    }
}

/// A window of a file's bytes in hex, a line of depth. Any size scrolls: a window is one seek.
fn hex(ask: &Ask) -> Loaded {
    let w = match dizzy_preview::hex::read(&ask.path, ask.from as u64, ask.depth) {
        Ok(w) if w.file_len > 0 => w,
        _ => return NOTHING,
    };
    let lines: Vec<Vec<Run>> = w.lines().map(|l| textfile::plain_line(&l)).collect();
    let body = Lines {
        total: usize::try_from(w.total_lines()).unwrap_or(usize::MAX),
        start: (w.offset / dizzy_preview::hex::PER_LINE as u64) as usize,
        widest: lines
            .first()
            .map_or(0, |l| l.iter().map(|r| r.text.chars().count()).sum()),
        lines,
        capped: false,
        grey: false,
        hex: true,
    };
    (Body::Lines(Arc::new(body)), false)
}

/// The start of a text file: enough bytes for `depth` lines (16 KB, then more as more is
/// asked), and whether the file goes on. Nothing for a binary file or anything but a regular
/// file (a FIFO would block the thread for good).
pub fn read_text(path: &Path, depth: usize) -> Option<(String, bool)> {
    if !std::fs::metadata(path).ok()?.is_file() {
        return None;
    }
    let want = ((depth as u64) * 160).clamp(16 * 1024, MAX_BYTES);
    let mut buf = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(want + 1)
        .read_to_end(&mut buf)
        .ok()?;
    let cut = buf.len() as u64 > want;
    buf.truncate(want as usize);
    let decoded = filetext::decode(&buf, filetext::legacy(), usize::MAX).ok()?;
    let mut text = decoded.text.into_owned();
    // A cut may split the last character or line; drop that line.
    if cut {
        if let Some(end) = text.rfind('\n') {
            text.truncate(end + 1);
        }
    }
    Some((text, cut))
}
