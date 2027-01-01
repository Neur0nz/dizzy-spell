//! What the window remembers between runs: saved filters and recently opened entries, as
//! plain text files in the user's settings folder, one entry a line, fields split by tabs. A
//! missing file is never an error: the window starts with the defaults. One that is there but
//! cannot be read is never written over.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use crate::columns::Table;
use crate::filters::{self, Filter};
use crate::inside::Chosen;
use crate::themes::Look;

/// A saved filter: a name, the query it stands for in the query language (`type:code dm:7d`),
/// so anything that can be typed can be saved, and the folder searched in.
///
/// The folder is a field of its own, never `in:"…"` in the query: the query language has no
/// way to write a `"` inside quotes. Files written before it had its own field hold it in the
/// query; applying a saved filter takes it out of there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    pub name: String,
    pub query: String,
    pub folder: Option<PathBuf>,
}

impl Saved {
    /// A saved filter in words: "type Code · modified last 7 days · in /x/y z · “report”". The
    /// words are read as the engine reads them, a quoted phrase as one.
    pub fn described(&self) -> String {
        let (mut tokens, mut rest) = (Vec::new(), Vec::new());
        for w in filters::words(&self.query) {
            match Filter::parse(w) {
                Some(f) => tokens.push(format!("{} {}", f.kind.label(), f.value())),
                None => {
                    let w = w.replace('"', "");
                    match w.get(..3) {
                        Some(h) if h.eq_ignore_ascii_case("in:") => {
                            tokens.push(format!("in {}", &w[3..]))
                        }
                        _ if w.is_empty() => {}
                        _ => rest.push(format!("\u{201c}{w}\u{201d}")),
                    }
                }
            }
        }
        if let Some(folder) = &self.folder {
            tokens.push(format!("in {}", folder.display()));
        }
        tokens.extend(rest);
        tokens.join(" · ")
    }
}

/// An entry used before, as the first view lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    pub path: PathBuf,
    pub at: i64,
    /// Whether it was a folder when opened, so the first view shows its icon without asking
    /// the disk.
    pub is_dir: bool,
    /// Whether it is listed as one of the last opened, below what the history suggests.
    pub latest: bool,
}

const SAVED_FILE: &str = "saved-filters.tsv";
const PREFS_FILE: &str = "prefs.tsv";
const INSIDE_FILE: &str = "inside-files.tsv";
const LEFT_FILE: &str = "not-deleted.txt";

/// The preference that names the summon hotkey, in words ("Alt+Space").
pub const PREF_HOTKEY: &str = "hotkey";
/// The same for the running programs; none unless set.
pub const PREF_PROGRAMS_HOTKEY: &str = "hotkey_processes";
/// Whether a tap of the Windows key alone summons the search too, on Windows: `on` or `off` (the
/// default).
pub const PREF_WIN_KEY: &str = "win_key";
/// The preview pane's width in pixels, as last dragged.
pub const PREF_PANE_WIDTH: &str = "pane_width";
/// Whether accents count in searches: `on` or `off` (the default).
pub const PREF_ACCENTS: &str = "match_accents";
/// Whether files with the same name and size show as one result: `on` or `off` (the
/// default).
pub const PREF_MERGE_COPIES: &str = "merge_copies";
/// Whether a clear sum is answered above the files: `on` (the default) or `off`.
pub const PREF_ANSWER_SUMS: &str = "answer_sums";
/// Whether what follows a `>` is a command for a terminal: `on` (the default) or `off`.
pub const PREF_RUN_COMMANDS: &str = "run_commands";
/// Whether the pages of the system's settings that the words name show above the files: `on` (the
/// default) or `off`.
pub const PREF_FIND_PAGES: &str = "find_settings";
/// Whether each search also runs as typed on the other keyboard layout: `on` or `off` (the
/// default).
pub const PREF_TWO_LAYOUTS: &str = "two_layouts";
/// The two keyboard layouts searched in, by the system's ids, joined by a comma.
pub const PREF_LAYOUTS: &str = "layouts";
/// Whether the bottom bar shows the app's own RAM, disk and CPU use: `on` (the default) or
/// `off`.
pub const PREF_SHOW_USAGE: &str = "show_usage";
/// The colour theme: `dark`, `light`, or `system` (the default), which follows the system's.
pub const PREF_THEME: &str = "theme";
/// The colour set (`themes::Set::id`), and the accent (`themes::Accent::id`).
pub const PREF_COLOURS: &str = "colours";
pub const PREF_ACCENT: &str = "accent_colour";
/// Whether the dark theme is on black, and whether the colours have more contrast: `on` or
/// `off` (the default).
pub const PREF_BLACK: &str = "pure_black";
pub const PREF_CONTRAST: &str = "more_contrast";
/// What the system last said of the look of apps (`themes::System::format`), for a start's
/// first window.
pub const PREF_SYSTEM_LOOK: &str = "system_look";
/// Whether the window's animations play: `on` (the default) or `off`.
pub const PREF_ANIMATIONS: &str = "animations";
/// "done" once the first-start welcome was put away.
pub const PREF_WELCOMED: &str = "welcomed";
/// The results table (`columns::Table::parse` and `format`): the columns that show, in order,
/// by their ids (`name,folder,size,modified`).
pub const PREF_TABLE_COLUMNS: &str = "table_columns";
/// Every column's width in the full window (`name:420,folder:280,...`), and in the summon one.
pub const PREF_TABLE_WIDTHS: &str = "table_widths";
pub const PREF_TABLE_WIDTHS_SUMMON: &str = "table_widths_summon";
/// The height of a result row in pixels, with a mouse.
pub const PREF_TABLE_ROW: &str = "table_row";
/// The height of a touch screen's result rows: `normal` (the default) or `large`.
pub const PREF_TABLE_TOUCH_ROW: &str = "table_touch_row";
/// The windows whose results have a header row: `full,summon` (the default), one of them, or
/// `none`.
pub const PREF_TABLE_HEADER: &str = "table_header";

/// The preferences read, each its default where the file does not say.
#[derive(Debug, Clone, PartialEq)]
pub struct Prefs {
    pub hotkey: Option<String>,
    pub programs_hotkey: Option<String>,
    pub win_key: bool,
    pub pane_width: Option<f32>,
    pub accents: bool,
    pub merge_copies: bool,
    pub answer_sums: bool,
    pub run_commands: bool,
    pub find_pages: bool,
    pub two_layouts: bool,
    pub layouts: Vec<String>,
    pub show_usage: bool,
    pub theme: Option<String>,
    pub look: Look,
    pub animations: bool,
    pub welcomed: bool,
    pub table: Table,
}

impl Prefs {
    /// A missing or unreadable file, or none (`dir`), gives the defaults. A preference set but
    /// not written yet (`keep_pref`) is in.
    pub fn load(dir: Option<&Path>) -> Prefs {
        let mut said = dir.map(load_prefs).unwrap_or_default();
        let is = |key, value: &str| said.get(key).is_some_and(|v| v == value);
        Prefs {
            win_key: is(PREF_WIN_KEY, "on"),
            accents: is(PREF_ACCENTS, "on"),
            merge_copies: is(PREF_MERGE_COPIES, "on"),
            answer_sums: !is(PREF_ANSWER_SUMS, "off"),
            run_commands: !is(PREF_RUN_COMMANDS, "off"),
            find_pages: !is(PREF_FIND_PAGES, "off"),
            two_layouts: is(PREF_TWO_LAYOUTS, "on"),
            show_usage: !is(PREF_SHOW_USAGE, "off"),
            animations: !is(PREF_ANIMATIONS, "off"),
            welcomed: said.contains_key(PREF_WELCOMED),
            pane_width: said.get(PREF_PANE_WIDTH).and_then(|v| v.parse().ok()),
            layouts: said
                .get(PREF_LAYOUTS)
                .map(|v| v.split(',').map(str::to_string).collect())
                .unwrap_or_default(),
            table: Table::parse(|key| said.get(key).map(String::as_str)),
            look: Look::parse(|key| said.get(key).cloned()),
            theme: said.remove(PREF_THEME),
            hotkey: said.remove(PREF_HOTKEY),
            programs_hotkey: said.remove(PREF_PROGRAMS_HOTKEY).filter(|w| !w.is_empty()),
        }
    }
}

/// The app's settings folder.
pub fn default_dir() -> Option<PathBuf> {
    engine::settings_dir()
}

/// The filters a first run starts with.
pub fn default_saved() -> Vec<Saved> {
    [
        ("Recent code", "type:code dm:7d"),
        ("Documents this month", "type:doc dm:30d"),
        ("Big files", "size:>100mb"),
        ("Today", "dm:today"),
    ]
    .into_iter()
    .map(|(name, query)| Saved {
        name: name.into(),
        query: query.into(),
        folder: None,
    })
    .collect()
}

/// Whether a path can be one field of a line: valid Unicode, without tabs or line breaks.
pub fn storable(path: &Path) -> bool {
    path.to_str()
        .is_some_and(|p| !p.contains(['\n', '\r', '\t']))
}

/// A name or query as one field of a line: tabs and line breaks become spaces.
fn field(s: &str) -> String {
    s.chars()
        .map(|c| {
            if matches!(c, '\t' | '\n' | '\r') {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .to_string()
}

/// The saved filters: the defaults when there is no file yet. A file that is there but cannot
/// be read is an error, so that nothing writes over it.
///
/// A line is `name TAB query`, then `TAB folder` when there is one.
pub fn load_saved(dir: &Path) -> std::io::Result<Vec<Saved>> {
    let text = match std::fs::read_to_string(dir.join(SAVED_FILE)) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(default_saved()),
        Err(e) => return Err(e),
    };
    Ok(text
        .lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let (name, query) = (f.next()?, f.next()?);
            Some(Saved {
                name: name.to_string(),
                query: query.to_string(),
                folder: f.next().filter(|p| !p.is_empty()).map(PathBuf::from),
            })
        })
        .filter(|s| !s.name.is_empty())
        .collect())
}

/// Write the saved filters. A folder that is not `storable` is left out; `put` keeps such a
/// folder from being saved.
pub fn store_saved(dir: &Path, saved: &[Saved]) -> std::io::Result<()> {
    let mut text = String::new();
    for s in saved {
        text.push_str(&format!("{}\t{}", field(&s.name), field(&s.query)));
        if let Some(p) = s.folder.as_deref().filter(|p| storable(p)) {
            text.push_str(&format!("\t{}", p.display()));
        }
        text.push('\n');
    }
    write_whole(&dir.join(SAVED_FILE), text.as_bytes())
}

/// Where those folders are kept for the settings folder `dir`: in it, but for a portable copy's.
/// They are one computer's folders, as the places are, so they are beside its index.
fn inside_file(dir: &Path) -> PathBuf {
    let own = oskit::dirs::app_data()
        .filter(|_| oskit::dirs::portable().is_some() && default_dir().as_deref() == Some(dir));
    own.as_deref().unwrap_or(dir).join(INSIDE_FILE)
}

/// The folders whose files are kept ready to search inside; none when there is no file yet. A
/// file that is there but cannot be read is an error, so that nothing writes over it.
pub fn load_inside(dir: &Path) -> std::io::Result<Chosen> {
    match std::fs::read_to_string(inside_file(dir)) {
        Ok(text) => Ok(Chosen::from_text(&text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Chosen::default()),
        Err(e) => Err(e),
    }
}

pub fn store_inside(dir: &Path, chosen: &Chosen) -> std::io::Result<()> {
    write_whole(&inside_file(dir), chosen.to_text().as_bytes())
}

/// Add or replace (by name, ignoring case) a saved filter, keeping the others in order.
/// Refuses (returns false) a folder that cannot be written as a field.
pub fn put(saved: &mut Vec<Saved>, name: &str, query: &str, folder: Option<&Path>) -> bool {
    if folder.is_some_and(|p| !storable(p)) {
        return false;
    }
    let s = Saved {
        name: field(name),
        query: field(query),
        folder: folder.map(Path::to_path_buf),
    };
    match saved
        .iter_mut()
        .find(|o| o.name.eq_ignore_ascii_case(&s.name))
    {
        Some(o) => *o = s,
        None => saved.push(s),
    }
    true
}

/// The list of opened entries that versions before the usage history kept in a store's folder,
/// and the mark of the version that copied it into the history and left it there.
const OPENED: &str = "opened.tsv";
const OPENED_TAKEN: &str = "opened.tsv.taken";

/// The entries of `opened.tsv`, to go into the usage history; none when an earlier version
/// copied them there. A line is `when TAB path`, then `TAB dir` for a folder. An error when
/// there is no list, or none that can be read.
pub fn old_opened(dir: &Path) -> std::io::Result<Vec<Opened>> {
    let text = std::fs::read_to_string(dir.join(OPENED))?;
    if dir.join(OPENED_TAKEN).exists() {
        return Ok(Vec::new());
    }
    Ok(text
        .lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let (at, path) = (f.next()?, f.next()?);
            Some(Opened {
                at: at.parse().ok()?,
                path: PathBuf::from(path),
                is_dir: f.next() == Some("dir"),
                latest: false,
            })
        })
        .collect())
}

/// Delete `opened.tsv`, once the history holds its entries. The mark goes last: without it a
/// list left behind would be taken again.
pub fn delete_old_opened(dir: &Path) {
    if std::fs::remove_file(dir.join(OPENED)).is_ok() {
        let _ = std::fs::remove_file(dir.join(OPENED_TAKEN));
    }
}

/// Preferences set and not yet in their file, by the file's folder (`keep_pref`).
static UNWRITTEN: Mutex<BTreeMap<PathBuf, BTreeMap<String, String>>> = Mutex::new(BTreeMap::new());

/// The preferences file, `key TAB value` a line, with what is not written yet.
fn load_prefs(dir: &Path) -> BTreeMap<String, String> {
    // Looked at before the file: a write that ends in between is then in one of the two.
    let unwritten = UNWRITTEN
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(dir)
        .cloned();
    // The defaults where it cannot be read now: `write_prefs` does not write over it then.
    let mut prefs = read_prefs(dir).unwrap_or_default();
    prefs.extend(unwritten.unwrap_or_default());
    prefs
}

/// What the file says, nothing when there is none yet. One that is there but cannot be read now
/// (another program may hold it) is an error, so that nothing writes over it.
fn read_prefs(dir: &Path) -> std::io::Result<BTreeMap<String, String>> {
    let text = read_text(&dir.join(PREFS_FILE))?;
    let line = |l: &str| {
        let (k, v) = l.split_once('\t')?;
        Some((k.to_string(), v.to_string()))
    };
    Ok(text.lines().filter_map(line).collect())
}

/// Set one preference: `Prefs::load` has it from now on, its file once `write_prefs` ran. For
/// the window's thread, which a slow disk would hold up. A value with a tab or a line break
/// cannot be a field and is refused.
pub fn keep_pref(dir: &Path, key: &str, value: &str) -> std::io::Result<()> {
    let field = |t: &str| !t.contains(['\n', '\r', '\t']);
    if !field(key) || !field(value) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "a preference cannot hold a tab or a line break",
        ));
    }
    let mut unwritten = UNWRITTEN.lock().unwrap_or_else(PoisonError::into_inner);
    let of = unwritten.entry(dir.to_path_buf()).or_default();
    of.insert(key.to_string(), value.to_string());
    Ok(())
}

/// Write what `keep_pref` set: read the file, change those lines, write it back, so that the
/// others, and ones another process wrote since, are kept. What could not be written, or not
/// read before, is tried again with the next.
pub fn write_prefs(dir: &Path) -> std::io::Result<()> {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    let unwritten = || UNWRITTEN.lock().unwrap_or_else(PoisonError::into_inner);
    let Some(new) = unwritten().get(dir).cloned() else {
        return Ok(());
    };
    let mut prefs = read_prefs(dir)?;
    prefs.extend(new.clone());
    let text: String = prefs.iter().map(|(k, v)| format!("{k}\t{v}\n")).collect();
    write_whole(&dir.join(PREFS_FILE), text.as_bytes())?;
    let mut unwritten = unwritten();
    if let Some(of) = unwritten.get_mut(dir) {
        // Not one set again meanwhile, which its own write brings.
        of.retain(|k, v| new.get(k) != Some(v));
        if of.is_empty() {
            unwritten.remove(dir);
        }
    }
    Ok(())
}

/// Set one preference and write it at once.
pub fn store_pref(dir: &Path, key: &str, value: &str) -> std::io::Result<()> {
    keep_pref(dir, key, value)?;
    write_prefs(dir)
}

/// Held while the file of what a batch left behind is read and changed.
static LEFT: Mutex<()> = Mutex::new(());

/// Keep `lines`, what a batch of deletes could not do, until a window says them
/// (`take_left`): the one that asked may be closed by now. What an earlier one left stays.
pub fn add_left(dir: &Path, lines: &[String]) -> std::io::Result<()> {
    let _one = LEFT.lock().unwrap_or_else(PoisonError::into_inner);
    let path = dir.join(LEFT_FILE);
    let mut text = read_text(&path)?;
    for l in lines {
        text.push_str(&l.replace(['\n', '\r'], " "));
        text.push('\n');
    }
    write_whole(&path, text.as_bytes())
}

/// What `add_left` kept, which is then kept no more.
pub fn take_left(dir: &Path) -> Vec<String> {
    let _one = LEFT.lock().unwrap_or_else(PoisonError::into_inner);
    let path = dir.join(LEFT_FILE);
    let text = read_text(&path).unwrap_or_default();
    if !text.is_empty() {
        let _ = std::fs::remove_file(&path);
    }
    text.lines().map(str::to_string).collect()
}

/// The text of the file at `path`, none when it is not there. A person may have edited it: UTF-16
/// reads too, with the mark editors put before it, and what is no text in any other costs the
/// line it is in, not the rest.
fn read_text(path: &Path) -> std::io::Result<String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(e) => return Err(e),
    };
    let utf16 = |rest: &[u8], unit: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = rest.as_chunks().0.iter().map(|u| unit(*u)).collect();
        String::from_utf16_lossy(&units)
    };
    Ok(match &bytes[..] {
        [0xff, 0xfe, rest @ ..] => utf16(rest, u16::from_le_bytes),
        [0xfe, 0xff, rest @ ..] => utf16(rest, u16::from_be_bytes),
        [0xef, 0xbb, 0xbf, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        all => String::from_utf8_lossy(all).into_owned(),
    })
}

/// Replace the file at `path`, and make its folder if this is the first one in it.
fn write_whole(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    oskit::file::replace(path, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::columns::Column;

    #[test]
    fn a_preference_is_set_alone_and_kept_with_the_others() {
        // Not made yet, as before the first start.
        let base = testkit::TempDir::new();
        let d = base.join("new");
        assert!(load_prefs(&d).is_empty(), "no file reads as no preferences");
        store_pref(&d, PREF_HOTKEY, "Alt+Space").unwrap();
        store_pref(&d, "theme", "dark").unwrap();
        store_pref(&d, PREF_HOTKEY, "Ctrl+K").unwrap();
        let prefs = load_prefs(&d);
        assert_eq!(prefs.get(PREF_HOTKEY).map(String::as_str), Some("Ctrl+K"));
        assert_eq!(prefs.get("theme").map(String::as_str), Some("dark"));
        assert!(store_pref(&d, PREF_HOTKEY, "a\tb").is_err());
    }

    /// What cannot be read must not be written over with the one preference set.
    #[test]
    fn a_damaged_or_unreadable_file_keeps_the_other_preferences() {
        let d = testkit::TempDir::new();
        std::fs::write(d.join(PREFS_FILE), b"theme\tdark\nhotkey\t\xff\n").unwrap();
        store_pref(&d, PREF_ACCENTS, "on").unwrap();
        let prefs = Prefs::load(Some(&d));
        assert_eq!(
            (prefs.theme.as_deref(), prefs.accents),
            (Some("dark"), true)
        );

        // A folder in the file's place reads as an error.
        let d = testkit::TempDir::new();
        std::fs::create_dir(d.join(PREFS_FILE)).unwrap();
        assert!(read_prefs(&d).is_err());
        assert!(store_pref(&d, PREF_ACCENTS, "on").is_err());
        assert!(Prefs::load(Some(&d)).accents, "it still counts in this run");
    }

    #[test]
    fn preferences_read_as_set_and_else_as_their_defaults() {
        let d = testkit::TempDir::new();
        let none = Prefs::load(Some(&d));
        assert_eq!(none, Prefs::load(None));
        assert!(
            none.animations && none.show_usage && !none.accents && !none.welcomed && !none.win_key
        );
        assert_eq!(none.table, Table::default());
        let odd = "pane_width\twide\nshow_usage\tperhaps\nfrom_later\t1\ntable_row\ttall\n\
                   table_columns\t\ntable_header\t\ntable_widths\tname:wide,from_later:9\n";
        std::fs::write(d.join(PREFS_FILE), odd).unwrap();
        assert_eq!(Prefs::load(Some(&d)), none);
        for (key, value) in [
            (PREF_HOTKEY, "Alt+Space"),
            (PREF_PROGRAMS_HOTKEY, "Ctrl+Alt+P"),
            (PREF_WIN_KEY, "on"),
            (PREF_PANE_WIDTH, "420.5"),
            (PREF_LAYOUTS, "us,il"),
            (PREF_THEME, "dark"),
            (PREF_WELCOMED, "done"),
            (PREF_ANIMATIONS, "off"),
            (PREF_ACCENTS, "on"),
            (PREF_MERGE_COPIES, "on"),
            (PREF_ANSWER_SUMS, "off"),
            (PREF_RUN_COMMANDS, "off"),
            (PREF_FIND_PAGES, "off"),
            (PREF_TWO_LAYOUTS, "on"),
            (PREF_SHOW_USAGE, "off"),
        ] {
            keep_pref(&d, key, value).unwrap();
        }
        write_prefs(&d).unwrap();
        let set = Prefs {
            hotkey: Some("Alt+Space".into()),
            programs_hotkey: Some("Ctrl+Alt+P".into()),
            win_key: true,
            pane_width: Some(420.5),
            accents: true,
            merge_copies: true,
            answer_sums: false,
            run_commands: false,
            find_pages: false,
            two_layouts: true,
            layouts: vec!["us".into(), "il".into()],
            show_usage: false,
            theme: Some("dark".into()),
            look: Look::default(),
            animations: false,
            welcomed: true,
            table: Table::default(),
        };
        assert_eq!(Prefs::load(Some(&d)), set);
        let kept = read_prefs(&d).unwrap();
        assert_eq!(kept["from_later"], "1", "a later version's stays");
    }

    #[test]
    fn the_table_comes_back_as_it_was_left() {
        let d = testkit::TempDir::new();
        let mut table = Table::default();
        table.columns.truncate(3);
        table.columns.push(Column::Extension);
        table.row = 44.0;
        table.full.header = false;
        table.summon.widths[Column::Name as usize] = 250.0;
        for (key, value) in table.format() {
            keep_pref(&d, key, &value).unwrap();
        }
        write_prefs(&d).unwrap();
        assert_eq!(Prefs::load(Some(&d)).table, table);
        // One line lost or spoilt costs no other.
        keep_pref(&d, PREF_TABLE_COLUMNS, "").unwrap();
        keep_pref(&d, PREF_TABLE_ROW, "44px").unwrap();
        table.columns = Table::default().columns;
        table.row = Table::default().row;
        assert_eq!(Prefs::load(Some(&d)).table, table);
    }

    #[test]
    fn a_preference_counts_before_it_is_written() {
        let d = testkit::TempDir::new();
        store_pref(&d, "theme", "dark").unwrap();
        keep_pref(&d, "theme", "light").unwrap();
        keep_pref(&d, "accents", "on").unwrap();
        assert_eq!(load_prefs(&d)["theme"], "light");
        assert_eq!(read_prefs(&d).unwrap()["theme"], "dark");
        // Another process set one meanwhile: it stays.
        std::fs::write(d.join(PREFS_FILE), "theme\tdark\nother\tkept\n").unwrap();
        write_prefs(&d).unwrap();
        let written = read_prefs(&d).unwrap();
        assert_eq!(written, load_prefs(&d));
        assert_eq!((&*written["theme"], &*written["accents"]), ("light", "on"));
        assert_eq!(written["other"], "kept");
        // Written, so what another process sets later counts.
        std::fs::write(d.join(PREFS_FILE), "theme\tdark\n").unwrap();
        assert_eq!(load_prefs(&d)["theme"], "dark");
    }

    /// Edited by hand, or held by another program for a moment: one change must not cost the
    /// person all the others.
    #[test]
    fn a_change_never_takes_the_other_preferences_along() {
        let d = testkit::TempDir::new();
        let file = d.join(PREFS_FILE);
        let text = "hotkey\tAlt+Space\ntheme\tdark\nlayouts\tus,il\n";
        let utf16 = |unit: fn(u16) -> [u8; 2]| -> Vec<u8> {
            let units = std::iter::once(0xfeff).chain(text.encode_utf16());
            units.flat_map(unit).collect()
        };
        let odd = b"hotkey\tAlt+Space\nname\tcaf\xe9\ntheme\tdark\nlayouts\tus,il\n".to_vec();
        let marked = [b"\xef\xbb\xbf", text.as_bytes()].concat();
        for bytes in [
            odd,
            marked,
            utf16(u16::to_le_bytes),
            utf16(u16::to_be_bytes),
        ] {
            std::fs::write(&file, bytes).unwrap();
            store_pref(&d, PREF_THEME, "light").unwrap();
            let prefs = Prefs::load(Some(&d));
            assert_eq!(prefs.hotkey.as_deref(), Some("Alt+Space"));
            assert_eq!(prefs.theme.as_deref(), Some("light"));
            assert_eq!(prefs.layouts, ["us", "il"]);
        }

        // One that cannot be read now (here it is a folder) is left alone, and the change is
        // written once it can.
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir(&file).unwrap();
        assert!(store_pref(&d, PREF_THEME, "dark").is_err());
        assert!(file.is_dir());
        assert_eq!(Prefs::load(Some(&d)).theme.as_deref(), Some("dark"));
        std::fs::remove_dir(&file).unwrap();
        std::fs::write(&file, text.replace("dark", "light")).unwrap();
        store_pref(&d, PREF_ACCENTS, "on").unwrap();
        let prefs = read_prefs(&d).unwrap();
        assert_eq!((&*prefs[PREF_THEME], &*prefs[PREF_ACCENTS]), ("dark", "on"));
        assert_eq!(prefs["hotkey"], "Alt+Space");
    }

    #[test]
    fn what_batches_left_behind_is_kept_until_it_is_taken_once() {
        // Not made yet, as before the first start.
        let base = testkit::TempDir::new();
        let d = base.join("new");
        assert!(take_left(&d).is_empty());
        add_left(&d, &["a: in\nuse".into(), "b".into()]).unwrap();
        add_left(&d, &["c".into()]).unwrap();
        assert_eq!(take_left(&d), ["a: in use", "b", "c"]);
        assert!(take_left(&d).is_empty());
        // What cannot be read stays: a later one does not write over it.
        std::fs::create_dir(d.join(LEFT_FILE)).unwrap();
        assert!(add_left(&d, &["d".into()]).is_err() && take_left(&d).is_empty());
        assert!(d.join(LEFT_FILE).is_dir());
    }

    #[test]
    fn saved_filters_round_trip_and_start_with_defaults() {
        // Not made yet, as before the first start.
        let base = testkit::TempDir::new();
        let d = base.join("new");
        assert_eq!(load_saved(&d).unwrap(), default_saved());
        let mut saved = load_saved(&d).unwrap();
        let odd = Path::new("/home/a/My \"Work\" folder");
        assert!(put(&mut saved, "Work\tdocs", "type:doc", Some(odd)));
        assert!(put(&mut saved, "big FILES", "size:>1gb", None));
        assert!(!put(&mut saved, "Bad", "x", Some(Path::new("/a\tb"))));
        store_saved(&d, &saved).unwrap();
        let back = load_saved(&d).unwrap();
        assert_eq!(back, saved);
        assert_eq!(back.len(), default_saved().len() + 1);
        assert_eq!(back[2].name, "big FILES");
        assert_eq!(back[2].query, "size:>1gb");
        let work = back.last().unwrap();
        assert_eq!(work.name, "Work docs");
        assert_eq!(work.query, "type:doc");
        assert_eq!(work.folder.as_deref(), Some(odd));
        // Saving none is remembered as none, not as the defaults.
        store_saved(&d, &[]).unwrap();
        assert!(load_saved(&d).unwrap().is_empty());
    }

    #[test]
    fn older_saved_files_still_read() {
        let d = testkit::TempDir::new();
        std::fs::write(d.join(SAVED_FILE), "Work\ttype:doc in:\"/x y\"\n").unwrap();
        let back = load_saved(&d).unwrap();
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].query, "type:doc in:\"/x y\"");
        assert_eq!(back[0].folder, None);
    }

    #[test]
    fn an_unreadable_saved_file_is_an_error_not_the_defaults() {
        let d = testkit::TempDir::new();
        // Not valid Unicode: there, but not readable as text.
        std::fs::write(d.join(SAVED_FILE), b"Work\t\xff\n").unwrap();
        assert!(load_saved(&d).is_err());
    }

    #[test]
    fn each_write_has_its_own_temporary_file() {
        let d = testkit::TempDir::new();
        let f = d.join("x.tsv");
        std::thread::scope(|s| {
            for i in 0..8 {
                let f = &f;
                s.spawn(move || write_whole(f, format!("{i}\n").repeat(1000).as_bytes()));
            }
        });
        // Whichever write landed last, the file is one write whole, and no temporary is left.
        let text = std::fs::read_to_string(&f).unwrap();
        let first = text.lines().next().unwrap();
        assert!(text.lines().all(|l| l == first) && text.lines().count() == 1000);
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
    }

    #[test]
    fn saved_queries_read_as_words() {
        let saved = |query: &str, folder: Option<&str>| Saved {
            name: "a".into(),
            query: query.into(),
            folder: folder.map(PathBuf::from),
        };
        // As written before the folder had its own field.
        assert_eq!(
            saved("type:code dm:7d in:\"/x/y z\" report", None).described(),
            "type Code · modified last 7 days · in /x/y z · \u{201c}report\u{201d}"
        );
        assert_eq!(
            saved("\"two words\" *.p? ext:rs", Some("/a \"b\"")).described(),
            "ext .rs · in /a \"b\" · \u{201c}two words\u{201d} · \u{201c}*.p?\u{201d}"
        );
    }
}
