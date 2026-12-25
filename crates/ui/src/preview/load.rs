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
        loop {
            let (body, more) = self.shown(ask, seek)?;
            let at = seek.then(|| first_match(&body, &ask.find)).flatten();
            // The kinds that are read from their start: on until it comes, or to the end.
            let on = seek && at.is_none() && more && ask.depth < MAX_DEPTH;
            if !on || self.moved_on(ask) {
                return Some((body, more, at));
            }
            *ask = ask.deeper();
        }
    }

    /// With `seek`, the kinds that need not be read from their start go to the first match.
    fn shown(&self, ask: &mut Ask, seek: bool) -> Option<Loaded> {
        let kind = ask.kind();
        if kind != Kind::Folder
            && std::fs::metadata(&ask.path).is_ok_and(|m| m.is_file() && m.len() == 0)
        {
            return Some(note("Empty file"));
        }
        Some(match kind {
            Kind::Text | Kind::Code => self.text(ask, seek)?,
            // These decoders run in the window's process, where nothing stops one that never
            // ends or fills the memory.
            Kind::Pdf | Kind::Doc(_) | Kind::Workbook if (self.broke)(&ask.path) => {
                note("Not previewed: a search inside this file failed on it")
            }
            // Read as text once, as it nests too deep further down, it stays text: the start
            // alone, asked for again while scrolling, may not.
            Kind::Markdown if self.has_text(ask) => self.text(ask, seek)?,
            Kind::Markdown => match markdown(ask) {
                Some(shown) => shown,
                None => self.text(ask, seek)?,
            },
            Kind::Picture => picture(ask, &|| self.moved_on(ask))?,
            Kind::Workbook => {
                if seek {
                    self.find_sheet(ask);
                }
                decoded(workbook(ask))
            }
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
    let top = |row| At { row, part: 0.0 };
    match body {
        Body::Lines(l) => {
            let mut text = String::new();
            for line in &l.lines {
                text.extend(line.iter().map(|r| r.text.as_str()));
                text.push('\n');
            }
            let before = &text[..find.first(&text)?];
            Some(top(
                l.start + memchr::memchr_iter(b'\n', before.as_bytes()).count()
            ))
        }
        Body::Doc(blocks) => blocks.iter().enumerate().find_map(|(row, b)| {
            let text: String = b.runs.iter().map(|r| r.text.as_str()).collect();
            let part = find.first(&text)? as f32 / text.len() as f32;
            Some(At { row, part })
        }),
        Body::Markdown(md) => {
            let items = md.items.lock().unwrap_or_else(PoisonError::into_inner);
            crate::view::first_in_markdown(&items, find)
        }
        Body::Sheet(s) => {
            let cells = s.drawn.cells.iter();
            cells
                .enumerate()
                .find_map(|(i, c)| find.first(&c.text).map(|_| top(i)))
        }
        Body::Pages(p) => p.drawn.iter().find_map(|p| {
            let marks = p.marks.iter().map(|m| m.y);
            let part = marks.min_by(f32::total_cmp)?;
            Some(At { row: p.index, part })
        }),
        _ => None,
    }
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
    fn text(&self, ask: &mut Ask, seek: bool) -> Option<Loaded> {
        match self.lines(ask, seek) {
            Ok(lines) => Some(lines),
            Err(NoLines::NotText) => Some(binary(ask)),
            Err(NoLines::Stopped) => None,
        }
    }

    /// A text file's window of lines; with `seek` the one around the first match.
    fn lines(&self, ask: &mut Ask, seek: bool) -> Result<Loaded, NoLines> {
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
            let stopped = || self.moved_on(ask);
            let line = file.index.first(&ask.path, &ask.find, stopped)?;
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
fn markdown(ask: &Ask) -> Option<Loaded> {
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
            let cell = g.cells.iter().find(|c| ask.find.first(&c.text).is_some())?;
            Some((g.sheet, cell.row as usize))
        };
        let others = || {
            (0..sheets)
                .filter(|&tab| tab != shown)
                .take_while(|_| began.elapsed() < SEEK_FOR && !self.moved_on(ask))
                .find_map(|tab| row(&read(Some(tab))?))
        };
        if let Some((sheet, row)) = row(&first).or_else(others) {
            ask.part = (sheet != shown).then_some(sheet).or(ask.part);
            while ask.depth <= row && ask.depth < MAX_DEPTH {
                *ask = ask.deeper();
            }
        }
    }

    /// The pages `ask` is for, and those drawn before that are near them. Nothing when the
    /// selection moves on while they are drawn.
    fn pdf(&self, ask: &mut Ask, seek: bool) -> dizzy_preview::Result<Option<Loaded>> {
        let doc = dizzy_preview::pdf::Document::open(&ask.path)?;
        let total = doc.pages();
        if seek {
            let began = Instant::now();
            let found = (0..total)
                .take_while(|_| began.elapsed() < SEEK_FOR && !self.moved_on(ask))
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
        let mut ends = Vec::with_capacity(total);
        let mut end = 0.0;
        for i in 0..total {
            let high = doc.page_size(i).map_or(1.0, |(w, h)| h / w);
            end += if high.is_finite() {
                high.clamp(0.01, 1000.0)
            } else {
                1.0
            };
            ends.push(end);
        }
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
        let same_words = before.is_some_and(|b| b.ask.find == ask.find);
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
                    marks: marks(&doc, i, &ask.find),
                },
                // A page that fails stays blank; the first one failing is an error.
                Err(e) if i == 0 => return Err(e),
                Err(_) => Page {
                    index: i,
                    width: 0,
                    height: 0,
                    image: None,
                    marks: Arc::default(),
                },
            };
            drawn.push(page);
        }
        if !same_words {
            for page in drawn.iter_mut().chain(&mut had) {
                page.marks = marks(&doc, page.index, &ask.find);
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
        let pages = Pages {
            ends: ends.into(),
            drawn,
        };
        Ok(Some((Body::Pages(pages), false)))
    }
}

/// Where on page `i` the words are.
fn marks(doc: &dizzy_preview::pdf::Document, i: usize, find: &Find) -> Arc<[iced::Rectangle]> {
    if find.is_empty() {
        return Arc::default();
    }
    let Ok(page) = doc.text(i) else {
        return Arc::default();
    };
    let found = find.all(&page.text).into_iter();
    let spots = found.flat_map(|(from, to)| page.spots(from, to));
    let mark = |s: dizzy_preview::pdf::Spot| iced::Rectangle {
        x: s.x,
        y: s.y,
        width: s.width,
        height: s.height,
    };
    spots.map(mark).collect()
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
                            "  │  "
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
            modified: match e.modified {
                Some(When::Unix(t)) => crate::data::full_time(t),
                Some(When::Local {
                    year,
                    month,
                    day,
                    hour,
                    minute,
                }) => {
                    format!("{year}-{month:02}-{day:02} {hour:02}:{minute:02}")
                }
                None => String::new(),
            },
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
                .map(|d| crate::data::full_time(d.as_secs() as i64))
                .unwrap_or_default();
            Entry {
                path: crate::data::shown(name).into_owned(),
                dir: *is_dir,
                size: match meta {
                    Some(m) if !is_dir => crate::data::size(m.len()),
                    _ => String::new(),
                },
                modified,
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
