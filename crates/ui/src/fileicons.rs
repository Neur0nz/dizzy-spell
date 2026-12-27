//! The file icons the system's file manager shows (Explorer on Windows, the icon theme on
//! Linux, the Files app's on Android), cached by type and read off the interface thread.
//!
//! A row asks with [`get`], which never waits: it answers from the cache, or queues the type
//! and answers `None`, and the row shows our own placeholder (`icons::file`) for that frame.
//! Two worker threads read the icons, one for icons per type (an extension, a folder) and one
//! for icons per file (a program's own icon, a shortcut's target), which can be slow on a
//! network share and must not hold up the others. Each batch read ends with a wake on
//! [`arrivals`], and the windows whose rows were left without one draw again ([`waited`]).
//!
//! Icons per type are kept for the program's life: there are few of them. Icons per file are
//! kept up to `CAP` at each size, and then forgotten all at once.
//!
//! On Windows an icon is pixels made for one display scale, so they are kept by size: a
//! window says its display's scale as its view is built ([`view_at`]), and one that moves to
//! another display asks for its icons again at that size. Until they are read, the ones at
//! hand are drawn stretched.
//!
//! `DIZZY_PLAIN_ICONS=1` keeps our own icons.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};

use iced::widget::{image, svg};
use iced::window;

use crate::signal::Signal;

#[cfg(target_os = "linux")]
mod freedesktop;
mod probe;
#[cfg(windows)]
mod windows;

pub use probe::probe;

/// A file icon as read from the system.
#[derive(Clone, Debug)]
pub enum Native {
    /// Pixels, as Windows draws them or a theme's PNG.
    #[cfg_attr(
        not(any(windows, target_os = "linux", target_os = "android")),
        allow(dead_code)
    )]
    Raster(image::Handle),
    /// A theme's SVG, drawn at the row's size.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Vector(svg::Handle),
    /// One of a theme's that can hardly be seen on a light surface.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Pale(Box<Native>),
}

impl Native {
    /// The icon to draw in a dark or a light window; none where it could hardly be seen.
    pub fn on(self, dark: bool) -> Option<Native> {
        match self {
            Native::Pale(icon) => dark.then_some(*icon),
            icon => Some(icon),
        }
    }
}

/// What an icon is read for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Key {
    Folder,
    /// A file with this extension (ASCII-lowercased, no dot; empty for none).
    Ext(String),
    /// This file's own icon.
    File(PathBuf),
}

#[derive(Clone)]
enum Slot {
    Queued,
    Ready(Native),
    /// The system has none: the placeholder stays.
    Missing,
}

/// Icons per file, and per type, kept before they are all forgotten. Each is a few KB.
const CAP: usize = 2048;

/// The icons read at one size.
#[derive(Default)]
struct Icons {
    folder: Option<Slot>,
    exts: HashMap<String, Slot>,
    files: HashMap<PathBuf, Slot>,
}

impl Icons {
    fn slot(&self, path: &Path, is_dir: bool, ext: &str) -> Option<Slot> {
        if is_dir {
            self.folder.clone()
        } else if own_icon(ext) || app_without_file(path) {
            match self.files.get(path) {
                // A file without an icon of its own shows its type's.
                Some(Slot::Missing) => self.exts.get(ext).cloned().or(Some(Slot::Missing)),
                other => other.cloned(),
            }
        } else {
            self.exts.get(ext).cloned()
        }
    }
}

#[derive(Default)]
struct State {
    /// By size in pixels ([`size`]); one per display scale in use, so a few at most.
    sizes: HashMap<u32, Icons>,
    /// Waiting to be read, each at a size: by type, by file.
    by_type: Vec<(u32, Key)>,
    by_file: Vec<(u32, Key)>,
    workers: bool,
}

thread_local! {
    /// The scale of the window whose view is being built (`view_at`).
    static SCALE: Cell<Option<f32>> = const { Cell::new(None) };
    /// That window.
    static VIEWED: Cell<Option<window::Id>> = const { Cell::new(None) };
    /// The windows whose views ask for an icon or a picture that is still to be read.
    static WAITING: RefCell<Vec<window::Id>> = const { RefCell::new(Vec::new()) };
}

/// The view built next on this thread is of window `id`, drawn at `scale` physical pixels to one
/// logical; `None` when the window has not said yet.
pub fn view_at(id: window::Id, scale: Option<f32>) {
    SCALE.with(|s| s.set(scale));
    VIEWED.with(|v| v.set(Some(id)));
    WAITING.with(|w| w.borrow_mut().retain(|w| *w != id));
}

/// Whose view is being built, for what makes a part of it later, as it comes in view
/// (`crate::tall`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewed(pub Option<window::Id>, pub Option<f32>);

/// The view being built now.
pub fn viewed() -> Viewed {
    Viewed(VIEWED.with(Cell::get), SCALE.with(Cell::get))
}

impl Viewed {
    /// What `make` makes is a part of this view, whichever was built since.
    pub fn part<T>(self, make: impl FnOnce() -> T) -> T {
        let set = |Viewed(id, scale)| {
            VIEWED.with(|v| v.set(id));
            SCALE.with(|s| s.set(scale));
        };
        let since = viewed();
        set(self);
        let made = make();
        set(since);
        made
    }
}

/// The view being built has a row whose icon or picture is still to be read.
pub(crate) fn wait() {
    if let Some(id) = VIEWED.with(Cell::get) {
        WAITING.with(|w| {
            let mut waiting = w.borrow_mut();
            if !waiting.contains(&id) {
                waiting.push(id);
            }
        });
    }
}

/// The windows that waited for what just arrived ([`arrivals`]), or for something else: each says
/// so again as its view is next built.
pub fn waited() -> Vec<window::Id> {
    WAITING.with(|w| std::mem::take(&mut *w.borrow_mut()))
}

/// The size in pixels to read icons at for the view being built. Only Windows gives pixels
/// for one scale; the others' icons do for every scale and are kept under one size, 0.
fn size() -> u32 {
    #[cfg(windows)]
    return match SCALE.with(Cell::get) {
        Some(scale) => (crate::tokens::sizes().icon * scale).round().max(1.0) as u32,
        None => windows::system_small(),
    };
    #[cfg(not(windows))]
    0
}

struct Cache {
    state: Mutex<State>,
    /// Wakes a worker: there is something queued.
    work: Condvar,
}

fn cache() -> &'static Cache {
    static C: OnceLock<Cache> = OnceLock::new();
    C.get_or_init(|| Cache {
        state: Mutex::new(State::default()),
        work: Condvar::new(),
    })
}

/// Whether native icons are read at all: not under tests (rows look the same on every
/// machine), not with `DIZZY_PLAIN_ICONS`, not where there is no reader for the system.
fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !cfg!(test)
            && (cfg!(windows) || cfg!(target_os = "linux") || cfg!(target_os = "android"))
            && std::env::var_os("DIZZY_PLAIN_ICONS").is_none_or(|v| v.is_empty() || v == "0")
    })
}

/// Whether this extension's files each have their own icon, as Explorer shows them.
fn own_icon(ext: &str) -> bool {
    if cfg!(windows) {
        matches!(
            ext,
            "exe" | "lnk" | "ico" | "url" | "cur" | "ani" | "scr" | "msc" | "cpl" | "appref-ms"
        )
    } else if cfg!(target_os = "android") {
        // An app package shows the app's own icon, as the Files app does.
        ext == "apk"
    } else {
        // A launcher names its program's icon.
        ext == "desktop"
    }
}

/// Whether `path` names a Windows app with no file (`engine::apps::SHELL_APPS`), whose icon
/// the shell gives by that name.
fn app_without_file(path: &Path) -> bool {
    path.to_string_lossy().starts_with(engine::apps::SHELL_APPS)
}

/// The icon for an entry, if it is read; if not, it is queued and `None` for now.
pub fn get(path: &Path, is_dir: bool, ext: &str) -> Option<Native> {
    if !enabled() {
        return None;
    }
    let c = cache();
    let mut s = c.state.lock().unwrap_or_else(PoisonError::into_inner);
    let px = size();
    match s.sizes.entry(px).or_default().slot(path, is_dir, ext) {
        Some(Slot::Ready(n)) => Some(n),
        Some(Slot::Missing) => None,
        Some(Slot::Queued) => {
            wait();
            at_hand(&s, path, is_dir, ext)
        }
        None => {
            wait();
            let key = if is_dir {
                Key::Folder
            } else if own_icon(ext) || app_without_file(path) {
                Key::File(path.to_path_buf())
            } else {
                Key::Ext(ext.to_string())
            };
            queue(&mut s, px, key);
            let other = at_hand(&s, path, is_dir, ext);
            drop(s);
            c.work.notify_all();
            other
        }
    }
}

/// The icon of a folder, or of the files with this extension, for an entry that is no file on the
/// disk, as inside an archive. None for a type whose files each have their own.
pub fn of_type(is_dir: bool, ext: &str) -> Option<Native> {
    if !is_dir && own_icon(ext) {
        return None;
    }
    get(Path::new(""), is_dir, ext)
}

/// The icon at another size than asked for, while that one is read: the window just came
/// from a display with another scale. The largest, which shrinks best.
fn at_hand(s: &State, path: &Path, is_dir: bool, ext: &str) -> Option<Native> {
    s.sizes
        .iter()
        .filter_map(|(px, icons)| match icons.slot(path, is_dir, ext) {
            Some(Slot::Ready(n)) => Some((*px, n)),
            _ => None,
        })
        .max_by_key(|(px, _)| *px)
        .map(|(_, n)| n)
}

/// Read the commonest types' icons now, so the first rows rarely wait for theirs.
pub fn warm() {
    if !enabled() {
        return;
    }
    const COMMON: [&str; 24] = [
        "", "txt", "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "jpg", "png", "gif", "mp3",
        "mp4", "zip", "html", "json", "md", "rs", "py", "js", "c", "dll", "log",
    ];
    let c = cache();
    let mut s = c.state.lock().unwrap_or_else(PoisonError::into_inner);
    let px = size();
    queue(&mut s, px, Key::Folder);
    for e in COMMON {
        queue(&mut s, px, Key::Ext(e.to_string()));
    }
    drop(s);
    c.work.notify_all();
}

/// Make room in a full cache: only what is still to be read stays.
fn forget_if_full<K: Eq + std::hash::Hash>(icons: &mut HashMap<K, Slot>) {
    if icons.len() >= CAP {
        icons.retain(|_, v| matches!(v, Slot::Queued));
    }
}

fn queue(s: &mut State, px: u32, key: Key) {
    let icons = s.sizes.entry(px).or_default();
    match &key {
        Key::Folder if icons.folder.is_none() => icons.folder = Some(Slot::Queued),
        Key::Ext(e) if !icons.exts.contains_key(e) => {
            forget_if_full(&mut icons.exts);
            icons.exts.insert(e.clone(), Slot::Queued);
        }
        Key::File(p) if !icons.files.contains_key(p) => {
            forget_if_full(&mut icons.files);
            icons.files.insert(p.clone(), Slot::Queued);
            // The type's icon stands in when the file has none of its own.
            if let Some(e) = p
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
            {
                queue(s, px, Key::Ext(e));
            }
        }
        _ => return,
    }
    if matches!(key, Key::File(_)) {
        s.by_file.push((px, key));
    } else {
        s.by_type.push((px, key));
    }
    if !s.workers {
        s.workers = true;
        for per_file in [false, true] {
            let _ = std::thread::Builder::new()
                .name(
                    if per_file {
                        "dizzy-icons"
                    } else {
                        "dizzy-types"
                    }
                    .into(),
                )
                .spawn(move || work(per_file));
        }
    }
}

/// A worker: read what is queued for it, a batch at a time, then wake the windows.
fn work(per_file: bool) {
    let mut reader = Reader::new();
    let c = cache();
    loop {
        let batch = {
            let mut s = c.state.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                let q = if per_file {
                    &mut s.by_file
                } else {
                    &mut s.by_type
                };
                if !q.is_empty() {
                    break std::mem::take(q);
                }
                s = c.work.wait(s).unwrap_or_else(PoisonError::into_inner);
            }
        };
        for (px, key) in batch {
            let slot = slot_of(|| reader.read(&key, px));
            let mut s = c.state.lock().unwrap_or_else(PoisonError::into_inner);
            let icons = s.sizes.entry(px).or_default();
            match key {
                Key::Folder => icons.folder = Some(slot),
                Key::Ext(e) => {
                    icons.exts.insert(e, slot);
                }
                Key::File(p) => {
                    // Forgotten while it was read (the cache was full): keep it forgotten.
                    if let Some(v) = icons.files.get_mut(&p) {
                        *v = slot;
                    }
                }
            }
        }
        wake();
    }
}

/// What `read` finds, or nothing where it panics: a damaged picture, or a thumbnailer or shell
/// extension of the system's, must not end the worker, which would leave every icon asked
/// for from then on unread. (The reader keeps nothing half done: it only adds what it read.)
fn slot_of(read: impl FnOnce() -> Option<Native>) -> Slot {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(read))
        .ok()
        .flatten()
        .map_or(Slot::Missing, Slot::Ready)
}

/// Icons, or rows' pictures, were read.
static ARRIVED: Signal<()> = Signal::new();

/// Wake the windows that wait to draw again: icons, or a row's picture (`thumbs`), arrived.
pub(crate) fn wake() {
    ARRIVED.send(());
}

/// How long a wake waits for more icons or pictures before the windows draw them: two
/// frames at 60 Hz, short enough that rows fill in as they come.
const GATHER: std::time::Duration = std::time::Duration::from_millis(32);

/// A wake each time icons (or rows' pictures) were read, for the windows that wait to draw
/// again. They come one after another: what comes within `GATHER` of the first is one redraw.
pub fn arrivals() -> impl iced::futures::Stream<Item = ()> {
    ARRIVED.newest(GATHER)
}

/// The system's icon reader, one per worker thread.
struct Reader {
    #[cfg(target_os = "linux")]
    theme: Option<freedesktop::Theme>,
    #[cfg(windows)]
    _com: windows::Com,
}

impl Reader {
    fn new() -> Reader {
        Reader {
            #[cfg(target_os = "linux")]
            theme: freedesktop::Theme::current(),
            #[cfg(windows)]
            _com: windows::Com::init(),
        }
    }

    /// The icon for `key`, `px` pixels square where the system draws it for one scale (`size`).
    #[allow(unused_variables)]
    fn read(&mut self, key: &Key, px: u32) -> Option<Native> {
        #[cfg(windows)]
        return match key {
            Key::Folder => windows::folder(px),
            Key::Ext(e) => windows::by_ext(e, px),
            Key::File(p) => windows::of_file(p, px),
        };
        #[cfg(target_os = "linux")]
        return {
            let theme = self.theme.as_ref()?;
            match key {
                Key::Folder => theme.folder(),
                Key::Ext(e) => theme.by_ext(e),
                Key::File(p) => theme.of_file(p),
            }
        };
        #[cfg(target_os = "android")]
        return {
            // The row's icon square, in the phone's pixels.
            let dp = crate::tokens::sizes().icon;
            let icon = match key {
                Key::Folder => crate::system::type_icon("", true, dp),
                Key::Ext(e) => crate::system::type_icon(e, false, dp),
                Key::File(p) => crate::system::package_icon(p, dp),
            }?;
            Some(Native::Raster(image::Handle::from_rgba(
                icon.side, icon.side, icon.rgba,
            )))
        };
        #[allow(unreachable_code)]
        None
    }
}

/// Decode a PNG to an image handle; the renderer gets pixels and decodes nothing.
#[cfg(target_os = "linux")]
fn png(bytes: &[u8]) -> Option<Native> {
    let mut d = ::png::Decoder::new(std::io::Cursor::new(bytes));
    d.set_transformations(::png::Transformations::normalize_to_color8());
    let p = crate::pictures::freedesktop::pixels(d.read_info().ok()?)?;
    let pale = freedesktop::pale(&p.rgba);
    let icon = Native::Raster(image::Handle::from_rgba(p.width, p.height, p.rgba));
    Some(if pale {
        Native::Pale(icon.into())
    } else {
        icon
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_icon_whose_reading_panics_is_missing() {
        let icon = || Native::Raster(image::Handle::from_rgba(1, 1, vec![0; 4]));
        assert!(matches!(slot_of(|| Some(icon())), Slot::Ready(_)));
        assert!(matches!(slot_of(|| None), Slot::Missing));
        assert!(matches!(slot_of(|| panic!("damaged")), Slot::Missing));
    }

    #[test]
    fn an_icon_at_another_size_stands_in_until_its_own_is_read() {
        let icon = |side: u32| {
            let px = vec![0; (side * side * 4) as usize];
            Slot::Ready(Native::Raster(image::Handle::from_rgba(side, side, px)))
        };
        let side = |n: Option<Native>| match n {
            Some(Native::Raster(image::Handle::Rgba { width, .. })) => Some(width),
            _ => None,
        };
        let mut s = State::default();
        let txt = |s: &State| side(at_hand(s, Path::new("a.txt"), false, "txt"));
        assert_eq!(txt(&s), None);
        for px in [16, 32, 24] {
            let icons = s.sizes.entry(px).or_default();
            icons.exts.insert("txt".into(), icon(px));
        }
        // Being read at the new display's size: no picture yet.
        s.sizes
            .entry(40)
            .or_default()
            .exts
            .insert("txt".into(), Slot::Queued);
        assert_eq!(txt(&s), Some(32));
        assert_eq!(side(at_hand(&s, Path::new("a.pdf"), false, "pdf")), None);
    }
}
