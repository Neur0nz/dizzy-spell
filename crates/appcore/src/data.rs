//! Turning engine rows into what a row shows: words for type, size and time,
//! and where the query matched.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chrono::{DateTime, Datelike, Local, TimeZone};
use engine::{fold_char, fold_name, FileType, Fold, Row};
use unicode_segmentation::UnicodeSegmentation;

use crate::columns::Column;

/// One result as the interface shows it. Acts on `row.path`, never on `name`.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub row: Row,
    pub kind: FileType,
    /// `row.name` as the window shows it (see `shown`). Only for showing: copying and
    /// opening use `row`.
    pub name: String,
    /// Byte ranges of `name` that matched a word of the query.
    pub hits: Vec<(usize, usize)>,
    /// `row.folder` as the window shows it (see `shown`).
    pub folder: String,
    pub type_label: String,
    pub size: String,
    /// Of a file whose text holds the words, the line of it that shows one, under the row; and
    /// the byte ranges of `quote` that matched.
    pub quote: Option<String>,
    pub quote_hits: Vec<(usize, usize)>,
    /// That line is yet to be read: an index told of the file (`engine::Handle::hit_lines`).
    /// `quote` is empty meanwhile, so that the row has its height.
    pub quote_due: bool,
    /// The copies the row stands for when copies are merged (`engine::Handle::copies`):
    /// 1 for a row with no other copy.
    pub copies: u32,
    /// A page of the system's settings (`Item::page`).
    pub page: bool,
    /// Whether the row is one of an opened group's other copies, shown under it
    /// (`results::List::open_copies`).
    pub copy: bool,
}

impl Item {
    pub fn new(row: Row, words: &[String]) -> Item {
        let kind = FileType::of(row.is_dir, row.ext.as_bytes());
        let name = shown(&row.name).into_owned();
        Item {
            kind,
            hits: hits(&name, words),
            name,
            folder: shown(&place_path(&row.folder)).into_owned(),
            // An unknown extension shows as itself, and can hold any character a name can.
            type_label: shown(&row.type_label()).into_owned(),
            // A folder shows the total of the files beneath it where the index counts it
            // (`Row::folder_total`), as Everything does, and nothing where it does not.
            size: if row.is_dir && !row.folder_total {
                String::new()
            } else {
                size(row.size)
            },
            quote: None,
            quote_hits: Vec::new(),
            quote_due: false,
            copies: 1,
            page: false,
            copy: false,
            row,
        }
    }

    /// The line read of a file that holds `words`; none where reading ended early, or the file
    /// does not hold them any more.
    pub fn quoted(&mut self, line: Option<String>, words: &[String]) {
        let line = line.unwrap_or_default();
        self.quote_hits = hits(&line, words);
        self.quote = Some(line);
        self.quote_due = false;
    }
}

/// The home folder, read once: paths under it are shown from it (`place_path`).
fn home() -> Option<&'static Path> {
    static HOME: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    HOME.get_or_init(oskit::dirs::home).as_deref()
}

/// A folder as a person reads it: "Home" for the home folder, the path inside it for a
/// folder under it ("Documents", "Pictures/2026"), and the whole path anywhere else, where
/// it starts with a root or a drive and so is never mistaken for one inside home. The full
/// path stays in the preview's folder tooltip, Copy path and the status panel.
pub fn place_path(folder: &Path) -> String {
    place_path_from(folder, home())
}

fn place_path_from(folder: &Path, home: Option<&Path>) -> String {
    let Some(home) = home.filter(|h| h.parent().is_some()) else {
        return folder.display().to_string();
    };
    match folder.strip_prefix(home) {
        Ok(rest) if rest.as_os_str().is_empty() => "Home".to_string(),
        Ok(rest) => rest.display().to_string(),
        Err(_) => folder.display().to_string(),
    }
}

impl Item {
    /// An app (`Engine::apps`): its menu folder or description where the folder would be,
    /// "App" as its type, no size or time.
    pub fn app(hit: &engine::AppHit, words: &[String]) -> Item {
        let mut item = Item::new(hit.row.clone(), words);
        item.kind = FileType::Apps;
        item.folder = shown(if hit.app.detail.is_empty() {
            "App"
        } else {
            &hit.app.detail
        })
        .into_owned();
        item.type_label = "App".into();
        item.size = String::new();
        item
    }

    /// A page of the system's settings (`Engine::pages`): what it is about, or where in them it
    /// is, where the folder would be.
    pub fn page(hit: &engine::AppHit, words: &[String]) -> Item {
        let mut item = Item::app(hit, words);
        if hit.app.detail.is_empty() {
            item.folder = "System settings".into();
        }
        item.type_label = "Setting".into();
        item.page = true;
        item
    }

    /// When it was modified, as of now: worded as it is drawn, or a row made yesterday would
    /// still say "Today". Empty for an app.
    pub fn modified(&self) -> String {
        self.dated(when)
    }

    /// `modified` for a narrow window: "09:14", "Yesterday", "10 Nov".
    pub fn short(&self) -> String {
        self.dated(when_short)
    }

    fn dated(&self, words: fn(i64) -> String) -> String {
        if self.kind == FileType::Apps {
            return String::new();
        }
        words(self.row.modified)
    }

    /// What the item has in `column`, whole; a date in its short form where `short`. Nothing
    /// where there is nothing to say: the size of a folder that is not counted, an app's dates,
    /// an attribute the index does not keep. From the row alone, never read from the disk.
    pub fn field(&self, column: Column, short: bool) -> Cow<'_, str> {
        let app = self.kind == FileType::Apps;
        let words = if short { when_short } else { when };
        let date = |at: Option<i64>| at.map(words).unwrap_or_default().into();
        match column {
            Column::Name => self.name.as_str().into(),
            Column::Folder => self.folder.as_str().into(),
            Column::Size => self.size.as_str().into(),
            Column::Modified => self.dated(words).into(),
            Column::Created => date(self.row.created),
            Column::Opened => date(self.row.accessed),
            Column::Type => self.type_label.as_str().into(),
            // The row stands for the app, not for the shortcut or `.desktop` file it has.
            Column::Extension if app => "".into(),
            Column::Extension => shown(&self.row.ext),
            Column::Owner => shown(self.row.owner.as_deref().unwrap_or_default()),
            Column::Marks => marks(self.row.flags.unwrap_or_default()).into(),
        }
    }

    /// A similar result: as `new`, with the letters of each word marked where they fall in
    /// the name, in order, at their best alignment (`engine::fuzzy`).
    pub fn similar(row: Row, words: &[String]) -> Item {
        let mut item = Item::new(row, words);
        item.hits = fuzzy_hits(&item.name, words);
        item
    }
}

/// Where the words of a query fall in `name` as subsequences: each matched letter, widened
/// to whole grapheme clusters, merged and sorted. Case and accents ignored, as in `hits`.
pub fn fuzzy_hits(name: &str, words: &[String]) -> Vec<(usize, usize)> {
    let w: Vec<&[u8]> = words.iter().map(|w| w.as_bytes()).collect();
    let out = engine::fuzzy::Pattern::new(&w, Fold::Bare).positions(name.as_bytes());
    widened(name, out)
}

/// `out` widened to whole grapheme clusters of `name`, sorted and merged.
pub fn widened(name: &str, mut out: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    if !name.is_ascii() && !out.is_empty() {
        let mut starts: Vec<usize> = name.grapheme_indices(true).map(|(i, _)| i).collect();
        starts.push(name.len());
        for (a, b) in &mut out {
            *a = starts[starts.partition_point(|&x| x <= *a) - 1];
            *b = starts[starts.partition_point(|&x| x < *b)];
        }
    }
    out.sort();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (a, b) in out {
        match merged.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => merged.push((a, b)),
        }
    }
    merged
}

/// What the window shows for a character of a file's name, a folder or a line of a file,
/// when that is not the character itself.
///
/// - Controls (C0, DEL) show as their Control Pictures, so "\n" or "\t" in a name is one
///   visible mark in its row, not a second line or a tab stop.
/// - The other paragraph separators (U+0085, U+2028, U+2029) show as visible marks. The text
///   shaper (cosmic-text 0.15) panics on a line that holds two paragraphs of different
///   direction, as "notes\u{2029}\u{5d3}.txt" does, and U+001C-U+001E, U+0085 and U+2029 each
///   start a paragraph.
/// - Explicit direction controls (embeddings, overrides, isolates, marks) show as U+FFFD, so
///   "invoice\u{202e}fdp.exe" cannot pass itself off as "invoiceexe.pdf".
///
/// One character for one, so a string keeps its length in characters.
fn shown_char(c: char) -> Option<char> {
    Some(match c {
        '\0'..='\x1f' => char::from_u32(0x2400 + c as u32)?,
        '\x7f' => '\u{2421}',
        // SYMBOL FOR NEWLINE, DOWNWARDS ARROW WITH CORNER LEFTWARDS, PILCROW.
        '\u{85}' => '\u{2424}',
        '\u{2028}' => '\u{21b5}',
        '\u{2029}' => '\u{b6}',
        // The other C1 controls draw nothing.
        '\u{80}'..='\u{9f}' => '\u{fffd}',
        c if is_direction_control(c) => '\u{fffd}',
        _ => return None,
    })
}

/// `s` as the window shows it: see `shown_char`. Every name, folder or other text that comes
/// from a file or a person goes through this before a text widget.
pub fn shown(s: &str) -> Cow<'_, str> {
    shown_but(s, |_| false)
}

/// LEFT-TO-RIGHT MARK, FIRST STRONG ISOLATE and POP DIRECTIONAL ISOLATE: the marks the window
/// adds to shown text so that right-to-left names keep their places. `shown` turns any such
/// mark that comes from a file into a visible U+FFFD first, so these are only ever ours.
pub const LRM: char = '\u{200e}';
pub const FSI: char = '\u{2068}';
pub const PDI: char = '\u{2069}';

/// Whether `c` is a right-to-left letter (Hebrew, Arabic, Syriac, Thaana, N'Ko and kin).
pub fn is_rtl(c: char) -> bool {
    matches!(c as u32,
        0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF)
}

/// Whether `s` holds a right-to-left letter.
pub fn has_rtl(s: &str) -> bool {
    s.chars().any(is_rtl)
}

/// A shown path that reads left to right, folder by folder, whatever its folders' scripts.
///
/// A separator has no direction of its own, so between two Hebrew folders it joins them into
/// one right-to-left run and they swap places. A left-to-right mark on each side of every
/// separator keeps it in the window's direction; each folder still reads in its own.
pub fn ltr_path(s: &str) -> Cow<'_, str> {
    if !has_rtl(s) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len() + 16);
    out.push(LRM);
    for c in s.chars() {
        if matches!(c, '/' | '\\' | '›') {
            out.extend([LRM, c, LRM]);
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// A shown name inside a left-to-right sentence ("מה קורה פה holds 4 items"): isolated, so it
/// neither pulls the sentence's words into its run nor turns the sentence around.
pub fn isolated(s: &str) -> Cow<'_, str> {
    if !has_rtl(s) {
        return Cow::Borrowed(s);
    }
    Cow::Owned(format!("{FSI}{s}{PDI}"))
}

/// Where the extension of a shown file name starts: the last dot, when the name has more
/// before it and 1 to 10 characters after it, none of them right to left or a space.
pub fn extension_at(name: &str) -> Option<usize> {
    let dot = name.rfind('.')?;
    let ext = &name[dot + 1..];
    let fits = dot > 0
        && !ext.is_empty()
        && ext.chars().count() <= 10
        && !ext.contains(char::is_whitespace)
        && !has_rtl(ext);
    fits.then_some(dot)
}

/// A shown file name laid out as every name in the list is: the stem reads in its own
/// direction, isolated, and the extension follows at the right end. So "שלום!.txt" shows its
/// "!" where a Hebrew reader ends the word, then ".txt". Names with no right-to-left letter
/// are left as they are.
pub fn name_shown(name: &str) -> Cow<'_, str> {
    if !has_rtl(name) {
        return Cow::Borrowed(name);
    }
    let at = extension_at(name).unwrap_or(name.len());
    Cow::Owned(format!("{LRM}{FSI}{}{PDI}{}", &name[..at], &name[at..]))
}

/// Lines of a file as the preview shows them: like `shown`, but each "\n" stays a line break.
pub fn shown_lines(s: &str) -> Cow<'_, str> {
    shown_but(s, |c| c == '\n')
}

fn shown_but(s: &str, keep: impl Fn(char) -> bool) -> Cow<'_, str> {
    let plain = |c: char| keep(c) || shown_char(c).is_none();
    if s.bytes().all(|b| (0x20..0x7f).contains(&b)) || s.chars().all(plain) {
        return Cow::Borrowed(s);
    }
    Cow::Owned(
        s.chars()
            .map(|c| {
                if keep(c) {
                    c
                } else {
                    shown_char(c).unwrap_or(c)
                }
            })
            .collect(),
    )
}

/// What a text field shows of what was typed or pasted into it: the paragraph separators that
/// do not end a line become spaces (see `shown_char` for why). The field's next edit keeps
/// that, which changes no search: they are white space to it already, or match no name.
pub fn typed(s: &str) -> Cow<'_, str> {
    let separator = |c: char| matches!(c, '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}');
    if !s.contains(separator) {
        return Cow::Borrowed(s);
    }
    Cow::Owned(s.replace(separator, " "))
}

/// Whether `c` is an explicit direction control: ARABIC LETTER MARK, the left-to-right and
/// right-to-left marks, the embeddings and overrides (U+202A-U+202E) and the isolates
/// (U+2066-U+2069). They draw nothing and only steer how text around them is ordered.
pub fn is_direction_control(c: char) -> bool {
    matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// A query as typed or pasted, without its direction controls (see `is_direction_control`).
///
/// Text copied from a right-to-left page, a chat or a file manager often carries them around
/// or inside its words ("\u{200f}שלום", "ext:\u{200e}pdf"). They are invisible, and a word
/// holding one matches no name and is no filter. They leave the field's text itself, not only
/// the words searched: the field then shows what is searched (an RLM first would also turn
/// the field right to left), Backspace never stops on a character that cannot be seen, and
/// filters, readings on the other layout, highlights and saved filters all read the same
/// text. A name that holds one (it shows as U+FFFD) is still found by the words on either
/// side of it. Zero-width joiners and non-joiners stay: they belong to words in Persian and
/// Indic scripts.
pub fn without_direction_controls(s: &str) -> Cow<'_, str> {
    if !s.contains(is_direction_control) {
        return Cow::Borrowed(s);
    }
    Cow::Owned(s.replace(is_direction_control, ""))
}

/// The texts the query looks for in names (`Query::name_texts`), for highlighting; none while
/// it cannot be read.
pub fn words(query: &str) -> Vec<String> {
    engine::parse(query, 0).map_or(Vec::new(), |q| q.name_texts())
}

/// The words of the query as they were typed, lowercased, without its filters: what the usage
/// history keeps of a search, so that it can be offered again. Of a path word (`docs/report`)
/// only the last part.
pub fn typed_words(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .filter(|w| !w.starts_with('!') && !w.contains(':') && !w.starts_with("*."))
        .map(|w| {
            let name = w.rsplit(engine::is_separator).next().unwrap_or_default();
            name.trim_matches('"').to_ascii_lowercase()
        })
        .filter(|w| !w.is_empty() && !w.starts_with("*."))
        .collect()
}

/// First occurrence of each word, case and accents ignored, widened to whole grapheme clusters
/// (a match that ends before a vowel sign or an accent takes it in), merged and sorted.
/// Accents are ignored even when the search counts them: the name matched, and the highlight
/// only shows where.
pub fn hits(name: &str, words: &[String]) -> Vec<(usize, usize)> {
    // The name folded, and for each folded byte the character of the name it came from.
    let mut folded: Vec<u8> = Vec::with_capacity(name.len());
    let mut from: Vec<(usize, usize)> = Vec::with_capacity(name.len());
    for (i, c) in name.char_indices() {
        if let Some(f) = fold_char(c, Fold::Bare) {
            for &b in f.encode_utf8(&mut [0; 4]).as_bytes() {
                folded.push(b);
                from.push((i, i + c.len_utf8()));
            }
        }
    }
    let out: Vec<(usize, usize)> = words
        .iter()
        .filter_map(|w| {
            let w = fold_name(w.as_bytes(), Fold::Bare);
            if w.is_empty() || w.len() > folded.len() {
                return None;
            }
            // A folded word is UTF-8, so it can only match from the start of a character.
            let a = folded.windows(w.len()).position(|x| x == w.as_slice())?;
            Some((from[a].0, from[a + w.len() - 1].1))
        })
        .collect();
    widened(name, out)
}

pub fn size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut u = 1;
    // By how it reads once rounded: "1.0 MB" rather than "1024 KB", "10 KB" than "10.0 KB".
    while v >= 1023.5 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if v < 9.95 {
        format!("{v:.1} {}", UNITS[u])
    } else {
        format!("{v:.0} {}", UNITS[u])
    }
}

/// `unix` in the local time zone.
///
/// Every row in view words its time in every view of the window, and on Windows `Local` asks
/// the system for the zone's rules each time. So a time asked for is kept for up to a second,
/// which is how long `Local` on Unix goes without looking whether the zone changed.
fn local(unix: i64) -> Option<DateTime<Local>> {
    type Seen = HashMap<i64, Option<DateTime<Local>>>;
    /// More rows than show at a time, and what is around them.
    const MOST: usize = 512;
    thread_local! {
        static SEEN: RefCell<Option<(Instant, Seen)>> = const { RefCell::new(None) };
    }
    SEEN.with_borrow_mut(|seen| {
        let fresh = seen
            .as_ref()
            .is_some_and(|(at, s)| at.elapsed() < Duration::from_secs(1) && s.len() < MOST);
        if !fresh {
            *seen = None;
        }
        let (_, times) = seen.get_or_insert_with(|| (Instant::now(), Seen::new()));
        *times
            .entry(unix)
            .or_insert_with(|| Local.timestamp_opt(unix, 0).single())
    })
}

/// "Today 09:14", "Yesterday 17:03", "10 Nov 14:31", "3 Mar 2025".
pub fn when(unix: i64) -> String {
    worded(unix, when_at)
}

/// `unix` in the words `words(t, now)` has for it.
fn worded(unix: i64, words: fn(DateTime<Local>, DateTime<Local>) -> String) -> String {
    match (local(unix), local(oskit::now())) {
        (Some(t), Some(now)) => words(t, now),
        _ => String::new(),
    }
}

fn when_at(t: DateTime<Local>, now: DateTime<Local>) -> String {
    let days = now
        .date_naive()
        .signed_duration_since(t.date_naive())
        .num_days();
    match days {
        0 => t.format("Today %H:%M").to_string(),
        1 => t.format("Yesterday %H:%M").to_string(),
        _ if t.year() == now.year() && days > 0 => t.format("%-d %b %H:%M").to_string(),
        _ => t.format("%-d %b %Y").to_string(),
    }
}

/// "09:14", "Yesterday", "10 Nov", "3 Mar 2025".
pub fn when_short(unix: i64) -> String {
    worded(unix, when_short_at)
}

fn when_short_at(t: DateTime<Local>, now: DateTime<Local>) -> String {
    let days = now
        .date_naive()
        .signed_duration_since(t.date_naive())
        .num_days();
    match days {
        0 => t.format("%H:%M").to_string(),
        1 => "Yesterday".into(),
        _ if t.year() == now.year() && days > 0 => t.format("%-d %b").to_string(),
        _ => t.format("%-d %b %Y").to_string(),
    }
}

/// The optional attributes a row carries, as the preview's facts: only those the index keeps
/// (and, for the created time, that the file system has).
pub fn attr_facts(row: &Row) -> Vec<(&'static str, String)> {
    let mut v = Vec::new();
    if let Some(t) = row.created {
        v.push(("Created", full_time(t)));
    }
    if let Some(t) = row.accessed {
        v.push(("Opened", full_time(t)));
    }
    if let Some(o) = &row.owner {
        v.push(("Owner", o.clone()));
    }
    if let Some(f) = row.flags {
        let marks = marks(f);
        v.push((
            "Marks",
            if marks.is_empty() {
                "None".to_string()
            } else {
                marks
            },
        ));
    }
    v
}

/// The marks among `flags` (`Row::flags`) in words: "Hidden, Read-only". Empty for none.
fn marks(flags: u8) -> String {
    let words = [
        (engine::Flags::HIDDEN, "Hidden"),
        (engine::Flags::READONLY, "Read-only"),
        (engine::Flags::SYSTEM, "System"),
    ];
    let set = words.into_iter().filter(|&(bit, _)| flags & bit != 0);
    set.map(|(_, word)| word).collect::<Vec<_>>().join(", ")
}

pub fn full_time(unix: i64) -> String {
    Local
        .timestamp_opt(unix, 0)
        .single()
        .map(|t| t.format("%-d %b %Y %H:%M").to_string())
        .unwrap_or_default()
}

/// A date and time of this place's clock, which names no zone (an archive's), in Unix seconds. The
/// earlier of two where the clock was put back, and none where it was put on.
pub fn unix_here(year: i32, [month, day, hour, minute]: [u8; 4]) -> Option<i64> {
    let [month, day, hour, minute] = [month, day, hour, minute].map(u32::from);
    Local
        .with_ymd_and_hms(year, month, day, hour, minute, 0)
        .earliest()
        .map(|t| t.timestamp())
}

/// An entry as a result row, as it is on the disk now (the first view's entries come from the
/// history, not the index); `None` when it is gone or cannot be read.
pub fn row_on_disk(path: &Path) -> Option<Row> {
    let meta = std::fs::metadata(path).ok()?;
    let secs = |t: std::io::Result<std::time::SystemTime>| {
        t.ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
    };
    let is_dir = meta.is_dir();
    Some(Row {
        size: if is_dir { 0 } else { meta.len() },
        modified: secs(meta.modified()).unwrap_or(0),
        created: secs(meta.created()),
        ..row_of(path, is_dir)
    })
}

/// A row of what is at `path`, with only what the path says of it: enough to act on.
pub fn row_of(path: &Path, is_dir: bool) -> Row {
    Row {
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string()),
        folder: path.parent().map(Path::to_path_buf).unwrap_or_default(),
        path: path.to_path_buf(),
        is_dir,
        size: 0,
        folder_total: false,
        modified: 0,
        ext: if is_dir {
            String::new()
        } else {
            path.extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default()
        },
        created: None,
        accessed: None,
        owner: None,
        flags: None,
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_time_with_no_zone_is_this_places() {
        let at = unix_here(2023, [11, 14, 9, 5]).unwrap();
        assert_eq!(full_time(at), "14 Nov 2023 09:05");
        assert_eq!(unix_here(2023, [2, 30, 9, 5]), None);
        assert_eq!(unix_here(1980, [0, 0, 0, 0]), None);
    }

    #[test]
    fn folders_under_home_show_from_home() {
        let home = Path::new("/home/ada");
        let show = |p: &str| place_path_from(Path::new(p), Some(home));
        assert_eq!(show("/home/ada"), "Home");
        assert_eq!(show("/home/ada/Documents"), "Documents");
        assert_eq!(show("/home/ada/Pictures/2026"), "Pictures/2026");
        // A sibling whose name starts the same is not inside home.
        assert_eq!(show("/home/adam/x"), "/home/adam/x");
        assert_eq!(show("/mnt/media"), "/mnt/media");
        // A home at the root would make every path look relative.
        assert_eq!(
            place_path_from(Path::new("/etc"), Some(Path::new("/"))),
            "/etc"
        );
        assert_eq!(place_path_from(Path::new("/etc"), None), "/etc");
    }
    use super::*;

    #[test]
    fn the_preview_shows_only_the_attributes_kept() {
        let mut row = Row {
            name: "a".into(),
            folder: "/".into(),
            path: "/a".into(),
            is_dir: false,
            size: 1,
            folder_total: false,
            modified: 0,
            ext: String::new(),
            created: None,
            accessed: None,
            owner: None,
            flags: None,
        };
        assert!(attr_facts(&row).is_empty());
        row.owner = Some("ada".into());
        row.flags = Some(engine::Flags::HIDDEN | engine::Flags::SYSTEM);
        assert_eq!(
            attr_facts(&row),
            vec![
                ("Owner", "ada".to_string()),
                ("Marks", "Hidden, System".to_string())
            ]
        );
        row.flags = Some(0);
        row.created = Some(0);
        let facts = attr_facts(&row);
        assert_eq!(facts[0].0, "Created");
        assert_eq!(facts[2], ("Marks", "None".to_string()));
    }

    /// Every column has its words from the row, in one place for the list and the preview; an
    /// extension can hold any character a name can, so it is made fit to show.
    #[test]
    fn a_field_says_what_the_row_has_and_nothing_where_it_has_nothing() {
        let row = Row {
            name: "Report.X\u{2029}Y".into(),
            folder: "/srv".into(),
            path: "/srv/Report.X\u{2029}Y".into(),
            is_dir: false,
            size: 2048,
            folder_total: false,
            modified: 1_000_000_000,
            ext: "x\u{2029}y".into(),
            created: None,
            accessed: Some(1_000_000_000),
            owner: Some("ada".into()),
            flags: Some(engine::Flags::HIDDEN | engine::Flags::READONLY),
        };
        let item = Item::new(row, &[]);
        for (column, words) in [
            (Column::Name, "Report.X\u{b6}Y"),
            (Column::Folder, "/srv"),
            (Column::Size, "2.0 KB"),
            (Column::Type, "X\u{b6}Y"),
            (Column::Extension, "x\u{b6}y"),
            (Column::Created, ""),
            (Column::Owner, "ada"),
            (Column::Marks, "Hidden, Read-only"),
        ] {
            assert_eq!(item.field(column, false), words, "{column:?}");
        }
        assert_eq!(item.field(Column::Opened, false), when(1_000_000_000));
        assert_eq!(item.field(Column::Modified, false), item.modified());
        // Of an app there is a name, what it is and where it is in the menu.
        let app = Item {
            kind: FileType::Apps,
            ..item
        };
        assert_eq!(app.field(Column::Modified, true), "");
        assert_eq!(app.field(Column::Extension, true), "");
    }

    #[test]
    fn highlights_ignore_case_and_accents() {
        assert_eq!(hits("École.txt", &words("ecole")), vec![(0, 6)]);
        assert_eq!(hits("RÉSUMÉ.pdf", &words("résumé")), vec![(0, 8)]);
        assert_eq!(hits("Привет мир", &words("ПРИВЕТ")), vec![(0, 12)]);
        assert_eq!(hits("plain", &words("é")), vec![]);
        // A path word highlights its name part.
        assert_eq!(words("docs/Report x/ y/*.pdf"), ["report"]);
        assert_eq!(hits("my report.txt", &words("docs/report")), vec![(3, 9)]);
    }

    #[test]
    fn every_text_a_name_is_searched_for_is_marked() {
        for (query, name, marked) in [
            ("draft|final", "the final.txt", vec![(4, 9)]),
            ("<annual report>", "report annual", vec![(0, 6), (7, 13)]),
            ("\"annual report\"", "my annual report", vec![(3, 16)]),
            ("case:Report", "my Report", vec![(3, 9)]),
            ("startwith:rep", "report", vec![(0, 3)]),
            ("!<draft|old> final", "final draft", vec![(0, 5)]),
            ("!case:Old new", "Old new", vec![(4, 7)]),
            ("re*rt size:>1kb ext:txt", "report.txt", vec![]),
            ("path:docs", "docs.txt", vec![]),
            ("regex:^a", "a.txt", vec![]),
        ] {
            assert_eq!(hits(name, &words(query)), marked, "{query}");
        }
    }

    #[test]
    fn hits_merge_and_ignore_case() {
        let w = words("Con fig ext:rs !x");
        assert_eq!(w, vec!["con", "fig"]);
        assert_eq!(hits("tsConfig.json", &w), vec![(2, 8)]);
        assert_eq!(hits("plain", &w), vec![]);
    }

    #[test]
    fn similar_rows_mark_the_letters_in_order() {
        let w = words("rprt");
        assert_eq!(fuzzy_hits("Report.txt", &w), vec![(0, 1), (2, 3), (4, 6)]);
        // The best alignment, not the first: a prefix, then a run.
        let w = words("cnfg");
        assert_eq!(
            fuzzy_hits("cafe_Config", &w),
            vec![(0, 1), (7, 9), (10, 11)]
        );
        // Accents are ignored, and a mark takes its whole cluster.
        let w = words("rsm");
        assert_eq!(
            fuzzy_hits("re\u{301}sume\u{301}", &w),
            vec![(0, 1), (4, 5), (6, 7)]
        );
    }

    #[test]
    fn shown_makes_controls_and_separators_visible() {
        assert!(matches!(shown("plain.txt"), Cow::Borrowed(_)));
        assert!(matches!(shown("דוח-רבעוני.pdf"), Cow::Borrowed(_)));
        assert_eq!(
            shown("report\nfinal\t.txt"),
            "report\u{240a}final\u{2409}.txt"
        );
        assert_eq!(shown("a\x7fb\x1dc"), "a\u{2421}b\u{241d}c");
        assert_eq!(shown("notes\u{2029}דוח.txt"), "notes\u{b6}דוח.txt");
        assert_eq!(shown("a\u{85}b\u{2028}c"), "a\u{2424}b\u{21b5}c");
        assert_eq!(shown("invoice\u{202e}fdp.exe"), "invoice\u{fffd}fdp.exe");
        for c in [
            '\u{200e}', '\u{200f}', '\u{61c}', '\u{202a}', '\u{2066}', '\u{2069}',
        ] {
            assert_eq!(shown(&format!("a{c}b")), "a\u{fffd}b", "{:x}", c as u32);
        }
        // One character for one.
        let odd = "x\u{1}\u{9f}\u{2029}\u{202d}y";
        assert_eq!(shown(odd).chars().count(), odd.chars().count());
        // The preview keeps its line breaks.
        assert_eq!(
            shown_lines("one\u{1e}a\ntwo\r"),
            "one\u{241e}a\ntwo\u{240d}"
        );
        assert_eq!(typed("a\u{2029}b\u{1c}c\nd"), "a b c\nd");
    }

    #[test]
    fn a_query_loses_its_direction_controls_and_keeps_its_joiners() {
        assert!(matches!(
            without_direction_controls("report שלום.pdf"),
            Cow::Borrowed(_)
        ));
        for c in [
            '\u{61c}', '\u{200e}', '\u{200f}', '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}',
            '\u{202e}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
        ] {
            assert!(is_direction_control(c), "{:x}", c as u32);
            assert_eq!(
                without_direction_controls(&format!("{c}שלום{c}.pdf ext:{c}pdf{c}")),
                "שלום.pdf ext:pdf",
                "{:x}",
                c as u32
            );
        }
        // The neighbours that are not direction controls stay.
        for c in [
            '\u{200b}', '\u{200c}', '\u{200d}', '\u{2029}', '\u{2065}', '\u{206a}',
        ] {
            assert!(!is_direction_control(c), "{:x}", c as u32);
        }
        assert_eq!(
            without_direction_controls("می\u{200c}خواهم"),
            "می\u{200c}خواهم"
        );
    }

    #[test]
    fn a_folder_shows_its_total_only_where_the_index_counts_it() {
        let mut row = Row {
            name: "photos".into(),
            folder: "/home".into(),
            path: "/home/photos".into(),
            is_dir: true,
            size: 3 << 30,
            folder_total: true,
            modified: 0,
            ext: String::new(),
            created: None,
            accessed: None,
            owner: None,
            flags: None,
        };
        assert_eq!(Item::new(row.clone(), &[]).size, "3.0 GB");
        row.size = 0;
        assert_eq!(Item::new(row.clone(), &[]).size, "0 B");
        row.folder_total = false;
        assert_eq!(Item::new(row, &[]).size, "");
    }

    #[test]
    fn an_item_shows_and_marks_its_shown_name() {
        let row = Row {
            name: "a\u{2029}report.txt".into(),
            folder: "/home/ada/x\ny".into(),
            path: "/home/ada/x\ny/a\u{2029}report.txt".into(),
            is_dir: false,
            size: 1,
            folder_total: false,
            modified: 0,
            ext: "txt".into(),
            created: None,
            accessed: None,
            owner: None,
            flags: None,
        };
        let it = Item::new(row, &words("report"));
        assert_eq!(it.name, "a\u{b6}report.txt");
        assert_eq!(&it.name[it.hits[0].0..it.hits[0].1], "report");
        assert_eq!(it.folder, "/home/ada/x\u{240a}y");
        // Acting on the file uses the real path.
        assert_eq!(it.row.name, "a\u{2029}report.txt");
        // An extension past a separator shows the same way.
        let row = Row {
            name: "x.\u{5d3}\u{2029}y".into(),
            folder: "/".into(),
            path: "/x.\u{5d3}\u{2029}y".into(),
            is_dir: false,
            size: 1,
            folder_total: false,
            modified: 0,
            ext: "\u{5d3}\u{2029}y".into(),
            created: None,
            accessed: None,
            owner: None,
            flags: None,
        };
        assert_eq!(Item::new(row, &[]).type_label, "\u{5d3}\u{b6}Y");
    }

    #[test]
    fn hits_take_in_whole_clusters() {
        // "कित" ends before the vowel sign of "ता"; "e" before a combining acute.
        let n = "\u{915}\u{93f}\u{924}\u{93e}\u{92c}.pdf";
        let w = vec!["\u{915}\u{93f}\u{924}".to_string()];
        assert_eq!(hits(n, &w), vec![(0, 12)]);
        assert_eq!(hits("cafe\u{301}-menu.txt", &words("cafe")), vec![(0, 6)]);
        assert_eq!(hits("cafe-menu.txt", &words("cafe")), vec![(0, 4)]);
    }

    #[test]
    fn sizes() {
        assert_eq!(size(702), "702 B");
        assert_eq!(size(1229), "1.2 KB");
        assert_eq!(size(14_540), "14 KB");
        assert_eq!(size(1023), "1023 B");
        assert_eq!(size(1024), "1.0 KB");
        assert_eq!(size(10_180), "9.9 KB");
        assert_eq!(size(10_230), "10 KB");
        assert_eq!(size(1_048_000), "1023 KB");
        assert_eq!(size(1_048_300), "1.0 MB");
        assert_eq!(size(1_048_575), "1.0 MB");
    }

    #[test]
    fn a_time_kept_for_a_moment_reads_as_one_looked_up() {
        let now = oskit::now();
        let times = [0, 1, -1, i64::MIN, i64::MAX, now, now + 86_400]
            .into_iter()
            .chain((0..1_500).map(|i| now - i * i * 1_000));
        for unix in times {
            let t = Local.timestamp_opt(unix, 0).single();
            // Asked twice: the second is from what is kept.
            for _ in 0..2 {
                assert_eq!(local(unix), t);
                assert_eq!(local(unix).map(|t| *t.offset()), t.map(|t| *t.offset()));
                // (On a day's last second the two could read another day.)
                let (before, words) = (Local::now(), when(unix));
                if before.date_naive() == Local::now().date_naive() {
                    let looked_up = t.map(|t| when_at(t, before)).unwrap_or_default();
                    assert_eq!(words, looked_up, "{unix}");
                }
            }
        }
    }

    #[test]
    fn relative_days() {
        let now = Local.with_ymd_and_hms(2026, 12, 4, 10, 0, 0).unwrap();
        let t = |d, h| Local.with_ymd_and_hms(2026, 12, d, h, 5, 0).unwrap();
        assert_eq!(when_at(t(4, 9), now), "Today 09:05");
        assert_eq!(when_at(t(3, 17), now), "Yesterday 17:05");
        assert_eq!(when_at(t(1, 8), now), "1 Dec 08:05");
        let old = Local.with_ymd_and_hms(2025, 3, 3, 8, 0, 0).unwrap();
        assert_eq!(when_at(old, now), "3 Mar 2025");
        assert_eq!(when_short_at(t(4, 9), now), "09:05");
        assert_eq!(when_short_at(t(3, 17), now), "Yesterday");
        assert_eq!(when_short_at(t(1, 8), now), "1 Dec");
        assert_eq!(when_short_at(old, now), "3 Mar 2025");
    }
}
