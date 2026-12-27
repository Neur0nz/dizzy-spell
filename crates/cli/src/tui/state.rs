//! What the terminal interface shows, and what each key does to it. Nothing here reads the disk
//! or draws: `App::press` says what is to be done (`Do`), `App::ask` what is to be searched for,
//! and `super` does both.

use super::menu::{self, About, Menu, Run};
use super::preview::Body;
use appcore::actions::Remember;
use appcore::data::{self, Item};
use appcore::filters;
use appcore::home::{FirstView, Home};
use appcore::query::{QueryLine, Tab};
use appcore::search::Order;
use appcore::store::Opened;
use crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};
use engine::{Count, Query, Row, Sort, UsedItem};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use unicode_segmentation::UnicodeSegmentation;

/// An entry of the first view: its row, why it is there, and whether for being opened last
/// (`Opened::latest`).
pub type Used = (Item, String, bool);

/// Terminals narrower than this show the selected row's folder and date on a line of its own.
pub const WIDE: u16 = 64;
/// Terminals at least this wide have room for the preview beside the list.
const ROOMY: u16 = 100;
/// The line the list starts at: the query, the suggestions and the titles are above it.
pub const LIST_TOP: u16 = 3;

/// What can be done to the selected row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Open,
    Edit,
    Reveal,
    Copy,
    CopyName,
    /// End, and leave the shell in the entry's folder.
    Go,
    Trash,
    /// Open the menu of what can be done to it.
    Menu,
}

/// What a key asks of the program around the state.
#[derive(Debug, Clone, PartialEq)]
pub enum Do {
    Nothing,
    Act(Act, PathBuf),
    /// Print this path and end: the picker's Enter.
    Pick(PathBuf),
    /// Leave the shell in this folder and end.
    Go(PathBuf),
    /// Tell `App::history_is` what the history holds of this path.
    History(PathBuf),
    Remember(Remember, PathBuf),
    /// Read the folders again.
    Walk,
    Quit,
}

/// A search to run: what `News` about it carries the same `seq`.
#[derive(Debug, Clone, PartialEq)]
pub struct Search {
    pub seq: u64,
    pub query: Query,
    pub sort: Sort,
    /// The words to mark in the names.
    pub words: Vec<String>,
}

/// Which rows of a search to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub from: usize,
    pub rows: usize,
}

/// What came of a search.
#[derive(Debug)]
pub enum Found {
    Rows(Window, Vec<Item>),
    Count(Count),
    /// It cannot be answered, and why.
    No(String),
}

/// How far the index is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Index {
    Opening,
    /// The folders are being read; entries seen so far.
    Reading(u64),
    /// It answers; what says as of when ("saved 14:32").
    Ready(String),
    Failed(String),
}

/// What the bottom line says until the next key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub text: String,
    pub bad: bool,
}

/// What a file holds, beside the list.
#[derive(Debug)]
pub struct Pane {
    /// The entry it is of, as it was when it was read.
    pub row: Row,
    /// None until it was read once.
    pub body: Option<Body>,
    /// The number of the read under way, whose answer is waited for.
    awaits: Option<u64>,
    /// It is to be read again: the file may have changed.
    old: bool,
    /// The first line that shows.
    pub top: usize,
}

/// A line of the first view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomeLine {
    Title(&'static str),
    Gap,
    /// An entry, and its place among the entries.
    Entry(usize, Home),
}

/// What the person asks for.
#[derive(Debug, Clone, PartialEq)]
struct Wanted {
    text: String,
    scope: Option<PathBuf>,
    order: Order,
}

/// What `App::ask` last searched for, and in which index.
#[derive(Debug, Clone, PartialEq)]
struct Asked {
    wanted: Wanted,
    index: u64,
}

pub struct App {
    pub line: QueryLine,
    /// The byte of `line.text` the caret stands before.
    pub caret: usize,
    pub order: Order,
    /// Enter prints the path instead of opening it.
    pub picks: bool,
    pub size: (u16, u16),

    pub first: FirstView,
    /// The rows of `first.suggested`.
    pub suggested: Vec<Used>,
    /// What went to the trash since what the index holds was read, and when.
    gone: Vec<(PathBuf, SystemTime)>,

    /// The rows read, and the place of the first of them.
    pub items: Vec<Item>,
    from: usize,
    pub count: Option<Count>,
    /// How many rows there are, once known.
    total: Option<usize>,
    pub selected: usize,
    /// The first row that shows.
    pub top: usize,

    pub index: Index,
    /// The folders searched, as the bottom line names them.
    pub places: String,
    /// How many names the index holds, once counted.
    pub names: Option<u64>,
    pub notice: Option<Notice>,
    pub menu: Option<Menu>,
    /// Whether the preview shows where there is room for it.
    pub preview: bool,
    pub pane: Option<Pane>,
    /// Goes up with each file read for the preview.
    reads: u64,
    /// The words to mark, in the names and in the preview.
    pub words: Vec<String>,
    /// What is wrong with the query.
    pub error: Option<String>,

    /// Goes up with each index put in the place of the last.
    version: u64,
    asked: Option<Asked>,
    /// What the rows on the screen answer: they stay until those of the next search are in.
    shown: Option<Wanted>,
    seq: u64,
    /// Rows of search `seq` are in.
    came: bool,
    /// The rows last asked for.
    window: Window,
    /// A key that waits for the search to answer: it means the first row of what is typed, until
    /// the next key.
    waiting: Option<Act>,
}

impl App {
    pub fn new(text: &str, order: Order, picks: bool) -> App {
        App {
            line: QueryLine {
                text: text.into(),
                ..QueryLine::default()
            },
            caret: text.len(),
            order,
            picks,
            size: (80, 24),
            first: FirstView::default(),
            suggested: Vec::new(),
            gone: Vec::new(),
            items: Vec::new(),
            from: 0,
            count: None,
            total: None,
            selected: 0,
            top: 0,
            index: Index::Opening,
            places: String::new(),
            names: None,
            notice: None,
            menu: None,
            preview: true,
            pane: None,
            reads: 0,
            words: Vec::new(),
            error: None,
            version: 0,
            asked: None,
            shown: None,
            seq: 0,
            came: false,
            window: Window { from: 0, rows: 0 },
            waiting: None,
        }
    }

    /// Whether the first view shows, not results: nothing is typed, or a saved filter is being
    /// picked with `@`.
    pub fn home(&self) -> bool {
        let text = self.line.text.trim();
        text.starts_with('@') || (text.is_empty() && self.line.scope.is_none())
    }

    /// Whether a search under way has yet to answer.
    pub fn busy(&self) -> bool {
        !self.home() && self.asked.is_some() && self.error.is_none() && !self.came
    }

    /// The lines of the list, whatever they hold.
    pub fn lines(&self) -> usize {
        usize::from(self.size.1.saturating_sub(LIST_TOP + 1)).max(1)
    }

    /// The selected row takes two lines.
    pub fn two_lines(&self) -> bool {
        self.size.0 < WIDE && self.lines() > 2
    }

    /// The cells the list takes; the preview has the rest.
    pub fn list_width(&self) -> u16 {
        match self.previews() {
            true => (u32::from(self.size.0) * 56 / 100) as u16,
            false => self.size.0,
        }
    }

    /// Whether the preview shows: it has room, and there are results.
    pub fn previews(&self) -> bool {
        self.preview && self.size.0 >= ROOMY && !self.home()
    }

    /// The entry to read for the preview, and the number of that read, if another is selected
    /// than it shows, or that one changed.
    pub fn ask_preview(&mut self) -> Option<(u64, Row)> {
        // Until the rows of what is typed are in, it stays as they do.
        let none = self.reach() == 0 && !self.busy() && !self.stale();
        if none || !self.previews() {
            self.pane = None;
            return None;
        }
        let row = self.row(self.selected)?.row.clone();
        let gone = self.is_gone(&row.path);
        let shown = |p: &Pane| p.row.modified == row.modified && (gone || !p.old);
        let last = self.pane.as_mut().filter(|p| p.row.path == row.path);
        if last.as_deref().is_some_and(shown) {
            return None;
        }
        self.reads += u64::from(!gone);
        let awaits = (!gone).then_some(self.reads);
        // What was read of it before shows until the new is in.
        let (body, top) = last.map_or((None, 0), |p| (p.body.take(), p.top));
        self.pane = Some(Pane {
            row: row.clone(),
            body,
            awaits,
            old: gone,
            top,
        });
        awaits.map(|n| (n, row))
    }

    /// What read `n` found.
    pub fn previewed(&mut self, n: u64, body: Body) {
        if let Some(p) = self.pane.as_mut().filter(|p| p.awaits == Some(n)) {
            (p.body, p.awaits) = (Some(body), None);
            self.scroll_preview(0);
        }
    }

    /// Say that the file is still being read, if nothing of it shows. Whether that is new.
    pub fn still_reading(&mut self) -> bool {
        let empty = |p: &&mut Pane| p.awaits.is_some() && p.body.is_none();
        let Some(p) = self.pane.as_mut().filter(empty) else {
            return false;
        };
        p.body = Some(Body::Says("Still reading…".into()));
        true
    }

    /// The editor ran: the file may hold something else now.
    pub fn edited(&mut self) {
        if let Some(p) = &mut self.pane {
            p.old = true;
        }
    }

    /// Whether the preview or a menu waits for an answer that comes in a moment as a rule.
    pub fn awaits(&self) -> bool {
        let menu = self.menu.as_ref().map(|m| &m.kind);
        self.pane.as_ref().is_some_and(|p| p.awaits.is_some())
            || matches!(menu, Some(menu::Kind::Actions { used: None, .. }))
    }

    fn scroll_preview(&mut self, by: isize) {
        let shown = self.lines();
        let Some(Pane {
            body: Some(Body::Lines { lines, numbered }),
            ..
        }) = &self.pane
        else {
            return;
        };
        let last = (self.preview_lines(lines, *numbered).count() + 3).saturating_sub(shown);
        if let Some(p) = &mut self.pane {
            p.top = p.top.saturating_add_signed(by).min(last);
        }
    }

    /// The preview's lines as they show, each with its number: code is cut at the edge, prose
    /// goes on in the next line.
    pub fn preview_lines<'a>(
        &self,
        lines: &'a [String],
        code: bool,
    ) -> impl Iterator<Item = (usize, &'a str)> {
        let room = match code {
            true => usize::MAX,
            false => usize::from(self.size.0.saturating_sub(self.list_width() + 3)).max(1),
        };
        let parts =
            move |(i, l): (usize, &'a String)| super::text::wrapped(l, room).map(move |l| (i, l));
        lines.iter().enumerate().flat_map(parts)
    }

    /// The rows that show at once.
    fn page(&self) -> usize {
        self.lines() - usize::from(self.two_lines())
    }

    /// How many rows can be selected: all of them once their number is known, or else those
    /// read.
    pub fn reach(&self) -> usize {
        self.total.unwrap_or(self.from + self.items.len())
    }

    pub fn row(&self, at: usize) -> Option<&Item> {
        self.items.get(at.checked_sub(self.from)?)
    }

    /// The lines of the first view.
    pub fn home_lines(&self) -> Vec<HomeLine> {
        let mut out = Vec::new();
        let mut title = "";
        for (i, entry) in self.first.entries(&self.line.text).into_iter().enumerate() {
            let over = self.first.heading(entry);
            if over != title {
                if i > 0 {
                    out.push(HomeLine::Gap);
                }
                out.push(HomeLine::Title(over));
                title = over;
            }
            out.push(HomeLine::Entry(i, entry));
        }
        out
    }

    /// The first line of the first view that shows, so that the selected one does.
    pub fn home_top(&self, lines: &[HomeLine]) -> usize {
        let at = |l: &HomeLine| matches!(l, HomeLine::Entry(i, _) if *i == self.first.at);
        let at = lines.iter().position(at).unwrap_or(0);
        (at + 1).saturating_sub(self.lines())
    }

    /// The selected entry: a result, or a suggestion of the first view.
    pub fn selection(&self) -> Option<&Item> {
        if !self.home() {
            return self.row(self.selected);
        }
        match self.first.line(&self.line.text)? {
            Home::Opened(i) => self.suggested.get(i).map(|(item, ..)| item),
            Home::Saved(_) => None,
        }
    }

    /// What the history keeps of the query when a row is taken from it: its words, then its
    /// filters, as the window writes them.
    pub fn typed(&self) -> String {
        if self.home() {
            return String::new();
        }
        let mut words = data::typed_words(&self.line.text);
        if !words.is_empty() {
            let all = filters::words(&self.line.text);
            let kept = all
                .into_iter()
                .filter(|w| filters::Filter::parse(w).is_some());
            words.extend(kept.map(str::to_string));
        }
        words.join(" ")
    }

    // What is typed.

    fn write(&mut self, text: String) {
        self.line.text = text;
        self.caret = self.line.text.len();
        self.first.at = 0;
    }

    pub fn insert(&mut self, s: &str) {
        self.waiting = None;
        if let Some(m) = &mut self.menu {
            m.write(s.trim());
            return;
        }
        let s: String = data::without_direction_controls(s)
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        self.line.cycle = None;
        self.line.text.insert_str(self.caret, &s);
        self.caret += s.len();
        self.first.at = 0;
    }

    fn erase(&mut self, to: usize) {
        let (a, b) = (self.caret.min(to), self.caret.max(to));
        self.line.cycle = None;
        self.line.text.replace_range(a..b, "");
        self.caret = a;
        self.first.at = 0;
    }

    fn back(&self) -> usize {
        let before = self.line.text[..self.caret].graphemes(true).next_back();
        self.caret - before.map_or(0, str::len)
    }

    fn forward(&self) -> usize {
        let after = self.line.text[self.caret..].graphemes(true).next();
        self.caret + after.map_or(0, str::len)
    }

    fn word_back(&self) -> usize {
        let before = &self.line.text[..self.caret];
        let word = before.trim_end();
        let space = word.char_indices().rfind(|(_, c)| c.is_whitespace());
        space.map_or(0, |(i, c)| i + c.len_utf8())
    }

    fn word_forward(&self) -> usize {
        let after = &self.line.text[self.caret..];
        let word = after.trim_start();
        let gone = after.len() - word.len();
        self.caret + gone + word.find(char::is_whitespace).unwrap_or(word.len())
    }

    // Keys.

    pub fn press(&mut self, key: KeyEvent) -> Do {
        // Windows tells of a key's release too.
        if key.kind == KeyEventKind::Release {
            return Do::Nothing;
        }
        self.notice = None;
        if self.menu.is_some() {
            return self.press_in_menu(key);
        }
        let waited = self.waiting.take().is_some();
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        match key.code {
            // AltGr, which Windows tells of as both: a letter like any other (`@`, `€`).
            KeyCode::Char(c) if ctrl == alt => {
                self.insert(c.encode_utf8(&mut [0; 4]));
                Do::Nothing
            }
            KeyCode::Char(c) if ctrl => self.control(latin(c)),
            KeyCode::Char(c) => match (act_of(c), latin(c)) {
                (Some(act), _) => self.act(act),
                (_, 'o') => {
                    self.menu = Some(Menu::new(menu::Kind::Order));
                    Do::Nothing
                }
                (_, 'p') => {
                    self.toggle_preview();
                    Do::Nothing
                }
                _ => Do::Nothing,
            },
            KeyCode::Enter => self.enter(),
            // It takes back a key that waits, and no more.
            KeyCode::Esc if waited => Do::Nothing,
            KeyCode::Esc => self.escape(),
            KeyCode::F(5) => Do::Walk,
            code => {
                self.edit_or_move(code, ctrl, alt);
                Do::Nothing
            }
        }
    }

    fn control(&mut self, c: char) -> Do {
        match c {
            'c' => return Do::Quit,
            'k' => return self.act(Act::Menu),
            'f' => self.menu = Some(Menu::new(menu::Kind::Filter(None))),
            'a' => self.caret = 0,
            'e' => self.caret = self.line.text.len(),
            'u' => self.erase(0),
            // Ctrl+Backspace is Ctrl+H to most terminals.
            'w' | 'h' => self.erase(self.word_back()),
            'n' => self.step(1),
            'p' => self.step(-1),
            _ => {}
        }
        Do::Nothing
    }

    fn edit_or_move(&mut self, code: KeyCode, ctrl: bool, alt: bool) {
        let page = self.page() as isize;
        let end = self.line.text.len();
        match code {
            KeyCode::Up if alt => self.scroll_preview(-1),
            KeyCode::Down if alt => self.scroll_preview(1),
            KeyCode::PageUp if alt => self.scroll_preview(-page),
            KeyCode::PageDown if alt => self.scroll_preview(page),
            KeyCode::Up => self.step(-1),
            KeyCode::Down => self.step(1),
            KeyCode::PageUp => self.step(-page),
            KeyCode::PageDown => self.step(page),
            KeyCode::Home if ctrl => self.step(isize::MIN),
            KeyCode::End if ctrl => self.step(isize::MAX),
            KeyCode::Home => self.caret = 0,
            KeyCode::End => self.caret = end,
            KeyCode::Left if ctrl => self.caret = self.word_back(),
            KeyCode::Right if ctrl => self.caret = self.word_forward(),
            KeyCode::Left => self.caret = self.back(),
            KeyCode::Right if self.caret == end => {
                if let Some(text) = self
                    .line
                    .take_ghost()
                    .filter(|_| self.line.ghost().is_some())
                {
                    self.write(text);
                }
            }
            KeyCode::Right => self.caret = self.forward(),
            KeyCode::Backspace if ctrl || alt => self.erase(self.word_back()),
            // At the start there is only the folder chip before the caret.
            KeyCode::Backspace if self.caret == 0 => self.line.scope = None,
            KeyCode::Backspace => self.erase(self.back()),
            KeyCode::Delete => self.erase(self.forward()),
            KeyCode::Tab | KeyCode::BackTab => {
                if let Tab::Write(text) = self.line.tab(code == KeyCode::Tab) {
                    self.write(text);
                }
            }
            _ => {}
        }
    }

    fn escape(&mut self) -> Do {
        if let Some(text) = self.line.undo_cycle() {
            self.write(text);
            return Do::Nothing;
        }
        if self.line.text.is_empty() && self.line.scope.is_none() {
            return Do::Quit;
        }
        self.line.scope = None;
        self.write(String::new());
        Do::Nothing
    }

    fn enter(&mut self) -> Do {
        if self.home() {
            if let Some(Home::Saved(i)) = self.first.line(&self.line.text) {
                self.take_saved(i);
                return Do::Nothing;
            }
        }
        self.act(Act::Open)
    }

    fn take_saved(&mut self, i: usize) {
        let saved = self.first.saved[i].clone();
        self.line.scope = saved.folder;
        self.line.cycle = None;
        self.write(saved.query);
    }

    fn act(&mut self, act: Act) -> Do {
        if !self.home() {
            // Rows of another search may still show under what is wrong with this one.
            if self.error.is_some() && !self.stale() {
                return Do::Nothing;
            }
            if self.shown.as_ref() != Some(&self.wanted()) {
                self.waiting = Some(act);
                return Do::Nothing;
            }
        }
        match self.selection() {
            None => Do::Nothing,
            Some(item) => {
                let row = item.row.clone();
                self.act_on(act, row)
            }
        }
    }

    fn act_on(&mut self, act: Act, row: Row) -> Do {
        let path = row.path.clone();
        match act {
            Act::Menu => {
                let row = Box::new(row);
                self.menu = Some(Menu::new(menu::Kind::Actions { row, used: None }));
                Do::History(path)
            }
            Act::Open if self.picks => Do::Pick(path),
            // A picker's shell waits for a path, and an app is in no folder of the person's.
            Act::Go if self.picks || engine::apps::is_launcher(&path) => Do::Nothing,
            Act::Go if row.is_dir => Do::Go(path),
            Act::Go => path.parent().map_or(Do::Nothing, |p| Do::Go(p.into())),
            act => Do::Act(act, path),
        }
    }

    // The menus.

    /// What the history holds of the entry at `path`, if its menu is still open.
    pub fn history_is(&mut self, path: &Path, now: Option<UsedItem>) {
        match self.menu.as_mut().map(|m| &mut m.kind) {
            Some(menu::Kind::Actions { row, used }) if row.path == path => *used = Some(now),
            _ => {}
        }
    }

    /// The entries the first view lists.
    pub fn suggest(&mut self, all: Vec<Used>) {
        let opened = |(item, _, latest): &Used| Opened {
            path: item.row.path.clone(),
            at: 0,
            is_dir: item.row.is_dir,
            latest: *latest,
        };
        self.first.suggested = all.iter().map(opened).collect();
        self.suggested = all;
        if self.home() {
            // The marked line may have been the last.
            self.step(0);
        }
    }

    pub fn menu_lines(&self) -> Vec<appcore::menu::Entry<Run>> {
        let about = About {
            text: &self.line.text,
            first: &self.first,
            order: self.order,
            picks: self.picks,
            preview: (self.size.0 >= ROOMY && !self.home()).then_some(self.preview),
        };
        let menu = self.menu.as_ref();
        menu.map_or(Vec::new(), |m| m.lines(&about))
    }

    fn press_in_menu(&mut self, key: KeyEvent) -> Do {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let alt = key.modifiers.contains(KeyModifiers::ALT);
        let last = self.menu_lines().len().saturating_sub(1);
        let Some(m) = &mut self.menu else {
            return Do::Nothing;
        };
        match key.code {
            KeyCode::Char(c) if ctrl == alt => m.write(c.encode_utf8(&mut [0; 4])),
            KeyCode::Char(c) if ctrl && latin(c) == 'c' => return Do::Quit,
            // The keys the lines name do the same as the lines; the menu's own closes it.
            KeyCode::Char(c) => {
                let (own, row) = match &m.kind {
                    menu::Kind::Actions { row, .. } => ('k', Some((**row).clone())),
                    menu::Kind::Filter(_) => ('f', None),
                    menu::Kind::Order => ('o', None),
                    menu::Kind::Trash(_) => return Do::Nothing,
                };
                self.menu = None;
                return match (act_of(c).filter(|_| alt), row) {
                    (Some(act), Some(row)) => self.act_on(act, row),
                    _ if latin(c) == own => Do::Nothing,
                    _ => self.press(key),
                };
            }
            KeyCode::Backspace => m.erase(),
            KeyCode::Up => m.at = m.at.checked_sub(1).unwrap_or(last),
            KeyCode::Down => m.at = if m.at >= last { 0 } else { m.at + 1 },
            KeyCode::PageUp | KeyCode::Home => m.at = 0,
            KeyCode::PageDown | KeyCode::End => m.at = last,
            KeyCode::Enter => return self.choose(),
            KeyCode::Esc => {
                // Back to all filters from the choices of one.
                self.menu = match m.kind {
                    menu::Kind::Filter(Some(_)) => Some(Menu::new(menu::Kind::Filter(None))),
                    _ => None,
                };
            }
            _ => {}
        }
        Do::Nothing
    }

    /// Do what the menu's marked line says.
    fn choose(&mut self) -> Do {
        let mut lines = self.menu_lines();
        let Some(m) = self.menu.take() else {
            return Do::Nothing;
        };
        if m.at >= lines.len() {
            self.menu = Some(m);
            return Do::Nothing;
        }
        match (lines.swap_remove(m.at).msg, m.kind) {
            (Run::Open(kind), _) => self.menu = Some(Menu::new(kind)),
            (Run::Act(act), menu::Kind::Actions { row, .. } | menu::Kind::Trash(row)) => {
                return self.act_on(act, *row)
            }
            (Run::Remember(what), menu::Kind::Actions { row, .. }) => {
                return Do::Remember(what, row.path)
            }
            (Run::Filter(kind, f), _) => {
                self.line.cycle = None;
                self.write(menu::with_filter(&self.line.text, kind, f));
            }
            (Run::InFolder, _) => {
                let text = self.line.text.trim_end();
                let gap = if text.is_empty() { "" } else { " " };
                self.line.cycle = None;
                self.write(format!("{text}{gap}in:"));
            }
            (Run::Saved(i), _) => self.take_saved(i),
            (Run::Order(order), _) => self.order = order,
            (Run::Preview, _) => self.toggle_preview(),
            (Run::Close | Run::Act(_) | Run::Remember(_), _) => {}
        }
        Do::Nothing
    }

    fn toggle_preview(&mut self) {
        if self.size.0 < ROOMY {
            self.notice = Some(Notice {
                text: format!("The preview needs a terminal {ROOMY} columns wide"),
                bad: false,
            });
        } else {
            self.preview = !self.preview;
        }
    }

    // Moving in the list.

    fn step(&mut self, by: isize) {
        if self.home() {
            let last = self.first.entries(&self.line.text).len().saturating_sub(1);
            self.first.at = self.first.at.saturating_add_signed(by).min(last);
            return;
        }
        let last = self.reach().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(by).min(last);
        self.follow();
    }

    /// Scroll as little as shows the selected row.
    fn follow(&mut self) {
        let page = self.page();
        self.top = self
            .top
            .clamp((self.selected + 1).saturating_sub(page), self.selected);
    }

    pub fn resize(&mut self, w: u16, h: u16) {
        self.size = (w, h);
        self.follow();
        self.scroll_preview(0);
    }

    pub fn mouse(&mut self, e: MouseEvent) {
        const NOTCH: isize = 3;
        // A click or the wheel is for what is under it: the menu has keys alone.
        if self.menu.is_some() {
            if matches!(e.kind, MouseEventKind::Down(_)) {
                self.menu = None;
            }
            return;
        }
        let beside = self.previews() && e.column >= self.list_width();
        match e.kind {
            MouseEventKind::ScrollUp if beside => self.scroll_preview(-NOTCH),
            MouseEventKind::ScrollDown if beside => self.scroll_preview(NOTCH),
            MouseEventKind::Down(_) if beside => {}
            MouseEventKind::ScrollUp => self.wheel(-NOTCH),
            MouseEventKind::ScrollDown => self.wheel(NOTCH),
            MouseEventKind::Down(MouseButton::Left) => self.click(e.row),
            _ => {}
        }
    }

    fn wheel(&mut self, by: isize) {
        self.waiting = None;
        if self.home() {
            return self.step(by.signum());
        }
        let page = self.page();
        let last = self.reach().saturating_sub(page);
        self.top = self.top.saturating_add_signed(by).min(last);
        self.selected = self.selected.clamp(self.top, self.top + page - 1);
    }

    fn click(&mut self, y: u16) {
        self.waiting = None;
        let Some(line) = y.checked_sub(LIST_TOP).map(usize::from) else {
            return;
        };
        if line >= self.lines() {
            return;
        }
        if self.home() {
            let lines = self.home_lines();
            if let Some(HomeLine::Entry(i, _)) = lines.get(self.home_top(&lines) + line) {
                self.first.at = *i;
            }
            return;
        }
        let mut at = self.top + line;
        if self.two_lines() && at > self.selected {
            at -= 1;
        }
        if at < self.reach() {
            self.selected = at;
            self.follow();
        }
    }

    // Searching.

    fn wanted(&self) -> Wanted {
        Wanted {
            text: self.line.text.clone(),
            scope: self.line.scope.clone(),
            order: self.order,
        }
    }

    /// Whether what is typed, the order or the index changed since the last search.
    fn stale(&self) -> bool {
        let same = |a: &Asked| a.index == self.version && a.wanted == self.wanted();
        !self.asked.as_ref().is_some_and(same)
    }

    /// An index answers now, in the place of the last one if there was one. It holds the files
    /// as they were at `then`.
    pub fn answers(&mut self, index: Index, then: SystemTime) {
        self.index = index;
        self.version += 1;
        self.gone.retain(|(_, at)| *at > then);
    }

    /// The entry at `path` was moved to the trash, which the index is not told of.
    pub fn trashed(&mut self, path: PathBuf, at: SystemTime) {
        self.gone.push((path, at));
    }

    /// Whether the entry at `path` went to the trash since what the index holds was read.
    pub fn is_gone(&self, path: &Path) -> bool {
        self.gone.iter().any(|(g, _)| path.starts_with(g))
    }

    /// What to search for, if what is typed, the order or the index changed since the last call.
    pub fn ask(&mut self) -> Option<(Search, Window)> {
        if self.version == 0 || !self.stale() {
            return None;
        }
        let wanted = self.wanted();
        // Of these the person stays at the same place.
        let again = self.shown.as_ref() == Some(&wanted);
        self.asked = Some(Asked {
            wanted,
            index: self.version,
        });
        self.seq += 1;
        self.error = None;
        if self.home() {
            self.waiting = None;
            self.clear();
            return None;
        }
        let (query, words) = match self.query() {
            Ok(q) => q,
            Err(why) => {
                self.error = Some(why);
                self.waiting = None;
                return None;
            }
        };
        self.came = false;
        self.words.clone_from(&words);
        let from = if again { self.top } else { 0 };
        self.window = Window {
            from: from.saturating_sub(self.lines()),
            rows: self.lines() * 4,
        };
        let search = Search {
            seq: self.seq,
            query,
            sort: self.order.sort(),
            words,
        };
        Some((search, self.window))
    }

    fn query(&self) -> Result<(Query, Vec<String>), String> {
        if let Some(why) = appcore::procs::only_in_window(&self.line.text) {
            return Err(why);
        }
        let (query, text) = match self.line.query() {
            // A filter still being typed: the rest of the query meanwhile.
            Err(e) if self.line.completes(&e.word) => {
                let text = self.line.typed_so_far();
                let line = QueryLine {
                    text: text.clone(),
                    scope: self.line.scope.clone(),
                    ..QueryLine::default()
                };
                (line.query(), text)
            }
            q => (q, self.line.text.clone()),
        };
        let query = query.map_err(|e| e.to_string())?;
        if !query.content.is_empty() {
            return Err("content: searches inside files in the window only".into());
        }
        Ok((query, data::words(&text)))
    }

    /// The rows to read next, once those that show, or will after one more page, are not in.
    pub fn more(&mut self) -> Option<Window> {
        if self.home() || !self.came || self.stale() {
            return None;
        }
        let lines = self.lines();
        let want = self.top.saturating_sub(lines)..(self.top + 2 * lines).min(self.reach_far());
        let have = self.window.from..self.window.from + self.window.rows;
        if want.is_empty() || (have.start <= want.start && want.end <= have.end) {
            return None;
        }
        self.window = Window {
            from: self.top.saturating_sub(2 * lines),
            rows: lines * 5,
        };
        Some(self.window)
    }

    fn reach_far(&self) -> usize {
        self.total.unwrap_or(usize::MAX)
    }

    fn clear(&mut self) {
        self.items.clear();
        (self.from, self.selected, self.top) = (0, 0, 0);
        (self.count, self.total) = (None, None);
        self.shown = None;
        self.came = true;
    }

    /// What search `seq` found. A key that waited for it is done now.
    pub fn found(&mut self, seq: u64, found: Found) -> Do {
        if seq != self.seq || self.home() {
            return Do::Nothing;
        }
        match found {
            Found::No(why) => {
                self.clear();
                self.error = Some(why);
                // One pressed since waits for the next search.
                if !self.stale() {
                    self.waiting = None;
                }
            }
            Found::Count(count) => {
                if let Count::Exact(n) = count {
                    self.total = Some(n as usize);
                    self.keep_in_reach();
                }
                self.count = Some(count);
            }
            Found::Rows(window, items) => {
                let mut stood = None;
                if !self.came {
                    self.came = true;
                    let asked = self.asked.as_ref().map(|a| a.wanted.clone());
                    if self.shown == asked {
                        // A new index answered: the person stays at their file, or where it was.
                        stood = self.row(self.selected).map(|i| i.row.path.clone());
                    } else {
                        self.clear();
                        self.shown = asked;
                    }
                }
                let end = window.from + items.len();
                // Reading ended early: these are the last rows.
                if items.len() < window.rows && (window.from == 0 || !items.is_empty()) {
                    self.total = Some(end);
                } else {
                    // The number may be the last index's until this one's is counted.
                    self.total = self.total.map(|n| n.max(end));
                }
                (self.from, self.items) = (window.from, items);
                let same = |i: &Item| Some(&i.row.path) == stood.as_ref();
                if let Some(at) = self.items.iter().position(same) {
                    let at = window.from + at;
                    self.top = (self.top + at).saturating_sub(self.selected);
                    self.selected = at;
                }
                self.keep_in_reach();
                if let Some(act) = self.waiting.take() {
                    return self.act(act);
                }
            }
        }
        Do::Nothing
    }

    fn keep_in_reach(&mut self) {
        self.selected = self.selected.min(self.reach().saturating_sub(1));
        self.follow();
    }
}

/// What Alt and the key of `c` do to the selected entry.
fn act_of(c: char) -> Option<Act> {
    match latin(c) {
        'e' => Some(Act::Edit),
        'r' => Some(Act::Reveal),
        'c' => Some(Act::Copy),
        'g' => Some(Act::Go),
        _ => None,
    }
}

/// The letter that the key of `c` types on a Latin keyboard, so that Alt+E is the same key while
/// the keyboard is Hebrew.
fn latin(c: char) -> char {
    const HEBREW: [(char, char); 12] = [
        ('ש', 'a'),
        ('ב', 'c'),
        ('ק', 'e'),
        ('כ', 'f'),
        ('ע', 'g'),
        ('ל', 'k'),
        ('מ', 'n'),
        ('ם', 'o'),
        ('פ', 'p'),
        ('ר', 'r'),
        ('ו', 'u'),
        ('\'', 'w'),
    ];
    let same = HEBREW.iter().find(|(h, _)| *h == c);
    same.map_or(c.to_ascii_lowercase(), |(_, l)| *l)
}

#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;
