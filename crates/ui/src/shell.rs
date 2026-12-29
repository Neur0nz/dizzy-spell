//! The windows over one engine: the full window and the small summon window. Each window has
//! its own search; the shell routes each window's events to it, and the engine's changes to
//! both. The desktop (`desk`: the hotkey, the tray icon and later copies of the program)
//! shows and hides them.
//!
//! The summon window starts each time with a fresh search and an empty query, so the first
//! view (saved filters, then recently opened entries) is its first screen. It goes away when
//! an entry is opened or shown in its folder, on Esc with nothing left to clear, and when it
//! loses focus (once an open it started has finished, since the app being opened may take
//! the focus first).
//!
//! Going away hides the window rather than closing it, and a hidden one is made soon after
//! start. The fresh search is made as the window goes (history and saved filters read
//! again, the first view searched), so that a summon only shows a window that is ready: no
//! window or drawing surface to make, no disk read, no search. A hidden window is not drawn
//! and its view is not built (the patched `iced_winit`, vendor/README.md): it is built and
//! drawn as it shows, from what it holds then. Each time it goes, and once when it is made,
//! it is hidden after one frame of its fresh first view. Where a window cannot be hidden
//! (Wayland), it is opened and closed each time.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use appcore::themes::{self, Look, Theming};
use engine::Engine;
use iced::widget::operation;
use iced::widget::scrollable::RelativeOffset;
use iced::{event, window, Element, Event, Size, Subscription, Task, Theme};

use crate::desk::{self, Cmd, Desk, Hotkey, Shortcut, WinKey};
use crate::{after, blocking, let_go, on_event, slow, startup, store, view};
use crate::{Acted, App, ForShell, Message, Shows};

/// The summon window's size.
pub const SUMMON: Size = Size::new(840.0, 460.0);

/// The hotkey or a click on the tray icon takes the focus from the summon window just before
/// it asks to show or hide it; within this long after the window went that way, the ask was to
/// hide it, and it stays hidden.
const JUST_LEFT: Duration = Duration::from_millis(400);

/// How long after start the hidden summon window is made: after the first window's first
/// frame, so that start does not wait for it.
const SPARE_AFTER: Duration = Duration::from_millis(500);
/// How long the summon window that went may wait for its fresh first view to be drawn before
/// it hides anyway.
const HIDE_AFTER: Duration = Duration::from_millis(80);
/// How long the first window waits for the usage history (`read_history`).
const HISTORY_WAIT: Duration = Duration::from_millis(20);

/// How the program was started.
#[derive(Debug, Clone, Default)]
pub struct Start {
    /// Open the summon window instead of the full one.
    pub summon: bool,
    /// Open no window, only the tray icon (`autostart::FLAG`, a start at sign-in); the full
    /// window where there is no tray to come back from.
    pub background: bool,
    /// Show the running programs in the summon window alone.
    pub processes: bool,
    /// Open the disk space window instead of the full one.
    pub space: bool,
    pub roots: Vec<PathBuf>,
}

impl Start {
    /// Flags, then the folders to index. `--summon` opens the summon window alone, `--processes`
    /// that window on the running programs, `--disk-space` the disk space window, `--background`
    /// none.
    pub fn from_args(args: impl IntoIterator<Item = std::ffi::OsString>) -> Start {
        let mut start = Start::default();
        for a in args {
            if a == "--summon" {
                start.summon = true;
            } else if a == "--processes" {
                start.processes = crate::procs::offered();
            } else if a == "--disk-space" {
                start.space = crate::space::offered();
            } else if a == crate::autostart::FLAG {
                start.background = true;
            } else {
                start.roots.push(PathBuf::from(a));
            }
        }
        start
    }
}

pub struct Shell {
    engine: Engine,
    /// The engine's `generation()` before any window asked it anything (`crate::Watch`).
    unseen: u64,
    /// The one theme every window has, shown or hidden.
    theming: Theming,
    /// Where it is kept, also while no window is open.
    store_dir: Option<PathBuf>,
    /// At start, while the theme follows the system's: what opens the first window, which
    /// waits for the system to say its mode. Opened before that, a window would be light,
    /// a flash of white in a dark system.
    opening: Option<Task<Msg>>,
    full: Option<(window::Id, App)>,
    /// The summon window while it shows.
    summon: Option<(window::Id, App)>,
    /// The disk space window.
    space: Option<(window::Id, App)>,
    /// The summon window while it is hidden, with its first view ready to show.
    spare: Option<(window::Id, App)>,
    /// A hidden summon window being made.
    making_spare: Option<window::Id>,
    /// The summon window that went, still showing until its fresh first view is drawn: a
    /// hidden window is not drawn, and until its first frame as it shows again the window
    /// system shows what it last drew, which would be its last summon for a moment. Also the
    /// hidden summon window just made, until its first frame.
    hiding: Option<window::Id>,
    /// Whether the index changed since the hidden summon window searched. It does not search
    /// on every change while hidden; it catches up as it shows.
    spare_stale: bool,
    /// The engine's generation when the last change to the index was heard of. Changes come
    /// seldom while no window shows, so the summon window looks at it too as it shows.
    heard: u64,
    /// Whether the summon window is hidden between summons instead of closed: where something
    /// can summon it, and windows can be hidden.
    keep_summon: bool,
    /// Whether the summon window has had the focus. Losing it puts the window away, but a
    /// window can report losing a focus it never had as it opens.
    summon_focused: bool,
    /// Whether the summon window lost the focus while an open ran: it goes once that ends.
    summon_left: bool,
    /// When the summon window last went because it lost the focus.
    summon_lost: Option<Instant>,
    /// Whether it showed the running programs then.
    lost_programs: bool,
    quitting: bool,
    /// Whether this program starts again once it has quit ([`Shell::restart`]).
    restart: bool,
    /// Whether a downloaded update is already with the updater ("Restart now"), so that
    /// quitting does not hand it over a second time.
    update_handed: bool,
    /// `crate::batch_runs`: whether files are on their way to the bin.
    batch_runs: fn() -> bool,
    desk: Desk,
    /// Whether the Windows key alone summons the search too; `None` where that is not offered.
    win_key: Option<WinKey>,
    /// Each window's size as it knows it, for `subscription` (`Known`).
    known: Known,
    /// The scale of the display each window is on, times the app's own (`system::ui_scale`).
    /// Kept here because the hidden summon window gets a fresh `App` each time it goes.
    scales: HashMap<window::Id, f32>,
}

/// What a window is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Full,
    Summon,
    Space,
    /// The hidden summon window.
    Spare,
}

#[derive(Debug, Clone)]
pub enum Msg {
    /// Some window's first rows are slow: each window looks at how far they got.
    Tick,
    /// The system's light or dark mode, asked at the start or changed since.
    SystemTheme(iced::theme::Mode),
    /// The system's accent colour, and whether it asks for more contrast.
    SystemLook(themes::System),
    /// A message for one window's search.
    To(window::Id, Message),
    /// The index changed: every window that shows results searches again.
    EngineChanged,
    Focused(window::Id),
    Unfocused(window::Id),
    Closed(window::Id),
    /// The window is on a display of this scale: asked as it opened, or it moved to another
    /// display, or the display's scale was changed.
    Scaled(window::Id, f32),
    /// A request from the desktop: the hotkey, the tray icon or a later copy.
    Desk(Cmd),
    /// A search, a place or a file to choose that another app or the launcher asked for
    /// (Android): it goes to the full window.
    Asked(crate::system::Ask),
    /// Make the hidden summon window.
    MakeSpare,
    /// The hidden summon window is made.
    SpareMade(window::Id),
    /// A frame of an animation, drawn in this window.
    Frame(window::Id),
    /// A window drew a frame (followed only while the summon window is going).
    Drawn(window::Id),
    /// Hide the summon window that went, drawn or not.
    Hide(window::Id),
    /// The usage history is read, or more was taken into it, after the first window was made.
    HistoryRead,
    /// Whether the updater took the update that this window's "Restart now" gave it.
    HandedOver(window::Id, Result<(), String>),
    /// The hotkey set was written to the settings, or why not.
    HotkeyKept(Shortcut, Option<String>),
    /// The index is saved: stop.
    Exit,
    /// File icons were read from the system: the windows draw again.
    IconsArrived,
    /// System fonts were loaded for characters the loaded ones lacked (`fonts`).
    FontsLoaded,
    /// The index of files' words has others now (`inside::written`).
    WordsKept,
    /// A step of Android's back gesture, for the full window.
    BackSwipe(crate::backswipe::Back),
    /// The soft keyboard's height over the full window (`softkeys`).
    Keyboard(f32),
    /// Time for the full window to read the app's own RAM, disk and CPU use again.
    Usage,
    /// Time for each window's open status panel to read the engine's facts again.
    StatusPanel,
}

/// Start this program anew, with the folders it was given and the full window.
fn start_again() -> std::io::Result<()> {
    let args = std::env::args_os().skip(1);
    let folders = Start::from_args(args).roots;
    std::process::Command::new(std::env::current_exe()?)
        .args(folders)
        .spawn()
        .map(drop)
}

/// Whether `m` says that the usage history changed: an entry was opened, forgotten, pinned or
/// kept out of the suggestions.
fn changes_history(m: &Message) -> bool {
    matches!(
        m,
        Message::OpenDone(Acted::Opened(_)) | Message::Remembered(_)
    )
}

/// Where the usage history is kept, beside the saved index, and where earlier versions kept
/// their list of opened entries. Not with `DIZZY_NO_SAVE`, which keeps nothing.
fn history_files() -> Option<(PathBuf, Option<PathBuf>)> {
    if std::env::var_os("DIZZY_NO_SAVE").is_some() {
        return None;
    }
    let dir = engine::default_index_dir()?;
    Some((engine::usage_path(&dir), store::default_dir()))
}

/// Read the usage history of `files` (`history_files`) and take in the list, on a thread of its
/// own: a long history takes a while to read, and so does a drive that an old entry is on when
/// it sleeps. To be called when the first window is about to be made, what it returns waits a
/// moment for the history, so that the window has its suggestions from its first frame, and
/// says when more came later.
fn read_history(
    engine: &Engine,
    files: Option<(PathBuf, Option<PathBuf>)>,
) -> impl FnOnce() -> Task<Msg> {
    use iced::futures::{channel::mpsc, StreamExt};
    let (read, first) = std::sync::mpsc::channel();
    let (more, later) = mpsc::unbounded();
    if let Some((usage, store)) = files {
        let engine = engine.clone();
        oskit::spawn("history", move || {
            engine.attach_history(usage);
            let _ = read.send(());
            let _ = more.unbounded_send(());
            // Not into a history that cannot be read.
            if let (Some(store), None) = (store, engine.history_error()) {
                if take_opened(&engine, &store) {
                    let _ = more.unbounded_send(());
                }
            }
        });
    }
    move || {
        let in_time = first.recv_timeout(HISTORY_WAIT).is_ok();
        Task::run(later.skip(usize::from(in_time)), |()| Msg::HistoryRead)
    }
}

/// Record the opens in the list in `store` that earlier versions kept as uses, and delete the
/// list once they are saved, so that what is forgotten later is nowhere; when one cannot be
/// saved the list stays for the next start. An entry the history already holds a use of at its
/// time or later is left out: that open was recorded when it was made (the two clocks were read
/// a moment apart, hence the few seconds' slack). Whether any was recorded.
fn take_opened(engine: &Engine, store: &Path) -> bool {
    let Ok(mut opened) = store::old_opened(store) else {
        return false;
    };
    let mut any = false;
    opened.sort_by_key(|o| o.at);
    for o in opened {
        let known = engine
            .used_item(&o.path)
            .and_then(|u| u.last_used)
            .is_some_and(|t| t >= o.at - 5);
        if !known {
            engine.record_use_at(&o.path, engine::Use::Open, "", o.at);
            any = true;
            if engine.history_error().is_some() {
                return any;
            }
        }
    }
    store::delete_old_opened(store);
    any
}

impl Shell {
    pub fn boot(start: Start) -> (Shell, Task<Msg>) {
        crate::fileicons::warm();
        // Folders named on the command line replace the places marked Index for this run;
        // without them the engine walks the places (the home folder at first).
        let roots = start.roots;
        // A background catch-up (Android's job) holds the save: stop it and let it save first.
        appcore::headless::window_starting();
        // The saved index is searchable at once and catches up in the background.
        let engine = match engine::default_index_dir() {
            Some(dir) if std::env::var_os("DIZZY_NO_SAVE").is_none() => {
                let places = roots.is_empty();
                let engine = Engine::open_saved_for_window(roots, dir.clone());
                // `dz` asks about the places, not about folders named for this run.
                if places {
                    appcore::running::answer_from(&engine, &dir);
                }
                engine
            }
            _ => Engine::open(roots),
        };
        let unseen = engine.generation();
        let history = read_history(&engine, history_files());
        // Tests end as whoever runs them says.
        if !cfg!(test) {
            crate::ending::listen(&engine);
        }
        crate::inside::install(&engine);
        // Android's file picker provider searches this engine while the window runs.
        appcore::headless::window_started(&engine);
        // `in:` also takes the names Windows shows for its own folders ("הורדות" for
        // Downloads). The shell takes a moment to answer, so not on the way to the window.
        let shown = engine.clone();
        oskit::spawn("names", move || {
            shown.set_shown_names(crate::shown::names())
        });
        // DIZZY_THEME wins over the kept choice, for screenshots and tests. With no choice
        // kept, or "system", the windows follow the system's light or dark mode, and the first
        // one opens once the system has said it (`opening`).
        let prefs = store::Prefs::load(store::default_dir().as_deref());
        let (dark, follow_system) = match std::env::var("DIZZY_THEME") {
            Ok(v) => (v == "dark", false),
            Err(_) => match prefs.theme.as_deref() {
                Some("dark") => (true, false),
                Some("light") => (false, false),
                _ => (false, true),
            },
        };
        let mut look = prefs.look;
        if let Some(said) = crate::system::look() {
            look.system = said;
        }
        let theming = Theming {
            dark,
            follows: follow_system,
            look,
        };
        // Following the system, the bars are painted once it has said its mode.
        if !follow_system {
            crate::system::paint_bars(&theming);
        }
        crate::system::choose_theme((!follow_system).then_some(dark), &look);
        let desk_on = std::env::var_os("DIZZY_NO_DESK").is_none();
        let mut shell = Shell {
            engine,
            unseen,
            theming,
            store_dir: store::default_dir(),
            opening: None,
            full: None,
            summon: None,
            space: None,
            spare: None,
            making_spare: None,
            hiding: None,
            spare_stale: false,
            heard: 0,
            keep_summon: desk_on && can_hide(),
            summon_focused: false,
            summon_left: false,
            summon_lost: None,
            lost_programs: false,
            quitting: false,
            restart: false,
            update_handed: false,
            batch_runs: crate::batch_runs,
            known: Known::default(),
            scales: HashMap::new(),
            desk: if !desk_on {
                Desk::none()
            } else {
                let search = prefs.hotkey.as_deref().unwrap_or(desk::DEFAULT_HOTKEY);
                Desk::start(search, prefs.programs_hotkey.as_deref())
            },
            win_key: (cfg!(windows) && desk_on).then(WinKey::default),
        };
        if prefs.win_key {
            shell.turn_win_key(true);
        }
        let history = history();
        let task = if start.summon {
            // The summon window shown now is kept hidden once it goes.
            shell.open_summon()
        } else if start.processes {
            shell.step(Msg::Desk(Cmd::Processes))
        } else if start.space {
            shell.open_space(None, String::new())
        } else if start.background && shell.desk.tray {
            // Ready for the hotkey, with nothing on screen.
            if shell.keep_summon {
                after(SPARE_AFTER, Msg::MakeSpare)
            } else {
                Task::none()
            }
        } else if shell.keep_summon {
            let later = after(SPARE_AFTER, Msg::MakeSpare);
            Task::batch([shell.open_full(), later])
        } else {
            shell.open_full()
        };
        let task = if follow_system {
            shell.opening = Some(task);
            iced::system::theme().map(Msg::SystemTheme)
        } else {
            task
        };
        (shell, Task::batch([task, history]))
    }

    /// The summon window's search goes on in the full window: its words, filters, folder and
    /// order. The summon window goes away and the full window opens or comes forward.
    fn summon_to_full(&mut self) -> Task<Msg> {
        let Some((_, s)) = &self.summon else {
            return Task::none();
        };
        let (text, filters, scope, order) = (
            s.line.text.clone(),
            s.line.filters.clone(),
            s.line.scope.clone(),
            s.order,
        );
        let lead = s.lead_taken();
        let away = self.close_summon();
        let open = self.open_full();
        let Some((id, full)) = &mut self.full else {
            return Task::batch([away, open]);
        };
        let id = *id;
        full.uncover();
        full.line.text = text;
        full.line.filters = filters;
        full.line.scope = scope;
        full.read_list_name();
        full.order = order;
        full.take_lead(lead);
        let search = full.search_line().map(move |m| Msg::To(id, m));
        let focus = operation::focus(full.query_id()).map(move |m| Msg::To(id, m));
        Task::batch([away, open, search, focus])
    }

    fn open_full(&mut self) -> Task<Msg> {
        if let Some((id, _)) = &self.full {
            return raise(*id);
        }
        let size = Size::new(
            env_f32("DIZZY_WIDTH", 1280.0),
            env_f32("DIZZY_HEIGHT", 800.0),
        );
        let (id, open) = window::open(window::Settings {
            size,
            // Not above the size asked for: a phone's window, or one tried at a phone's size.
            min_size: Some(Size::new(480f32.min(size.width), 320f32.min(size.height))),
            exit_on_close_request: false,
            icon: icon(),
            platform_specific: platform(false),
            ..Default::default()
        });
        let (mut app, task) = App::start(self.engine.clone(), false, self.theming, size.width);
        // A crash last time comes first: it names the file the user can send.
        if let Some(crashed) = crate::crash::take_notice() {
            app.notice = Some(crashed);
        }
        let hotkeys = [Shortcut::Search, Shortcut::Processes].map(|w| self.desk.hotkey(w));
        if let Some(trouble) = hotkeys.iter().find_map(|h| h.trouble.as_ref()) {
            app.notice.get_or_insert_with(|| trouble.clone());
        }
        self.tell_hotkey(&mut app);
        self.give_saved(&mut app);
        self.full = Some((id, app));
        open.discard()
            .chain(sharp_icons(id))
            .chain(ask_scale(id))
            .chain(task.map(move |m| Msg::To(id, m)))
    }

    /// Show the disk space window at `folder`, or where it is or starts, with only what `lens`
    /// matches weighed.
    fn open_space(&mut self, folder: Option<PathBuf>, lens: String) -> Task<Msg> {
        if self.quitting || !crate::space::offered() {
            return Task::none();
        }
        if let Some((id, app)) = &mut self.space {
            let id = *id;
            let show = if folder.is_none() && lens.is_empty() {
                Task::none()
            } else {
                let folder = folder.unwrap_or_else(|| appcore::disk::start(&app.engine));
                let show = crate::space::Msg::Show(folder, lens);
                app.update(Message::Space(show))
                    .map(move |m| Msg::To(id, m))
            };
            return Task::batch([raise(id), show]);
        }
        let (id, open) = window::open(window::Settings {
            size: crate::space::SIZE,
            min_size: Some(Size::new(560.0, 420.0)),
            exit_on_close_request: false,
            icon: icon(),
            platform_specific: platform(false),
            ..Default::default()
        });
        let (mut app, first) = App::space(self.engine.clone(), self.theming, folder, lens);
        self.give_saved(&mut app);
        self.space = Some((id, app));
        open.discard()
            .chain(sharp_icons(id))
            .chain(ask_scale(id))
            .chain(first.map(move |m| Msg::To(id, m)))
    }

    /// Another window's message that is for the full window: it opens or comes forward, and
    /// takes it.
    fn in_full(&mut self, m: Message) -> Task<Msg> {
        let open = self.open_full();
        let Some((id, full)) = &mut self.full else {
            return open;
        };
        let id = *id;
        full.uncover();
        let task = full.update(m).map(move |m| Msg::To(id, m));
        Task::batch([open, task])
    }

    /// Show the summon window with a fresh search: the hidden one, made ready as it went,
    /// when there is one, or a new one.
    fn open_summon(&mut self) -> Task<Msg> {
        // Windows trims an idle program's working set: bring the index back in while the
        // window shows, before the first keystroke reads it. Returns at once.
        self.engine.prefault();
        if let Some((id, _)) = &self.summon {
            return raise(*id);
        }
        self.summon_focused = false;
        self.summon_left = false;
        if let Some((id, mut app)) = self.spare.take() {
            startup::hidden_window(None);
            startup::summon_window(Some(id));
            // Shown again before it finished going: it stays.
            self.hiding = None;
            // Nothing of the last summon carries over (its late results are kept out, too).
            app.dismiss = false;
            app.opening = false;
            app.notice = None;
            app.appear();
            let to = move |m| Msg::To(id, m);
            let focus = operation::focus(app.query_id()).map(to);
            // The window keeps its widgets' state across summons: the first view's list
            // starts at the top again.
            let top = operation::snap_to(app.results_id(), RelativeOffset::START).map(to);
            // The index changed while it was hidden: search again, after it shows.
            let unheard = self.engine.generation() != self.heard;
            let catch_up = if std::mem::take(&mut self.spare_stale) || unheard {
                Task::done(Msg::To(id, Message::EngineChanged))
            } else {
                Task::none()
            };
            // As high as its first view, which may have more or fewer lines than as it hid.
            let fit = fit_summon(id, &app);
            self.summon = Some((id, app));
            // It shows centred, on Windows on the display in use, elsewhere on the one it was
            // made on. Some window managers drop the level of a window that was hidden, so it
            // is set again.
            return on_display_in_use(id)
                .chain(fit)
                .chain(window::set_mode(id, window::Mode::Windowed))
                .chain(window::set_level(id, window::Level::AlwaysOnTop))
                .chain(window::gain_focus(id))
                .chain(focus)
                .chain(top)
                .chain(catch_up);
        }
        let (id, open) = window::open(summon_settings(true));
        let (mut app, task) = App::start(self.engine.clone(), true, self.theming, SUMMON.width);
        (app.height, app.window_height) = (SUMMON.height, SUMMON.height);
        startup::summon_mark("app_start");
        startup::summon_window(Some(id));
        self.tell_hotkey(&mut app);
        self.give_saved(&mut app);
        app.appear();
        self.summon = Some((id, app));
        open.discard()
            .chain(sharp_icons(id))
            .chain(on_display_in_use(id))
            .chain(window::gain_focus(id))
            .chain(ask_scale(id))
            .chain(task.map(move |m| Msg::To(id, m)))
    }

    /// A fresh summon search for the hidden window `id`, `size` large: an empty query, the
    /// history and the saved filters read again, the first view searched.
    fn ready_summon(&self, id: window::Id, size: Size, seq: u64) -> (App, Task<Msg>) {
        let (mut app, task) = App::ready(self.engine.clone(), true, self.theming, size.width, seq);
        (app.height, app.window_height) = (size.height, size.height);
        self.tell_hotkey(&mut app);
        self.give_saved(&mut app);
        (app, task.map(move |m| Msg::To(id, m)))
    }

    /// F12 and the Actions menu: the other theme, kept as the choice from now on.
    fn toggle_theme(&mut self) -> Task<Msg> {
        self.choose_theme(Some(!self.theming.dark))
    }

    /// The choice in Settings: light, dark, or `None` to follow the system. Kept for the next
    /// start.
    fn choose_theme(&mut self, dark: Option<bool>) -> Task<Msg> {
        let follows = dark.is_none();
        self.theming.follows = follows;
        crate::system::choose_theme(dark, &self.theming.look);
        for (_, app) in self.windows_mut() {
            app.theming.follows = follows;
        }
        // Not saved only means the choice lasts until the app closes.
        if let Some(dir) = self.store_dir.clone() {
            let word = match dark {
                None => "system",
                Some(true) => "dark",
                Some(false) => "light",
            };
            crate::keep_pref(&dir, store::PREF_THEME, word);
        }
        match dark {
            Some(dark) => self.paint_theme(
                Theming {
                    dark,
                    ..self.theming
                },
                true,
            ),
            // What the system says arrives in a moment.
            None => iced::system::theme().map(Msg::SystemTheme),
        }
    }

    /// The look chosen in Settings (colours, accent, pure black, more contrast), or with what
    /// the system says of it now. Kept for the next start.
    fn choose_look(&mut self, look: Look) -> Task<Msg> {
        if look == self.theming.look {
            iced_winit::unchanged();
            return Task::none();
        }
        if let Some(dir) = self.store_dir.clone() {
            let was = self.theming.look.format();
            for ((key, value), (_, was)) in look.format().into_iter().zip(was) {
                if value != was {
                    crate::keep_pref(&dir, key, &value);
                }
            }
        }
        let theming = Theming {
            look,
            ..self.theming
        };
        crate::system::choose_theme((!theming.follows).then_some(theming.dark), &look);
        self.paint_theme(theming, true)
    }

    /// Switch the theme in every window at once, blending the colours in the windows shown
    /// when `blend`. A hidden summon window that kept the old theme would paint it as it
    /// shows or hides.
    fn paint_theme(&mut self, theming: Theming, blend: bool) -> Task<Msg> {
        self.theming = theming;
        crate::system::paint_bars(&theming);
        let mut tasks = Vec::new();
        for (id, app) in self.shown_mut() {
            let id = *id;
            tasks.push(app.paint(theming, blend).map(move |m| Msg::To(id, m)));
        }
        // The hidden window is not seen: it changes at once.
        if let Some((id, app)) = &mut self.spare {
            let id = *id;
            tasks.push(app.paint(theming, false).map(move |m| Msg::To(id, m)));
        }
        Task::batch(tasks)
    }

    /// Make the hidden summon window, unless there is one or the summon window shows.
    fn make_spare(&mut self) -> Task<Msg> {
        if !self.keep_summon
            || self.quitting
            || self.summon.is_some()
            || self.spare.is_some()
            || self.making_spare.is_some()
        {
            return Task::none();
        }
        let (id, open) = window::open(summon_settings(false));
        self.making_spare = Some(id);
        open.then(|id| {
            sharp_icons(id)
                .chain(Task::done(Msg::SpareMade(id)))
                .chain(ask_scale(id))
        })
    }

    /// Whether `id` is the summon window, showing or hidden.
    fn is_summon(&self, id: window::Id) -> bool {
        [&self.summon, &self.spare]
            .into_iter()
            .flatten()
            .any(|(w, _)| *w == id)
            || self.making_spare == Some(id)
    }

    /// Every window: the full window, the summon window, the disk space window, the hidden
    /// summon window.
    fn windows(&self) -> impl Iterator<Item = &(window::Id, App)> {
        [&self.full, &self.summon, &self.space, &self.spare]
            .into_iter()
            .flatten()
    }

    /// The windows on screen: all but the hidden summon window.
    fn shown(&self) -> impl Iterator<Item = &(window::Id, App)> {
        [&self.full, &self.summon, &self.space]
            .into_iter()
            .flatten()
    }

    fn shown_mut(&mut self) -> impl Iterator<Item = &mut (window::Id, App)> {
        [&mut self.full, &mut self.summon, &mut self.space]
            .into_iter()
            .flatten()
    }

    /// Every window's search, to change.
    fn windows_mut(&mut self) -> impl Iterator<Item = &mut (window::Id, App)> {
        [
            &mut self.full,
            &mut self.summon,
            &mut self.space,
            &mut self.spare,
        ]
        .into_iter()
        .flatten()
    }

    /// Close the summon window. Typing in the full window goes to its query field again, once
    /// that window has the focus. With no window left and no tray icon to come back from, the
    /// program stops.
    fn close_summon(&mut self) -> Task<Msg> {
        let Some((id, app)) = self.summon.take() else {
            return Task::none();
        };
        startup::summon_window(None);
        let (size, seq) = (app.window_size(), app.seq);
        // Like every window that closes: it may hold the last of an index replaced since.
        let_go(app);
        // Hidden, with a fresh search ready for the next summon.
        let away = if self.keep_summon && self.spare.is_none() {
            let (fresh, search) = self.ready_summon(id, size, seq);
            self.spare = Some((id, fresh));
            self.spare_stale = false;
            startup::hidden_window(Some(id));
            // Hidden once its fresh first view is drawn, or soon whatever happens.
            self.hiding = Some(id);
            Task::batch([search, hide_late(id)])
        } else {
            window::close(id)
        };
        match &self.full {
            None if self.desk.tray || self.space.is_some() => away,
            None => Task::batch([away, self.quit()]),
            Some((full, app)) => {
                let full = *full;
                let focus = operation::focus(app.query_id()).map(move |m| Msg::To(full, m));
                Task::batch([away, focus])
            }
        }
    }

    /// The hidden summon window and the disk space window search as Settings, which is in the
    /// full window, says.
    fn mirror_full(&mut self) {
        let Some((_, full)) = &self.full else {
            return;
        };
        for (_, app) in [&mut self.spare, &mut self.space].into_iter().flatten() {
            app.merge_copies = full.merge_copies;
            app.answer_sums = full.answer_sums;
            app.run_commands = full.run_commands;
            app.find_pages = full.find_pages;
            app.pair_as(full);
        }
    }

    /// A new window that could not read the saved filters has those of the open ones.
    fn give_saved(&self, app: &mut App) {
        let open = self.windows().next().filter(|_| !app.saved_writable);
        if let Some((_, open)) = open {
            app.first.saved.clone_from(&open.first.saved);
        }
    }

    /// The results table is one for all the windows that show results: what `id` made of it shows
    /// in the others at once, the hidden summon window included.
    fn share_table(&mut self, id: window::Id) -> Task<Msg> {
        let mut windows = [&mut self.full, &mut self.summon, &mut self.spare];
        let shown = || windows.iter().filter_map(|w| w.as_ref());
        let Some((_, from)) = shown().find(|(w, _)| *w == id) else {
            return Task::none();
        };
        // After every message: nothing is copied for one that changed nothing.
        if shown().all(|(_, app)| app.table == from.table) {
            return Task::none();
        }
        let table = from.table.clone();
        let mut tasks = Vec::new();
        for (id, app) in windows.iter_mut().filter_map(|w| w.as_mut()) {
            if app.table != table {
                let id = *id;
                iced_winit::only(id);
                app.set_table(table.clone());
                // Lower rows leave room for more of them.
                let preview = app.fit_top().unwrap_or_else(Task::none);
                let task = Task::batch([preview, app.fetch()]);
                tasks.push(task.map(move |m| Msg::To(id, m)));
            }
        }
        Task::batch(tasks)
    }

    /// Take the windows and the tray icon away, save the index, then stop. The save is off this
    /// thread and writes the last checkpoint, which takes a moment on a busy disk: nothing is
    /// left on screen for it. Running opens and other changes on disk get a moment to finish.
    fn quit(&mut self) -> Task<Msg> {
        if self.quitting {
            return Task::none();
        }
        self.quitting = true;
        // A later copy now waits for this one to be gone, instead of handing it a request.
        desk::stopping();
        let update = !self.update_handed;
        let mut restart = self.restart && update;
        let engine = self.engine.clone();
        let save = blocking(
            move || {
                // First, so that the index saved has what they changed, and because the
                // updater waits only a minute for this process to be gone.
                crate::wait_for_batches();
                // A downloaded update goes in then. Its updater starts the program again itself:
                // it would stop a copy started beside it.
                if update && !crate::ending::session_ends() {
                    restart &= !crate::updates::apply_on_quit(restart);
                }
                crate::ending::save(&engine);
                if restart {
                    // It waits for this one to be gone (`desk::claim`), which is a moment now.
                    let _ = start_again();
                }
            },
            |_| Msg::Exit,
        );
        // Android ends the activity itself, with its one window.
        if cfg!(target_os = "android") {
            return save;
        }
        self.desk = Desk::none();
        self.hiding = None;
        let windows = [
            self.full.take(),
            self.summon.take(),
            self.space.take(),
            self.spare.take(),
        ];
        let close = windows
            .into_iter()
            .flatten()
            .map(|(id, _)| window::close(id));
        Task::batch(close.chain([save]))
    }

    /// Whether files are still on their way to the bin, which window `id` then says: a restart
    /// is not to wait for them, and the updater would not (it waits a minute).
    fn still_moving(&mut self, id: window::Id) -> bool {
        let moving = (self.batch_runs)();
        if let Some(app) = self.app(id).filter(|_| moving) {
            app.notice = Some("Files are still being moved. Try again when that is done.".into());
        }
        moving
    }

    /// "Restart now": the updater takes the update and waits for this process to end, which
    /// then quits as the tray menu quits it (the index saved), and starts again with the full
    /// window, where the user was. When the updater cannot take it, the window says why and
    /// the program runs on.
    fn restart_to_update(&mut self, id: window::Id) -> Task<Msg> {
        if self.quitting || self.update_handed || self.still_moving(id) {
            return Task::none();
        }
        // From now on, so that quitting meanwhile does not hand it over as well.
        self.update_handed = true;
        // Off this thread: it is another program that starts.
        let lost = Err("the updater did not start".into());
        let hand_over = crate::or_if_lost(|| crate::updates::hand_over(true), lost);
        crate::finishing(hand_over, move |taken| Msg::HandedOver(id, taken))
    }

    fn handed_over(&mut self, id: window::Id, taken: Result<(), String>) -> Task<Msg> {
        let Err(e) = taken else {
            return self.quit();
        };
        self.update_handed = false;
        if let Some(app) = self.app(id) {
            app.say(Some(format!("Could not update: {e}")));
        }
        Task::none()
    }

    /// Quit as the tray menu does, the index saved, and start again with the full window. A
    /// downloaded update goes in on the way (`quit`).
    fn restart(&mut self) -> Task<Msg> {
        if self.quitting {
            return Task::none();
        }
        self.restart = true;
        self.quit()
    }

    /// Give a window the hotkeys as they stand, for the settings to show.
    fn tell_hotkey(&self, app: &mut App) {
        app.hotkey = self.desk.hotkey_shown(Shortcut::Search);
        app.programs_hotkey = self.desk.hotkey_shown(Shortcut::Processes);
        app.win_key.clone_from(&self.win_key);
    }

    /// Have the Windows key alone summon the search too, or no longer, and tell every window. Not
    /// kept where it could not be done.
    fn set_win_key(&mut self, on: bool) -> Task<Msg> {
        if self.turn_win_key(on) {
            if let Some(dir) = &self.store_dir {
                crate::keep_switch(dir, store::PREF_WIN_KEY, on);
            }
        }
        for (_, app) in [&mut self.full, &mut self.summon, &mut self.spare]
            .into_iter()
            .flatten()
        {
            app.win_key.clone_from(&self.win_key);
        }
        Task::none()
    }

    /// Turn that on or off, where it is offered; whether it was done.
    fn turn_win_key(&mut self, on: bool) -> bool {
        let Some(now) = &mut self.win_key else {
            return false;
        };
        let trouble = self.desk.set_win_key(on).err();
        let done = trouble.is_none();
        *now = WinKey {
            on: on && done,
            trouble,
        };
        done
    }

    /// Set a hotkey from a window's settings, or none, keep it, and tell every window. When it
    /// cannot be set, the one before stays and the asking window says why.
    fn set_hotkey(&mut self, id: window::Id, which: Shortcut, words: Option<&str>) -> Task<Msg> {
        match self.desk.set_hotkey(which, words) {
            Ok(tidy) => {
                self.hotkey_stands(which, None);
                let Some(dir) = store::default_dir() else {
                    return Task::none();
                };
                let key = match which {
                    Shortcut::Search => store::PREF_HOTKEY,
                    Shortcut::Processes => store::PREF_PROGRAMS_HOTKEY,
                };
                return crate::in_turn(
                    move || store::store_pref(&dir, key, &tidy).err(),
                    move |e| {
                        let trouble = e.map(|e| format!("Set for now, but not kept: {e}"));
                        Msg::HotkeyKept(which, trouble)
                    },
                );
            }
            Err(trouble) => {
                if let Some(app) = self.app(id) {
                    hotkey_of(app, which).trouble = Some(trouble);
                }
            }
        }
        Task::none()
    }

    /// Tell every window a hotkey, and what is wrong with it.
    fn hotkey_stands(&mut self, which: Shortcut, trouble: Option<String>) {
        let stands = self.desk.hotkey_shown(which);
        let apps = [&mut self.full, &mut self.summon, &mut self.spare];
        for (_, app) in apps.into_iter().flatten() {
            *hotkey_of(app, which) = Hotkey {
                words: stands.words.clone(),
                trouble: trouble.clone().or_else(|| stands.trouble.clone()),
            };
        }
    }

    /// Whether the summon window went a moment ago, for the key or click that comes now.
    fn just_left(&mut self) -> bool {
        let lost = self.summon_lost.take();
        lost.is_some_and(|at| at.elapsed() < JUST_LEFT)
    }

    /// Whether the summon window shows the running programs.
    fn shows_programs(&self) -> bool {
        self.summon.as_ref().is_some_and(|(_, a)| a.procs.is_some())
    }

    fn app(&mut self, id: window::Id) -> Option<&mut App> {
        self.windows_mut().find(|(w, _)| *w == id).map(|(_, a)| a)
    }

    /// Work out anew what every window but `id` suggests: the history changed.
    fn suggest_except(&self, id: Option<window::Id>) -> Task<Msg> {
        Task::batch(
            self.windows()
                .filter(|(w, _)| Some(*w) != id)
                .map(|(w, app)| {
                    let w = *w;
                    app.suggest().map(move |m| Msg::To(w, m))
                }),
        )
    }

    /// A message for the hidden summon window. It takes only what its own fresh search
    /// brings and its window reports. Everything else is the last summon's, late: an open or
    /// a copy that ended after the window went, or a key pressed as it went. Taken, a late
    /// "opened" would put the next summon away at its first key, and a notice would show in
    /// it. What it opened still counts for what the windows suggest.
    fn for_spare(&mut self, id: window::Id, m: Message) -> Task<Msg> {
        // Results that come as one message are taken or kept out each by itself.
        if let Message::Together(all) = m {
            let tasks: Vec<_> = all.into_iter().map(|m| self.for_spare(id, m)).collect();
            return Task::batch(tasks);
        }
        if changes_history(&m) {
            return self.suggest_except(None);
        }
        let own = matches!(
            m,
            Message::Rows { .. }
                | Message::Counts { .. }
                | Message::QuickCount { .. }
                | Message::TopHits { .. }
                | Message::Suggested(_)
                | Message::Past(_)
                | Message::HomeItem(..)
                | Message::LayoutsRead(_)
                | Message::Preview(..)
                | Message::PaneWaited(_)
                | Message::EngineChanged
                | Message::Resized(_)
                | Message::ListSize(_)
        );
        let hidden = self.hiding != Some(id);
        match self.app(id) {
            Some(app) if own => {
                let task = app.update(m).map(move |m| Msg::To(id, m));
                // Hidden, it takes the height of its first view before anyone sees it.
                match hidden {
                    true => Task::batch([task, fit_summon(id, app)]),
                    false => task,
                }
            }
            _ => Task::none(),
        }
    }

    /// Takes `msg`, then notes each window's size for `subscription` (`Known`).
    pub fn update(&mut self, msg: Msg) -> Task<Msg> {
        let timed = slow::handling(&msg);
        let task = self.step(msg);
        drop(timed);
        // A window that shows results again after the index changed without it.
        let late = self.shown_mut().map(|(id, app)| {
            let id = *id;
            app.catch_up().map(move |m| Msg::To(id, m))
        });
        let task = Task::batch(late.collect::<Vec<_>>().into_iter().chain([task]));
        self.known
            .set(self.windows().map(|(id, a)| (*id, a.window_size())));
        let scales = std::mem::take(&mut self.scales);
        for (id, app) in self.windows_mut() {
            app.scale = scales.get(id).copied();
        }
        self.scales = scales;
        let reruns = self.shown().map(|(_, a)| a.rerun_took);
        let slowest = reruns.max();
        crate::watch::pace(slowest.is_some(), slowest.unwrap_or_default());
        task
    }

    /// Which window `id` is; none for one that has gone or is still being made.
    fn role(&self, id: window::Id) -> Option<Role> {
        [
            (&self.full, Role::Full),
            (&self.summon, Role::Summon),
            (&self.space, Role::Space),
            (&self.spare, Role::Spare),
        ]
        .into_iter()
        .find(|(w, _)| w.as_ref().is_some_and(|(w, _)| *w == id))
        .map(|(_, role)| role)
    }

    /// Give `m` to the full window, which alone it is for.
    fn hand_to_full(&mut self, m: Message) -> Task<Msg> {
        iced_winit::unchanged();
        match &self.full {
            Some((id, _)) => self.update(Msg::To(*id, m)),
            None => Task::none(),
        }
    }

    /// What window `id` asks of the shell.
    fn for_shell(&mut self, id: window::Id, m: ForShell) -> Task<Msg> {
        iced_winit::every();
        match m {
            ForShell::Quit => match self.role(id) {
                Some(Role::Summon) => self.close_summon(),
                // Beside the tray icon, whose menu quits the program, or another window.
                Some(Role::Full) if self.desk.tray || self.space.is_some() => {
                    let_go(self.full.take());
                    window::close(id)
                }
                // Closed, it holds nothing: what it kept of the index goes with it.
                Some(Role::Space) if self.desk.tray || self.full.is_some() => {
                    let_go(self.space.take());
                    window::close(id)
                }
                _ => self.quit(),
            },
            ForShell::ToggleTheme => self.toggle_theme(),
            ForShell::ChooseTheme(dark) => self.choose_theme(dark),
            ForShell::ChooseLook(look) => self.choose_look(Look {
                // Not chosen there, and it may have changed since the page was drawn.
                system: self.theming.look.system,
                ..look
            }),
            ForShell::OpenFull => self.summon_to_full(),
            ForShell::OpenSpace(folder, lens) => {
                let summoned = self.role(id) == Some(Role::Summon);
                // First, so that the summon window that goes does not stop the program.
                let open = self.open_space(folder, lens);
                if summoned {
                    return Task::batch([self.close_summon(), open]);
                }
                open
            }
            ForShell::InFull(m) => {
                let summoned = self.role(id) == Some(Role::Summon);
                // First, as for the disk space window.
                let open = self.in_full(*m);
                if summoned {
                    return Task::batch([self.close_summon(), open]);
                }
                open
            }
            ForShell::SetHotkey(which, words) => self.set_hotkey(id, which, words.as_deref()),
            ForShell::SetWinKey(on) => self.set_win_key(on),
            // `step` answers it, as it changes no window.
            ForShell::Seen(_) => Task::none(),
            ForShell::RestartToUpdate => self.restart_to_update(id),
            ForShell::TryGraphics => {
                if !self.quitting && self.still_moving(id) {
                    return Task::none();
                }
                crate::renderer::forget_failure();
                self.restart()
            }
        }
    }

    /// Every window is built and drawn again after a message, but where this says which are
    /// (`iced_winit::only`) or that none is (`unchanged`). One that is only handed on to windows
    /// changes nothing itself: what becomes of it there is said as each takes it.
    fn step(&mut self, msg: Msg) -> Task<Msg> {
        match msg {
            Msg::To(id, Message::Shell(ForShell::Seen(seq))) => {
                iced_winit::unchanged();
                window::is_minimized(id).map(move |minimized| {
                    let seen = crate::procs::Msg::Seen(seq, minimized != Some(true));
                    Msg::To(id, Message::Procs(seen))
                })
            }
            Msg::To(id, Message::Shell(m)) => self.for_shell(id, m),
            Msg::Exit => iced::exit(),
            // Nothing changes but the cache the rows read: the views after this draw them.
            Msg::IconsArrived => {
                iced_winit::unchanged();
                crate::fileicons::waited()
                    .into_iter()
                    .for_each(iced_winit::only);
                Task::none()
            }
            // The windows' views are built again after it, and their text laid out with the
            // fonts just loaded (`fonts`).
            Msg::FontsLoaded => Task::none(),
            Msg::BackSwipe(step) => self.hand_to_full(Message::BackSwipe(step)),
            Msg::Keyboard(height) => self.hand_to_full(Message::Keyboard(height)),
            Msg::Usage => self.hand_to_full(Message::SampleUsage),
            Msg::StatusPanel => {
                iced_winit::unchanged();
                let tasks: Vec<_> = self
                    .status_panels()
                    .into_iter()
                    .map(|id| self.update(Msg::To(id, Message::StatusRefresh)))
                    .collect();
                Task::batch(tasks)
            }
            Msg::HistoryRead => {
                iced_winit::unchanged();
                self.suggest_except(None)
            }
            Msg::HandedOver(id, taken) => self.handed_over(id, taken),
            Msg::HotkeyKept(which, trouble) => {
                match trouble {
                    Some(_) => self.hotkey_stands(which, trouble),
                    None => iced_winit::unchanged(),
                }
                Task::none()
            }
            Msg::SystemTheme(mode) => {
                let dark = mode == iced::theme::Mode::Dark;
                let opening = self.opening.take();
                let now = self.theming;
                // At start the bars have the system's plain light or dark until now.
                let new = dark != now.dark || opening.is_some();
                let painted = if now.follows && new {
                    self.paint_theme(Theming { dark, ..now }, opening.is_none())
                } else {
                    iced_winit::unchanged();
                    Task::none()
                };
                Task::batch([painted, opening.unwrap_or_else(Task::none)])
            }
            Msg::SystemLook(system) => self.choose_look(Look {
                system,
                ..self.theming.look
            }),
            Msg::To(id, m) if self.role(id) == Some(Role::Spare) => {
                // Seen by nobody, but while it makes itself ready (`SpareMade`, `close_summon`).
                match self.hiding == Some(id) {
                    true => iced_winit::only(id),
                    false => iced_winit::unchanged(),
                }
                self.for_spare(id, m)
            }
            Msg::To(id, m) => {
                let summoned = self.role(id) == Some(Role::Summon);
                if summoned && matches!(m, Message::Rows { offset: 0, .. }) {
                    startup::summon_mark("rows");
                }
                // What one window opens or forgets counts for what the others suggest too.
                let others = if changes_history(&m) {
                    self.suggest_except(Some(id))
                } else {
                    Task::none()
                };
                let Some(app) = self.app(id) else {
                    iced_winit::unchanged();
                    return others;
                };
                let before = app.first.saved.clone();
                app.changed = Shows::Nowhere;
                let task = app.update(m).map(move |m| Msg::To(id, m));
                match app.changed {
                    Shows::Everywhere => iced_winit::every(),
                    Shows::Here => iced_winit::only(id),
                    Shows::Soon => iced_winit::soon(id, crate::HOLD),
                    Shows::Nowhere => iced_winit::unchanged(),
                }
                let saved = Some(&app.first.saved).filter(|now| **now != before);
                let saved = saved.cloned();
                if self.role(id) == Some(Role::Full) {
                    self.mirror_full();
                }
                // A filter saved or removed in one window is in the others at once.
                if let Some(saved) = saved {
                    iced_winit::every();
                    for (_, app) in self.windows_mut() {
                        app.first.saved.clone_from(&saved);
                    }
                }
                let task = Task::batch([task, others, self.share_table(id)]);
                if !summoned {
                    return task;
                }
                let Some((_, summon)) = &self.summon else {
                    return task;
                };
                let (dismiss, opening) = (summon.dismiss, summon.opening);
                let task = Task::batch([task, fit_summon(id, summon)]);
                // Gone elsewhere while an open ran: go now that it is done, whatever came of it.
                if dismiss || (self.summon_left && !opening) {
                    iced_winit::every();
                    return Task::batch([task, self.close_summon()]);
                }
                task
            }
            // Stopping: no window opens again.
            Msg::Desk(_) | Msg::Asked(_) if self.quitting => Task::none(),
            // Its window has nothing more to do: none opens for it.
            Msg::Asked(crate::system::Ask::PickOver(_)) if self.full.is_none() => Task::none(),
            Msg::Asked(ask) => {
                let open = self.open_full();
                let Some((id, full)) = &mut self.full else {
                    return open;
                };
                let id = *id;
                let search = full
                    .update(Message::Asked(ask))
                    .map(move |m| Msg::To(id, m));
                Task::batch([open, search])
            }
            Msg::Desk(Cmd::Summon) => {
                let just_left = self.just_left();
                if self.summon.is_some() {
                    self.close_summon()
                } else if just_left {
                    Task::none()
                } else {
                    startup::summon_ask();
                    self.open_summon()
                }
            }
            Msg::Desk(Cmd::Processes) => {
                // The hotkey took the focus from the window that showed them (`JUST_LEFT`).
                if self.just_left() && self.lost_programs {
                    return Task::none();
                }
                let open = match self.summon {
                    Some(_) => Task::none(),
                    None => {
                        startup::summon_ask();
                        self.open_summon()
                    }
                };
                let Some((id, _)) = &self.summon else {
                    return open;
                };
                let show = Message::Procs(crate::procs::Msg::Summoned);
                let show = self.update(Msg::To(*id, show));
                Task::batch([open, show])
            }
            Msg::Desk(Cmd::ProcessesFull) => self.in_full(Message::Procs(crate::procs::open())),
            Msg::Desk(Cmd::Show) => self.open_full(),
            Msg::Desk(Cmd::Space) => self.open_space(None, String::new()),
            Msg::Desk(Cmd::Wake) => {
                iced_winit::unchanged();
                Task::none()
            }
            Msg::Desk(Cmd::Quit) => self.quit(),
            Msg::MakeSpare => {
                iced_winit::unchanged();
                self.make_spare()
            }
            Msg::SpareMade(id) => {
                iced_winit::only(id);
                if self.making_spare == Some(id) {
                    self.making_spare = None;
                }
                // A summon window opened while this one was made: one is enough.
                if self.spare.is_some() || self.summon.is_some() || self.quitting {
                    return window::close(id);
                }
                let (app, search) = self.ready_summon(id, SUMMON, 0);
                self.spare = Some((id, app));
                self.spare_stale = false;
                startup::hidden_window(Some(id));
                // Made hidden, it is drawn until it is hidden on purpose: one frame of its
                // first view makes its drawing surface and renderer ready, which otherwise
                // the first summon waits for (about 10 ms on X11). Then it is put away and
                // costs no frames.
                self.hiding = Some(id);
                Task::batch([search, hide_late(id)])
            }
            // Handled once the frame is on screen, which may have waited for the display: what
            // moves is put where it is by now, not where it was as the frame began.
            Msg::Frame(id) => {
                iced_winit::only(id);
                match self.shown_mut().find(|(w, _)| *w == id) {
                    Some((_, app)) => app.frame(Instant::now()).map(move |m| Msg::To(id, m)),
                    None => Task::none(),
                }
            }
            Msg::Drawn(id) | Msg::Hide(id) => {
                iced_winit::unchanged();
                if self.hiding != Some(id) {
                    return Task::none();
                }
                self.hiding = None;
                let fit = match self.app(id) {
                    Some(app) => fit_summon(id, app),
                    None => Task::none(),
                };
                window::set_mode(id, window::Mode::Hidden).chain(fit)
            }
            // The hidden summon window catches up as it shows, not on every change.
            Msg::Tick => {
                iced_winit::unchanged();
                let ids: Vec<window::Id> = self.shown().map(|(w, _)| *w).collect();
                Task::batch(
                    ids.into_iter()
                        .map(|id| self.update(Msg::To(id, Message::Tick))),
                )
            }
            // The group "Inside files" looks for them, and draws once it has others.
            Msg::WordsKept => {
                iced_winit::unchanged();
                let follow = |(id, app): &mut (window::Id, App)| {
                    let id = *id;
                    app.words_kept().map(move |m| Msg::To(id, m))
                };
                Task::batch(self.shown_mut().map(follow).collect::<Vec<_>>())
            }
            Msg::EngineChanged => {
                iced_winit::unchanged();
                self.heard = self.engine.generation();
                crate::inside::names_changed();
                if let Some((_, app)) = &mut self.spare {
                    app.let_go();
                    self.spare_stale = true;
                }
                let ids: Vec<window::Id> = self.shown().map(|(w, _)| *w).collect();
                let tasks: Vec<_> = ids
                    .into_iter()
                    .map(|id| self.update(Msg::To(id, Message::EngineChanged)))
                    .collect();
                Task::batch(tasks)
            }
            // A field asks for its caret's frame itself.
            Msg::Focused(id) => {
                iced_winit::unchanged();
                if self.role(id) == Some(Role::Summon) {
                    startup::summon_mark("focused");
                    self.summon_focused = true;
                    self.summon_left = false;
                }
                Task::none()
            }
            // Clicking elsewhere puts the summon window away, as Esc does; while an open runs,
            // once it is done, so that its result still has a window to reach.
            Msg::Unfocused(id) if self.summon_focused && self.role(id) == Some(Role::Summon) => {
                if self.summon.as_ref().is_some_and(|(_, s)| s.opening) {
                    iced_winit::only(id);
                    self.summon_left = true;
                    return Task::none();
                }
                self.summon_lost = Some(Instant::now());
                self.lost_programs = self.shows_programs();
                self.close_summon()
            }
            // Drawn once more, without a caret.
            Msg::Unfocused(id) => {
                iced_winit::only(id);
                if let Some(app) = self.app(id) {
                    app.let_drags_go();
                }
                Task::none()
            }
            Msg::Scaled(id, display) => {
                let scale = display * crate::system::ui_scale();
                let before = self.scales.insert(id, scale);
                let app = self.app(id).filter(|_| before != Some(scale));
                let Some(app) = app else {
                    iced_winit::unchanged();
                    return Task::none();
                };
                iced_winit::only(id);
                app.scale = Some(scale);
                let preview = app.sharpen_preview().map(move |m| Msg::To(id, m));
                // Set as the window opened, for the display it opened on.
                let icons = match before {
                    Some(_) => sharp_icons(id),
                    None => Task::none(),
                };
                Task::batch([preview, icons])
            }
            Msg::Closed(id) => {
                self.scales.remove(&id);
                if self.hiding == Some(id) {
                    self.hiding = None;
                }
                let_go(match self.role(id) {
                    Some(Role::Full) => self.full.take(),
                    Some(Role::Summon) => self.summon.take(),
                    Some(Role::Space) => self.space.take(),
                    Some(Role::Spare) => self.spare.take(),
                    None => None,
                });
                Task::none()
            }
        }
    }

    pub fn view(&self, id: window::Id) -> Element<'_, Msg> {
        match self.role(id) {
            Some(Role::Summon) => startup::summon_mark("view"),
            Some(Role::Spare) => startup::hidden_view(),
            _ => {}
        }
        match self.windows().find(|(w, _)| *w == id) {
            Some((_, app)) => {
                crate::fileicons::view_at(id, app.scale);
                // The size the window draws at, from the frame it first draws at it: the
                // `Resized` event comes after (`subscription` drops it then).
                let known = app.window_size();
                crate::quiet::size_check(view::view(app), known, Message::Resized)
                    .map(move |m| Msg::To(id, m))
            }
            None => iced::widget::Space::new().into(),
        }
    }

    pub fn title(&self, id: window::Id) -> String {
        if self.is_summon(id) {
            "Dizzy Spell search".into()
        } else if self.role(id) == Some(Role::Space) {
            "Disk space".into()
        } else {
            "Dizzy Spell".into()
        }
    }

    pub fn theme(&self, id: window::Id) -> Theme {
        match self.windows().find(|(w, _)| *w == id) {
            Some((_, a)) => a.theme(),
            // A summon window being made.
            None if self.theming.dark => Theme::Dark,
            None => Theme::Light,
        }
    }

    /// What shows of a window where nothing is drawn: under its content, and on Windows in the
    /// strip a larger size uncovers until the next frame. The content's own surface, so that the
    /// strip cannot be told from it.
    pub fn style(&self, theme: &Theme) -> iced::theme::Style {
        iced::theme::Style {
            background_color: crate::tokens::color(self.theming.tokens().surface),
            ..iced::theme::Base::base(theme)
        }
    }

    /// The windows whose status panel is open: the full window's, the summon window's, or
    /// both. A panel whose menu closed is not refreshed again.
    fn status_panels(&self) -> Vec<window::Id> {
        self.shown()
            .filter(|(_, a)| a.status_panel.is_some() && a.status_open())
            .map(|(id, _)| *id)
            .collect()
    }

    pub fn subscription(&self) -> Subscription<Msg> {
        // A `Resized` event for a size a window's view already said (`quiet::size_check`)
        // would only rebuild and draw it again. The sizes are read as each event comes
        // through, not part of what this subscription is (`Known`).
        let keys = event::listen_with(route)
            .with(self.known.clone())
            .filter_map(|(known, msg)| (!known.says(&msg)).then_some(msg));
        let closed = window::close_events().map(Msg::Closed);
        let changes =
            Subscription::run_with(crate::Watch(self.engine.clone(), self.unseen), crate::watch)
                .map(|_| Msg::EngineChanged);
        let desk = Subscription::run(desk::commands).map(Msg::Desk);
        let icons = Subscription::run(crate::fileicons::arrivals).map(|()| Msg::IconsArrived);
        let fonts = Subscription::run(crate::fonts::arrivals).map(|()| Msg::FontsLoaded);
        let words = Subscription::run(crate::inside::written).map(|()| Msg::WordsKept);
        let asks = Subscription::run(crate::system::asks).map(Msg::Asked);
        let mut all = vec![keys, closed, changes, desk, icons, fonts, words, asks];
        if cfg!(target_os = "android") {
            all.push(Subscription::run(crate::backswipe::gestures).map(Msg::BackSwipe));
            all.push(Subscription::run(crate::softkeys::heights).map(Msg::Keyboard));
        }
        all.push(Subscription::run(crate::system::looks).map(Msg::SystemLook));
        if self.theming.follows {
            all.push(iced::system::theme_changes().map(Msg::SystemTheme));
        }
        // Only while Settings waits for a new shortcut: every key combination pressed.
        if self.windows().any(|(_, a)| a.recording.is_some()) {
            all.push(event::listen_with(recorded));
        }
        if startup::on() {
            all.push(event::listen_raw(startup::frames));
        }
        if self.hiding.is_some() {
            all.push(event::listen_raw(drawn));
        }
        // Only while a window's first rows are being read, or its search inside files reads
        // (or, held at its guard, still lists): how far, every 200 ms.
        if self.shown().any(|(_, a)| a.waiting() || a.reading_files()) {
            all.push(iced::time::every(std::time::Duration::from_millis(200)).map(|_| Msg::Tick));
        } else if let Some(every) = self.shown().find_map(|(_, a)| a.inside_every()) {
            // Settings shows how far the reading in the background is.
            all.push(iced::time::every(every).map(|_| Msg::Tick));
        }
        // Frames only while an animation runs. Nothing moves for long: the status dot is
        // steady, so a long walk costs no frames of its own.
        // Only the animating windows' own frames, each of which draws its window alone
        // (`iced_winit::only`).
        let moving: Vec<window::Id> = self
            .shown()
            .filter(|(_, a)| a.animating())
            .map(|(id, _)| *id)
            .collect();
        if !moving.is_empty() {
            all.push(event::listen_raw(frame_of).with(moving).filter_map(
                |(moving, msg)| match msg {
                    Msg::Frame(id) if moving.contains(&id) => Some(msg),
                    _ => None,
                },
            ));
        }
        // Only while the full window shows its use in the bottom bar and is not left alone: a
        // reading every few seconds (usage.rs).
        if self
            .full
            .as_ref()
            .is_some_and(|(_, a)| crate::usage::reads(a))
        {
            all.push(iced::time::every(crate::usage::EVERY).map(|_| Msg::Usage));
        }
        // Only while a window's status panel is open.
        if !self.status_panels().is_empty() {
            all.push(iced::time::every(crate::status::EVERY).map(|_| Msg::StatusPanel));
        }
        // Only while a scrollbar thumb is held: every pointer move is a message then.
        if self.shown().any(|(_, a)| a.list.drag.is_some()) {
            all.push(event::listen_with(drag_moves));
        }
        // Only while the preview pane's edge or a part of the table is held.
        if self.shown().any(|(_, a)| a.drags()) {
            all.push(event::listen_with(released));
        }
        Subscription::batch(all)
    }
}

fn hotkey_of(app: &mut App, which: Shortcut) -> &mut Hotkey {
    match which {
        Shortcut::Search => &mut app.hotkey,
        Shortcut::Processes => &mut app.programs_hotkey,
    }
}

/// Each window's size as it last took itself to be, which `Shell::update` writes after each
/// message, shared with the subscription that carries every key press, the focus and the
/// windows' `Resized` events: that drops a `Resized` for a size its window already knows,
/// reading the sizes as the event comes through.
///
/// Its hash leaves the sizes out, so that subscription stays the same one as the sizes change.
/// Were they part of it, iced would end it and start another at each step of a resize, and the
/// events sent to the old one that it had not yet taken (a key press, the focus) would be lost.
///
/// An event read only after a later size was said passes and sets the earlier size; the
/// window's next frame says the later one again (`quiet::size_check`).
#[derive(Debug, Clone, Default)]
struct Known(Arc<Mutex<Vec<(window::Id, Size)>>>);

impl std::hash::Hash for Known {
    fn hash<H: std::hash::Hasher>(&self, _: &mut H) {}
}

impl Known {
    fn set(&self, sizes: impl Iterator<Item = (window::Id, Size)>) {
        let mut known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        known.clear();
        known.extend(sizes);
    }

    /// Whether `msg` only says a size its window already knows.
    fn says(&self, msg: &Msg) -> bool {
        let Msg::To(id, Message::Resized(size)) = msg else {
            return false;
        };
        let known = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        known.contains(&(*id, *size))
    }
}

/// Hide the summon window `id` after [`HIDE_AFTER`], if it has not drawn by then.
fn hide_late(id: window::Id) -> Task<Msg> {
    after(HIDE_AFTER, Msg::Hide(id))
}

/// The frames drawn, while the summon window that went waits for its fresh first view to be
/// drawn before it hides. iced draws in the same step that reports the frame, so the hide this
/// leads to comes after it.
fn drawn(event: Event, _status: event::Status, id: window::Id) -> Option<Msg> {
    match event {
        Event::Window(window::Event::RedrawRequested(_)) => Some(Msg::Drawn(id)),
        _ => None,
    }
}

/// Each window's frames, as the step of an animation (`Msg::Frame`).
fn frame_of(event: Event, _status: event::Status, id: window::Id) -> Option<Msg> {
    match event {
        Event::Window(window::Event::RedrawRequested(_)) => Some(Msg::Frame(id)),
        _ => None,
    }
}

/// Pointer moves, while a window's scrollbar thumb is held, to that window's search.
fn drag_moves(event: Event, _status: event::Status, id: window::Id) -> Option<Msg> {
    match event {
        Event::Mouse(iced::mouse::Event::CursorMoved { position }) => {
            Some(Msg::To(id, Message::BarDrag(position.y)))
        }
        // The drag ends wherever the button comes up, also outside the list. The lane
        // ends it itself (`pressed_at`), also when the press and the release come in one
        // batch, before this subscription exists; this is the backstop for a lane gone
        // mid-drag. A second `BarRelease` changes nothing. Only while a drag is on: every
        // other release would be a message that changes nothing.
        Event::Mouse(iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left)) => {
            Some(Msg::To(id, Message::BarRelease))
        }
        _ => None,
    }
}

/// The end of a drag of the preview pane's edge or of a part of the table, for one gone from the
/// window in mid-drag: else it says where the pointer goes, and ends the drag, itself
/// (`pressed_at`).
fn released(event: Event, _status: event::Status, id: window::Id) -> Option<Msg> {
    match event {
        Event::Mouse(iced::mouse::Event::ButtonReleased(iced::mouse::Button::Left)) => {
            Some(Msg::To(id, Message::BarRelease))
        }
        _ => None,
    }
}

/// Each window's events to its own search.
fn route(event: Event, status: event::Status, id: window::Id) -> Option<Msg> {
    match event {
        Event::Window(window::Event::Opened { .. }) => {
            startup::shown();
            startup::summon_mark("opened");
        }
        Event::Window(window::Event::Focused) => return Some(Msg::Focused(id)),
        Event::Window(window::Event::Unfocused) => return Some(Msg::Unfocused(id)),
        Event::Window(window::Event::Rescaled(scale)) => return Some(Msg::Scaled(id, scale)),
        _ => {}
    }
    on_event(event, status, id).map(|m| Msg::To(id, m))
}

/// A key combination pressed while Settings records a shortcut (`crate::combo`).
fn recorded(event: Event, _status: event::Status, id: window::Id) -> Option<Msg> {
    match event {
        Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key,
            physical_key,
            modifiers,
            ..
        }) => crate::combo(&key, physical_key, modifiers)
            .map(|words| Msg::To(id, Message::HotkeyPressed(words))),
        _ => None,
    }
}

/// The summon window: small, centred, on top, without a title bar.
fn summon_settings(visible: bool) -> window::Settings {
    window::Settings {
        size: SUMMON,
        position: window::Position::Centered,
        visible,
        resizable: false,
        decorations: false,
        level: window::Level::AlwaysOnTop,
        exit_on_close_request: false,
        icon: icon(),
        platform_specific: platform(true),
        ..Default::default()
    }
}

/// The summon window `id` made as high as what `app` shows in it (`App::summon_height`).
fn fit_summon(id: window::Id, app: &App) -> Task<Msg> {
    let height = app.summon_height();
    if (height - app.height).abs() < 1.0 {
        return Task::none();
    }
    window::resize(id, Size::new(SUMMON.width, height))
}

/// Whether a window can be hidden and shown again. Not on Wayland, where winit cannot hide
/// one: it would show at once and stay. winit picks Wayland when these are set.
fn can_hide() -> bool {
    // Android has one window, the activity's: no second window to keep hidden.
    if cfg!(target_os = "android") {
        return false;
    }
    if !cfg!(target_os = "linux") {
        return true;
    }
    let set = |v: &str| std::env::var_os(v).is_some_and(|v| !v.is_empty());
    !(set("WAYLAND_DISPLAY") || set("WAYLAND_SOCKET"))
}

/// Bring an open window to the front. A minimized window is restored first: on Windows,
/// winit ignores a focus request for a minimized window.
fn raise(id: window::Id) -> Task<Msg> {
    window::minimize(id, false).chain(window::gain_focus(id))
}

/// Ask the new window `id` for its display's scale; `Rescaled` events say each change.
fn ask_scale(id: window::Id) -> Task<Msg> {
    window::scale_factor(id).map(move |scale| Msg::Scaled(id, scale))
}

/// Put the summon window `id` in the middle of the display the pointer is on (Windows): iced
/// tells a program neither where the displays are nor where the pointer is.
fn on_display_in_use(id: window::Id) -> Task<Msg> {
    #[cfg(windows)]
    return window::run(id, |w| crate::winplace::center(w, SUMMON)).discard();
    #[cfg(not(windows))]
    {
        let _ = id;
        Task::none()
    }
}

/// The exe's own icon on window `id`, new or moved to a display of another scale: big and
/// small, sharp at every size Windows draws (see `winicon`); `icon()` alone gives Windows one 64-pixel picture to stretch.
fn sharp_icons(id: window::Id) -> Task<Msg> {
    #[cfg(windows)]
    return window::run(id, crate::winicon::set).discard();
    #[cfg(not(windows))]
    {
        let _ = id;
        Task::none()
    }
}

fn icon() -> Option<window::Icon> {
    window::icon::from_rgba(desk::WINDOW_ICON.to_vec(), 64, 64).ok()
}

fn env_f32(name: &str, default: f32) -> f32 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

#[cfg(target_os = "windows")]
fn platform(summon: bool) -> window::settings::PlatformSpecific {
    use window::settings::platform::CornerPreference;
    window::settings::PlatformSpecific {
        // The summon window is a passing thing: no taskbar button, the system's rounded
        // corners and shadow even without a title bar.
        skip_taskbar: summon,
        undecorated_shadow: summon,
        corner_preference: if summon {
            CornerPreference::Round
        } else {
            CornerPreference::Default
        },
        ..Default::default()
    }
}

#[cfg(target_os = "linux")]
fn platform(_summon: bool) -> window::settings::PlatformSpecific {
    window::settings::PlatformSpecific {
        application_id: "dizzy-spell".into(),
        ..Default::default()
    }
}

#[cfg(not(any(target_os = "windows", target_os = "linux")))]
fn platform(_summon: bool) -> window::settings::PlatformSpecific {
    Default::default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{data, list, MenuKind, Press};

    /// A shell with both windows, as if they had opened.
    fn shell() -> (Shell, window::Id, window::Id) {
        let engine = Engine::new(Vec::new());
        let (full, summon) = (window::Id::unique(), window::Id::unique());
        let mut s = App::blank(engine.clone());
        s.summon = true;
        let shell = Shell {
            full: Some((full, App::blank(engine.clone()))),
            summon: Some((summon, s)),
            space: None,
            spare: None,
            making_spare: None,
            hiding: None,
            spare_stale: false,
            heard: engine.generation(),
            keep_summon: false,
            unseen: engine.generation(),
            engine,
            theming: Theming::default(),
            store_dir: None,
            opening: None,
            summon_focused: false,
            summon_left: false,
            summon_lost: None,
            lost_programs: false,
            quitting: false,
            restart: false,
            update_handed: false,
            // Another test's batch is not this one's.
            batch_runs: || false,
            desk: Desk::none(),
            win_key: None,
            known: Known::default(),
            scales: HashMap::new(),
        };
        (shell, full, summon)
    }

    /// Each recipe's identity in the shell's subscription.
    fn identities(sh: &Shell) -> Vec<u64> {
        use iced::advanced::subscription::{into_recipes, Hasher};
        use std::hash::Hasher as _;
        let mut ids: Vec<u64> = into_recipes(sh.subscription())
            .iter()
            .map(|r| {
                let mut h = Hasher::default();
                r.hash(&mut h);
                h.finish()
            })
            .collect();
        ids.sort_unstable();
        ids
    }

    /// The shown windows as they would be drawn now.
    fn drawn(sh: &Shell) -> Vec<(window::Id, Vec<u8>)> {
        let draw = |app: &App| crate::view::testing::painted_now(app, app.width, app.height);
        sh.shown().map(|(id, app)| (*id, draw(app))).collect()
    }

    /// Which windows are drawn for `msg`; the others must look as they did before it.
    fn drawn_for(sh: &mut Shell, msg: Msg) -> Vec<window::Id> {
        let what = format!("{msg:?}");
        let before = drawn(sh);
        let _ = iced_winit::said();
        let _ = sh.update(msg);
        let draws = iced_winit::said();
        for ((id, was), (_, is)) in before.iter().zip(drawn(sh)) {
            let role = sh.role(*id).unwrap();
            assert!(draws.holds(*id) || *was == is, "{role:?} after {what}");
        }
        let ids = before.into_iter().map(|(id, _)| id);
        ids.filter(|id| draws.holds(*id)).collect()
    }

    /// `shell`, both windows with five results.
    fn with_results() -> (Shell, window::Id, window::Id) {
        let (mut sh, full, summon) = shell();
        for (_, app) in sh.windows_mut() {
            let summon = app.summon;
            *app = crate::view::testing::table_window(Default::default(), 900.0);
            app.summon = summon;
            let _ = app.update(Message::Resized(Size::new(900.0, 600.0)));
        }
        (sh, full, summon)
    }

    /// Where a message says that a window need not be drawn, nothing may have changed there: it
    /// would show what was until something else draws it.
    #[test]
    fn a_message_draws_the_windows_it_changes_and_no_others() {
        use crate::{Change, Column, Grip};
        use iced::mouse::ScrollDelta;
        let (mut sh, full, summon) = with_results();
        let lines = |y| Message::Wheel(ScrollDelta::Lines { x: 0.0, y });
        let tall = Message::Table(Change::Rows(72.0));
        let line = Message::TableGrab(Grip::Divider(1), iced::Point::ORIGIN);
        let drag = |x| Message::TableDrag(iced::Vector::new(x, 0.0));
        let one = [
            Message::Select(2),
            Message::Move(1),
            Message::OpenMenu(MenuKind::Order),
            Message::CloseMenu,
            Message::ToggleCopies(1),
            Message::BarOver(true),
            Message::TogglePreview,
            Message::PaneGrab,
            Message::PaneDrag(-30.0),
            Message::BarRelease,
            line,
            drag(40.0),
            Message::Key(Press::Esc),
            Message::ListSize(Size::new(900.0, 130.0)),
            lines(-1.5),
            Message::BarPress(3.0),
            Message::BarRelease,
            Message::Acted(Acted::Copy("path", "x".into())),
            Message::QueryChanged("other".into()),
            Message::ClearQuery,
            Message::OpenSettings,
            Message::RecordHotkey(Some(Shortcut::Search)),
            Message::CloseSettings,
            Message::Resized(Size::new(880.0, 590.0)),
        ];
        for m in one {
            let what = format!("{m:?}");
            assert_eq!(drawn_for(&mut sh, Msg::To(full, m)), [full], "{what}");
        }
        let every = [
            tall,
            Message::Table(Change::Toggle(Column::Extension)),
            Message::Speed(engine::Speed::Fast),
            Message::SetAnimations(crate::motion::wanted()),
            Message::Shell(ForShell::ToggleTheme),
        ];
        for m in every {
            let what = format!("{m:?}");
            let both = drawn_for(&mut sh, Msg::To(full, m));
            assert_eq!(both, [full, summon], "{what}");
        }
        // A saved filter is every window's.
        for (from, name) in [(full, "letters"), (summon, "notes")] {
            let _ = sh.update(Msg::To(from, Message::QueryChanged(name.into())));
            let saved = Message::SaveAs(name.into());
            assert_eq!(drawn_for(&mut sh, Msg::To(from, saved)), [full, summon]);
        }
    }

    #[test]
    fn what_changes_nothing_draws_no_window() {
        use iced::theme::Mode;
        let (mut sh, full, summon) = with_results();
        sh.theming.follows = true;
        let _ = sh.update(Msg::Scaled(full, 1.0));
        let still = Message::Wheel(iced::mouse::ScrollDelta::Lines { x: 1.0, y: 0.0 });
        let hidden = window::Id::unique();
        sh.spare = Some((hidden, App::blank(sh.engine.clone())));
        // The first reading of the app's own use shows; switched off, none is taken.
        assert_eq!(drawn_for(&mut sh, Msg::Usage), [full]);
        sh.full.as_mut().unwrap().1.show_usage = false;
        for msg in [
            Msg::Focused(full),
            Msg::Focused(summon),
            Msg::SystemTheme(Mode::Light),
            Msg::Scaled(full, 1.0),
            Msg::Scaled(window::Id::unique(), 2.0),
            Msg::Drawn(full),
            Msg::Hide(summon),
            Msg::MakeSpare,
            Msg::HotkeyKept(Shortcut::Search, None),
            Msg::Desk(Cmd::Wake),
            Msg::Tick,
            Msg::Usage,
            Msg::StatusPanel,
            Msg::IconsArrived,
            Msg::To(hidden, Message::Suggested(Vec::new())),
            Msg::To(window::Id::unique(), Message::CloseMenu),
            Msg::To(full, Message::Noop),
            Msg::To(full, Message::Together(vec![Message::Noop])),
            Msg::To(full, Message::Tick),
            Msg::To(full, Message::BarDrag(5.0)),
            Msg::To(full, Message::BarRelease),
            Msg::To(full, Message::PaneDrag(5.0)),
            Msg::To(full, still),
        ] {
            let what = format!("{msg:?}");
            assert_eq!(drawn_for(&mut sh, msg), [], "{what}");
        }
        assert_eq!(drawn_for(&mut sh, Msg::Scaled(full, 2.0)), [full]);
        // Its caret goes.
        assert_eq!(drawn_for(&mut sh, Msg::Unfocused(full)), [full]);
        let mode = Msg::SystemTheme(Mode::Dark);
        assert_eq!(drawn_for(&mut sh, mode), [full, summon]);
    }

    /// Only the window whose rows wait for a picture is drawn as pictures come.
    /// Where the last search was quick, a letter's window is drawn a moment later, with what it
    /// finds; the other window is not.
    #[test]
    fn a_letter_waits_for_quick_results_in_its_own_window() {
        let (mut sh, full, summon) = shell();
        let app = sh.app(full).unwrap();
        app.took.store(1_000, crate::Ordering::Relaxed);
        let _ = iced_winit::said();
        let _ = sh.update(Msg::To(full, Message::QueryChanged("report".into())));
        let now = iced_winit::said();
        assert!(!now.holds(full) && !now.holds(summon));
        assert!(iced_winit::said_soon(full).is_some());
        assert!(iced_winit::said_soon(summon).is_none());
    }

    #[test]
    fn a_picture_that_comes_draws_the_window_that_waits_for_it() {
        crate::thumbs::on_for_test();
        let (mut sh, full, summon) = with_results();
        let photo = crate::view::testing::item("notes.jpg", "/home/no-such-folder", "notes");
        let app = sh.app(full).unwrap();
        app.list.put(0, vec![photo], 1);
        app.list.set_total(1);
        app.list.set_row(72.0);
        for id in [full, summon] {
            let _ = sh.view(id);
        }
        let mut draws = || {
            let _ = iced_winit::said();
            let _ = sh.update(Msg::IconsArrived);
            iced_winit::said()
        };
        let now = draws();
        assert!(now.holds(full) && !now.holds(summon));
        assert!(!draws().holds(full), "until its view waits again");
    }

    /// Lower rows, set in another window, leave room for rows that were not read yet.
    #[test]
    fn a_window_reads_the_rows_that_another_makes_room_for() {
        let (mut sh, full, summon) = shell();
        let any = sh.engine.search("notes", engine::Sort::default()).unwrap();
        let rows = |row: f32| Msg::To(summon, Message::Table(crate::Change::Rows(row)));
        let app = sh.app(full).unwrap();
        app.line.text = "notes".into();
        app.run.handle = Some(Arc::new(any));
        let _ = sh.update(rows(72.0));
        let app = sh.app(full).unwrap();
        let items =
            (0..list::PAGE).map(|i| data::Item::new(crate::testing::row(&format!("/r/{i}")), &[]));
        app.list.put(0, items.collect(), list::PAGE);
        app.list.set_total(5_000);
        app.list.height = 2_000.0;
        app.list.fetching = None;
        let _ = app.fetch();
        assert!(app.list.fetching.is_none(), "all its rows are there");
        let _ = sh.update(rows(24.0));
        assert!(sh.app(full).unwrap().list.fetching.is_some());
    }

    /// The system may take the mouse as the window loses the focus, and never say that the button
    /// came up.
    #[test]
    fn a_window_that_loses_the_focus_gives_up_what_the_mouse_held() {
        use crate::Grip;
        let (mut sh, full, _) = with_results();
        let before = sh.app(full).unwrap().table.clone();
        let line = Message::TableGrab(Grip::Divider(1), iced::Point::ORIGIN);
        let drag = Message::TableDrag(iced::Vector::new(60.0, 0.0));
        for (grab, drag) in [
            (line, drag),
            (Message::PaneGrab, Message::PaneDrag(-60.0)),
            (Message::BarPress(3.0), Message::BarDrag(9.0)),
        ] {
            let _ = sh.update(Msg::To(full, grab));
            let _ = sh.update(Msg::To(full, drag.clone()));
            let again = Msg::To(full, drag.clone());
            assert_eq!(drawn_for(&mut sh, again), [], "it is there already");
            let _ = sh.update(Msg::Unfocused(full));
            let app = sh.app(full).unwrap();
            assert!(!app.drags() && app.list.drag.is_none(), "{drag:?}");
            assert_eq!(app.pane_width, None, "as wide as it was");
            // The pointer goes on, and a click somewhere lets a button go.
            assert_eq!(drawn_for(&mut sh, Msg::To(full, drag)), []);
            let _ = sh.update(Msg::To(full, Message::BarRelease));
            assert_eq!(sh.app(full).unwrap().table, before);
        }
    }

    #[test]
    fn a_change_to_the_table_shows_in_every_window() {
        use crate::{Change, Column};
        let (mut sh, full, summon) = shell();
        let hidden = window::Id::unique();
        sh.spare = Some((hidden, App::blank(sh.engine.clone())));
        for (from, row) in [(full, 44.0), (summon, 60.0)] {
            let app = sh.app(from).unwrap();
            let mut table = app.table.clone();
            table.columns.push(Column::Type);
            table.row = row;
            app.change_table(table.clone());
            let _ = sh.update(Msg::To(from, Message::CloseMenu));
            for id in [full, summon, hidden] {
                let (_, app) = sh.windows().find(|(w, _)| *w == id).unwrap();
                assert_eq!((&app.table, app.list.row), (&table, row));
            }
        }
        // From a menu too; the header is each window's own.
        let table = |sh: &Shell, id| {
            let (_, app) = sh.windows().find(|(w, _)| *w == id).unwrap();
            (app.table.columns.clone(), app.table_pane().header)
        };
        let _ = sh.update(Msg::To(full, Message::Table(Change::Reset)));
        let (mut columns, _) = table(&sh, summon);
        for change in [Change::Toggle(Column::Extension), Change::Header] {
            let _ = sh.update(Msg::To(summon, Message::Table(change)));
        }
        columns.push(Column::Extension);
        assert_eq!(table(&sh, summon), (columns.clone(), false));
        assert_eq!(table(&sh, full), (columns.clone(), true));
        assert_eq!(table(&sh, hidden), (columns, true));
        // So does one asked for before the index keeps it, which each shows once it does.
        let show = Change::Show(Column::Marks);
        let _ = sh.update(Msg::To(summon, Message::Table(show)));
        for id in [full, summon, hidden] {
            assert!(table(&sh, id).0.contains(&Column::Marks));
        }
    }

    #[test]
    fn a_drag_of_the_table_shows_in_the_other_window_once_it_ends() {
        use crate::{Grip, RowAt};
        let (mut sh, full, summon) = shell();
        let app = crate::view::testing::table_window(Default::default(), 1000.0);
        sh.full = Some((full, app));
        let at = iced::Point::ORIGIN;
        let grips = [Grip::Divider(1), Grip::Row(RowAt::List(2), 28.0)];
        for grip in grips {
            let was = sh.app(summon).unwrap().table.clone();
            for message in [
                Message::TableGrab(grip, at),
                Message::TableDrag(iced::Vector::new(30.0, 30.0)),
                Message::CloseMenu,
            ] {
                let _ = sh.update(Msg::To(full, message));
                assert!(sh.app(full).unwrap().drags(), "{grip:?}");
                assert_eq!(sh.app(summon).unwrap().table, was, "{grip:?}");
            }
            let _ = sh.update(Msg::To(full, Message::BarRelease));
            let table = sh.app(full).unwrap().table.clone();
            assert_ne!(table, was, "{grip:?}");
            assert_eq!(sh.app(summon).unwrap().table, table, "{grip:?}");
        }
        // One window's widths are not the other's, which has its own (`Table::summon`).
        let table = sh.app(summon).unwrap().table.clone();
        assert_ne!(table.full.widths, table.summon.widths);
        // The other's drag goes when the table changes under it.
        let _ = sh.update(Msg::To(full, Message::TableGrab(Grip::Divider(1), at)));
        let mut other = table;
        other.columns.pop();
        sh.app(summon).unwrap().change_table(other);
        let _ = sh.update(Msg::To(summon, Message::CloseMenu));
        assert!(!sh.app(full).unwrap().drags());
    }

    /// Rows made high in one window leave fewer top hits in the other: its selection goes to one
    /// that shows.
    #[test]
    fn higher_rows_leave_no_window_s_selection_on_a_hidden_top_hit() {
        let (mut sh, full, summon) = shell();
        let mut app = crate::view::testing::table_window(Default::default(), 1000.0);
        let hits = crate::testing::top_hits(&app, &["/r/a", "/r/b", "/r/c", "/r/d", "/r/e"]);
        let _ = app.update(Message::Resized(Size::new(1000.0, 600.0)));
        let _ = app.update(hits);
        app.set_top_at(Some(4));
        sh.full = Some((full, app));
        let rows = Message::Table(crate::Change::Rows(72.0));
        let _ = sh.update(Msg::To(summon, rows));
        let app = sh.app(full).unwrap();
        let last = app.top_hits().len() - 1;
        assert!(last < 4);
        assert_eq!(app.top_at, Some(last));
    }

    #[test]
    fn a_resized_event_is_dropped_only_for_the_size_its_window_knows() {
        let (mut sh, full, summon) = shell();
        let (big, small) = (Size::new(900.0, 700.0), Size::new(720.0, 300.0));
        let _ = sh.update(Msg::To(full, Message::Resized(big)));
        let _ = sh.update(Msg::To(summon, Message::Resized(small)));
        let says = |id, s| sh.known.says(&Msg::To(id, Message::Resized(s)));
        assert!(says(full, big) && says(summon, small));
        assert!(
            !says(full, small) && !says(summon, big),
            "another window's size"
        );
        assert!(!sh.known.says(&Msg::Focused(summon)));
        // A new size, said and then known.
        let _ = sh.update(Msg::To(summon, Message::Resized(big)));
        assert!(sh.known.says(&Msg::To(summon, Message::Resized(big))));
        assert!(!sh.known.says(&Msg::To(summon, Message::Resized(small))));
    }

    #[test]
    fn the_input_subscription_stays_the_same_one_as_a_window_resizes() {
        let (mut sh, full, _) = shell();
        let _ = sh.update(Msg::To(full, Message::Resized(Size::new(900.0, 700.0))));
        let before = identities(&sh);
        let _ = sh.update(Msg::To(full, Message::Resized(Size::new(901.0, 700.0))));
        assert_eq!(
            identities(&sh),
            before,
            "a new one would lose the events not yet taken"
        );
    }

    #[test]
    fn the_window_s_opened_entries_are_taken_into_the_history_once() {
        let store = testkit::TempDir::new();
        let list = store.join("opened.tsv");
        std::fs::write(&list, "2000\t/a/new\n1000\t/a/old\tdir\n").unwrap();
        // A history the command line started: it knows of one of them, opened since.
        let engine = Engine::new(Vec::new());
        engine.record_use_at(Path::new("/a/new"), engine::Use::Open, "", 2_001);
        assert_eq!(engine.used_item(Path::new("/a/new")).unwrap().uses, 1);
        assert!(engine.used_item(Path::new("/a/old")).is_none());

        assert!(take_opened(&engine, &store));
        assert_eq!(engine.used_item(Path::new("/a/new")).unwrap().uses, 1);
        let old = engine.used_item(Path::new("/a/old")).unwrap();
        assert_eq!((old.uses, old.last_used), (1, Some(1_000)));
        assert!(!list.exists(), "what is forgotten later must not stay here");
        // One an earlier version took already only goes.
        std::fs::write(&list, "3000\t/a/forgotten\n").unwrap();
        std::fs::write(store.join("opened.tsv.taken"), "").unwrap();
        take_opened(&engine, &store);
        assert!(engine.used_item(Path::new("/a/forgotten")).is_none());
        assert_eq!(std::fs::read_dir(&store).unwrap().count(), 0);
        // One the history cannot save stays for the next start.
        std::fs::write(&list, "4000\t/a/unsaved\n").unwrap();
        let usage = store.join("usage.tsv");
        engine.attach_history(usage.clone());
        assert_eq!(engine.history_error(), None);
        let _ = std::fs::remove_file(&usage);
        std::fs::create_dir(&usage).unwrap();
        take_opened(&engine, &store);
        assert!(engine.history_error().is_some());
        assert!(list.exists());
    }

    #[test]
    fn a_history_that_comes_after_the_first_window_is_told_to_it() {
        let store = testkit::TempDir::new();
        let files = (store.join("usage"), Some(store.join("old")));
        let earlier = Engine::new(Vec::new());
        earlier.attach_history(files.0.clone());
        earlier.record_use_at(Path::new("/a/known"), engine::Use::Open, "", 2_000);
        assert_eq!(earlier.history_error(), None);
        let told = |files| {
            let engine = Engine::new(Vec::new());
            let messages = said(read_history(&engine, files)());
            assert!(messages.iter().all(|m| matches!(m, Msg::HistoryRead)));
            (engine, messages.len())
        };
        // Read before the window is made, on a machine that is not busy: nothing more to say.
        let (engine, times) = told(Some(files.clone()));
        assert!(engine.used_item(Path::new("/a/known")).is_some() && times < 2);
        // What an earlier version kept is taken in without the window waiting for it.
        std::fs::create_dir(store.join("old")).unwrap();
        std::fs::write(store.join("old/opened.tsv"), "1000\t/a/old\n").unwrap();
        let (engine, times) = told(Some(files));
        assert!(engine.used_item(Path::new("/a/old")).is_some());
        assert!((1..3).contains(&times), "{times}");
        assert_eq!(told(None).1, 0);
    }

    /// The summon window's status opens the panel there too, and the panel's clock refreshes
    /// it in that window, not only in the full one.
    #[test]
    fn the_summon_window_s_status_panel_refreshes() {
        let (mut sh, full, summon) = shell();
        assert!(sh.status_panels().is_empty());
        let _ = sh.update(Msg::To(summon, Message::OpenMenu(MenuKind::Status)));
        assert_eq!(sh.status_panels(), [summon]);
        sh.summon.as_mut().unwrap().1.usage = None;
        let _ = sh.update(Msg::StatusPanel);
        assert!(
            sh.app(summon).unwrap().usage.is_some(),
            "the summon window's panel read the facts again"
        );
        assert!(sh.app(full).unwrap().status_panel.is_none());
    }

    #[test]
    fn the_hotkey_that_took_the_focus_hides_the_summon_window_for_good() {
        let (mut sh, _, summon) = shell();
        let _ = sh.update(Msg::Focused(summon));
        // X11 takes the focus for the hotkey's grab, then the hotkey arrives.
        let _ = sh.update(Msg::Unfocused(summon));
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        assert!(sh.summon.is_none());
        // Later, the hotkey shows it again.
        sh.summon_lost = Some(Instant::now() - JUST_LEFT);
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        assert!(sh.summon.is_some());
    }

    #[test]
    fn an_asked_search_replaces_the_full_windows_query_and_clears_what_covers_it() {
        let (mut sh, full, _) = shell();
        let _ = sh.update(Msg::To(full, Message::QueryChanged("ext:png old".into())));
        let _ = sh.update(Msg::To(full, Message::OpenMenu(MenuKind::Actions)));
        let _ = sh.update(Msg::Asked(crate::system::Ask::Search {
            query: "ext:pdf invoice".into(),
            keyboard: false,
        }));
        let app = sh.app(full).unwrap();
        assert_eq!(app.line.text, "invoice");
        let words: Vec<&str> = app.line.filters.iter().map(|f| f.word.as_str()).collect();
        assert_eq!(words, ["ext:pdf"], "the asked filter, not the one before");
        assert!(app.menu.is_none() && !app.settings_open && !app.page);
    }

    #[test]
    fn an_asked_search_with_no_full_window_opens_one() {
        let (mut sh, _, _) = shell();
        sh.full = None;
        let _ = sh.update(Msg::Asked(crate::system::Ask::Search {
            query: "notes".into(),
            keyboard: true,
        }));
        let (_, app) = sh.full.as_ref().unwrap();
        assert_eq!(app.line.text, "notes");
    }

    #[test]
    fn a_hotkey_that_cannot_be_set_is_said_in_the_window_that_asked() {
        let (mut sh, full, summon) = shell();
        let _ = sh.update(Msg::To(
            full,
            Message::Shell(ForShell::SetHotkey(Shortcut::Search, Some("Ctrl+K".into()))),
        ));
        let app = sh.app(full).unwrap();
        assert_eq!(
            app.hotkey.words,
            desk::DEFAULT_HOTKEY,
            "the one before stays"
        );
        assert!(app.hotkey.trouble.is_some());
        assert!(sh.app(summon).unwrap().hotkey.trouble.is_none());
    }

    /// Off Windows, where turning it on always fails.
    #[cfg(not(windows))]
    #[test]
    fn a_windows_key_that_cannot_be_had_stays_off_and_every_window_says_why() {
        let (mut sh, full, summon) = shell();
        let set = |on| Msg::To(full, Message::Shell(ForShell::SetWinKey(on)));
        let _ = sh.update(set(true));
        assert_eq!(sh.app(full).unwrap().win_key, None, "not offered");
        let dir = testkit::TempDir::new();
        sh.store_dir = Some(dir.to_path_buf());
        sh.win_key = Some(WinKey::default());
        let _ = sh.update(set(true));
        for id in [full, summon] {
            let now = sh.app(id).unwrap().win_key.clone().unwrap();
            assert!(!now.on && now.trouble.is_some());
        }
        assert!(!store::Prefs::load(Some(&dir)).win_key);
        let _ = sh.update(set(false));
        assert_eq!(sh.app(summon).unwrap().win_key, Some(WinKey::default()));
    }

    #[test]
    fn with_no_hotkey_the_full_window_says_why_and_the_settings_know() {
        let (mut sh, _, _) = shell();
        sh.full = None;
        sh.desk = Desk::failed("No hotkey: no display");
        let _ = sh.update(Msg::Desk(Cmd::Show));
        let (_, app) = sh.full.as_ref().unwrap();
        assert_eq!(app.notice.as_deref(), Some("No hotkey: no display"));
        assert_eq!(app.hotkey.trouble.as_deref(), Some("No hotkey: no display"));
    }

    #[test]
    fn where_no_hotkey_is_expected_the_full_window_is_quiet_but_the_settings_advise() {
        let (mut sh, _, _) = shell();
        sh.full = None;
        let _ = sh.update(Msg::Desk(Cmd::Show));
        let (_, app) = sh.full.as_ref().unwrap();
        assert_eq!(app.notice, None);
        assert_eq!(
            app.hotkey.trouble.as_deref(),
            Some("No hotkeys in this run")
        );
    }

    #[test]
    fn with_a_tray_icon_closing_the_windows_leaves_the_program_running() {
        let (mut sh, full, summon) = shell();
        sh.desk.tray = true;
        let _ = sh.update(Msg::To(full, Message::Shell(ForShell::Quit)));
        assert!(sh.full.is_none() && !sh.quitting);
        let _ = sh.update(Msg::To(summon, Message::Shell(ForShell::Quit)));
        assert!(sh.summon.is_none() && !sh.quitting);
        // The tray menu's Quit stops it.
        let _ = sh.update(Msg::Desk(Cmd::Quit));
        assert!(sh.quitting);
    }

    #[test]
    fn quitting_takes_the_windows_and_the_tray_icon_away_before_the_save() {
        let (mut sh, _, _) = shell();
        sh.desk.tray = true;
        sh.spare = Some((window::Id::unique(), App::blank(sh.engine.clone())));
        let _ = sh.update(Msg::Desk(Cmd::Space));
        let id = space(&sh).unwrap();
        assert_eq!(sh.windows().count(), 4);
        let _ = sh.update(Msg::Desk(Cmd::Quit));
        assert!(sh.quitting && !sh.desk.tray);
        assert_eq!(sh.windows().count(), 0);
        // What a window sent as it went opens none again.
        let _ = sh.update(Msg::To(id, Message::OpenSettings));
        let _ = sh.update(Msg::To(
            id,
            Message::Shell(ForShell::OpenSpace(None, String::new())),
        ));
        assert_eq!(sh.windows().count(), 0);
    }

    #[test]
    fn restart_now_goes_through_quit_or_says_why_it_cannot() {
        let (mut sh, full, _) = shell();
        sh.desk.tray = true;
        let restart = Message::Shell(ForShell::RestartToUpdate);
        let task = sh.update(Msg::To(full, restart.clone()));
        // The updater starts on a thread of its own: the window goes on until it answers, and
        // another press, or quitting meanwhile, hands nothing over again.
        assert!(!sh.quitting && sh.update_handed);
        assert!(said(sh.update(Msg::To(full, restart.clone()))).is_empty());
        for answer in said(task) {
            let _ = sh.update(answer);
        }
        if cfg!(windows) && crate::updates::installed() {
            // Handed over, or not, by what is on this machine; either way not exit(0).
            assert!(sh.quitting || sh.full.as_ref().unwrap().1.notice.is_some());
            return;
        }
        // No installed copy here: the updater cannot take it, so the program runs on and the
        // window says why, rather than ending without saving.
        assert!(!sh.quitting && !sh.update_handed);
        let (_, app) = sh.full.as_ref().unwrap();
        assert!(
            app.notice
                .as_deref()
                .is_some_and(|n| n.starts_with("Could not update")),
            "{:?}",
            app.notice
        );
        // Once quitting, a late "Restart now" changes nothing.
        let _ = sh.update(Msg::Desk(Cmd::Quit));
        let _ = sh.update(Msg::To(full, restart));
        assert!(sh.quitting && !sh.update_handed);
        // One that the updater took ends the program as Quit does.
        let (mut sh, full, _) = shell();
        sh.update_handed = true;
        let _ = sh.update(Msg::HandedOver(full, Ok(())));
        assert!(sh.quitting);
    }

    /// The updater would stop waiting for this process long before a large batch is done.
    #[test]
    fn while_files_are_moved_no_restart_begins_and_the_window_says_so() {
        for ask in [ForShell::RestartToUpdate, ForShell::TryGraphics] {
            let (mut sh, full, _) = shell();
            sh.batch_runs = || true;
            let _ = sh.update(Msg::To(full, Message::Shell(ask)));
            assert!(!sh.quitting && !sh.restart && !sh.update_handed);
            let notice = sh.full.as_ref().unwrap().1.notice.as_deref();
            assert!(
                notice.is_some_and(|n| n.contains("still being moved")),
                "{notice:?}"
            );
        }
    }

    #[test]
    fn trying_the_graphics_card_again_quits_to_start_again() {
        let (mut sh, full, _) = shell();
        let again = Message::Shell(ForShell::TryGraphics);
        let _ = sh.update(Msg::To(full, again.clone()));
        assert!(sh.quitting && (sh.restart || sh.update_handed));
        // Quitting already, for good: no copy starts after it.
        let (mut sh, full, _) = shell();
        let _ = sh.update(Msg::Desk(Cmd::Quit));
        let _ = sh.update(Msg::To(full, again));
        assert!(!sh.restart);
    }

    #[test]
    fn without_a_tray_icon_closing_the_full_window_stops_the_program() {
        let (mut sh, full, _) = shell();
        let _ = sh.update(Msg::To(full, Message::Shell(ForShell::Quit)));
        assert!(sh.quitting);
    }

    #[test]
    fn open_full_carries_the_summon_search_into_the_full_window() {
        let (mut sh, full, summon) = shell();
        let _ = sh.update(Msg::To(summon, Message::QueryChanged("report".into())));
        let menu = sh.app(summon).unwrap().menu_entries(MenuKind::Actions);
        let entry = menu.iter().find(|e| e.name == "Open full Dizzy Spell");
        assert_eq!(entry.map(|e| e.keys), Some("Ctrl O"));
        let _ = sh.update(Msg::To(summon, Message::Shell(ForShell::OpenFull)));
        assert!(sh.summon.is_none());
        let (w, app) = sh.full.as_ref().unwrap();
        assert_eq!((*w, app.line.text.as_str()), (full, "report"));
        // The full window has no such entry: it is the full window.
        let menu = sh.app(full).unwrap().menu_entries(MenuKind::Actions);
        assert!(menu.iter().all(|e| e.name != "Open full Dizzy Spell"));
    }

    #[test]
    fn open_full_keeps_the_dice_that_were_rolled() {
        let (mut sh, full, summon) = shell();
        let rolled = Message::QueryChanged("roll 10d1000000".into());
        let _ = sh.update(Msg::To(summon, rolled));
        let answer = sh.app(summon).unwrap().answer().cloned();
        assert!(answer.is_some());
        let _ = sh.update(Msg::To(summon, Message::Shell(ForShell::OpenFull)));
        assert_eq!(sh.app(full).unwrap().answer().cloned(), answer);
    }

    #[test]
    fn open_full_with_no_full_window_opens_one() {
        let (mut sh, _, summon) = shell();
        sh.full = None;
        let _ = sh.update(Msg::To(summon, Message::QueryChanged("notes".into())));
        let _ = sh.update(Msg::To(summon, Message::Key(Press::CtrlO)));
        // Ctrl+O asks for it; the message it returns does it.
        let _ = sh.update(Msg::To(summon, Message::Shell(ForShell::OpenFull)));
        assert!(sh.summon.is_none());
        assert_eq!(
            sh.full.as_ref().map(|(_, a)| a.line.text.as_str()),
            Some("notes")
        );
    }

    #[test]
    fn the_hotkey_shows_the_summon_window_or_puts_it_away() {
        let (mut sh, _, _) = shell();
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        assert!(sh.summon.is_none());
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        assert!(sh.summon.as_ref().is_some_and(|(_, a)| a.summon));
        // A second Show focuses the full window that is open; it opens no other.
        let before = sh.full.as_ref().map(|(w, _)| *w);
        let _ = sh.update(Msg::Desk(Cmd::Show));
        assert_eq!(sh.full.as_ref().map(|(w, _)| *w), before);
    }

    #[test]
    fn the_shortcut_for_programs_shows_them_in_the_summon_window_or_puts_it_away() {
        let (mut sh, _, summon) = shell();
        let lists = |sh: &Shell| (sh.summon.as_ref()).map(|(_, a)| a.procs.is_some());
        // Over a search that shows, then away, then in a window of its own.
        let _ = sh.update(Msg::Desk(Cmd::Processes));
        assert_eq!(lists(&sh), Some(true));
        let _ = sh.update(Msg::Desk(Cmd::Processes));
        assert_eq!(lists(&sh), None);
        let _ = sh.update(Msg::Desk(Cmd::Processes));
        assert_eq!(lists(&sh), Some(true));
        // X11 takes the focus for the key first, and the window goes with it.
        let id = sh.summon.as_ref().unwrap().0;
        assert_ne!(id, summon);
        let _ = sh.update(Msg::Focused(id));
        let _ = sh.update(Msg::Unfocused(id));
        let _ = sh.update(Msg::Desk(Cmd::Processes));
        assert_eq!(lists(&sh), None);
        // Where a search went so, the programs were not what showed.
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        let id = sh.summon.as_ref().unwrap().0;
        let _ = sh.update(Msg::Focused(id));
        let _ = sh.update(Msg::Unfocused(id));
        let _ = sh.update(Msg::Desk(Cmd::Processes));
        assert_eq!(lists(&sh), Some(true));
        // Esc puts it away: there is no search under them.
        let id = sh.summon.as_ref().unwrap().0;
        let _ = sh.update(Msg::To(id, Message::Key(crate::Press::Esc)));
        assert_eq!(lists(&sh), None);
    }

    #[test]
    fn the_tray_shows_the_programs_in_the_full_window() {
        let (mut sh, full, _) = shell();
        let _ = sh.update(Msg::To(full, Message::OpenSettings));
        for _ in 0..2 {
            let _ = sh.update(Msg::Desk(Cmd::ProcessesFull));
            let app = sh.app(full).unwrap();
            assert!(app.procs.is_some() && !app.settings_open);
        }
    }

    #[test]
    fn the_summon_window_goes_when_it_loses_a_focus_it_had() {
        let (mut sh, full, summon) = shell();
        // As it opens, a window can report losing a focus it never had.
        let _ = sh.update(Msg::Unfocused(summon));
        assert!(sh.summon.is_some());
        let _ = sh.update(Msg::Focused(summon));
        let _ = sh.update(Msg::Unfocused(full));
        assert!(sh.summon.is_some());
        let _ = sh.update(Msg::Unfocused(summon));
        assert!(sh.summon.is_none());
        assert!(!sh.quitting, "the full window is still open");
    }

    #[test]
    fn what_the_summon_window_opens_and_saves_shows_in_the_full_window() {
        let (mut sh, full, summon) = shell();
        let saved = store::Saved {
            name: "Mine".into(),
            query: "type:code".into(),
            folder: None,
        };
        let _ = sh.update(Msg::To(summon, Message::QueryChanged("type:code ".into())));
        save(&mut sh, summon, "Mine");
        let task = sh.update(Msg::To(
            summon,
            Message::OpenDone(Acted::Opened("/x/a.txt".into())),
        ));
        assert!(sh.summon.is_none(), "opening an entry puts the window away");
        assert!(suggesting(task).contains(&full));
        let app = sh.app(full).unwrap();
        assert_eq!(app.first.saved, vec![saved]);
    }

    #[test]
    fn the_summon_window_stays_while_an_open_runs() {
        let (mut sh, full, summon) = shell();
        let _ = sh.update(Msg::Focused(summon));
        let _ = sh.update(Msg::To(summon, Message::OpenPath("/x/a.txt".into())));
        // The launched app can take the focus before the open returns.
        let _ = sh.update(Msg::Unfocused(summon));
        assert!(
            sh.summon.is_some(),
            "the open's result has a window to reach"
        );
        let done = Acted::Opened("/x/a.txt".into());
        let task = sh.update(Msg::To(summon, Message::OpenDone(done)));
        assert!(sh.summon.is_none());
        assert!(suggesting(task).contains(&full));
    }

    #[test]
    fn a_failed_open_after_the_focus_went_elsewhere_puts_the_window_away() {
        let (mut sh, _, summon) = shell();
        let _ = sh.update(Msg::Focused(summon));
        let _ = sh.update(Msg::To(summon, Message::OpenPath("/x/gone".into())));
        let _ = sh.update(Msg::Unfocused(summon));
        let failed = Acted::Notice(Some("Could not open".into()));
        let _ = sh.update(Msg::To(summon, Message::OpenDone(failed)));
        assert!(sh.summon.is_none());

        // Back in the window before it finished: it stays.
        let (mut sh, _, summon) = shell();
        let _ = sh.update(Msg::Focused(summon));
        let _ = sh.update(Msg::To(summon, Message::OpenPath("/x/gone".into())));
        let _ = sh.update(Msg::Unfocused(summon));
        let _ = sh.update(Msg::Focused(summon));
        let failed = Acted::Notice(Some("Could not open".into()));
        let _ = sh.update(Msg::To(summon, Message::OpenDone(failed)));
        assert!(sh.summon.is_some());
    }

    #[test]
    fn a_program_that_is_stopping_opens_no_window() {
        let (mut sh, _, _) = shell();
        sh.full = None;
        sh.summon = None;
        let _ = sh.update(Msg::Desk(Cmd::Quit));
        assert!(sh.quitting);
        let _ = sh.update(Msg::Desk(Cmd::Show));
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        assert!(sh.full.is_none() && sh.summon.is_none());
    }

    #[test]
    fn closing_the_summon_window_alone_stops_the_program() {
        let (mut sh, _, summon) = shell();
        sh.full = None;
        let _ = sh.update(Msg::To(summon, Message::Shell(ForShell::Quit)));
        assert!(sh.summon.is_none() && sh.quitting);
    }

    #[test]
    fn summon_is_a_flag_and_the_rest_are_folders() {
        let s = Start::from_args(["--summon", "/a", "b"].map(Into::into));
        assert!(s.summon);
        assert_eq!(s.roots, vec![PathBuf::from("/a"), PathBuf::from("b")]);
        assert!(!Start::from_args(["/a".into()]).summon);
        let b = Start::from_args(["--background".into()]);
        assert!(b.background && !b.summon && b.roots.is_empty());
    }

    #[test]
    fn disk_space_is_a_flag_and_opens_its_window_alone() {
        assert!(Start::from_args(["--processes".into()]).processes);
        let s = Start::from_args(["--disk-space", "/a"].map(Into::into));
        assert!(s.space && !s.summon && !s.background);
        assert_eq!(s.roots, vec![PathBuf::from("/a")]);
    }

    /// Save the search in window `id` under `name`, the only one saved, in no file.
    fn save(sh: &mut Shell, id: window::Id, name: &str) {
        for (_, app) in sh.windows_mut() {
            app.store_dir = None;
            app.first.saved.clear();
        }
        let _ = sh.update(Msg::To(id, Message::SaveAs(name.into())));
    }

    fn space(sh: &Shell) -> Option<window::Id> {
        sh.space.as_ref().map(|(w, _)| *w)
    }

    #[test]
    fn one_disk_space_window_opens_and_comes_forward_again() {
        let (mut sh, full, summon) = shell();
        let _ = sh.update(Msg::To(
            full,
            Message::Shell(ForShell::OpenSpace(None, String::new())),
        ));
        let id = space(&sh).unwrap();
        assert_eq!(sh.title(id), "Disk space");
        assert!(sh.app(id).unwrap().space.is_some());
        let _ = sh.update(Msg::Desk(Cmd::Space));
        assert_eq!(space(&sh), Some(id));
        // From the summon window, which it takes the place of.
        let _ = sh.update(Msg::To(
            summon,
            Message::Shell(ForShell::OpenSpace(None, "ext:iso".into())),
        ));
        assert_eq!(space(&sh), Some(id));
        assert!(sh.summon.is_none() && !sh.quitting);
    }

    #[test]
    fn closing_the_disk_space_window_stops_only_a_program_with_nothing_else() {
        let open = || {
            let (mut sh, full, _) = shell();
            sh.summon = None;
            let _ = sh.update(Msg::Desk(Cmd::Space));
            let id = space(&sh).unwrap();
            (sh, full, id)
        };
        let (mut sh, full, id) = open();
        let _ = sh.update(Msg::To(id, Message::Shell(ForShell::Quit)));
        assert!(sh.space.is_none() && sh.full.is_some() && !sh.quitting);
        let _ = sh.update(Msg::To(full, Message::Shell(ForShell::Quit)));
        assert!(sh.quitting);
        // The full window first.
        let (mut sh, full, id) = open();
        let _ = sh.update(Msg::To(full, Message::Shell(ForShell::Quit)));
        assert!(sh.full.is_none() && sh.space.is_some() && !sh.quitting);
        let _ = sh.update(Msg::To(id, Message::Shell(ForShell::Quit)));
        assert!(sh.quitting);
        // With a tray icon the program stays.
        let (mut sh, _, id) = open();
        sh.full = None;
        sh.desk.tray = true;
        let _ = sh.update(Msg::To(id, Message::Shell(ForShell::Quit)));
        assert!(sh.space.is_none() && !sh.quitting);
    }

    #[test]
    fn a_search_or_settings_from_the_disk_space_window_are_the_full_window_s() {
        let (mut sh, _, _) = shell();
        sh.full = None;
        let _ = sh.update(Msg::Desk(Cmd::Space));
        let id = space(&sh).unwrap();
        let ask = |m| Msg::To(id, Message::Shell(ForShell::InFull(Box::new(m))));
        let _ = sh.update(ask(Message::OpenSettings));
        assert!(sh.full.as_ref().unwrap().1.settings_open);
        assert!(!sh.app(id).unwrap().settings_open);
        let _ = sh.update(ask(Message::SearchIn("/a/films".into())));
        let (_, full) = sh.full.as_ref().unwrap();
        assert!(!full.settings_open);
        assert_eq!(full.line.scope, Some("/a/films".into()));
        assert_eq!(space(&sh), Some(id));
    }

    #[test]
    fn settings_open_from_the_summon_window_in_the_full_one() {
        for had_full in [true, false] {
            let (mut sh, _, summon) = keeping();
            if !had_full {
                sh.full = None;
            }
            sh.summon.as_mut().unwrap().1.line.text = "report".into();
            let ask = ForShell::InFull(Box::new(Message::OpenSettings));
            let _ = sh.update(Msg::To(summon, Message::Shell(ask)));
            let (_, full) = sh.full.as_ref().unwrap();
            assert!(full.settings_open, "had a full window: {had_full}");
            assert_eq!(full.line.text, "", "its own search stays");
            assert!(sh.summon.is_none() && !sh.quitting);
            assert_eq!(spare(&sh), Some(summon));
        }
    }

    #[test]
    fn what_the_disk_space_window_opens_counts_in_what_the_others_suggest() {
        let (mut sh, _, summon) = keeping();
        let _ = sh.update(Msg::To(summon, Message::Shell(ForShell::Quit)));
        let _ = sh.update(Msg::Desk(Cmd::Space));
        let id = space(&sh).unwrap();
        assert!(sh.full.is_some() && sh.spare.is_some());
        let done = Acted::Opened("/x/film.mkv".into());
        let asked = suggesting(sh.update(Msg::To(id, Message::OpenDone(done))));
        assert!(asked.contains(&sh.full.as_ref().unwrap().0));
        assert!(asked.contains(&spare(&sh).unwrap()));
    }

    #[test]
    fn the_disk_space_window_s_search_bar_has_what_the_others_save_and_set() {
        let (mut sh, full, _) = shell();
        let _ = sh.update(Msg::Desk(Cmd::Space));
        let id = space(&sh).unwrap();
        let big = [crate::testing::saved("Big", "size:>1gb", None)];
        // From either window to the other.
        for (from, to) in [(full, id), (id, full)] {
            let _ = sh.update(Msg::To(from, Message::QueryChanged("size:>1gb ".into())));
            save(&mut sh, from, "Big");
            assert_eq!(sh.app(to).unwrap().first.saved, big);
            // Not from a window that has none and did not change them.
            sh.app(to).unwrap().first.saved.clear();
            let _ = sh.update(Msg::To(to, Message::Noop));
            assert_eq!(sh.app(from).unwrap().first.saved, big);
            let _ = sh.update(Msg::To(from, Message::RemoveSaved(0)));
            assert!(sh.app(from).unwrap().first.saved.is_empty());
        }
        let _ = sh.update(Msg::To(full, Message::SetTwoLayouts(true)));
        assert!(sh.app(id).unwrap().keyboards.two_layouts);
    }

    #[test]
    fn what_a_window_that_closed_since_opened_or_forgot_reaches_the_others() {
        let (mut sh, full, summon) = shell();
        sh.full = None;
        let opened = Message::OpenDone(Acted::Opened("/x/a.txt".into()));
        for m in [opened, Message::Remembered("Forgotten".into())] {
            assert_eq!(suggesting(sh.update(Msg::To(full, m))), [summon]);
        }
    }

    /// The windows `task` works out anew what to suggest in.
    fn suggesting(task: Task<Msg>) -> Vec<window::Id> {
        let ids = said(task).into_iter().filter_map(|m| match m {
            Msg::To(id, Message::Suggested(_)) => Some(id),
            _ => None,
        });
        ids.collect()
    }

    /// The messages of `task`, run to its end.
    fn said(task: Task<Msg>) -> Vec<Msg> {
        use iced::futures::StreamExt;
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut messages = Vec::new();
        if let Some(mut s) = iced_winit::runtime::task::into_stream(task) {
            while let Some(a) = rt.block_on(s.next()) {
                if let iced_winit::runtime::Action::Output(m) = a {
                    messages.push(m);
                }
            }
        }
        messages
    }

    fn spare(sh: &Shell) -> Option<window::Id> {
        sh.spare.as_ref().map(|(w, _)| *w)
    }

    /// A shell that hides the summon window between summons.
    fn keeping() -> (Shell, window::Id, window::Id) {
        let (mut sh, full, summon) = shell();
        sh.keep_summon = true;
        (sh, full, summon)
    }

    #[test]
    fn the_summon_window_that_goes_is_hidden_and_shows_again_with_a_fresh_search() {
        let (mut sh, _, summon) = keeping();
        if let Some((_, s)) = &mut sh.summon {
            s.line.text = "report".into();
        }
        let _ = sh.update(Msg::To(summon, Message::Shell(ForShell::Quit)));
        assert!(sh.summon.is_none() && !sh.quitting);
        assert_eq!(spare(&sh), Some(summon));
        let (_, ready) = sh.spare.as_ref().unwrap();
        assert!(
            ready.summon && ready.line.text.is_empty(),
            "reset as it went"
        );
        assert_eq!(
            sh.title(summon),
            "Dizzy Spell search",
            "hidden, it keeps its name"
        );
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        let (id, app) = sh.summon.as_ref().unwrap();
        assert_eq!(*id, summon, "the same window shows again");
        assert!(app.summon && app.line.text.is_empty());
        assert_eq!(spare(&sh), None);
        // And goes again the same way.
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        assert_eq!(spare(&sh), Some(summon));
    }

    /// A search with few results leaves a low window, which has to grow again for the first view.
    #[test]
    fn the_summon_window_shows_again_as_high_as_its_first_view() {
        let (mut sh, _, summon) = keeping();
        let low = Size::new(SUMMON.width, 240.0);
        let _ = sh.update(Msg::To(summon, Message::Resized(low)));
        let _ = sh.update(Msg::To(summon, Message::Shell(ForShell::Quit)));
        let (_, app) = sh.spare.as_ref().unwrap();
        assert_eq!(app.window_size(), low, "the window is the one that went");
        assert!(app.summon_height() > low.height + 1.0);
        assert_eq!(fit_summon(summon, app).units(), 1);
        // Once it is that high, nothing more is asked.
        let fits = Size::new(SUMMON.width, app.summon_height());
        let _ = sh.update(Msg::To(summon, Message::Resized(fits)));
        let (_, app) = sh.spare.as_ref().unwrap();
        assert_eq!(fit_summon(summon, app).units(), 0);
    }

    #[test]
    fn the_hidden_summon_window_takes_its_first_view() {
        let (mut sh, _, summon) = keeping();
        let _ = sh.update(Msg::To(summon, Message::Shell(ForShell::Quit)));
        let used = store::Opened {
            path: "/r/plan.txt".into(),
            at: 1,
            is_dir: false,
            latest: false,
        };
        let first = Message::Together(vec![
            Message::Suggested(vec![used]),
            Message::Past(vec!["ext:pdf tax".into()]),
        ]);
        let _ = sh.update(Msg::To(summon, first));
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        let (_, app) = sh.summon.as_ref().unwrap();
        assert_eq!(app.first.suggested.len(), 1);
        assert_eq!(app.line.past, ["ext:pdf tax"]);
    }

    #[test]
    fn search_settings_reach_the_hidden_summon_window() {
        let (mut sh, full, summon) = keeping();
        let _ = sh.update(Msg::To(summon, Message::Shell(ForShell::Quit)));
        let merge = crate::settings::Msg::MergeCopies(true);
        let _ = sh.update(Msg::To(full, Message::Settings(merge)));
        let sums = crate::settings::Msg::AnswerSums(false);
        let _ = sh.update(Msg::To(full, Message::Settings(sums)));
        let commands = crate::settings::Msg::RunCommands(false);
        let _ = sh.update(Msg::To(full, Message::Settings(commands)));
        let pages = crate::settings::Msg::FindPages(false);
        let _ = sh.update(Msg::To(full, Message::Settings(pages)));
        let _ = sh.update(Msg::To(full, Message::SetTwoLayouts(true)));
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        let (_, app) = sh.summon.as_ref().unwrap();
        assert!(app.merge_copies && app.keyboards.two_layouts);
        assert!(!app.answer_sums && !app.run_commands && !app.find_pages);
    }

    #[test]
    fn a_search_sent_to_the_full_window_shows_and_has_the_keys() {
        let searches = [
            ForShell::OpenFull,
            ForShell::InFull(Box::new(Message::SearchIn("/r".into()))),
        ];
        for m in searches {
            let (mut sh, full, summon) = shell();
            let _ = sh.update(Msg::To(full, Message::OpenSettings));
            let _ = sh.update(Msg::To(full, Message::RecordHotkey(Some(Shortcut::Search))));
            assert!(sh.app(full).unwrap().recording.is_some());
            let _ = sh.update(Msg::To(summon, Message::Shell(m)));
            let app = sh.app(full).unwrap();
            assert!(!app.settings_open && app.recording.is_none());
        }
    }

    #[test]
    fn a_hidden_summon_window_does_not_keep_the_program_running() {
        let (mut sh, _, summon) = keeping();
        sh.full = None;
        let _ = sh.update(Msg::To(summon, Message::Shell(ForShell::Quit)));
        assert!(sh.summon.is_none() && sh.quitting);
    }

    #[test]
    fn a_window_keeps_its_displays_scale_through_a_fresh_search() {
        let (mut sh, full, summon) = shell();
        let scale = |sh: &Shell, id| sh.windows().find(|(w, _)| *w == id).unwrap().1.scale;
        assert_eq!(scale(&sh, summon), None);
        let _ = sh.update(Msg::Scaled(summon, 1.5));
        assert_eq!((scale(&sh, summon), scale(&sh, full)), (Some(1.5), None));
        // Hidden, it has a new search on the same display; moved while hidden, it follows.
        sh.keep_summon = true;
        let _ = sh.update(Msg::To(summon, Message::Shell(ForShell::Quit)));
        assert_eq!(spare(&sh), Some(summon));
        assert_eq!(scale(&sh, summon), Some(1.5));
        let _ = sh.update(Msg::Scaled(summon, 2.0));
        assert_eq!(scale(&sh, summon), Some(2.0));
        let _ = sh.update(Msg::Closed(summon));
        assert!(!sh.scales.contains_key(&summon));
    }

    #[test]
    fn the_hidden_summon_window_is_made_once_and_named_as_the_summon_window() {
        let (mut sh, _, _) = keeping();
        sh.summon = None;
        let _ = sh.update(Msg::MakeSpare);
        let made = sh.making_spare.expect("one is being made");
        assert_eq!(sh.title(made), "Dizzy Spell search");
        let _ = sh.update(Msg::MakeSpare);
        assert_eq!(sh.making_spare, Some(made), "no second one");
        let _ = sh.update(Msg::SpareMade(made));
        assert_eq!((spare(&sh), sh.making_spare), (Some(made), None));
        assert_eq!(sh.hiding, Some(made), "drawn once before it is put away");
        let _ = sh.update(Msg::Drawn(made));
        assert_eq!(sh.hiding, None);
        let _ = sh.update(Msg::MakeSpare);
        assert!(sh.making_spare.is_none());
        // A summon shows it.
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        assert_eq!(sh.summon.as_ref().map(|(w, _)| *w), Some(made));
    }

    #[test]
    fn a_summon_while_the_hidden_window_is_made_leaves_one_summon_window() {
        let (mut sh, _, _) = keeping();
        sh.summon = None;
        let _ = sh.update(Msg::MakeSpare);
        let made = sh.making_spare.unwrap();
        // Summoned before it was made: a new window opens.
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        let shown = sh.summon.as_ref().map(|(w, _)| *w).unwrap();
        assert_ne!(shown, made);
        let _ = sh.update(Msg::SpareMade(made));
        assert_eq!(spare(&sh), None, "the one made late is closed");
        let _ = sh.update(Msg::To(shown, Message::Shell(ForShell::Quit)));
        assert_eq!(spare(&sh), Some(shown));
    }

    #[test]
    fn without_a_way_to_summon_or_to_hide_the_summon_window_closes() {
        let (mut sh, _, summon) = shell();
        let _ = sh.update(Msg::To(summon, Message::Shell(ForShell::Quit)));
        assert_eq!(spare(&sh), None);
        let _ = sh.update(Msg::MakeSpare);
        assert_eq!(sh.making_spare, None);
    }

    /// "System" in Settings follows the system's mode as it changes; a theme chosen by hand
    /// stops following it.
    #[test]
    fn the_theme_follows_the_system_until_one_is_chosen() {
        let (mut sh, full, _) = keeping();
        let dark = iced::theme::Mode::Dark;
        let _ = sh.update(Msg::To(full, Message::Shell(ForShell::ChooseTheme(None))));
        assert!(sh.app(full).unwrap().theming.follows);
        let _ = sh.update(Msg::SystemTheme(dark));
        assert!(sh.app(full).unwrap().tokens.dark);
        let _ = sh.update(Msg::SystemTheme(iced::theme::Mode::Light));
        assert!(!sh.app(full).unwrap().tokens.dark);
        let _ = sh.update(Msg::To(
            full,
            Message::Shell(ForShell::ChooseTheme(Some(false))),
        ));
        assert!(!sh.app(full).unwrap().theming.follows);
        let _ = sh.update(Msg::SystemTheme(dark));
        assert!(!sh.app(full).unwrap().tokens.dark, "a chosen theme stays");
        // F12 chooses too.
        let _ = sh.update(Msg::To(full, Message::Shell(ForShell::ToggleTheme)));
        assert!(sh.app(full).unwrap().tokens.dark && !sh.theming.follows);
    }

    /// The look chosen in Settings is every window's at once and the next start's, and so is what
    /// the system says of it.
    #[test]
    fn a_chosen_look_is_every_windows_and_kept() {
        let dir = testkit::TempDir::new();
        let (mut sh, full, summon) = keeping();
        sh.store_dir = Some(dir.to_path_buf());
        let look = Look {
            set: themes::Set::Nord,
            accent: themes::Accent::System,
            ..Look::default()
        };
        let _ = sh.update(Msg::To(full, Message::Shell(ForShell::ChooseLook(look))));
        let system = themes::System::parse("23703f,contrast");
        let _ = sh.update(Msg::SystemLook(system));
        let look = Look { system, ..look };
        for id in [full, summon] {
            let app = sh.app(id).unwrap();
            assert_eq!(app.theming.look, look);
            assert!(!app.tokens.dark && app.theming.look.more_contrast());
        }
        assert!(crate::wait_for_running(Duration::from_secs(10)));
        assert_eq!(store::Prefs::load(Some(&dir)).look, look);
        // Light and dark still change, in the same look.
        let _ = sh.update(Msg::To(full, Message::Shell(ForShell::ToggleTheme)));
        let app = sh.app(summon).unwrap();
        assert!(app.theming.dark && app.theming.look == look);
        // Started for the tray, no window is open when the system says it.
        (sh.full, sh.summon, sh.spare) = (None, None, None);
        let _ = sh.update(Msg::SystemLook(themes::System::default()));
        assert!(crate::wait_for_running(Duration::from_secs(10)));
        let kept = store::Prefs::load(Some(&dir)).look;
        assert_eq!(kept.system, themes::System::default());
    }

    /// The first window opens once the system has said its mode, painted for it: no white
    /// frame, and no fade from light to dark, at a start in a dark system.
    #[test]
    fn the_first_window_opens_in_the_systems_theme() {
        let (mut sh, full, _) = keeping();
        sh.theming.follows = true;
        sh.opening = Some(Task::done(Msg::Focused(full)));
        let open = sh.update(Msg::SystemTheme(iced::theme::Mode::Dark));
        let app = sh.app(full).unwrap();
        assert!(app.tokens.dark && app.motion.themes.is_none());
        assert!(sh.opening.is_none());
        let opened = said(open);
        assert!(opened
            .iter()
            .any(|m| matches!(m, Msg::Focused(w) if *w == full)));
        // A mode switched later blends.
        let _ = sh.update(Msg::SystemTheme(iced::theme::Mode::Light));
        assert!(sh.app(full).unwrap().motion.themes.is_some());
    }

    #[test]
    fn a_theme_switched_in_the_summon_window_stays_as_it_hides_and_everywhere() {
        let (mut sh, full, summon) = keeping();
        let _ = sh.update(Msg::To(summon, Message::Shell(ForShell::ToggleTheme)));
        assert!(sh.app(full).unwrap().tokens.dark, "the full window follows");
        // Hiding resets the summon window; the fresh one must not paint light.
        let _ = sh.update(Msg::To(summon, Message::Shell(ForShell::Quit)));
        assert_eq!(spare(&sh), Some(summon));
        assert!(sh.spare.as_ref().unwrap().1.tokens.dark);
        // With the full window closed too, the next summon is still dark.
        sh.full = None;
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        assert!(sh.summon.as_ref().unwrap().1.tokens.dark);
    }

    #[test]
    fn the_hidden_summon_window_shows_what_the_full_window_opened_saved_and_themed() {
        let (mut sh, full, summon) = keeping();
        let _ = sh.update(Msg::To(summon, Message::Shell(ForShell::Quit)));
        let _ = sh.update(Msg::To(full, Message::Shell(ForShell::ToggleTheme)));
        let done = Acted::Opened("/x/b.txt".into());
        let asked = suggesting(sh.update(Msg::To(full, Message::OpenDone(done))));
        assert!(asked.contains(&summon));
        let found = store::Opened {
            path: "/x/b.txt".into(),
            at: 1,
            is_dir: false,
            latest: false,
        };
        let _ = sh.update(Msg::To(summon, Message::Suggested(vec![found.clone()])));
        let _ = sh.update(Msg::To(full, Message::QueryChanged("report".into())));
        save(&mut sh, full, "Mine");
        let (_, ready) = sh.spare.as_ref().unwrap();
        assert!(ready.tokens.dark);
        assert_eq!(ready.first.suggested, [found]);
        assert_eq!(ready.first.saved[0].name, "Mine");
    }

    #[test]
    fn a_hidden_summon_window_that_closes_is_forgotten() {
        let (mut sh, _, summon) = keeping();
        let _ = sh.update(Msg::To(summon, Message::Shell(ForShell::Quit)));
        let _ = sh.update(Msg::Closed(summon));
        assert_eq!(spare(&sh), None);
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        assert_ne!(sh.summon.as_ref().map(|(w, _)| *w), Some(summon));
    }

    /// Results of its own fresh search that come as one message (`Message::Together`) reach
    /// the hidden summon window; the last summon's late ones in it still stay out.
    #[test]
    fn the_hidden_summon_window_takes_its_own_results_that_come_together() {
        let (mut sh, _, summon) = keeping();
        let _ = sh.update(Msg::To(summon, Message::Shell(ForShell::Quit)));
        assert_eq!(spare(&sh), Some(summon));
        let found = vec![store::Opened {
            path: "/x/a.txt".into(),
            at: 0,
            is_dir: false,
            latest: false,
        }];
        let late = Message::Acted(Acted::Notice(Some("late".into())));
        let _ = sh.update(Msg::To(
            summon,
            Message::Together(vec![Message::Suggested(found.clone()), late]),
        ));
        let (_, ready) = sh.spare.as_ref().unwrap();
        assert_eq!(
            ready.first.suggested, found,
            "its own suggestions are taken"
        );
        assert!(ready.notice.is_none(), "the late notice stays out");
    }

    #[test]
    fn an_open_that_ends_after_the_summon_window_went_does_not_put_the_next_one_away() {
        let (mut sh, full, summon) = keeping();
        let _ = sh.update(Msg::Focused(summon));
        let _ = sh.update(Msg::To(summon, Message::OpenPath("/x/a.txt".into())));
        if let Some((_, s)) = &mut sh.summon {
            s.notice = Some("Copied".into());
        }
        // Esc while the open runs: the window goes, and is made ready for the next summon.
        let _ = sh.update(Msg::To(summon, Message::ClearQuery));
        assert_eq!(spare(&sh), Some(summon));
        let done = Acted::Opened("/x/a.txt".into());
        let asked = suggesting(sh.update(Msg::To(summon, Message::OpenDone(done))));
        assert!(asked.contains(&full) && asked.contains(&summon));
        let _ = sh.update(Msg::To(
            summon,
            Message::Acted(Acted::Notice(Some("late".into()))),
        ));
        let (_, ready) = sh.spare.as_ref().unwrap();
        assert!(
            !ready.dismiss && ready.notice.is_none(),
            "the late results stay out"
        );
        // The next summon stays through its first key.
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        let _ = sh.update(Msg::To(summon, Message::QueryChanged("r".into())));
        assert!(sh.summon.is_some());
    }

    #[test]
    fn the_hidden_summon_window_searches_again_only_as_it_shows() {
        let (mut sh, _, summon) = keeping();
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        assert_eq!(spare(&sh), Some(summon));
        // Its first view searches nothing, but it may have been put away with a search.
        let last = sh.engine.search("report", engine::Sort::default()).unwrap();
        let hidden = &mut sh.spare.as_mut().unwrap().1;
        assert!(hidden.run.handle.is_none());
        hidden.run.handle = Some(Arc::new(last));
        let _ = sh.update(Msg::EngineChanged);
        let _ = sh.update(Msg::EngineChanged);
        let hidden = &sh.spare.as_ref().unwrap().1;
        assert!(
            hidden.run.handle.is_none(),
            "no search while hidden, and none keeps the old index in memory"
        );
        assert!(sh.spare_stale);
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        assert!(!sh.spare_stale, "it catches up as it shows");
    }

    #[test]
    fn a_new_search_in_the_same_window_takes_no_rows_of_the_last() {
        let (mut sh, _, _) = keeping();
        if let Some((_, s)) = &mut sh.summon {
            s.seq = 7;
        }
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        assert!(sh.spare.as_ref().unwrap().1.seq > 7);
    }

    #[test]
    fn the_summon_window_hides_once_its_fresh_view_is_drawn() {
        let (mut sh, full, summon) = keeping();
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        assert_eq!(sh.hiding, Some(summon), "it waits for a frame");
        let _ = sh.update(Msg::Drawn(full));
        assert_eq!(
            sh.hiding,
            Some(summon),
            "another window's frame is not its own"
        );
        let _ = sh.update(Msg::Drawn(summon));
        assert_eq!(sh.hiding, None);
        // Summoned again before it hid: the late hide does not take it away.
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        assert_eq!(sh.hiding, Some(summon));
        let _ = sh.update(Msg::Desk(Cmd::Summon));
        assert_eq!(sh.hiding, None);
        let _ = sh.update(Msg::Hide(summon));
        assert!(sh.summon.is_some());
    }
}
