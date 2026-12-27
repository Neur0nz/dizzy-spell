//! The disk space window: what one folder holds, as a treemap, a list and totals by kind, all
//! of it or only what a search matches. What it shows is made by `appcore::disk` off this
//! thread, one page at a time: the window keeps what it wants to show (`Ask`), and while a
//! page is being made, the last one stays on screen.
//!
//! It is an `App` like the other windows (`App::space`), so that its menus, keys, notices and
//! what can be done to the selected entry are the same everywhere; the shell opens it. Its
//! query line is theirs too (`App::line`): a search there weighs what it matches (`App::weigh`).

mod view;

use engine::Engine;
use iced::advanced::image::Handle;
use iced::widget::scrollable::AbsoluteOffset;
use iced::widget::{operation, Id};
use iced::{Size, Task};
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use appcore::disk::{self, Ask, Entry, No, Page, Pixels, Selected, Stop, Tab};
use appcore::themes::Theming;
use appcore::tidy::Rule;

use crate::drive::{self, Drives};
use crate::ease::Eases as _;
use crate::tidy::{self, Tidy};
use crate::tokens as tk;
use crate::tray::{self, Tray};
use crate::treemap::{self, Deed};
use crate::{after, blocking, data, finishing, let_go, startup, store, system};
use crate::{App, Filter, Item, Message, Press, DOUBLE_CLICK};

pub use view::view;

/// The window's size as it opens.
pub const SIZE: Size = Size::new(1180.0, 780.0);

/// Whether this system has the window: not a phone, which shows one window at a time.
pub fn offered() -> bool {
    !cfg!(target_os = "android") && !system::touch()
}

/// The list, for scrolling (operations reach every window).
const LIST: &str = "space-list";

/// How long the picture before stays beneath a new one (`Treemap::before`).
const BENEATH: Duration = Duration::from_secs(1);
/// A page the person waits for longer than this says that it is being made.
const PATIENCE: Duration = Duration::from_millis(300);

pub struct Window {
    ask: Ask,
    page: Option<Page>,
    /// A page newer than the one on screen that is not what the window wants any more: the
    /// next one starts from it.
    newer: Option<Page>,
    picture: Option<(Pixels, Handle)>,
    /// The one before it, and the page (`seq`) that took its place.
    before: Option<(u64, Handle)>,
    names: Vec<treemap::Name>,
    /// Why there is no page for what is asked.
    trouble: Option<No>,
    loading: Option<Loading>,
    /// The pages asked for, counted: one that was stopped is not taken for a later one.
    seq: u64,
    /// The index's generation as of the last page, or as of the last try that came to none.
    seen: Option<u64>,
    /// When the last look at the index as it was then ended, and how long it took.
    looked: Option<(Instant, Duration)>,
    /// A page for a change on the disk is due (`Msg::Due`).
    due: bool,
    /// The box the pointer rests on.
    over: Option<(u32, Option<Box<Item>>)>,
    /// Where the list is scrolled to, which the list itself writes here (`scrolled`), and its
    /// height.
    scroll: Cell<f32>,
    height: f32,
    /// Scroll to the selected line once the page is there.
    reveal: bool,
    /// The line to select once it is read.
    line: Option<usize>,
    last_click: Option<(usize, Instant)>,
    /// Whether the query line was typed in last, and not the list, the map or the folders used:
    /// what Tab goes on with.
    pub typing: bool,
    /// What is set aside to delete.
    pub tray: Tray,
    /// The drives, and what was measured of them beside the index.
    pub drives: Drives,
    /// What can likely go.
    tidy: Tidy,
}

struct Loading {
    ask: Ask,
    stop: Arc<Stop>,
    since: Instant,
    /// The index as this was asked for, and whether the page is to be of that or a later one.
    generation: u64,
    fresh: bool,
}

impl Drop for Window {
    fn drop(&mut self) {
        if let Some(l) = &self.loading {
            l.stop.stop();
        }
    }
}

#[derive(Debug, Clone)]
pub enum Msg {
    /// Page `.0` was made, in this long.
    Made(u64, Box<Result<Page, No>>, Duration),
    /// Time for a page for what changed on the disk.
    Due,
    /// Show this folder, all of it or what this search matches in it.
    Show(PathBuf, String),
    Go(PathBuf),
    /// The folder above.
    Up,
    Tab(Tab),
    Map(Deed),
    /// The entry of a box of this page, read for what the person did to it.
    Read(Box<Page>, Entry, Then, Option<Box<Item>>),
    /// The picture before the one of page `.0` is not needed any more.
    Settled(u64),
    Row(usize),
    RowMenu(usize),
    /// Open or close the folder on this line, in place.
    Toggle(usize),
    /// Weigh only the files of one type.
    Ext(String),
    /// The list was scrolled to rows whose entries are not read yet (`Window::scrolled`).
    Scrolled,
    Height(Size),
    /// Show the folder in the file manager.
    Browse,
    Tray(tray::Msg),
    Tidy(tidy::Msg),
    Drive(drive::Msg),
}

/// What a box's entry is read for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Then {
    Name(u32),
    Select,
    Menu,
}

fn say(m: Msg) -> Message {
    Message::Space(m)
}

impl Window {
    fn new(folder: PathBuf, lens: String, theming: Theming) -> Window {
        Window {
            ask: Ask {
                folder,
                lens,
                colours: appcore::treemap::Look::of(&theming.tokens()),
                rows: 0..40,
                ..Ask::default()
            },
            page: None,
            newer: None,
            picture: None,
            before: None,
            names: Vec::new(),
            trouble: None,
            loading: None,
            seq: 0,
            seen: None,
            looked: None,
            due: false,
            over: None,
            scroll: Cell::new(0.0),
            height: 300.0,
            reveal: false,
            line: None,
            last_click: None,
            typing: false,
            tray: Tray::default(),
            drives: Drives::default(),
            tidy: Tidy::default(),
        }
    }

    /// The selected entry, for the menus and keys every window has.
    pub fn selected_item(&self) -> Option<&Item> {
        Some(&self.selected()?.item)
    }

    /// What the menu has for the drive the window is on.
    pub fn offers_drive(&self) -> Option<(String, Message)> {
        self.drives.offers(self.page.as_ref()?)
    }

    /// What the menu has for the "Clean up" list while that shows: to set aside all that a rule
    /// found, and to look for copies.
    pub fn offers_tidy(&self) -> Vec<(String, Message)> {
        let page = self.page.as_ref();
        let Some(page) = page.filter(|p| p.ask.tab == Tab::Tidy && p.ask.lens.is_empty()) else {
            return Vec::new();
        };
        let all = |s: &disk::Suggestion| {
            let words = format!("Set aside: {} ({})", s.rule.name(), data::size(s.bytes));
            (words, tidy::say(tidy::Msg::Aside(s.rule)))
        };
        let (words, msg) = self.tidy.offers();
        let look = (words.to_string(), msg);
        page.tidy().iter().map(all).chain([look]).collect()
    }

    /// Set all that `rule` found in the folder shown aside.
    fn set_aside(&self, rule: Rule) -> Task<Message> {
        let Some(page) = self.page.clone() else {
            return Task::none();
        };
        // Off this thread: names may be read from the disk.
        let work = move || {
            let all = page.suggested(rule);
            let copy = |p: &Path| page.copy_of(p).filter(|_| rule == Rule::Copies);
            let picked = |(path, size): (PathBuf, u64)| tray::Picked {
                beside: page.measured_of(&path),
                copy: copy(&path).cloned().map(Box::new),
                path,
                size,
            };
            all.into_iter().map(picked).collect()
        };
        blocking(work, |all| say(Msg::Tray(tray::Msg::All(all))))
    }

    /// Look for what can go, and show what is known of that by now.
    fn tidy_up(&mut self, engine: &Engine) -> Task<Message> {
        let (page, places) = (self.page.as_ref(), self.tray.places());
        let look = self.tidy.look(page, engine, places, self.drives.beside());
        self.ask.found = self.tidy.found().clone();
        look
    }

    /// Whether `path` is in one of the indexed places: only what is may be set aside to delete.
    /// The rest of a drive is the system's and the programs', and is shown for its size.
    pub fn indexed(&self, path: &Path) -> bool {
        self.page.as_ref().is_some_and(|p| p.indexed(path))
    }

    fn selected(&self) -> Option<&Selected> {
        self.page.as_ref()?.selected.as_ref()
    }

    /// Whether the person waits for a page long enough to be told.
    pub fn waiting(&self) -> bool {
        self.loading.is_some() && !self.shows_place()
    }

    /// Whether the search that says what to weigh cannot be weighed.
    fn lens_trouble(&self) -> bool {
        matches!(self.trouble, Some(No::Lens(_)))
    }

    /// Whether the page on screen is of the folder and the search asked for.
    fn shows_place(&self) -> bool {
        self.page
            .as_ref()
            .is_some_and(|p| p.ask.folder == self.ask.folder && p.ask.lens == self.ask.lens.trim())
    }

    /// Make a page for what is wanted now, unless the one on screen already is it; `fresh`
    /// also for what changed on the disk. One page is made at a time, and `made` goes on to
    /// what is wanted by then: another page at once, one for a change after its rest.
    fn want(&mut self, engine: &Engine, fresh: bool) -> Task<Message> {
        self.ask.rows = self.rows();
        if let Some(l) = &self.loading {
            // Of a folder or a search nobody waits for any more.
            if l.ask.folder != self.ask.folder || l.ask.lens != self.ask.lens {
                l.stop.stop();
            }
            return Task::none();
        }
        // Asked for again once that is done (`drive::Msg::Less`).
        if self.drives.taking_out() {
            return Task::none();
        }
        let beside = self.drives.beside().clone();
        let old = self.newer.as_ref().or(self.page.as_ref());
        let shown = self.newer.is_none() && self.trouble.is_none();
        let is_it = |p: &&Page| !fresh && shown && p.answers(&self.ask) && p.is_with(&beside);
        if let Some(p) = old.filter(is_it) {
            // It may be older than the last try, which came to no page: a search refused.
            self.seen = Some(p.generation());
            return self.changed(engine);
        }
        // A new search, or a first page, is of the index as it is now.
        let fresh = fresh || old.is_none_or(|p| p.ask.lens != self.ask.lens.trim());
        let old = old.cloned();
        self.seq += 1;
        let (seq, ask) = (self.seq, self.ask.clone());
        let stop = Arc::new(Stop::default());
        self.loading = Some(Loading {
            ask: ask.clone(),
            stop: stop.clone(),
            since: Instant::now(),
            generation: engine.generation(),
            fresh,
        });
        let engine = engine.clone();
        blocking(
            move || {
                let from = Instant::now();
                let made = disk::load(&engine, &beside, ask, old.as_ref(), fresh, &stop);
                (Box::new(made), from.elapsed())
            },
            move |(made, took)| say(Msg::Made(seq, made, took)),
        )
    }

    fn made(
        &mut self,
        engine: &Engine,
        seq: u64,
        made: Result<Page, No>,
        took: Duration,
    ) -> Task<Message> {
        if seq != self.seq {
            return Task::none();
        }
        let Some(l) = self.loading.take() else {
            return Task::none();
        };
        if l.fresh {
            self.looked = Some((Instant::now(), took));
        }
        match &made {
            Ok(page) => self.seen = Some(page.generation()),
            Err(No::Stopped) => {}
            Err(_) => self.seen = Some(l.generation),
        }
        let same_place = l.ask.folder == self.ask.folder && l.ask.lens == self.ask.lens;
        let mut show = match &made {
            Ok(page) => Task::batch([self.drives.look(page), self.drives.fill(page)]),
            Err(_) => Task::none(),
        };
        match made {
            Ok(page) if same_place && l.ask.selected == self.ask.selected => {
                // What has gone is not asked for again.
                if page.ask.folder != self.ask.folder {
                    self.ask.folder = page.ask.folder.clone();
                    show = show.chain(self.scroll_to_top());
                }
                self.ask.selected = page.ask.selected.clone();
                self.trouble = None;
                let_go(self.newer.take());
                show = show.chain(self.show(page));
            }
            Ok(page) => {
                let_go(self.newer.replace(page));
                self.trouble = self.trouble.take().filter(|_| !same_place);
            }
            Err(No::Stopped) => {}
            Err(why) if same_place => {
                if why == No::NoIndex {
                    let_go((self.page.take(), self.newer.take()));
                    self.picture = None;
                }
                self.trouble = Some(why);
            }
            Err(_) => {}
        }
        // Scrolled meanwhile, where the page before had what came in view.
        self.ask.rows = self.rows();
        let beside = self.drives.beside();
        let wanted = match (&self.trouble, &self.newer, &self.page) {
            // Told why not: only another ask or a change tries once more.
            (Some(_), ..) => false,
            (_, Some(_), _) | (_, _, None) => true,
            (_, _, Some(p)) => !p.answers(&self.ask) || !p.is_with(beside),
        };
        let next = match wanted {
            true => self.want(engine, false),
            false => self.changed(engine),
        };
        let tidy = self.tidy_up(engine);
        Task::batch([show, next, tidy])
    }

    fn show(&mut self, page: Page) -> Task<Message> {
        let mut settle = Task::none();
        let kept = match (&self.picture, &page.picture) {
            (Some((now, _)), Some(p)) => now.same(&p.pixels),
            (None, None) => true,
            _ => false,
        };
        if !kept {
            let seq = self.seq;
            self.before = self.picture.take().map(|(_, h)| (seq, h));
            self.picture = page.picture.as_ref().map(|p| {
                let (w, h) = (u32::from(p.map.area.width), u32::from(p.map.area.height));
                (p.pixels.clone(), Handle::from_rgba(w, h, p.pixels.take()))
            });
            if self.before.is_some() {
                settle = after(BENEATH, say(Msg::Settled(seq)));
            }
            self.over = None;
        }
        let names = |p: &Page| p.picture.as_ref().map(Arc::as_ptr);
        if self.page.as_ref().map(names) != Some(names(&page)) {
            let map = page.picture.as_ref().map(|p| &p.map);
            self.names = map.map(treemap::names).unwrap_or_default();
        }
        // The one before may hold the last of an index that was replaced.
        let_go(self.page.replace(page));
        // The list may have got shorter.
        let back = self.scroll_to(self.scroll.get());
        let line = self.line.is_some_and(|i| self.select_line(i));
        let scroll = if std::mem::take(&mut self.reveal) || line {
            self.reveal()
        } else {
            Task::none()
        };
        Task::batch([settle, back.chain(scroll)])
    }

    /// Follow the index, which may have changed, or its state: a page for that is made after a
    /// rest, however the page on screen came about. What a person asks for never waits for it.
    pub fn changed(&mut self, engine: &Engine) -> Task<Message> {
        // A page being made asks again once it is there (`made`).
        if self.due || self.loading.is_some() || self.seen == Some(engine.generation()) {
            return Task::none();
        }
        self.due = true;
        let wait = self.looked.map_or(Duration::ZERO, |(at, took)| {
            disk::due(self.page.as_ref(), took, at, Instant::now())
        });
        after(wait, say(Msg::Due))
    }

    fn row(&self) -> f32 {
        tk::sizes().row
    }

    /// The rows in view.
    fn rows(&self) -> std::ops::Range<usize> {
        let top = self.scroll.get();
        let first = (top / self.row()).max(0.0) as usize;
        let last = ((top + self.height) / self.row()).ceil().max(0.0) as usize;
        first..last
    }

    /// The list is scrolled to `y`. Whether to ask for what is in view then (`Msg::Scrolled`),
    /// as some of it is not read yet: the list draws itself while it scrolls, so there is
    /// nothing else for the window to do. A page being made goes on to it once it is there.
    fn scrolled(&self, y: f32) -> bool {
        self.scroll.set(y.min(self.furthest()));
        let page = self.page.as_ref().filter(|_| self.loading.is_none());
        page.is_some_and(|p| !p.covers(&self.rows()))
    }

    /// How far down the list goes.
    fn furthest(&self) -> f32 {
        let rows = self.page.as_ref().map_or(0, Page::rows);
        (rows as f32 * self.row() - self.height).max(0.0)
    }

    /// Scroll the list the least that puts its selected line in view.
    fn reveal(&mut self) -> Task<Message> {
        match self.selected().and_then(|s| s.line) {
            Some(i) => self.scroll_to_line(i),
            None => Task::none(),
        }
    }

    fn scroll_to_line(&mut self, line: usize) -> Task<Message> {
        let top = line as f32 * self.row();
        let least = (top + self.row() - self.height).max(0.0);
        self.scroll_to(self.scroll.get().clamp(least, top.max(least)))
    }

    /// Scroll the list to `y`, or as far as it goes. The list is told: it says nothing itself
    /// when it gets shorter, and would scroll back once it is longer again.
    fn scroll_to(&mut self, y: f32) -> Task<Message> {
        let to = y.min(self.furthest());
        if self.scroll.replace(to) == to {
            return Task::none();
        }
        operation::scroll_to(Id::new(LIST), AbsoluteOffset { x: 0.0, y: to })
    }

    fn scroll_to_top(&mut self) -> Task<Message> {
        self.scroll.set(0.0);
        operation::scroll_to(Id::new(LIST), AbsoluteOffset { x: 0.0, y: 0.0 })
    }

    fn go(&mut self, folder: PathBuf) -> Task<Message> {
        self.typing = false;
        if folder == self.ask.folder {
            return Task::none();
        }
        // Up: what one came from is selected there.
        let from = std::mem::replace(&mut self.ask.folder, folder);
        let child = from
            .ancestors()
            .find(|p| p.parent() == Some(&self.ask.folder))
            .map(Path::to_path_buf)
            .or_else(|| self.ask.folder.as_os_str().is_empty().then_some(from));
        self.reveal = child.is_some();
        self.ask.selected = child;
        self.line = None;
        self.over = None;
        self.trouble = None;
        self.scroll_to_top()
    }

    fn select_line(&mut self, i: usize) -> bool {
        self.typing = false;
        let Some(page) = &mut self.page else {
            return false;
        };
        if !page.select_line(i) {
            return false;
        }
        self.line = None;
        self.ask.selected = page.ask.selected.clone();
        true
    }

    /// Select line `i` and bring it in view, once it is read if it is not yet.
    fn move_to(&mut self, i: usize) -> Task<Message> {
        if !self.select_line(i) {
            self.line = Some(i);
        }
        self.scroll_to_line(i)
    }

    /// The folder a search here is of, unless that is all there is.
    pub fn searched(&self, engine: &Engine) -> Option<PathBuf> {
        let folder = &self.ask.folder;
        let all = folder.as_os_str().is_empty() || *folder == disk::start(engine);
        (!all).then(|| folder.clone())
    }

    /// The path of the folder on line `i`.
    fn folder_at(&self, i: usize) -> Option<PathBuf> {
        let page = self.page.as_ref()?;
        page.lines().get(i)?.folder?;
        Some(page.entry(i)?.row.path.clone())
    }

    fn toggle(&mut self, i: usize) {
        self.typing = false;
        let line = self.page.as_ref().and_then(|p| p.lines().get(i));
        if let Some(Entry::Rule(r)) = line.map(|l| l.item) {
            self.toggle_rule(r);
        } else if let Some(p) = self.folder_at(i).filter(|_| self.ask.tab == Tab::Contents) {
            if !self.ask.open.remove(&p) {
                self.ask.open.insert(p);
            }
        }
    }

    fn toggle_rule(&mut self, r: Rule) {
        if !self.ask.rules.remove(&r) {
            self.ask.rules.insert(r);
        }
    }

    /// Select an entry read for a box of the page `of`, its line shown: the folders it lies in
    /// open. Whether it is selected already: once the index has changed, the next page does it.
    fn pick(&mut self, of: &Page, item: Entry, entry: Item) -> bool {
        // The window went on to another folder, such as when the click was half a double one.
        if of.ask.folder != self.ask.folder {
            return false;
        }
        self.typing = false;
        let path = entry.row.path.clone();
        let Some(page) = &mut self.page else {
            return false;
        };
        let now = page.same_state(of);
        if now {
            page.select(item, entry);
        }
        self.ask.selected = Some(path.clone());
        self.line = None;
        if self.ask.tab == Tab::Contents {
            for p in path.ancestors().skip(1) {
                if p == self.ask.folder || p.as_os_str().is_empty() {
                    break;
                }
                // Above the places indexed there is nothing to open.
                self.ask.open.insert(p.to_path_buf());
            }
        }
        self.reveal = true;
        now
    }

    /// Weigh only what `lens` matches.
    fn weigh(&mut self, lens: String) -> Task<Message> {
        if lens == self.ask.lens {
            return Task::none();
        }
        self.ask.lens = lens;
        self.trouble = None;
        self.line = None;
        self.scroll_to_top()
    }

    fn on_map(&mut self, deed: Deed) -> Task<Message> {
        let tile = match deed {
            Deed::Sized(area) => {
                self.ask.area = Some(area);
                return Task::none();
            }
            Deed::Over(None) => {
                self.over = None;
                return Task::none();
            }
            Deed::Over(Some(t)) | Deed::Click(t) | Deed::DoubleClick(t) | Deed::RightClick(t) => t,
        };
        let Some(page) = &self.page else {
            return Task::none();
        };
        let map = page.picture.as_ref().map(|p| &p.map);
        let Some(mut hit) = map.and_then(|m| m.tiles.get(tile as usize)) else {
            return Task::none();
        };
        let then = match deed {
            Deed::Over(_) => {
                self.over = Some((tile, None));
                Then::Name(tile)
            }
            Deed::RightClick(_) => Then::Menu,
            Deed::DoubleClick(_) => {
                // Into the folder, or the one the file is in.
                while hit.folder.is_none() {
                    hit = &map.expect("it has the tile").tiles[hit.up as usize];
                }
                let page = page.clone();
                let Some(item) = hit.item else {
                    return Task::none();
                };
                return blocking(
                    move || page.read(item),
                    |entry| match entry {
                        Some(e) => say(Msg::Go(e.row.path)),
                        None => Message::Noop,
                    },
                );
            }
            _ => Then::Select,
        };
        let Some(item) = hit.item else {
            return Task::none();
        };
        // A box of many small files has a name and no more.
        if item.is_many() && !matches!(then, Then::Name(_)) {
            return Task::none();
        }
        // Off this thread: with the least memory, names are read from the disk.
        let page = page.clone();
        blocking(
            move || {
                let entry = page.read(item).map(Box::new);
                (Box::new(page), entry)
            },
            move |(page, entry)| say(Msg::Read(page, item, then, entry)),
        )
    }

    fn key(&mut self, key: Press) -> Task<Message> {
        let Some(page) = &self.page else {
            return Task::none();
        };
        let n = page.lines().len();
        let at = self.line.or(self.selected().and_then(|s| s.line));
        let screen = ((self.height / self.row()) as usize)
            .saturating_sub(1)
            .max(1);
        let last = n.saturating_sub(1);
        let line = at.and_then(|i| Some((i, page.lines().get(i)?)));
        let to = match (key, at) {
            _ if n == 0 => return Task::none(),
            (Press::Left, Some(_)) => match line {
                Some((i, l)) if l.open => {
                    self.toggle(i);
                    return Task::none();
                }
                // To the folder it lies in.
                Some((i, l)) => match page.lines()[..i].iter().rposition(|p| p.depth < l.depth) {
                    // Which cannot be selected.
                    Some(up) if matches!(page.lines()[up].item, Entry::Rule(_)) => {
                        self.toggle(up);
                        return Task::none();
                    }
                    Some(up) => up,
                    None => return Task::none(),
                },
                None => return Task::none(),
            },
            (Press::Right, Some(_)) => match line {
                Some((i, l)) if l.open => (i + 1).min(last),
                Some((i, _)) => {
                    self.toggle(i);
                    return Task::none();
                }
                None => return Task::none(),
            },
            // None of its lines can be selected while all are closed.
            (Press::Right, None) if self.ask.tab == Tab::Tidy => {
                let all = page.tidy().iter().map(|s| s.rule);
                self.ask.rules = all.collect();
                return Task::none();
            }
            (Press::Left | Press::Right, None) => return Task::none(),
            (Press::Down | Press::PageDown, None) | (Press::CtrlHome, _) => 0,
            (Press::Up | Press::PageUp, None) | (Press::CtrlEnd, _) => last,
            (Press::Up, Some(i)) => i.saturating_sub(1),
            (Press::Down, Some(i)) => (i + 1).min(last),
            (Press::PageUp, Some(i)) => i.saturating_sub(screen),
            (Press::PageDown, Some(i)) => (i + screen).min(last),
            _ => return Task::none(),
        };
        // Over a line that stands for many, on the same way.
        let one = |i: &usize| page.lines().get(*i).is_none_or(|l| !l.item.is_many());
        let down = at.is_none_or(|at| to > at);
        let next = match down {
            true => {
                let back = at.map_or(0, |at| at + 1)..to;
                (to..n).chain(back.rev()).find(one)
            }
            false => (0..=to).rev().chain(to + 1..at.unwrap_or(n)).find(one),
        };
        next.map_or_else(Task::none, |i| self.move_to(i))
    }

    fn set_tab(&mut self, tab: Tab) -> Task<Message> {
        self.typing = false;
        if tab == self.ask.tab {
            return Task::none();
        }
        self.ask.tab = tab;
        self.line = None;
        self.reveal = self.ask.selected.is_some();
        self.scroll_to_top()
    }
}

/// What the window does with a key before the keys every window has.
pub fn key(app: &mut App, key: Press) -> Option<Task<Message>> {
    let offered = app.suggestions();
    let asked = !app.line.text.is_empty() || !app.line.filters.is_empty();
    let w = app.space.as_mut()?;
    if matches!(
        key,
        Press::Left | Press::Right | Press::Tab | Press::ShiftTab
    ) && w.tray.turn()
    {
        return Some(Task::none());
    }
    if let Some(m) = w.tray.key(key) {
        return Some(app.update(say(Msg::Tray(m))));
    }
    let task = match key {
        Press::Delete => return Some(app.update(say(Msg::Tray(tray::Msg::Toggle)))),
        Press::Up
        | Press::Down
        | Press::PageUp
        | Press::PageDown
        | Press::CtrlHome
        | Press::CtrlEnd
        | Press::Left
        | Press::Right => w.key(key),
        // What is typed goes on first (`App::press`): Tab writes in what is suggested, Esc takes
        // that back, or clears the search.
        Press::Tab if offered.is_some() => return None,
        Press::ShiftTab if offered.is_some_and(|(_, _, cycling)| cycling) => return None,
        Press::Esc if asked => return None,
        Press::Tab | Press::ShiftTab => {
            let at = Tab::ALL.iter().position(|&t| t == w.ask.tab).unwrap_or(0);
            let n = Tab::ALL.len();
            let to = if key == Press::Tab {
                at + 1
            } else {
                at + n - 1
            };
            w.set_tab(Tab::ALL[to % n])
        }
        Press::Backspace => return Some(app.update(say(Msg::Up))),
        Press::Enter => {
            let item = w.selected_item()?;
            let to = match item.row.is_dir {
                true => say(Msg::Go(item.row.path.clone())),
                false => Message::Open,
            };
            return Some(app.update(to));
        }
        Press::Esc => {
            w.ask.selected = None;
            if let Some(p) = &mut w.page {
                p.select_none();
            }
            Task::none()
        }
        Press::CtrlI | Press::CtrlO | Press::CtrlShiftD => Task::none(),
        _ => return None,
    };
    let more = w.want(&app.engine, false);
    Some(Task::batch([task, more]))
}

impl App {
    /// A disk space window over `engine`, at `folder` and with only what `lens` matches
    /// weighed; at the start (`disk::start`) with neither.
    pub fn space(
        engine: Engine,
        theming: Theming,
        folder: Option<PathBuf>,
        lens: String,
    ) -> (Self, Task<Message>) {
        let mut app = App::blank(engine);
        app.theming = theming;
        app.tokens = tk::palette(&theming.tokens());
        app.width = SIZE.width;
        app.store_dir = store::default_dir();
        let prefs = store::Prefs::load(app.store_dir.as_deref());
        let layouts = app.ready_line(&prefs);
        app.write_line(&lens);
        let lens = app.line.typed_so_far();
        let folder = folder.unwrap_or_else(|| disk::start(&app.engine));
        let mut w = Window::new(folder, lens, theming);
        let first = w.want(&app.engine, true);
        // Tests leave the person's own folder alone.
        let dir = app.store_dir.clone().filter(|_| !cfg!(test));
        let places = w.tray.open(&app.engine, dir);
        let kept = app.engine.index_folder().map(|f| f.now);
        let drives = w.drives.open(kept);
        app.space = Some(Box::new(w));
        let past = app.suggest();
        startup::mark("space_new");
        (app, Task::batch([first, places, drives, layouts, past]))
    }

    /// Weigh what the query line says, in the folder it names where it has one: that is the one
    /// the window shows from then on, and no token.
    pub(crate) fn weigh(&mut self) -> Task<Message> {
        let folder = self.line.scope.take();
        // A filter still being typed (`type:im`) is no search to refuse yet.
        let lens = self.line.typed_so_far();
        let Some(w) = &mut self.space else {
            return Task::none();
        };
        let top = w.weigh(lens);
        let go = folder.map_or_else(Task::none, |f| w.go(f));
        let more = w.want(&self.engine, false);
        Task::batch([top, go, more])
    }

    pub(crate) fn space_update(&mut self, m: Msg) -> Task<Message> {
        let Some(w) = &mut self.space else {
            return Task::none();
        };
        let engine = &self.engine;
        let task = match m {
            Msg::Made(seq, made, took) => return w.made(engine, seq, *made, took),
            Msg::Due => {
                w.due = false;
                if w.page.is_none() {
                    // There may be an index by now: it is being added up until that is known.
                    w.trouble = w.trouble.take().filter(|t| *t != No::NoIndex);
                }
                return w.want(engine, true);
            }
            Msg::Show(folder, lens) => {
                self.write_line(&lens);
                self.line.scope = Some(folder);
                return self.search_line();
            }
            Msg::Go(folder) => w.go(folder),
            Msg::Up => match disk::above(&w.ask.folder) {
                Some(up) => w.go(up),
                None => Task::none(),
            },
            Msg::Tab(tab) => {
                w.tray.review = false;
                w.set_tab(tab)
            }
            Msg::Map(deed) => w.on_map(deed),
            Msg::Read(_, _, Then::Name(tile), entry) => {
                if let Some((at, name)) = &mut w.over {
                    if *at == tile {
                        *name = entry;
                    }
                }
                return Task::none();
            }
            Msg::Read(_, _, _, None) => return Task::none(),
            Msg::Read(of, item, then, Some(entry)) => {
                let picked = w.pick(&of, item, *entry);
                let more = w.want(engine, false);
                return match then {
                    Then::Menu if picked => Task::batch([more, self.open_context_menu()]),
                    _ => more,
                };
            }
            Msg::Settled(seq) => {
                w.before = w.before.take().filter(|(at, _)| *at != seq);
                // The picture that shows was over it.
                return self.same();
            }
            Msg::Row(i) => {
                let now = Instant::now();
                let twice = w
                    .last_click
                    .is_some_and(|(at, when)| at == i && now - when < DOUBLE_CLICK);
                w.last_click = (!twice).then_some((i, now));
                if !w.select_line(i) {
                    return Task::none();
                }
                if twice {
                    return key(self, Press::Enter).unwrap_or_else(Task::none);
                }
                Task::none()
            }
            Msg::RowMenu(i) => {
                if !w.select_line(i) {
                    return Task::none();
                }
                return self.open_context_menu();
            }
            Msg::Toggle(i) => {
                w.toggle(i);
                Task::none()
            }
            Msg::Ext(ext) => {
                let list = w.set_tab(Tab::Contents);
                // Beside what else is searched for, as the list of types was of that; but one that
                // makes no token (it has a space, say) is a search of its own.
                let search = match Filter::parse(&format!("ext:{ext}")) {
                    Some(f) => self.add_filter(f),
                    None => {
                        self.write_line(&format!("ext:\"{ext}\""));
                        self.search_line()
                    }
                };
                return Task::batch([list, search, self.weigh()]);
            }
            Msg::Scrolled => Task::none(),
            Msg::Height(size) => {
                w.height = size.height;
                w.scroll_to(w.scroll.get())
            }
            Msg::Tray(m) => {
                match m {
                    tray::Msg::Said(why) => {
                        self.notice = why;
                        return Task::none();
                    }
                    tray::Msg::Back(why) => {
                        self.notice = why;
                        return w.drives.back(w.page.as_ref());
                    }
                    _ => {}
                }
                // Not of a page that is on its way out: what is selected is what shows.
                let item = w.selected_item();
                if let Some(i) = item.filter(|_| matches!(m, tray::Msg::Toggle)) {
                    if !w.indexed(&i.row.path) {
                        let why = "Only what is in an indexed folder can be set aside here.";
                        self.notice = Some(why.into());
                        return Task::none();
                    }
                }
                let page = w.page.as_ref();
                let selected = item.map(|i| tray::Picked {
                    path: i.row.path.clone(),
                    size: i.row.size,
                    beside: page.map_or((0, 0), |p| p.measured_of(&i.row.path)),
                    // In its list, that is why it goes.
                    copy: page
                        .filter(|p| p.ask.tab == Tab::Tidy)
                        .and_then(|p| p.copy_of(&i.row.path))
                        .cloned()
                        .map(Box::new),
                });
                let drives = match &m {
                    tray::Msg::Done(done) => w.drives.gone(&done.gone()),
                    tray::Msg::Places(_) => {
                        let places = w.tray.update(m, engine, selected);
                        return Task::batch([places, w.tidy_up(engine)]);
                    }
                    _ => return w.tray.update(m, engine, selected),
                };
                let tray = w.tray.update(m, engine, selected);
                return Task::batch([tray, drives, w.want(engine, false)]);
            }
            Msg::Drive(drive::Msg::Said(why)) => {
                self.notice = why;
                return Task::none();
            }
            // Only to be drawn: what the window shows stays as it is.
            Msg::Drive(drive::Msg::Tick(seq)) => return w.drives.tick(seq),
            Msg::Drive(m) => w.drives.update(m, engine, w.page.as_ref()),
            Msg::Tidy(m) => {
                let more = match &m {
                    // Only to be drawn.
                    tidy::Msg::Tick(_) => return w.tidy.update(m, None, engine, None),
                    tidy::Msg::Toggle(r) => {
                        w.toggle_rule(*r);
                        Task::none()
                    }
                    tidy::Msg::Show(r) => {
                        w.tray.review = false;
                        w.ask.rules = [*r].into();
                        w.set_tab(Tab::Tidy)
                    }
                    tidy::Msg::Aside(r) => return w.set_aside(*r),
                    _ => Task::none(),
                };
                let (page, places) = (w.page.as_ref(), w.tray.places());
                let work = w.tidy.update(m, page, engine, places);
                Task::batch([more, work, w.tidy_up(engine)])
            }
            Msg::Browse => {
                let folder = w.ask.folder.clone();
                return finishing(
                    move || {
                        let e = system::open(&folder).err()?;
                        Some(format!("{}: {e}", folder.display()))
                    },
                    |trouble| Message::Acted(crate::Acted::Notice(trouble)),
                );
            }
        };
        let more = w.want(engine, false);
        Task::batch([task, more])
    }

    /// The window paints in another theme: the treemap's colours too.
    pub(crate) fn space_colours(&mut self) -> Task<Message> {
        let Some(w) = &mut self.space else {
            return Task::none();
        };
        w.ask.colours = appcore::treemap::Look::of(&self.theming.tokens());
        w.want(&self.engine, false)
    }
}

#[cfg(test)]
mod tests;
