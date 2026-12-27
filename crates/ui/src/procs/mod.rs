//! The running programs in the window (`ps:chrome`, `kill:chrome`, and what has a file open;
//! `appcore::procs` has their list): read about once a second while they show, and closed or ended
//! from the list.

#[cfg(test)]
mod tests;
mod view;

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::AtomicUsize;
use std::sync::{Mutex, PoisonError};

use crate::*;
use appcore::procs::{
    self as programs, Asked, By, Enter, Key, Line, List, No, Reader, Snapshot, Target,
};
use appcore::suggest::Lists;
use iced::widget::scrollable::AbsoluteOffset;
use iced::widget::Id;

pub use view::{footer, view};

/// The time from one reading to the next. The second comes sooner: how busy a program is shows
/// only between two.
const EVERY: Duration = Duration::from_secs(1);
const SECOND: Duration = Duration::from_millis(500);
/// How many times as long as a reading took it is at least until the next, up to `LONGEST_REST`: on
/// a slow computer, or one that runs thousands of programs, readings of up to half a second take a
/// twentieth of one processor and not all of it.
const RESTS: u32 = 20;
const LONGEST_REST: Duration = Duration::from_secs(10);
/// How many threads may wait at once for what has a file open. On a drive whose server is away each
/// waits for minutes, and searches run on the same threads.
const LOOKUPS: usize = 4;
/// How soon after a program was closed or ended the list is read again.
const SOON: Duration = Duration::from_millis(250);
/// How long a first reading may take before the window says what it waits for.
const SLOW: Duration = Duration::from_millis(400);
/// For how long after the pointer moved over the list it keeps its order.
const HOLDS: Duration = Duration::from_secs(3);

pub struct Window {
    pub list: List,
    enter: Enter,
    /// Only what has this file open shows: its path as the line has it, and in full.
    using: Option<(String, PathBuf)>,
    /// What has it open is still not known after a moment.
    slow: bool,
    /// Shared with the worker that reads: how busy a program is, is told from the reading before.
    reader: Arc<Mutex<Reader>>,
    /// The readings asked for, counted: what an older chain of them brings is dropped.
    seq: u64,
    /// Nothing was read since the window went out of sight.
    paused: bool,
    /// Why the last reading came to nothing.
    trouble: Option<String>,
    /// Where the list is scrolled to, which the list itself writes here, and its height.
    scroll: Cell<f32>,
    height: f32,
    /// When the pointer last moved over the list.
    pointed: Cell<Option<Instant>>,
    last_click: Option<(Key, Instant)>,
    /// What Esc goes back to.
    back: Back,
    /// What the open menu is about: what was selected as it opened.
    about: Option<Arc<About>>,
    /// When Enter or a double-click opened the menu, or a question took its place. What comes a
    /// moment after was pressed before anyone could read it (`hasty`).
    opened: Option<Instant>,
    /// The menu asks whether to do this to it.
    sure: Option<Deed>,
    /// The launchers of the installed apps by the programs they start, for their icons.
    launchers: Arc<HashMap<String, PathBuf>>,
}

/// A line, and the processes that it stood for then. What is done to it is done to those, and to
/// none that came since under the same name.
#[derive(Debug)]
pub struct About {
    line: Line,
    targets: Vec<Target>,
}

#[derive(Debug, Default)]
enum Back {
    /// The line was typed: it is cleared.
    #[default]
    Clear,
    /// Shown over this search, with this line.
    Search(Box<QueryLine>, String),
    /// The summon window opened for this line alone.
    Away(String),
}

/// What is done to a program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Deed {
    /// Ask it to close.
    Close,
    /// End it without asking.
    Kill,
}

#[derive(Debug, Clone)]
pub enum Msg {
    /// Show the programs that these words match.
    Show(String),
    /// The same in the summon window, for the system-wide shortcut.
    Summoned,
    /// Show those of an app: its launcher or program, and its name.
    ShowOf(PathBuf, String),
    /// Show what has this file open.
    Using(PathBuf),
    Read(u64, Result<Read, String>),
    /// The first reading of this chain takes long.
    Slow(u64),
    /// Time for another reading.
    Again(u64),
    /// The same, and whether the window is there to be seen (`ForShell::Seen`).
    Seen(u64, bool),
    Launchers(Arc<HashMap<String, PathBuf>>),
    Row(Key),
    RowMenu(Key),
    /// Show each process of a program under it, or no longer.
    Toggle(Key),
    /// A click on the title of a column.
    Sort(By),
    Height(Size),
    /// Enter, or the button that says what it does.
    Enter,
    /// Do this, after a question where it needs one.
    Ask(Deed, Arc<About>),
    /// Do it.
    Do(Deed, Arc<About>),
    Done(Deed, String, Arc<Result<(), No>>, Vec<Target>),
    ShowFile(PathBuf),
    Copy(&'static str, String),
}

/// What a reading brought: what runs, and what of it has the file open that was asked about.
#[derive(Debug, Clone)]
pub struct Read {
    runs: Arc<Snapshot>,
    holders: Option<Vec<programs::Id>>,
    /// How long it took.
    took: Duration,
}

/// One of the `LOOKUPS`, given back when this is dropped.
struct Lookup(&'static AtomicUsize);

impl Lookup {
    fn new(under_way: &'static AtomicUsize) -> Option<Lookup> {
        let lookup = Lookup(under_way);
        (under_way.fetch_add(1, Ordering::Relaxed) < LOOKUPS).then_some(lookup)
    }
}

impl Drop for Lookup {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn say(m: Msg) -> Message {
    Message::Procs(m)
}

/// Whether the window lists them: with a mouse and keyboard, as the disk space window.
pub fn offered() -> bool {
    programs::offered() && !system::touch()
}

/// Show them all.
pub fn open() -> Msg {
    Msg::Show(String::new())
}

/// The menus' line that shows them, from any window.
pub fn entry() -> Entry {
    Entry::new(Group::View, "Processes", say(open()))
        .keys("Ctrl Shift P")
        .with(Glyph::Programs)
}

/// The line in the menu of an app that shows its processes.
pub fn entry_of(row: &Row) -> Option<Entry> {
    let program = cfg!(windows) && matches!(&*row.ext, "exe" | "lnk" | "appref-ms");
    let app = offered() && !row.is_dir;
    (app && (program || engine::apps::is_launcher(&row.path))).then(|| {
        let show = say(Msg::ShowOf(row.path.clone(), row.name.to_string()));
        Entry::new(Group::Open, "Show its processes", show).with(Glyph::Programs)
    })
}

/// The line in a file's menu that shows what has it open.
pub fn entry_using(row: &Row) -> Option<Entry> {
    // A shortcut is not what runs, and nothing keeps one open.
    let shortcut = matches!(&*row.ext, "lnk" | "appref-ms") || engine::apps::is_launcher(&row.path);
    let file = !row.is_dir && !shortcut;
    (offered() && file).then(|| {
        let show = say(Msg::Using(row.path.clone()));
        Entry::new(Group::Open, "What is using this file", show).with(Glyph::Programs)
    })
}

/// The time from a reading that took so long to the next. The first takes longer than any other.
fn rest(first: bool, took: Duration) -> Duration {
    match first {
        true => SECOND,
        false => (took * RESTS).clamp(EVERY, LONGEST_REST),
    }
}

const NO_ANSWER: &str = "Still waiting for a drive or server that does not answer";

fn read(reader: &Mutex<Reader>, file: Option<&Path>) -> Result<Read, String> {
    if file.is_some_and(|f| !f.is_absolute()) {
        return Err("The file's whole path is needed".into());
    }
    static UNDER_WAY: AtomicUsize = AtomicUsize::new(0);
    // Before the reader, which one that waits holds on to.
    let _lookup = (file.map(|_| Lookup::new(&UNDER_WAY).ok_or(NO_ANSWER))).transpose()?;
    let mut reader = reader.lock().unwrap_or_else(PoisonError::into_inner);
    let start = Instant::now();
    // First, so that what opened it is among what runs.
    let holders = file.map(programs::holders).transpose();
    let holders = holders.map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => "The file is not there".to_string(),
        std::io::ErrorKind::IsADirectory => "This is a folder. Only files can be looked up".into(),
        _ => format!("Could not tell what is using the file: {e}"),
    })?;
    let runs = reader.read();
    let runs = runs.map_err(|e| format!("Could not read what runs: {e}"))?;
    Ok(Read {
        runs: Arc::new(runs),
        holders,
        took: start.elapsed(),
    })
}

impl Window {
    fn new() -> Window {
        Window {
            list: List::default(),
            enter: Enter::Shows,
            using: None,
            slow: false,
            reader: Arc::default(),
            seq: 0,
            paused: false,
            trouble: None,
            scroll: Cell::new(0.0),
            height: 300.0,
            pointed: Cell::new(None),
            last_click: None,
            back: Back::Clear,
            about: None,
            opened: None,
            sure: None,
            launchers: Arc::default(),
        }
    }

    /// Read what runs, and go on so. A chain of readings under way ends.
    fn read(&mut self) -> Task<Message> {
        self.begin_chain();
        self.read_on()
    }

    /// The same a moment from now, when what was closed or ended may be gone.
    fn read_soon(&mut self) -> Task<Message> {
        self.begin_chain();
        after(SOON, say(Msg::Again(self.seq)))
    }

    fn begin_chain(&mut self) {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        self.seq = SEQ.fetch_add(1, Ordering::Relaxed) + 1;
        self.paused = false;
    }

    fn read_on(&self) -> Task<Message> {
        let (seq, reader) = (self.seq, self.reader.clone());
        let file = self.using.as_ref().map(|(_, path)| path.clone());
        let lost = Err("The reading stopped".to_string());
        let read = or_if_lost(move || read(&reader, file.as_deref()), lost);
        blocking(read, move |read| say(Msg::Read(seq, read)))
    }

    /// `held`: the list keeps its order, as a menu lies over it.
    fn took(&mut self, read: Result<Read, String>, held: bool) -> Task<Message> {
        let first = !self.list.is_read();
        let took = read.as_ref().map_or(Duration::ZERO, |r| r.took);
        match read {
            Ok(read) => {
                let now = Instant::now();
                let pointed = self.pointed.get().is_some_and(|at| now - at < HOLDS);
                self.list.holders = read.holders.map(|ids| ids.into_iter().collect());
                self.list.take(read.runs, held || pointed, now);
                self.trouble = None;
            }
            Err(why) => self.trouble = Some(why),
        }
        after(rest(first, took), say(Msg::Again(self.seq)))
    }

    /// How high the list and the titles over it are, once there is one.
    pub fn content_height(&self) -> Option<f32> {
        // An empty list says why in two lines.
        let rows = self.list.lines().len().max(3) as f32;
        (self.list.is_read() || self.trouble.is_some())
            .then(|| view::HEADS + rows * tokens::sizes().row)
    }

    /// List only what has this file open, or all. What it held was another list.
    fn set_using(&mut self, using: Option<(String, PathBuf)>) {
        self.using = using;
        self.trouble = None;
        self.slow = false;
        let order = self.list.order();
        self.list = List::default();
        self.list.set_order(order, Instant::now());
        // A server that is away may hold up the reading under way for minutes, and the reader with
        // it.
        self.reader = Arc::default();
    }

    fn if_slow(&self) -> Task<Message> {
        after(SLOW, say(Msg::Slow(self.seq)))
    }

    /// Scroll the list so that the selected line shows.
    fn scroll_into_view(&self, id: Id) -> Task<Message> {
        let Some((at, _)) = self.list.selected() else {
            return Task::none();
        };
        let row = tokens::sizes().row;
        let (top, from) = (at as f32 * row, self.scroll.get());
        let to = if top < from {
            top
        } else if top + row > from + self.height {
            top + row - self.height
        } else {
            return Task::none();
        };
        self.scroll_to(id, to)
    }

    fn scroll_to(&self, id: Id, y: f32) -> Task<Message> {
        self.scroll.set(y);
        operation::scroll_to(id, AbsoluteOffset { x: 0.0, y })
    }

    /// Move the selection by `key`; none for one that moves nothing.
    fn moved(&mut self, key: Press) -> Option<()> {
        let page = (self.height / tokens::sizes().row).max(1.0) as usize;
        let last = self.list.lines().len().saturating_sub(1);
        let (at, on) = self.list.moves_from();
        let to = match key {
            Press::Up => at.saturating_sub(1),
            // The one that took the place of a line that has gone.
            Press::Down if !on => at,
            Press::Down => at + 1,
            Press::PageUp => at.saturating_sub(page),
            Press::PageDown => at + page,
            Press::CtrlHome => 0,
            Press::CtrlEnd => last,
            _ => return None,
        };
        self.list.select(to.min(last));
        Some(())
    }

    /// Whether Enter asks the selected program to close. Not one that the person did not name nor
    /// choose: with `kill:` alone it is only the heaviest, and one that merely mentions the words
    /// where it was started comes first when none is called so. Nor one that is closing: many end
    /// at once when they are told again.
    fn closes(&self) -> bool {
        let named = |l: &Line| self.list.chosen() || self.list.searches() && l.called;
        let closes = |(_, l): (usize, &Line)| named(l) && l.asked != Some(Asked::Closing);
        self.enter == Enter::Closes && self.list.selected().is_some_and(closes)
    }

    /// The selected line, for a menu or something done to it.
    pub(crate) fn selected(&self) -> Option<Arc<About>> {
        let (_, line) = self.list.selected()?;
        Some(Arc::new(About {
            line: line.clone(),
            targets: self.list.targets(&line.key),
        }))
    }

    /// Whether `m` answers a menu or a question that only just opened: the second click of a
    /// double-click, or Enter pressed twice.
    pub fn hasty(&self, m: &Msg) -> bool {
        matches!(m, Msg::Ask(..) | Msg::Do(..))
            && self.opened.is_some_and(|at| at.elapsed() < DOUBLE_CLICK)
    }

    /// What can be done with the program the menu is about.
    fn entries(&self) -> Vec<Entry> {
        let Some(about) = &self.about else {
            return Vec::new();
        };
        if let Some(deed) = self.sure {
            return sure_entries(deed, about);
        }
        let line = &about.line;
        let key = || line.key.clone();
        let many = match line.count {
            1 => String::new(),
            n => counted(n as u64, "process"),
        };
        let note = if line.own {
            &many
        } else {
            "needs administrator rights"
        };
        let ask = |deed| say(Msg::Ask(deed, about.clone()));
        let close = Entry::new(Group::Program, "Close", ask(Deed::Close)).with(Glyph::Close);
        let enter = self.enter == Enter::Closes;
        let mut v = vec![
            close.note(note).keys(if enter { "Enter" } else { "" }),
            Entry::new(Group::Program, "Force kill\u{2026}", ask(Deed::Kill)).with(Glyph::Kill),
        ];
        if let Some(open) = line.open {
            let words = if open {
                "Hide its processes"
            } else {
                "Show each process"
            };
            let e = Entry::new(Group::Open, words, say(Msg::Toggle(key())));
            v.push(e.keys("Tab").with(Glyph::Programs));
        }
        let copy =
            |what, words, text: String| Entry::new(Group::Copy, words, say(Msg::Copy(what, text)));
        if let Some(exe) = &line.exe {
            let show = Entry::new(
                Group::Open,
                "Show its file",
                say(Msg::ShowFile(exe.to_path_buf())),
            );
            v.push(show.keys("Ctrl Enter").with(Glyph::Folder));
            let path = copy("path", "Copy path", exe.display().to_string());
            v.push(path.keys("Ctrl C").with(Glyph::Copy));
        }
        let name = copy("name", "Copy name", line.name.clone());
        v.push(name.keys("Ctrl Shift C").with(Glyph::Text));
        if let Some(pid) = line.pid {
            let number = copy("process ID", "Copy process ID", pid.to_string());
            v.push(number.note(pid.to_string()).with(Glyph::Text));
        }
        let by = self.list.order().by;
        v.extend(By::ALL.map(|b| {
            let e = Entry::new(
                Group::View,
                format!("Order: {}", b.title()),
                say(Msg::Sort(b)),
            );
            e.on(b == by).with(Glyph::Order)
        }));
        v
    }
}

/// Whether `deed` waits for a yes: a program that may lose what it did not save, and several that
/// each go on by themselves.
pub fn asks_first(deed: Deed, about: &About) -> bool {
    let roots = about.targets.iter().filter(|t| t.root).count();
    deed == Deed::Kill || !programs::OFFERS_TO_SAVE || roots > 1
}

/// The question before `deed`, with the no after the yes.
fn sure_entries(deed: Deed, about: &Arc<About>) -> Vec<Entry> {
    let line = &about.line;
    let name = data::shown(&line.name);
    let (group, yes, note, glyph) = match deed {
        Deed::Kill => {
            let what = match line.count {
                1 => format!("Force kill {name}"),
                n => format!("Force kill {name} ({n} processes)"),
            };
            (Group::ForceKill, what, "nothing is saved", Glyph::Kill)
        }
        Deed::Close => {
            let what = match line.count {
                1 => format!("Close {name}"),
                n => format!("Close {name} ({n} processes)"),
            };
            let note = match programs::OFFERS_TO_SAVE {
                true => "",
                false => "it may not save",
            };
            (Group::CloseSure, what, note, Glyph::Close)
        }
    };
    vec![
        Entry::new(group, yes, say(Msg::Do(deed, about.clone())))
            .note(note)
            .with(glyph),
        Entry::new(group, "Cancel", Message::CloseMenu)
            .keys("Esc")
            .with(Glyph::Cancel),
    ]
}

impl App {
    /// What the query line asks of the running programs, if it does.
    pub(crate) fn asks_programs(&self) -> Option<programs::Ask<'_>> {
        let here = self.lists_programs();
        programs::ask(&self.line.text).filter(|_| here)
    }

    fn lists_programs(&self) -> bool {
        offered() && self.space.is_none() && self.pick.is_none()
    }

    /// Read `ps:` or `settings:` at the start of the line however it was typed
    /// (`programs::read_name`).
    pub(crate) fn read_list_name(&mut self) {
        self.line.lists = Lists {
            programs: self.lists_programs(),
            pages: self.may_list_pages(),
        };
        let pair = self.keyboards.filter_pair.clone();
        if self.line.lists.programs {
            programs::read_name(&mut self.line.text, pair.as_deref());
        }
        if self.line.lists.pages {
            appcore::pages::read_name(&mut self.line.text, pair.as_deref());
        }
    }

    /// The query line asks for programs, if it does: they take the place of results.
    pub(crate) fn list_programs(&mut self) -> Option<Task<Message>> {
        let ask = self.asks_programs()?;
        let (enter, words) = (ask.enter, ask.words.to_string());
        let file = ask.file.map(str::to_string);
        let mut tasks = Vec::new();
        if self.procs.is_none() {
            self.rest();
            self.page = false;
            // Nor the answer to a sum, which the search from before works out again.
            self.take_lead(Default::default());
            self.line.filters.clear();
            self.line.scope = None;
            let mut w = Window::new();
            // With a file, it is read below.
            if file.is_none() {
                tasks.push(w.read());
            }
            tasks.push(self.find_launchers());
            self.procs = Some(Box::new(w));
        }
        let pair = self.keyboards.filter_pair.clone();
        let id = self.programs_id();
        if let Some(w) = &mut self.procs {
            if w.using.as_ref().map(|(text, _)| text) != file.as_ref() {
                let using = file.map(|f| (f.clone(), PathBuf::from(f)));
                w.set_using(using);
                // Each letter of a path that is typed makes another.
                let read = match w.using {
                    Some(_) => w.read_soon(),
                    None => w.read(),
                };
                tasks.extend([read, w.if_slow()]);
            }
            w.enter = enter;
            w.list.firm = enter == Enter::Closes;
            if w.list.search(&words, pair.as_deref(), Instant::now()) {
                tasks.push(w.scroll_to(id, 0.0));
            }
        }
        Some(Task::batch(tasks))
    }

    /// Linux names no icon for a program, but its app's launcher does.
    fn find_launchers(&self) -> Task<Message> {
        if !cfg!(target_os = "linux") {
            return Task::none();
        }
        let engine = self.engine.clone();
        let find = move || {
            let all = engine::Query {
                file_type: Some(FileType::Apps),
                ..engine::Query::default()
            };
            let of = |hit: engine::apps::AppHit| {
                let program = engine::apps::program_of(&hit.app.path)?;
                let name = program.file_name()?.to_string_lossy().into_owned();
                Some((name, hit.app.path))
            };
            Arc::new(
                engine
                    .apps(&all, usize::MAX)
                    .into_iter()
                    .filter_map(of)
                    .collect(),
            )
        };
        blocking(find, |all| say(Msg::Launchers(all)))
    }

    /// The window is in sight again: read on.
    pub(crate) fn programs_again(&mut self) -> Task<Message> {
        let seen = !self.settings_open;
        match self.procs.as_mut().filter(|w| w.paused && seen) {
            Some(w) => w.read(),
            None => Task::none(),
        }
    }

    /// Show the running programs that `line` asks for over what the window shows now, which Esc
    /// brings back. `again` asks a full window for the same.
    fn show_programs(&mut self, line: &str, again: Msg) -> Task<Message> {
        if !offered() {
            return Task::none();
        }
        if self.space.is_some() {
            let show = say(again);
            return Task::done(Message::Shell(ForShell::InFull(Box::new(show))));
        }
        let mut tasks = Vec::new();
        if self.settings_open {
            tasks.push(self.update(Message::CloseSettings));
        }
        let text = data::without_direction_controls(line).into_owned();
        let back = match self.procs.take() {
            Some(w) => w.back,
            None => Back::Search(Box::new(self.line.clone()), text.clone()),
        };
        self.drop_menu();
        self.line = QueryLine {
            text,
            past: std::mem::take(&mut self.line.past),
            lists: Lists {
                programs: true,
                pages: self.may_list_pages(),
            },
            ..QueryLine::default()
        };
        tasks.push(self.search_line());
        if let Some(w) = &mut self.procs {
            w.back = back;
        }
        tasks.push(self.to_query());
        Task::batch(tasks)
    }

    /// Esc: the words typed after `ps:` go, then the programs do. None where they do not show.
    pub(crate) fn leave_programs(&mut self) -> Option<Task<Message>> {
        let w = self.procs.as_ref()?;
        let began = match &w.back {
            Back::Search(_, began) | Back::Away(began) => began.clone(),
            Back::Clear => return Some(self.go_back()),
        };
        if self.line.text.trim() == began {
            return Some(self.go_back());
        }
        let search = self.set_text(began);
        Some(Task::batch([search, self.to_query()]))
    }

    fn go_back(&mut self) -> Task<Message> {
        match self.procs.as_mut().map(|w| std::mem::take(&mut w.back)) {
            Some(Back::Search(line, _)) => {
                let past = std::mem::take(&mut self.line.past);
                self.line = QueryLine { past, ..*line };
            }
            Some(Back::Away(_)) if self.summon => {
                self.dismiss = true;
                return Task::none();
            }
            _ => self.line.text.clear(),
        }
        Task::batch([self.search_line(), self.to_query()])
    }

    /// What `key` does in the list of programs; none where it does what it does elsewhere.
    pub(crate) fn programs_key(&mut self, key: Press) -> Option<Task<Message>> {
        let id = self.programs_id();
        // Tab goes through what it offered, of which `ps:` may be one.
        let offered = (self.line.cycle.as_ref()).is_some_and(|c| c.offer.choices.len() > 1);
        let w = self.procs.as_mut()?;
        if w.moved(key).is_some() {
            return Some(w.scroll_into_view(id));
        }
        let line = w.list.selected().map(|(_, l)| l.clone());
        let on_line = |to: fn(Line) -> Option<Msg>| line.and_then(to);
        let msg = match key {
            Press::CtrlShiftP => return Some(self.go_back()),
            Press::Enter => Some(Msg::Enter),
            Press::Tab | Press::ShiftTab | Press::Esc if offered => return None,
            Press::Tab => on_line(|l| Some(Msg::Toggle(l.key))),
            Press::Right => on_line(|l| (l.open == Some(false)).then_some(Msg::Toggle(l.key))),
            Press::Left => {
                on_line(|l| (l.open == Some(true) || l.under()).then_some(Msg::Toggle(l.key)))
            }
            Press::CtrlEnter => on_line(|l| Some(Msg::ShowFile(l.exe?.to_path_buf()))),
            Press::CtrlC => on_line(|l| Some(Msg::Copy("path", l.exe?.display().to_string()))),
            Press::CtrlShiftC => on_line(|l| Some(Msg::Copy("name", l.name))),
            // These are of files.
            Press::ShiftTab
            | Press::CtrlF
            | Press::CtrlS
            | Press::CtrlI
            | Press::CtrlShiftEnter
            | Press::Backspace
            | Press::Delete
            | Press::ShiftDelete => None,
            _ => return None,
        };
        Some(msg.map_or_else(Task::none, |m| self.update(say(m))))
    }

    /// A menu opens: a program's is about the one selected now.
    pub(crate) fn programs_menu(&mut self) {
        if let Some(w) = &mut self.procs {
            w.about = w.selected();
            w.opened = None;
            w.sure = None;
        }
    }

    /// Open it by what may be pressed again at once: Enter, or a click on a line.
    fn open_programs_menu(&mut self) -> Task<Message> {
        let open = self.open_menu(MenuKind::Item);
        if let Some(w) = &mut self.procs {
            w.opened = Some(Instant::now());
        }
        open
    }

    /// Whether the open menu is a question about a program, in which there is nothing to search.
    pub(crate) fn asks_of_program(&self) -> bool {
        self.programs_entries().1
    }

    /// The entries of the menu of the program it is about; and whether they are all, a
    /// question.
    pub(crate) fn programs_entries(&self) -> (Vec<Entry>, bool) {
        let w = self.procs.as_ref().filter(|_| !self.settings_open);
        w.map_or_else(Default::default, |w| (w.entries(), w.sure.is_some()))
    }

    /// What the open menu is about, by name.
    pub(crate) fn menu_is_of(&self) -> Option<String> {
        if let Some(doomed) = &self.deleting {
            return Some(doomed.row.name.clone());
        }
        match &self.procs {
            Some(w) => (w.about.as_ref()).map(|a| data::shown(&a.line.name).into_owned()),
            None => self.selected_item().map(|i| i.name.to_string()),
        }
    }

    pub(crate) fn programs_update(&mut self, m: Msg) -> Task<Message> {
        let m = match m {
            Msg::Show(words) => {
                return self.show_programs(&format!("ps:{words}"), Msg::Show(words.clone()));
            }
            Msg::Using(path) => {
                let show = self.show_programs(&programs::using(&path), Msg::Using(path.clone()));
                // The line cannot hold every path as it is.
                let more = self.procs.as_mut().and_then(|w| {
                    let (text, _) = w.using.take()?;
                    w.set_using(Some((text, path)));
                    let read = w.read();
                    Some(Task::batch([read, w.if_slow()]))
                });
                return Task::batch([show].into_iter().chain(more));
            }
            Msg::Summoned => {
                // Already up for them: put away, as the search's shortcut does.
                if self.procs.is_some() {
                    self.dismiss = true;
                    return Task::none();
                }
                let fresh = self.line.text.is_empty() && self.line.filters.is_empty();
                let show = self.show_programs("ps:", Msg::Summoned);
                if let Some(w) = self.procs.as_mut().filter(|_| fresh) {
                    w.back = Back::Away("ps:".into());
                }
                return show;
            }
            Msg::ShowOf(path, name) => {
                let words = move || programs::words_for(&path, &name);
                return blocking(words, |words| say(Msg::Show(words)));
            }
            Msg::Done(deed, name, done, targets) => {
                return self.program_done(deed, &name, &done, &targets)
            }
            m => m,
        };
        let id = self.programs_id();
        let (away, held) = (self.away || self.settings_open, self.menu.is_some());
        let Some(w) = &mut self.procs else {
            return self.same();
        };
        let now = Instant::now();
        match m {
            Msg::Read(seq, read) if seq == w.seq => return w.took(read, held),
            Msg::Again(seq) if seq == w.seq => {
                let read = match away {
                    true => {
                        w.paused = true;
                        Task::none()
                    }
                    // Only Windows says of itself that a window was minimized. X11 does when asked,
                    // and Wayland never: there it reads on.
                    false if cfg!(windows) => w.read_on(),
                    false => Task::done(Message::Shell(ForShell::Seen(seq))),
                };
                self.same = true;
                return read;
            }
            Msg::Seen(seq, seen) if seq == w.seq => {
                let read = match seen {
                    true => w.read_on(),
                    false => after(EVERY, say(Msg::Again(seq))),
                };
                self.same = true;
                return read;
            }
            Msg::Read(..) | Msg::Again(_) | Msg::Seen(..) => return self.same(),
            Msg::Slow(seq) if seq == w.seq && w.using.is_some() && !w.list.is_read() => {
                w.slow = true;
            }
            Msg::Slow(_) => return self.same(),
            Msg::Launchers(all) => w.launchers = all,
            Msg::Height(size) => {
                w.height = size.height;
                return self.same();
            }
            Msg::Sort(by) => {
                w.list.set_order(w.list.order().clicked(by), now);
                return match w.list.chosen() {
                    true => w.scroll_into_view(id),
                    false => w.scroll_to(id, 0.0),
                };
            }
            Msg::Toggle(key) => {
                if let Some(at) = w.list.find(&key) {
                    w.list.toggle(at, now);
                    return w.scroll_into_view(id);
                }
            }
            Msg::Row(key) => {
                let Some(at) = w.list.find(&key) else {
                    return Task::none();
                };
                w.list.select(at);
                let again = |(k, t): &(Key, Instant)| *k == key && now - *t < DOUBLE_CLICK;
                if w.last_click.take().as_ref().is_some_and(again) {
                    return self.open_programs_menu();
                }
                w.last_click = Some((key, now));
            }
            Msg::RowMenu(key) => {
                if let Some(at) = w.list.find(&key) {
                    w.list.select(at);
                    return self.open_context_menu();
                }
            }
            Msg::Enter => {
                let Some(about) = w.selected() else {
                    return Task::none();
                };
                if w.closes() {
                    return self.programs_update(Msg::Ask(Deed::Close, about));
                }
                return self.open_programs_menu();
            }
            Msg::Ask(_, about) | Msg::Do(_, about)
                if (about.targets.iter()).any(|t| t.id.pid == std::process::id()) =>
            {
                self.drop_menu();
                return self.flash("This is Dizzy Spell itself".into());
            }
            Msg::Ask(deed, about) if asks_first(deed, &about) => {
                let open = match self.menu.is_some() {
                    true => Task::none(),
                    false => self.open_menu(MenuKind::Item),
                };
                if let (Some(w), Some(m)) = (&mut self.procs, &mut self.menu) {
                    w.about = Some(about);
                    w.sure = Some(deed);
                    w.opened = Some(now);
                    m.query.clear();
                    // On the no, unless it is what Enter was pressed for.
                    m.at = usize::from(deed == Deed::Kill);
                    m.scroll = 0.0;
                }
                return open;
            }
            Msg::Ask(deed, about) | Msg::Do(deed, about) => {
                // The next to come first once it ended was not chosen.
                let runs = |key: &Key| {
                    let of = w.list.targets(key);
                    of.iter()
                        .any(|t| about.targets.iter().any(|a| a.id == t.id))
                };
                let key = &about.line.key;
                if let Some(at) = w.list.find(key).filter(|_| runs(key)) {
                    w.list.select(at);
                }
                let work = move || {
                    let targets = about.targets.clone();
                    let done = match deed {
                        Deed::Close => programs::close(&targets).map(|_| ()),
                        Deed::Kill => programs::kill(&targets),
                    };
                    (about.line.name.clone(), Arc::new(done), targets)
                };
                return blocking(work, move |(name, done, targets)| {
                    say(Msg::Done(deed, name, done, targets))
                });
            }
            Msg::ShowFile(path) => {
                let show = move || match system::reveal(&path) {
                    Ok(()) => Acted::Revealed,
                    Err(e) => Acted::Notice(Some(format!("Could not show the file: {e}"))),
                };
                return blocking(show, Message::Acted);
            }
            Msg::Copy(what, text) => return self.update(Message::Acted(Acted::Copy(what, text))),
            // Taken above.
            Msg::Show(_) | Msg::Using(_) | Msg::Summoned | Msg::ShowOf(..) | Msg::Done(..) => {}
        }
        Task::none()
    }

    fn program_done(
        &mut self,
        deed: Deed,
        name: &str,
        done: &Result<(), No>,
        targets: &[Target],
    ) -> Task<Message> {
        let name = data::shown(name);
        let mut tasks = Vec::new();
        if let Some(w) = &mut self.procs {
            if done.is_ok() && deed == Deed::Close {
                w.list.asked(targets, Instant::now());
            }
            tasks.push(w.read_soon());
        }
        let said = match (done, deed) {
            (Ok(()), Deed::Close) => format!("Asked {name} to close"),
            (Ok(()), Deed::Kill) => format!("Ended {name}"),
            (Err(no), _) => programs::why_not(&name, no, deed == Deed::Kill),
        };
        match done {
            Ok(()) => tasks.push(self.flash(said)),
            Err(_) => self.say(Some(said)),
        }
        Task::batch(tasks)
    }
}
