//! `dizzy` with nothing to search for, or `-i`: the search as you type, in the terminal.
//!
//! - `state`: what shows and what each key does, with no disk and no screen.
//! - `menu`: what the menus list.
//! - `preview`: what a file holds, documents read in a helper process.
//! - `draw`, `look`, `text`: that as cells, their colours, and text in reading order.
//! - `screen`: the terminal taken over and given back.
//! - `acts`: opening, editing, copying, moving to the trash.
//!
//! This module joins them. The thread that reads the keys never waits for the index: opening it,
//! searching, counting, reading and opening files are other threads' work, whose `News` it takes
//! between keys.

mod acts;
mod draw;
mod look;
mod menu;
mod preview;
mod screen;
mod state;
mod text;

pub use acts::hold_clipboard;
pub use screen::possible;

use crate::args::write_path;
use appcore::actions::{self, Acted};
use appcore::data::{self, Item};
use appcore::home::HOME_OPENED;
use appcore::search::{self, Order};
use appcore::store;
use crossterm::event::{self, Event};
use engine::{Count, Engine, Handle, Progress, SettingsProblem, Status, UsedItem};
use look::{Depth, Look};
use preview::{Documents, Previewer};
use screen::Screen;
use state::{Act, App, Do, Found, Index, Notice, Search, Window};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

/// How the interface starts.
pub struct Start {
    pub text: String,
    /// The folders to search; the window's when empty.
    pub roots: Vec<PathBuf>,
    pub order: Order,
    /// Read the folders instead of the saved index.
    pub walk: bool,
    /// End the picked path with a zero byte instead of a new line.
    pub zero: bool,
    /// Print the path Enter is pressed on instead of opening it.
    pub picks: bool,
}

/// How often the window's saved index is looked at for a newer one.
const LOOK: Duration = Duration::from_secs(2);
/// A newer one is read this long after the last at the soonest: a busy disk saves often.
const REREAD: Duration = Duration::from_secs(10);
/// What a menu or the preview waits for is there sooner than this as a rule. After it the pane
/// says that the file is still being read, and the news is looked at less often.
const SOON: Duration = Duration::from_secs(1);
/// A file read for the preview holds up the next no longer than this.
const OVERDUE: Duration = Duration::from_secs(3);
/// Past searches Tab offers from.
const PAST: usize = 200;

enum News {
    /// The index opened, or was read again: what answers from now on.
    Index(Engine, Result<Fresh, String>),
    Names(u64),
    Found(u64, Found),
    /// What this read for the preview found.
    Preview(u64, preview::Body),
    /// What the history holds of the entry at this path.
    History(PathBuf, Option<UsedItem>),
    /// What a change to the history came to.
    Remembered(String),
    /// What the first view suggests after it.
    Suggested(Vec<(Item, String)>),
    /// What came of a key's act.
    Acted(Acted),
    /// The entry at this path is in the trash, and the word for it.
    Trashed(PathBuf, String),
    /// This computer has no clipboard for this text: the terminal may.
    NoClipboard(String),
}

/// What is read with an index for the first view.
struct Fresh {
    /// The folders were read, not a save.
    walked: bool,
    /// When they were read, or the save written.
    then: SystemTime,
    /// "saved 14:32".
    asof: String,
    suggested: Vec<(Item, String)>,
    past: Vec<String>,
}

/// What the search thread is asked.
enum Ask {
    Search(Engine, Box<Search>, Window),
    /// More rows of the search it last made.
    Rows(Window),
}

pub fn run(start: Start) -> Result<ExitCode, String> {
    let picks = start.picks;
    let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
    let depth = Depth::of(var);
    let light = matches!(depth, Depth::Full | Depth::Indexed) && {
        use terminal_colorsaurus::{theme_mode, QueryOptions, ThemeMode};
        matches!(theme_mode(QueryOptions::default()), Ok(ThemeMode::Light))
    };
    let zero = start.zero;
    let mut screen = Screen::open(picks).map_err(|e| e.to_string())?;
    let mut run = Running::new(start);
    // The look chosen in the window. Light or dark is the terminal's own: its background stays.
    let chosen = store::Prefs::load(store::default_dir().as_deref()).look;
    let ended = run.keys(&mut screen, &Look::new(&chosen.tokens(!light), depth));
    screen.close();
    let Some(path) = ended.map_err(|e| e.to_string())? else {
        // A picker left without a choice fails, so that `vim "$(dizzy)" || …` can tell.
        return Ok(ExitCode::from(u8::from(picks)));
    };
    let mut out = std::io::stdout().lock();
    let printed = write_path(&mut out, &path)
        .and_then(|()| out.write_all(if zero { b"\0" } else { b"\n" }))
        .and_then(|()| out.flush());
    printed
        .map(|()| ExitCode::SUCCESS)
        .map_err(|e| e.to_string())
}

struct Running {
    app: App,
    /// What answers the searches.
    engine: Engine,
    /// What is being opened or read, to say how far it is.
    opening: Option<Engine>,
    /// The folders are to be read once that is done.
    walk_next: bool,
    /// Since when what answers is as it is, as the bottom line says it.
    asof: String,
    /// The folder of the save that answers, and the time of its newest file.
    save: Option<PathBuf>,
    saved: Option<SystemTime>,
    looked: Instant,
    read: Instant,
    search: Sender<Ask>,
    preview: Previewer,
    /// When the preview or a menu last asked for something.
    asked: Instant,
    tell: Sender<News>,
    news: Receiver<News>,
    /// The search under way, to stop when the next is typed.
    live: Live,
    /// Acts whose end is yet to be told of.
    acting: usize,
}

type Live = Arc<Mutex<Option<Arc<Handle>>>>;

impl Running {
    fn new(start: Start) -> Running {
        let mut app = App::new(&start.text, start.order, start.picks);
        if let Some(dir) = store::default_dir() {
            app.first.saved = store::load_saved(&dir).unwrap_or_default();
        }
        let engine = match engine::default_index_dir().filter(|_| !start.walk) {
            Some(dir) => Engine::saved(start.roots, dir),
            None => Engine::new(start.roots),
        };
        if let Some(SettingsProblem::Unreadable(why)) = engine.settings_problem() {
            app.notice = Some(bad(why));
        }
        let places: Vec<String> = engine.roots().iter().map(|r| data::place_path(r)).collect();
        app.places = match &places[..] {
            all if all.len() < 3 => all.join(" and "),
            all => format!("{} places", all.len()),
        };
        let (tell, news) = channel();
        let live = Live::default();
        let mut run = Running {
            app,
            opening: None,
            walk_next: false,
            asof: String::new(),
            save: engine.index_folder().map(|f| f.now),
            saved: None,
            looked: Instant::now(),
            read: Instant::now(),
            search: searcher(tell.clone(), Arc::clone(&live)),
            preview: previewer(tell.clone()),
            asked: Instant::now(),
            engine: engine.clone(),
            tell,
            news,
            live,
            acting: 0,
        };
        run.saved = run.save.as_deref().and_then(newest);
        let saved = run.saved;
        run.open(engine, move |e| {
            attach_history(e);
            match e.read_save() {
                Ok(()) => Ok(saved),
                Err(_) => read_folders(e),
            }
        });
        run
    }

    /// Take keys and news until the person leaves; the path picked.
    fn keys(&mut self, screen: &mut Screen, look: &Look) -> std::io::Result<Option<PathBuf>> {
        let size = screen.terminal.size()?;
        self.app.resize(size.width, size.height);
        let mut fresh = true;
        loop {
            if screen.told_to_end() {
                self.stop_search();
                return Ok(None);
            }
            while let Ok(news) = self.news.try_recv() {
                fresh = true;
                let then = self.hear(news, screen)?;
                if let Some(end) = self.carry_out(then, screen)? {
                    return Ok(end);
                }
            }
            fresh |= self.watch();
            self.ask();
            if self.asked.elapsed() >= SOON {
                fresh |= self.app.still_reading();
            }
            if fresh {
                screen.terminal.draw(|f| draw::draw(&self.app, look, f))?;
                fresh = false;
            }
            let soon = self.app.awaits() && self.asked.elapsed() < SOON;
            let wait = match (
                self.app.busy() || soon,
                self.opening.is_some() || self.acting > 0,
            ) {
                _ if self.app.index == Index::Opening => 5,
                (true, _) => 5,
                (_, true) => 50,
                _ => 250,
            };
            if !event::poll(Duration::from_millis(wait))? {
                continue;
            }
            // All that came, so that a pasted or held key is one search and one frame.
            loop {
                fresh = true;
                let then = match event::read()? {
                    Event::Key(k) => self.app.press(k),
                    Event::Paste(s) => {
                        self.app.insert(&s);
                        Do::Nothing
                    }
                    Event::Mouse(m) => {
                        self.app.mouse(m);
                        Do::Nothing
                    }
                    Event::Resize(w, h) => {
                        self.app.resize(w, h);
                        Do::Nothing
                    }
                    _ => Do::Nothing,
                };
                if let Some(end) = self.carry_out(then, screen)? {
                    return Ok(end);
                }
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }
    }

    /// Send the search thread what the state asks for.
    fn ask(&mut self) {
        if let Some((search, window)) = self.app.ask() {
            self.stop_search();
            let _ = self
                .search
                .send(Ask::Search(self.engine.clone(), Box::new(search), window));
        } else if let Some(window) = self.app.more() {
            let _ = self.search.send(Ask::Rows(window));
        }
        if let Some((n, row)) = self.app.ask_preview() {
            self.asked = Instant::now();
            self.preview.ask(n, row);
        }
    }

    fn stop_search(&self) {
        if let Some(h) = lock(&self.live).take() {
            h.cancel();
        }
    }

    fn hear(&mut self, news: News, screen: &Screen) -> std::io::Result<Do> {
        match news {
            News::Found(seq, found) => return Ok(self.app.found(seq, found)),
            News::Names(n) => self.app.names = Some(n),
            News::Preview(n, body) => self.app.previewed(n, body),
            News::History(path, used) => self.app.history_is(&path, used),
            News::Suggested(all) => self.app.suggest(all),
            News::Remembered(says) => {
                self.acting -= 1;
                self.app.notice = Some(good(says));
            }
            News::Index(engine, Ok(fresh)) => {
                self.opening = None;
                self.read = Instant::now();
                // The folders were read again: nothing saves that.
                if fresh.walked {
                    self.save = None;
                }
                self.engine = engine;
                self.asof = fresh.asof;
                self.app.suggest(fresh.suggested);
                self.app.line.past = fresh.past;
                self.app
                    .answers(Index::Ready(self.asof.clone()), fresh.then);
            }
            News::Index(_, Err(why)) => {
                self.opening = None;
                self.app.index = match self.asof.is_empty() {
                    true => Index::Failed(why),
                    false => {
                        self.app.notice = Some(bad(why));
                        Index::Ready(self.asof.clone())
                    }
                };
            }
            News::Acted(acted) => {
                self.acting -= 1;
                self.app.notice = said(acted);
            }
            News::Trashed(path, says) => {
                self.acting -= 1;
                self.app.notice = Some(good(says));
                self.app.trashed(path, SystemTime::now());
            }
            News::NoClipboard(text) => {
                self.acting -= 1;
                screen.copy(&text)?;
                self.app.notice = Some(good("Sent it to the terminal to copy"));
            }
        }
        if self.opening.is_none() && std::mem::take(&mut self.walk_next) {
            self.walk();
        }
        Ok(Do::Nothing)
    }

    /// Do what a key asks for. Outside `None` the interface ends, with the path picked if one
    /// was.
    fn carry_out(
        &mut self,
        then: Do,
        screen: &mut Screen,
    ) -> std::io::Result<Option<Option<PathBuf>>> {
        match then {
            Do::Nothing => {}
            Do::Quit => {
                self.settle(screen);
                return Ok(Some(None));
            }
            Do::Walk => self.walk(),
            // It asks the disk where the entry is, and waits for a search that ranks.
            Do::History(path) => {
                self.asked = Instant::now();
                let (engine, tell) = (self.engine.clone(), self.tell.clone());
                oskit::spawn("history", move || {
                    let used = engine.used_item(&path);
                    let _ = tell.send(News::History(path, used));
                });
            }
            Do::Remember(what, path) => {
                self.acting += 1;
                let (engine, tell) = (self.engine.clone(), self.tell.clone());
                oskit::spawn("remember", move || {
                    let says = actions::remember(&engine, &path, what);
                    let _ = tell.send(News::Remembered(says));
                    let _ = tell.send(News::Suggested(suggested(&engine)));
                });
            }
            Do::Pick(path) => match acts::there(&path) {
                Ok(()) => {
                    let taken = Acted::Copy("path", String::new());
                    actions::record(&self.engine, &path, &taken, &self.app.typed());
                    self.settle(screen);
                    return Ok(Some(Some(path)));
                }
                Err(why) => self.app.notice = Some(bad(why)),
            },
            Do::Go(dir) => match acts::go(&dir, std::env::var_os("DIZZY_GO")) {
                Ok(()) => {
                    self.settle(screen);
                    return Ok(Some(None));
                }
                Err(why) => self.app.notice = Some(bad(why)),
            },
            Do::Act(Act::Edit, path) => {
                let picks = self.app.picks;
                let done = match acts::there(&path) {
                    Ok(()) => screen.lend(|| acts::edit(&path, picks))?,
                    gone => gone,
                };
                // The terminal may have another size now.
                let size = screen.terminal.size()?;
                self.app.resize(size.width, size.height);
                self.app.edited();
                match done {
                    Ok(()) => {
                        let opened = Acted::Opened(path.clone());
                        actions::record(&self.engine, &path, &opened, &self.app.typed());
                    }
                    Err(why) => self.app.notice = Some(bad(why)),
                }
            }
            Do::Act(act, path) => self.act(act, path),
        }
        Ok(None)
    }

    /// Open, show or copy `path` on a thread of its own: each asks another program.
    fn act(&mut self, act: Act, path: PathBuf) {
        self.acting += 1;
        let (engine, typed, tell) = (self.engine.clone(), self.app.typed(), self.tell.clone());
        oskit::spawn("act", move || {
            let acted = match acts::there(&path) {
                Err(why) => Acted::Notice(Some(why)),
                Ok(()) => match act {
                    Act::Reveal => acts::reveal(&path),
                    Act::Copy => Acted::Copy("path", path.display().to_string()),
                    Act::CopyName => {
                        let name = path.file_name().unwrap_or(path.as_os_str());
                        Acted::Copy("name", name.to_string_lossy().into_owned())
                    }
                    Act::Trash => acts::trash(&path),
                    Act::Open | Act::Edit | Act::Go | Act::Menu => acts::open(&path),
                },
            };
            actions::record(&engine, &path, &acted, &typed);
            let news = match acted {
                Acted::Copy(_, text) if acts::remote() || acts::copy(&text).is_err() => {
                    News::NoClipboard(text)
                }
                Acted::Flash(says) if act == Act::Trash => News::Trashed(path, says),
                acted => News::Acted(acted),
            };
            let _ = tell.send(news);
        });
    }

    /// Give what Enter started a moment to begin before the program ends.
    fn settle(&mut self, screen: &Screen) {
        self.stop_search();
        let since = Instant::now();
        while self.acting > 0 {
            let left = Duration::from_secs(1).saturating_sub(since.elapsed());
            match self.news.recv_timeout(left) {
                Ok(News::Acted(_) | News::Remembered(_) | News::Trashed(..)) => self.acting -= 1,
                Ok(News::NoClipboard(text)) => {
                    self.acting -= 1;
                    let _ = screen.copy(&text);
                }
                Ok(_) => {}
                Err(_) => return,
            }
        }
    }

    // The index.

    /// Have `engine` answer once `read` is done with it, on a thread of its own: the time of the
    /// save it read, or none if it read the folders.
    fn open(
        &mut self,
        engine: Engine,
        read: impl FnOnce(&Engine) -> Result<Option<SystemTime>, String> + Send + 'static,
    ) {
        self.opening = Some(engine.clone());
        let tell = self.tell.clone();
        oskit::spawn("open", move || {
            let began = SystemTime::now();
            let fresh = read(&engine).map(|saved| Fresh::of(&engine, saved, began));
            let ready = fresh.is_ok();
            let _ = tell.send(News::Index(engine.clone(), fresh));
            if let Ok(all) = engine.search("", Order::NEWEST.sort()) {
                if ready {
                    let _ = tell.send(News::Names(all.count()));
                }
            }
        });
    }

    /// Read the folders again, into memory: the save is the window's to write.
    fn walk(&mut self) {
        if let Some(e) = &self.opening {
            self.walk_next = !matches!(e.status(), Status::Indexing(_));
            return;
        }
        let engine = Engine::new(self.engine.roots());
        let _ = engine.set_settings(self.engine.settings());
        self.open(engine, |e| {
            attach_history(e);
            read_folders(e)
        });
    }

    /// Follow how far the index is, and take a newer save of the window's. Whether anything
    /// changed that shows.
    fn watch(&mut self) -> bool {
        if let Some(e) = &self.opening {
            // A save being read again answers all the while.
            let now = match e.status() {
                Status::Indexing(Progress::Listing(l)) => Index::Reading(l.entries()),
                Status::Indexing(_) => Index::Opening,
                _ => return false,
            };
            return std::mem::replace(&mut self.app.index, now.clone()) != now;
        }
        let Some(save) = self.save.as_deref() else {
            return false;
        };
        if self.looked.elapsed() < LOOK || self.read.elapsed() < REREAD {
            return false;
        }
        self.looked = Instant::now();
        let now = newest(save);
        if now.is_some() && now != self.saved {
            self.saved = now;
            // One caught half written is read at the next look; until then the last answers.
            self.open(self.engine.clone(), move |e| e.read_save().map(|()| now));
        }
        false
    }
}

fn attach_history(e: &Engine) {
    if let Some(dir) = engine::default_index_dir() {
        e.attach_history(engine::usage_path(&dir));
    }
}

fn read_folders(e: &Engine) -> Result<Option<SystemTime>, String> {
    e.index_once();
    match e.status() {
        Status::Failed(why) => Err(why),
        _ => Ok(None),
    }
}

impl Fresh {
    fn of(engine: &Engine, saved: Option<SystemTime>, began: SystemTime) -> Fresh {
        let now = oskit::now();
        let since = |t: SystemTime| t.duration_since(SystemTime::UNIX_EPOCH).ok();
        let time = saved.and_then(since).map_or(now, |t| t.as_secs() as i64);
        let when = data::when_short(time).replace("Yesterday", "yesterday");
        Fresh {
            walked: saved.is_none(),
            then: saved.unwrap_or(began),
            asof: format!("{} {when}", if saved.is_none() { "read" } else { "saved" }),
            suggested: suggested(engine),
            past: engine.past_searches(PAST),
        }
    }
}

/// What the history suggests for the first view, and why. Asks the disk.
fn suggested(engine: &Engine) -> Vec<(Item, String)> {
    let now = oskit::now();
    let hits = engine.suggestions(HOME_OPENED).into_iter();
    hits.map(|h| (Item::new(h.row, &[]), h.why.describe(now)))
        .collect()
}

/// When the save in `dir` was last written: the time of its newest file, but for those the window
/// has yet to finish.
fn newest(dir: &Path) -> Option<SystemTime> {
    let unfinished = |p: &Path| {
        let ext = p.extension();
        ext.is_some_and(|e| ["tmp", "part", "sort"].iter().any(|u| e == *u))
    };
    let files = std::fs::read_dir(dir).ok()?.flatten().map(|f| f.path());
    let finished = files.filter(|p| !p.ends_with("lock") && !unfinished(p));
    // Not from the list of the folder: Windows' has old times for files that are open.
    let facts = finished.filter_map(|p| std::fs::metadata(p).ok());
    facts
        .filter(|m| m.is_file())
        .filter_map(|m| m.modified().ok())
        .max()
}

fn good(text: impl Into<String>) -> Notice {
    Notice {
        text: text.into(),
        bad: false,
    }
}

fn bad(text: impl Into<String>) -> Notice {
    Notice {
        text: text.into(),
        bad: true,
    }
}

/// What the bottom line says of an act.
fn said(acted: Acted) -> Option<Notice> {
    match acted {
        Acted::Notice(why) => why.map(bad),
        Acted::Copy(what, _) => Some(good(format!("Copied the {what}"))),
        Acted::Opened(path) => {
            let name = path.file_name().unwrap_or(path.as_os_str());
            Some(good(format!("Opened {}", name.to_string_lossy())))
        }
        Acted::Revealed => Some(good("Shown in its folder")),
        Acted::Flash(text) => Some(good(text)),
    }
}

/// The thread that searches. It answers the newest ask alone: rows first, then their number,
/// which takes longer and is counted on a thread of its own, so that the list can scroll
/// meanwhile.
fn searcher(tell: Sender<News>, live: Live) -> Sender<Ask> {
    let (ask, asked) = channel::<Ask>();
    oskit::spawn("search", move || {
        let mut last: Option<(Box<Search>, Arc<Handle>)> = None;
        while let Ok(mut ask) = asked.recv() {
            while let Ok(newer) = asked.try_recv() {
                ask = newer;
            }
            let (window, fresh) = match ask {
                Ask::Search(engine, search, window) => {
                    let h = Arc::new(engine.search_query(search.query.clone(), search.sort));
                    *lock(&live) = Some(Arc::clone(&h));
                    last = Some((search, h));
                    (window, true)
                }
                Ask::Rows(window) => (window, false),
            };
            let Some((search, h)) = &last else { continue };
            let seq = search.seq;
            let found = match h.try_rows(window.from, window.rows) {
                Ok(rows) => {
                    let items = search::items_of(h, window.from, rows, &search.words);
                    Found::Rows(window, items)
                }
                Err(e) => Found::No(e.to_string()),
            };
            let answered = matches!(found, Found::Rows(..));
            if h.cancelled() || tell.send(News::Found(seq, found)).is_err() {
                continue;
            }
            if fresh && answered {
                let (h, tell) = (Arc::clone(h), tell.clone());
                oskit::spawn("count", move || {
                    let quick = h.quick_count();
                    let _ = tell.send(News::Found(seq, Found::Count(quick)));
                    if let Count::AtMost(_) = quick {
                        let n = Count::Exact(h.count());
                        if !h.cancelled() {
                            let _ = tell.send(News::Found(seq, Found::Count(n)));
                        }
                    }
                });
            }
        }
    });
    ask
}

fn previewer(tell: Sender<News>) -> Previewer {
    let documents = Documents::default();
    let read = move |row: &_, stop: &dyn Fn() -> bool| preview::read(row, &documents, stop);
    Previewer::new(OVERDUE, read, move |n, body| {
        let _ = tell.send(News::Preview(n, body));
    })
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod testing {
    use super::state::{App, Do};
    use appcore::data::Item;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use std::path::Path;

    /// A row of 180 KB from 14 November 2023; a folder where the path ends in a slash.
    pub fn file(path: &str) -> Item {
        let is_dir = path.ends_with('/');
        let path = Path::new(path.trim_end_matches('/'));
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        let row = engine::Row {
            ext: name.rsplit_once('.').map_or("", |(_, e)| e).into(),
            name,
            folder: path.parent().unwrap().into(),
            path: path.into(),
            is_dir,
            size: 180 << 10,
            folder_total: false,
            modified: 1_700_000_000,
            created: None,
            accessed: None,
            owner: None,
            flags: None,
        };
        Item::new(row, &[])
    }

    pub fn key(app: &mut App, code: KeyCode) -> Do {
        app.press(KeyEvent::new(code, KeyModifiers::NONE))
    }

    /// Type `text`.
    pub fn press(app: &mut App, text: &str) -> Do {
        let mut last = Do::Nothing;
        for c in text.chars() {
            last = key(app, KeyCode::Char(c));
        }
        last
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_save_is_as_new_as_its_newest_finished_file() {
        let dir = testkit::TempDir::new();
        let write = |name: &str, secs| {
            let at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs);
            let f = std::fs::File::create(dir.path().join(name)).unwrap();
            f.set_modified(at).unwrap();
            Some(at)
        };
        write("names.dz", 10);
        let log = write("log.dz", 20);
        write("lock", 30);
        write("manifest.dz.tmp", 40);
        assert_eq!(super::newest(dir.path()), log);
    }
}
