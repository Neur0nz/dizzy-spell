//! Dizzy Spell interface: the full window and the small summon window (`shell`), built to
//! docs/design/design-system.md and its tokens. What the window works out rather than draws is
//! in the `appcore` crate.
//!
//! A library so that the desktop binary (`bin/dizzy-spell.rs`) and the Android app (`crates/android`,
//! a shared library the activity loads) run the same window.

pub mod a11y;
mod advanced;
mod app;
mod autostart;
pub mod backswipe;
mod bar;
mod bottom_sheet;
mod crash;
#[cfg(not(target_os = "android"))]
mod curl;
mod deeds;
mod desk;
mod drive;
mod ease;
mod ending;
mod executor;
mod field;
mod fileicons;
mod focus;
mod focus_told;
mod fonts;
mod found;
mod glass;
mod glide;
mod icons;
mod inside;
mod keymap;
mod launch;
mod layouts;
mod lines;
mod message;
mod motion;
mod picking;
mod pictures;
mod places;
mod pointed;
mod pressed_at;
mod preview;
mod procs;
mod quiet;
mod recycle;
mod renderer;
mod select;
mod settings;
mod sheetgrid;
mod sheets;
mod shell;
#[cfg(windows)]
mod shellmenu;
mod shown;
mod signal;
mod slots;
mod slow;
mod smoothing;
pub mod softkeys;
mod space;
mod startup;
mod steady;
mod styles;
mod switch;
pub mod system;
#[cfg(target_os = "linux")]
mod system_linux;
#[cfg(windows)]
mod system_windows;
mod tall;
#[cfg(test)]
mod testing;
mod textfile;
mod thumbs;
mod tidy;
mod tip;
mod tokens;
mod touch;
mod tray;
mod treemap;
mod tween;
mod updates;
mod usage;
mod view;
mod watch;
#[cfg(windows)]
mod win;
#[cfg(windows)]
mod winicon;
#[cfg(windows)]
mod winplace;
#[cfg(windows)]
mod winshell;
mod work;
mod wrap;

// The window's logic lives in `appcore`; these keep its old paths (`crate::data`).
pub use appcore::actions::{Acted, Action, Remember};
use appcore::columns::{Column, Table};
pub use appcore::home::{FirstView, Home};
pub use appcore::keys::{Keyboards, Press};
pub use appcore::menu::{self, Anchor, Glyph, Group, Menu, MenuKind, Page};
use appcore::query::{QueryLine, Tab};
pub use appcore::{counted, data, filters, fit, group, pace, status, store, suggest, type_name};
// The result list: `list` is what the window calls it.
pub use appcore::results as list;
use appcore::search::items_of;
pub use appcore::search::{Order, Other, Readings, Top, TopItem, OTHER_ROWS};
use appcore::themes::Theming;
// For tests/alloc_budget.rs only.
#[doc(hidden)]
pub use preview::testing as preview_testing;

use iced::futures::future::BoxFuture;
use oskit::now;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use engine::{
    Engine, FileType, Handle, ParseError, Query, Row, Sort, Speed, Status, TypeCounts, UsedItem,
};
use iced::keyboard::{self, Key};
use iced::widget::operation;
use iced::{event, window, Event, Font, Size, Task};

use app::finding;
use app::removal::{Doomed, Going, Taken};
use data::Item;
use deeds::{act, choose, delete_entries, open_file, open_own_folder, start_app};
use filters::{Filter, Kind};
use glide::Glide;
use keymap::on_event;
pub use keymap::{combo, latin, types};
pub use launch::main;
pub use message::{Change, ForShell, Grip, Message, RowAt, Shows};
use shell::Shell;
use store::Opened;
use tokens::{Shade, Tokens};
use watch::{watch, Watch};
use work::{
    after, blocking, current, finishing, gather, in_turn, keep_pref, keep_switch, let_go,
    or_if_lost, worker, Results, Running,
};
pub use work::{batch_runs, wait_for_batches, wait_for_running, Batch};

pub const SANS: Font = Font::with_name("IBM Plex Sans");
pub const SANS_SEMIBOLD: Font = Font {
    weight: iced::font::Weight::Semibold,
    ..Font::with_name("IBM Plex Sans")
};
pub const MONO: Font = Font::with_name("IBM Plex Mono");
/// IBM Plex Sans Text (450; iced's Medium, see vendor/README.md), bundled for the dark theme.
/// Light strokes on a dark ground read thinner and softer than dark on light; the text
/// renderer now raises light text's edge coverage itself (vendor/cryoglyph), and on top of
/// that 450 read heavier and blurrier than 400 at 100% scale, so `DARK_TEXT_WEIGHT` is off.
pub const SANS_TEXT: Font = Font {
    weight: iced::font::Weight::Medium,
    ..Font::with_name("IBM Plex Sans")
};

/// Whether the windows paint in the dark theme, for `sans`.
static DARK_TEXT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the dark theme sets its text in `SANS_TEXT` rather than `SANS`.
const DARK_TEXT_WEIGHT: bool = false;

/// The face for interface text in the current theme: `SANS`, or `SANS_TEXT` in dark when
/// `DARK_TEXT_WEIGHT` is on.
pub fn sans() -> Font {
    if DARK_TEXT_WEIGHT && DARK_TEXT.load(std::sync::atomic::Ordering::Relaxed) {
        SANS_TEXT
    } else {
        SANS
    }
}

/// How long a typed letter waits for quick results, to be drawn with them: half a refresh of a
/// 60 Hz screen, about one of a 120 Hz one.
const HOLD: Duration = Duration::from_millis(8);

/// Two clicks on the same row this close together open it.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

/// How long a notice that leaves by itself stays.
const NOTICE_FOR: Duration = Duration::from_secs(4);

/// How long a first-view line's right-click menu waits for the line's entry to be read.
const MENU_WAIT: std::time::Duration = std::time::Duration::from_millis(150);

/// One line of a menu, doing a window message.
pub type Entry = appcore::menu::Entry<Message>;

/// Past searches kept for suggestions.
const PAST: usize = 200;

/// How many of the first results a top hit is compared with: one shown among them is left
/// out of the top hits (`App::drop_echoed_top`).
const ECHO_ROWS: usize = 3;
/// The summon window's least height (`App::summon_height`): a few rows, so that it does not
/// jump with every key while the first letters are typed.
const SUMMON_MIN: f32 = 240.0;

/// The rows the top hits leave the list room for, and what the headings over them and over the
/// list take.
const LIST_LEAST: usize = 3;
const TOP_HEADINGS: f32 = 2.0 * tokens::ROW;

/// What a click was on, for telling a double click.
#[derive(Clone, Copy, PartialEq)]
enum Clicked {
    /// A row of the results.
    Row(usize),
    /// A top hit.
    Top(usize),
    /// A line of the first view.
    Home(usize),
    /// The line after a column of the results' table (`Grip::Divider`).
    Divider(usize),
    /// An entry of the folder previewed, by a hash of its path.
    Listed(u64),
}

/// What belongs to one run of a search: each run starts with a new one (`App::run_as`), so that
/// nothing is left of the run before.
#[derive(Default)]
pub struct Run {
    /// The engine's side of it: its rows are asked of this.
    pub handle: Option<Arc<Handle>>,
    /// The other reading's (`Other`), whose first rows and count are read beside this one's.
    pub side: Option<Arc<Handle>>,
    /// Why there are no results: the query does not parse, or asks too much.
    pub error: Option<ParseError>,
    /// Why the engine did not answer the query: it filters or sorts by an attribute the
    /// index does not keep ("the created time is not indexed").
    pub refused: Option<String>,
    /// An upper bound on the count while the exact one is computed (the tiny profile's long
    /// words), shown as "at most N".
    pub count_bound: Option<u64>,
    /// Thousandths read of a slow first screen (the tiny profile), while it is read.
    pub searching: Option<u32>,
    /// How far the search inside files shown has read (`content:`), as of the last look.
    pub reading: Option<engine::ContentProgress>,
    /// Whether it was still reading at a look (`App::reads_on`).
    pub reads_long: bool,
    /// What the bottom bar said of the search inside files before this one
    /// (`App::reading_said`).
    pub read_before: Option<engine::ContentProgress>,
    /// What would make the next search inside files quick, once this one took long, and whether
    /// that was looked at (`App::look_slow`).
    pub slow: Option<inside::Slow>,
    pub slow_seen: bool,
    /// The search inside files shown began over an index still being built or brought up to
    /// date, and was not stopped: it runs again, once, when the index is complete
    /// (`rerun`).
    pub inside_early: bool,
    /// Whether the person moved the view `FAR_SCROLL` rows or more down the list, since the
    /// run began (a re-run after changes on disk starts over): then its matches are kept.
    pub scrolled_far: bool,
    /// The results of the run being started, gathered into few messages (`job`, `run_main`).
    pub gathering: Option<Vec<BoxFuture<'static, Message>>>,
}

/// A search for the words typed inside files, offered beside one that looks in names.
pub struct LookInside {
    /// The query line's text for it: as typed, or in the other keyboard layout's letters while
    /// that reading fills the list.
    pub text: String,
    /// The search without its words, which is what `files` depends on.
    pub of: Query,
    /// How many files it would read; the last search's number until this one's comes.
    pub files: Option<u64>,
    /// How many of them an index tells of, so that they are not read.
    pub known: u64,
    /// How many entries the index had when they were counted, once it was complete. They are
    /// counted again only when that or the filters change: it takes 50 ms among 2.5 million
    /// entries.
    pub among: Option<u64>,
}

/// A sheet that slides out of the window (`bottom_sheet`), with what it showed as its menu
/// closed: what was chosen in it may have changed the rest already.
pub struct Leaving {
    pub menu: Menu,
    pub entries: Vec<Entry>,
    pub title: String,
}

pub struct App {
    pub tokens: Tokens,
    /// Physical pixels to one logical pixel on the display the window is on, once it is known
    /// (`Shell` keeps it).
    pub scale: Option<f32>,
    pub engine: Engine,
    pub status: Status,
    /// What the walk in progress waits for before it lists folders.
    pub reading: Option<engine::admin::Reading>,
    /// How fast the walk in progress finds entries, while one runs.
    pub walk_clock: Option<pace::Clock>,
    /// What the open status panel shows (`status`), while it is open.
    pub status_panel: Option<status::Panel>,
    /// The entries of each place, for the status panel. Kept while it is closed.
    pub counted: status::Counted,
    /// The search whose results show.
    pub run: Run,
    /// The query line: words, filter tokens, folder, past searches and Tab's cycle.
    pub line: QueryLine,
    /// Each window's own, and not kept: a sort made last week never follows into a launcher.
    pub order: Order,
    /// The optional attributes the index keeps, as the last run said: what its rows can show and
    /// be ordered by.
    pub kept: engine::AttrSet,
    /// The columns of the results and their widths, and the height of a row: every window's, but
    /// for what each has of its own (`App::table_pane`).
    pub table: Table,
    /// The part of the table being dragged, if one is, and what it makes of the table meanwhile.
    drag: Option<app::drags::Drag>,
    /// The results: which rows are fetched, the scroll position and the selection.
    pub list: list::List,
    pub counts: Option<TypeCounts>,
    /// `None` when there is no such search to offer (`Query::inside_files`).
    pub look_inside: Option<LookInside>,
    /// What the preview pane shows of the selected file, once read.
    pub shown: Option<Arc<preview::Preview>>,
    /// The shown Markdown, parsed.
    pub markdown: Vec<iced::widget::markdown::Item>,
    /// Reads previews for this window off the interface thread.
    previews: Arc<preview::Previews>,
    /// The selection the newest preview load is for; older results are dropped.
    preview_seq: u64,
    /// The photos whose pictures its rows show.
    photos: thumbs::Photos,
    /// The read under way, if any: of the selected file, or further into the one shown.
    asking: Option<preview::Ask>,
    /// Lines a text preview showed while a window was being read: read around them next.
    preview_need: Option<(usize, usize)>,
    /// Where the words that found the shown file are first in it: its preview starts there.
    preview_at: Option<found::At>,
    /// The pane's find line, while it is open.
    pub finding: Option<finding::Finding>,
    /// The entry the preview pane shows, and whether it still does for one that is being read.
    standing: app::pane::Standing,
    /// The preview pane's width, as the person dragged it.
    pub pane_width: Option<f32>,
    /// While the pane's edge is dragged: how wide the pane was at the press, and `pane_width` then.
    pub pane_drag: Option<(f32, Option<f32>)>,
    /// Whether the bottom bar shows the app's own RAM, disk and CPU use (a setting, on by
    /// default).
    pub show_usage: bool,
    /// Whether the list merges copies: files with the same name, case aside, and the same
    /// size are one row that opens to list them (a setting, off by default;
    /// `Handle::merging`).
    pub merge_copies: bool,
    /// Whether a clear sum is answered above the files (`app::lead`); one after an `=` always is.
    pub answer_sums: bool,
    /// Whether what follows a `>` is a command for a terminal (`app::lead`).
    pub run_commands: bool,
    /// Whether the pages of the system's settings that the words name show above the files
    /// (`app::pages`); `settings:` always lists them.
    pub find_pages: bool,
    /// The answer to what is typed, or why it has none; or the command to run.
    pub lead: Option<app::lead::Lead>,
    /// Whether the selection went from the answer to a result.
    lead_left: bool,
    /// What `lead` was worked out from.
    lead_of: Option<app::lead::Of>,
    /// The theme and the look chosen in Settings, which the shell keeps for every window;
    /// `tokens` are its colours, or on their way there.
    pub theming: Theming,
    /// The shortcut for which Settings waits for new keys to be pressed (`combo`).
    pub recording: Option<desk::Shortcut>,
    /// Whether the first view shows the first-start welcome: how to summon the app, what it
    /// indexes. Until it is put away.
    pub welcome: bool,
    /// The files known to hold the words, which the group "Inside files" shows.
    pub group: app::known::Group,
    /// The last reading of that use; `None` until the first.
    pub usage: Option<usage::Usage>,
    pub sampler: usage::Sampler,
    /// How many more readings of it to take while nothing happens (`usage::reads`).
    pub usage_left: u8,
    /// A short fact about the last action, shown in the status line.
    pub notice: Option<String>,
    /// The animations under way.
    pub motion: motion::Motion,
    /// A wheel notch's scroll, gliding to where it heads (`Glide`).
    glide: Option<Glide>,
    /// When a part of a notch last came: from a touchpad, or a wheel finer than notches.
    part_line: Option<Instant>,
    /// The time the view shows them at: the last step of one (`App::frame`), or its start.
    pub now: Instant,
    /// Which windows show what the messages taken since it was last read changed (`App::update`).
    pub changed: Shows,
    /// Whether the message being handled changes nothing that shows (`App::same`).
    same: bool,
    /// Whether what it changes is drawn with the results it asked for (`App::results_are_quick`).
    held: bool,
    /// Counts the notices that leave by themselves; a later one keeps its own time.
    notice_seq: u64,
    /// The window's width: the size asked for (`DIZZY_WIDTH`) until the window reports the
    /// size it opened at, then each resize.
    pub width: f32,
    /// The window's height, as it reports it, less the soft keyboard's (`softkeys`): the
    /// room the page has above it. Menus fit in it.
    pub height: f32,
    /// How much of the window's bottom Android's soft keyboard covers, which the page stays
    /// above (`softkeys`). Always 0 on a desktop.
    pub keyboard: f32,
    /// The window's whole height, the keyboard's room included (`window_size`).
    window_height: f32,
    /// Whether the window is minimized, which Windows says as a size of nothing. It runs no
    /// search for a change to the index then, but one for all of them as it comes back.
    away: bool,
    /// Whether the index changed while the window was minimized.
    missed: bool,
    /// Whether what the index takes is being read for Settings (`read_index_use`), and whether
    /// it changed since: one read at a time, as a drive may be slow to answer.
    index_use: Option<bool>,
    /// Memory choices on their way to the engine (`settings::Msg::Memory`).
    memory_writes: usize,
    /// Whether the index changed and the results were not run again, as nothing shows them
    /// (`unseen`): the shell runs them once something does (`catch_up`).
    behind: bool,
    /// Whether a change to the index, or a typed letter that waits for its results (`held`),
    /// changed what shows, though no frame was drawn for it yet (`is_old_news`).
    owes_frame: bool,
    /// What the last frame shows of the results, while a search run again quietly has changed
    /// some of it (`seen`).
    drawn: Option<app::seen::Seen>,
    /// Whether the message being handled is one of several whose changes are looked at together
    /// (`seen`).
    comparing: bool,
    /// When a re-run for a change to the index began, until its results come, and how long the
    /// last one took: the next change waits by that (`watch::pace`).
    rerun_began: Option<Instant>,
    rerun_took: Duration,
    /// The preview pane as the person set it (Ctrl+I); `None` follows the window width.
    pub preview: Option<bool>,
    /// In a window too narrow for the list beside the pane (`paged`), whether the selected
    /// entry's preview shows as a page in place of the list. Not kept: Esc (Android's Back),
    /// the page's close button and every new search go back to the list.
    pub page: bool,
    /// How far Android's back gesture has drawn the preview page aside, and from which edge
    /// (`true`: the left): `(progress, from_left)` while the page follows the finger.
    pub back: Option<(f32, bool)>,
    pub menu: Option<Menu>,
    /// The sheet of a menu that is closed, as it slides out of the window.
    pub leaving: Option<Leaving>,
    /// How far, from 0 to 1, Android's back gesture is on its way to close the open sheet.
    pub sheet_back: Option<f32>,
    /// Where the last right-click was, in the window; the menu it opens goes there.
    pub pointer: Option<Anchor>,
    /// A right-click's menu for this first-view line waits for the line's entry to be read
    /// (`HomeItem`), so that its own actions do not arrive later and push the others away
    /// from under the pointer; at most `MENU_WAIT`.
    menu_waits: Option<usize>,
    /// The entry of the folder previewed that the open menu is about, or that what is being done
    /// is done to, in place of the selected one (`App::subject`).
    pub(crate) listed: Option<Item>,
    /// The person's last click was on such an entry, and they chose no result since: the Delete
    /// key must not take the folder for it.
    in_listing: bool,
    /// The first view: saved filters, opened and suggested entries, the highlighted line.
    pub first: FirstView,
    /// The top hits above the results, for the words typed.
    pub top: Vec<TopItem>,
    /// The selected top hit; none while the selection is in the results.
    pub top_at: Option<usize>,
    /// Set by a new query until its top hits come: they take the selection unless the person
    /// moved it first.
    top_fresh: bool,
    /// The window's height as this query's first top hits came, which says how many show
    /// (`top_hits`). None before that.
    top_window: Option<f32>,
    /// Whether the selection was moved since the query last changed.
    moved: bool,
    /// What the history holds about the entry the actions menu is for, read as it opens.
    pub menu_usage: Option<UsedItem>,
    /// The entry that its menu asks about deleting for good: while set, the menu holds only the
    /// yes and the no. Kept as it was when asked, so that a list that changes under the menu
    /// cannot move the yes to another file.
    pub deleting: Option<Doomed>,
    /// The entries on their way to the bin, or being deleted.
    going: Vec<Going>,
    /// The file another app waits for (Android): the next file opened goes to that app, and a
    /// tap on one opens it at once (`Message::Click`).
    pub pick: Option<system::Pick>,
    /// The highlighted entry of the first view as a result, read from the disk, so that it
    /// previews and has the actions a result has. It counts only while it is still the
    /// highlighted one (`selected_item`).
    home_item: Option<Item>,
    /// Where saved filters and the history are kept; nothing is kept without it.
    store_dir: Option<PathBuf>,
    /// Whether the saved filters may be written: not when their file is there but could not
    /// be read, so that a save never replaces filters the window did not see.
    saved_writable: bool,
    /// What was last clicked, and when: a second click on it soon after opens it.
    last_click: Option<(Clicked, Instant)>,
    /// Whether the arrows or Tab moved the selection or a menu's highlight since the last
    /// tap: on a touch screen with a keyboard (a tablet's, a Chromebook's) the selection is
    /// then marked, as on the desktop, so Enter never acts on something unseen.
    pub keyed: bool,
    seq: u64,
    /// `seq`, for the workers: a result of an older run is dropped before it becomes a
    /// message, since it would change nothing on screen and still cost a view and a frame.
    live: Arc<AtomicU64>,
    /// How long the last search's first results took, in microseconds (`work::gather`): the next
    /// one's are guessed from it (`App::results_are_quick`). The most there is until they come.
    took: Arc<AtomicU64>,
    /// What the disk space window shows; none in the other windows.
    space: Option<Box<space::Window>>,
    /// The running programs, while the query line asks for them (`ps:`).
    procs: Option<Box<procs::Window>>,
    /// The summon window: compact, and it goes away once an entry is opened or Esc has
    /// nothing left to clear.
    pub summon: bool,
    /// Set when the summon window is done; the shell closes it.
    pub dismiss: bool,
    /// The summon hotkey and that of the running programs, as the shell set them; and why one is
    /// not set, or why the last one asked for could not be.
    pub hotkey: desk::Hotkey,
    pub programs_hotkey: desk::Hotkey,
    /// Whether the Windows key alone summons the search too, as the shell set it; `None` where
    /// that is not offered.
    pub win_key: Option<desk::WinKey>,
    /// Whether the program starts in the tray at sign-in, as the system said when Settings
    /// opened; `None` where that is not offered (`autostart`).
    pub start_at_login: Option<bool>,
    /// Why the last change to `start_at_login` could not be made.
    pub autostart_trouble: Option<String>,
    /// What the last "Add" or "Remove" of `dz` in the shells said.
    pub shells_said: Option<String>,
    /// Set while an open runs, until its `OpenDone`: the shell keeps the summon window for
    /// it, though the app being opened may take the focus first.
    pub opening: bool,
    /// The indexing settings screen shows instead of the list.
    pub settings_open: bool,
    /// Whether the Live panel shows how the index is held, on a phone (where it is folded).
    pub live_details: bool,
    pub settings: settings::Settings,
    /// What Settings last read as it was drawn (`settings::unsaid`).
    settings_unsaid: (updates::Check, u64),
    /// The keyboard layouts and the two-layout search's pairs.
    pub keyboards: Keyboards,
    /// Which reading of the query fills the list, and what the other one found.
    pub readings: Readings,
    /// The last count the reading in the list showed, kept while the next run counts.
    shown_main_count: Option<u64>,
    /// The run whose first rows are in.
    rows_seq: u64,
    /// The run whose matches were last asked to be kept (`Handle::keep`).
    keep_asked: Option<u64>,
    /// The run whose rows had the open group's copies read again (`reread_copies`).
    copies_read: Option<u64>,
    /// The run whose first rows are waited for, for the log of slow ones (`slow`).
    waiting: Option<slow::Search>,
    /// The last search inside files the person let read past its guard: the same query run
    /// again reads without asking.
    consented: Option<Query>,
}

/// How far down the person scrolls before the run's matches are kept (`App::note_scroll`):
/// past what a few wheel turns reach, so that most searches never pay for keeping.
const FAR_SCROLL: usize = 4 * list::PAGE;

/// mimalloc in place of the system allocator, with `--features mimalloc` (docs/perf/memory.md).
#[cfg(all(feature = "mimalloc", not(miri)))]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;
