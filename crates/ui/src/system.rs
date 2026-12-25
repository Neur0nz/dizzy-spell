//! What the window asks of the operating system: open a file or a link, show a file in its
//! folder, and pick folders to index.
//!
//! On the desktop these are `opener` and the system's folder picker (`rfd`). On Android they
//! go through the activity (Java), which `crates/android` reaches over JNI and hands to this
//! crate with [`set_android`], so that the window crate needs no JNI of its own.

use appcore::actions::Stays;
pub use appcore::actions::TRASH;
use appcore::aside::Kept;
use std::path::{Path, PathBuf};

use appcore::themes::{Look, System, Theming};
#[cfg(any(windows, target_os = "linux"))]
use appcore::tokens::Rgba;

/// Open `path` with the program the system picks for it.
pub fn open(path: &Path) -> Result<(), String> {
    #[cfg(not(target_os = "android"))]
    return opener::open(path).map_err(|e| e.to_string());
    #[cfg(target_os = "android")]
    return (android()?.open)(path);
}

/// Show `path` selected in its folder.
pub fn reveal(path: &Path) -> Result<(), String> {
    #[cfg(not(target_os = "android"))]
    return opener::reveal(path).map_err(|e| e.to_string());
    #[cfg(target_os = "android")]
    return (android()?.reveal)(path);
}

/// Open a web or mail link in the browser or mail program.
pub fn open_link(url: &str) -> Result<(), String> {
    #[cfg(not(target_os = "android"))]
    return opener::open(url).map_err(|e| e.to_string());
    #[cfg(target_os = "android")]
    return (android()?.open_link)(url);
}

/// Ask the person for folders with the system's folder picker (Explorer's on Windows, the
/// desktop's through its portal on Linux), opened at `at`. Blocks until they choose: run it
/// off the interface thread. Empty when they cancel.
pub fn pick_folders(at: &Path, title: &str) -> Vec<PathBuf> {
    #[cfg(not(target_os = "android"))]
    return rfd::FileDialog::new()
        .set_title(title)
        .set_directory(at)
        .pick_folders()
        .unwrap_or_default();
    #[cfg(target_os = "android")]
    return android().map_or_else(|_| Vec::new(), |a| (a.pick_folders)(at, title));
}

/// As `pick_folders`, for one folder.
#[cfg(not(target_os = "android"))]
pub fn pick_folder(at: &Path, title: &str) -> Option<PathBuf> {
    rfd::FileDialog::new()
        .set_title(title)
        .set_directory(at)
        .pick_folder()
}

/// Whether battery saver is on, and what can wait should. Always false off Windows.
#[cfg(not(target_os = "android"))]
pub fn battery_saver() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
        // SAFETY: SYSTEM_POWER_STATUS is plain data; all zeros is a valid value.
        let mut power: SYSTEM_POWER_STATUS = unsafe { std::mem::zeroed() };
        // SAFETY: the call writes only the struct it is given.
        let ok = unsafe { GetSystemPowerStatus(&mut power) };
        ok != 0 && power.SystemStatusFlag == 1
    }
    #[cfg(not(windows))]
    false
}

/// Whether the window is used with a finger rather than a mouse and keyboard: on Android, or
/// with `DIZZY_TOUCH=1` to try the touch layout on a desktop. Rows are tall enough to tap,
/// and key hints ("Enter", "Ctrl K") stay off the screen.
///
/// Tests ignore `DIZZY_TOUCH`, so that a developer who exported it still sees them pass: a
/// test that wants the touch layout says so with `set_touch_for_test` on its own thread.
pub fn touch() -> bool {
    #[cfg(test)]
    return TEST_TOUCH.with(std::cell::Cell::get);
    #[cfg(not(test))]
    {
        static TOUCH: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *TOUCH.get_or_init(|| {
            cfg!(target_os = "android")
                || std::env::var_os("DIZZY_TOUCH").is_some_and(|v| !v.is_empty() && v != "0")
        })
    }
}

#[cfg(test)]
thread_local! {
    static TEST_TOUCH: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Make `touch` answer `on` for the rest of this test's thread.
#[cfg(test)]
pub fn set_touch_for_test(on: bool) {
    TEST_TOUCH.with(|t| t.set(on));
}

/// How much larger than its design the window draws everything: `DIZZY_SCALE`, or
/// `window_scale` in `advanced.conf`, on the desktop (the system's display scale applies on
/// top). Read once, at start; 0.75 to 2.
/// On Android it is 1: the person's text size makes only the text larger (`text_size`), as
/// in other apps, so a phone keeps its width in dp.
pub fn ui_scale() -> f32 {
    #[cfg(target_os = "android")]
    return 1.0;
    #[cfg(not(target_os = "android"))]
    {
        static SCALE: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
        *SCALE.get_or_init(|| {
            env_scale("DIZZY_SCALE")
                .or(crate::advanced::get().window_scale)
                .map_or(1.0, |s| s.clamp(0.75, 2.0))
        })
    }
}

/// A scale from the environment; `None` when it is unset or not a number.
#[cfg(not(target_os = "android"))]
fn env_scale(var: &str) -> Option<f32> {
    std::env::var(var)
        .ok()
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|s| s.is_finite() && *s > 0.0)
}

/// The size text of design size `size` draws at, with the person's text size: on Android
/// the system's own sp-to-dp conversion (Settings > Display > Font size), which from
/// Android 14 grows small text more than large. The desktop draws text at its design size
/// (`DIZZY_SCALE` zooms the whole window there, `ui_scale`): its list keeps rows of a fixed
/// height. Widths and heights that are not text do not follow it (`tokens::sizes` grows
/// rows to fit their text).
pub fn text_size(size: f32) -> f32 {
    #[cfg(test)]
    return size * TEST_TEXT.with(std::cell::Cell::get);
    #[cfg(all(not(test), target_os = "android"))]
    {
        static CURVE: std::sync::OnceLock<Curve> = std::sync::OnceLock::new();
        CURVE.get_or_init(Curve::read).at(size)
    }
    #[cfg(all(not(test), not(target_os = "android")))]
    size
}

/// Android's text size conversion, read once at sizes from 8 to 100 and straight between
/// them, as Android's own non-linear scale is. The desktop has none (`text_size`).
#[cfg_attr(any(test, not(target_os = "android")), allow(dead_code))]
struct Curve(Vec<(f32, f32)>);

#[cfg_attr(any(test, not(target_os = "android")), allow(dead_code))]
impl Curve {
    const AT: [f32; 9] = [8.0, 10.0, 12.0, 14.0, 18.0, 20.0, 24.0, 30.0, 100.0];

    /// The curve through `to` at the sizes `AT`, leaving out what is not a size.
    fn through(to: impl Fn(f32) -> f32) -> Curve {
        Curve(
            Self::AT
                .iter()
                .map(|&sp| (sp, to(sp)))
                .filter(|(_, dp)| dp.is_finite() && *dp > 0.0)
                .collect(),
        )
    }

    #[cfg(target_os = "android")]
    fn read() -> Curve {
        Self::through(|sp| android().map_or(sp, |a| (a.text_dp)(sp)))
    }

    fn at(&self, size: f32) -> f32 {
        let p = &self.0;
        let (Some(&first), Some(&last)) = (p.first(), p.last()) else {
            return size;
        };
        if size <= first.0 {
            return size * first.1 / first.0;
        }
        if size >= last.0 {
            return size * last.1 / last.0;
        }
        let i = p
            .iter()
            .position(|&(sp, _)| sp >= size)
            .unwrap_or(p.len() - 1);
        let ((a, da), (b, db)) = (p[i - 1], p[i]);
        da + (db - da) * (size - a) / (b - a)
    }
}

#[cfg(test)]
thread_local! {
    static TEST_TEXT: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
}

/// Make `text_size` scale text by `scale` for the rest of this test's thread.
#[cfg(test)]
pub fn set_text_scale_for_test(scale: f32) {
    TEST_TEXT.with(|t| t.set(scale));
}

/// Bring the soft keyboard back up, when the person taps the search line after closing it.
/// The window asks for the keyboard only when the line first takes focus, so on its own it
/// stays down. Nothing on the desktop.
pub fn show_keyboard() {
    #[cfg(target_os = "android")]
    if let Ok(a) = android() {
        (a.show_keyboard)();
    }
}

/// Leave the app as Back does in other apps, when the window has nothing left to close, and
/// say whether it did. Only on Android: the desktop window stays where it is.
pub fn leave() -> bool {
    #[cfg(target_os = "android")]
    if let Ok(a) = android() {
        (a.leave)();
        return true;
    }
    false
}

/// Tell the soft keyboard the search line was cleared, so that it does not go on from the
/// words it last typed (a correction would put them back). Nothing on the desktop.
pub fn empty_keyboard() {
    #[cfg(target_os = "android")]
    if let Ok(a) = android() {
        (a.empty_keyboard)();
    }
}

/// A short buzz, as the phone gives when a long press opens an item's menu. Nothing on the
/// desktop.
pub fn haptic() {
    #[cfg(target_os = "android")]
    if let Ok(a) = android() {
        (a.haptic)();
    }
}

/// Whether the app may read the files it searches. On Android that takes "All files access",
/// which the person allows on a system page; until then the index holds next to nothing and
/// the window says so (`view::files_banner`). Asked once: the activity starts the app again
/// when access is allowed (`MainActivity.onResume`), so it does not change while it runs.
pub fn files_allowed() -> bool {
    #[cfg(target_os = "android")]
    {
        static ALLOWED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ALLOWED.get_or_init(|| android().map_or(true, |a| (a.files_allowed)()))
    }
    #[cfg(not(target_os = "android"))]
    true
}

/// Open the system's page where the person allows the app to read their files.
pub fn ask_files() {
    #[cfg(target_os = "android")]
    if let Ok(a) = android() {
        (a.ask_files)();
    }
}

/// The window's theme, for what the system draws around it (Android's bars). Nothing on the
/// desktop.
pub fn paint_bars(theming: &Theming) {
    #[cfg(target_os = "android")]
    if let Ok(a) = android() {
        let surface = crate::tokens::color(theming.tokens().surface);
        (a.set_dark)(theming.dark, surface);
    }
    #[cfg(not(target_os = "android"))]
    let _ = theming;
}

/// The theme chosen in Settings, `None` for the system's, and the look: Android shows the app's
/// start screen in it, before the app runs. Nothing on the desktop.
pub fn choose_theme(dark: Option<bool>, look: &Look) {
    #[cfg(target_os = "android")]
    if let Ok(a) = android() {
        (a.choose_theme)(dark, &look.ground());
    }
    #[cfg(not(target_os = "android"))]
    let _ = (dark, look);
}

/// What the system says of the look of apps, where it can say at once: on Android, which starts
/// the activity anew when it changes. The desktop says it a moment later, and as it changes
/// (`looks`).
pub fn look() -> Option<System> {
    #[cfg(target_os = "android")]
    return android().ok().map(|a| (a.look)());
    #[cfg(not(target_os = "android"))]
    None
}

/// What the desktop says of the look of apps, now and as it changes: Windows' accent colour and
/// contrast themes, the desktop portal's `accent-color` and `contrast` on Linux.
pub fn looks() -> impl iced::futures::Stream<Item = System> {
    #[cfg(any(windows, target_os = "linux"))]
    {
        use iced::futures::StreamExt;
        use mundy::{Contrast, Interest, Preferences};
        // As it is kept (`System::format`). The portal says that there is none with one out of
        // range.
        let byte = |v: f64| (0.0..=1.0).contains(&v).then(|| (v * 255.0).round() as u32);
        let colour = move |r, g, b| Some(Rgba::hex(byte(r)? << 16 | byte(g)? << 8 | byte(b)?));
        Preferences::stream(Interest::AccentColor | Interest::Contrast).map(move |p| System {
            accent: p
                .accent_color
                .0
                .and_then(|c| colour(c.red, c.green, c.blue)),
            contrast: matches!(p.contrast, Contrast::More | Contrast::Custom),
        })
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    iced::futures::stream::pending()
}

/// Dim what shows behind the system's bars by `dim` (black over it, 0 to 1), as a bottom sheet
/// dims the window between them, and cover the lower strip with `sheet`, the sheet's colour, by
/// `part` (0 to 1): the sheet then reaches the screen's edge. Nothing on the desktop.
pub fn shade(dim: f32, sheet: iced::Color, part: f32) {
    #[cfg(target_os = "android")]
    if let Ok(a) = android() {
        (a.shade)(dim, sheet, part);
    }
    #[cfg(not(target_os = "android"))]
    let _ = (dim, sheet, part);
}

/// Whether Android's animations are on: Settings has "Remove animations", and the developer
/// options a scale for them that may be off.
#[cfg(target_os = "android")]
pub fn animates() -> bool {
    android().map_or(true, |a| (a.animates)())
}

/// A search another app or the launcher asked for: on Android, text selected in another app
/// (its "Dizzy Spell" menu entry), text shared to the app, a search from an assistant, one of
/// the launcher icon's shortcuts, or the Quick Settings tile.
/// Or a place to open at, or a file to choose for another app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
    Search {
        /// The query, in the query line's own words (`ext:pdf` turns into its filter token).
        /// Empty for a fresh search.
        query: String,
        /// Bring up the soft keyboard, to type the search (the tile, the Search shortcut).
        keyboard: bool,
    },
    /// Show what `folder` holds, or the file `name` in it (another app's "Show in folder").
    Show {
        folder: PathBuf,
        name: Option<String>,
    },
    /// Choose a file for another app.
    Pick(Pick),
    /// The pick with this id ended: its file was handed over, or its app stopped waiting.
    PickOver(i32),
}

/// A file another app asked for (its attach button, say): the next file opened in the window
/// goes to that app (`choose`) instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pick {
    /// Which pick it is, for the activity.
    pub id: i32,
    /// The asking app's name, where the system tells it.
    pub app: Option<String>,
    /// The MIME types it takes (`image/*`); none for any.
    pub types: Vec<String>,
}

/// Hand `path` to the app that asked for a file with the pick `id`; an error says why that
/// app does not get it. Blocks: off the interface thread.
pub fn choose(id: i32, path: &Path) -> Result<(), String> {
    #[cfg(target_os = "android")]
    return (android()?.choose)(id, path);
    #[cfg(not(target_os = "android"))]
    {
        let _ = id;
        Err(no(path))
    }
}

/// Go back to the app that asked for a file with the pick `id`, with none chosen.
pub fn give_up(id: i32) {
    #[cfg(target_os = "android")]
    if let Ok(a) = android() {
        (a.give_up)(id);
    }
    #[cfg(not(target_os = "android"))]
    let _ = id;
}

type Asks = (
    iced::futures::channel::mpsc::UnboundedSender<Ask>,
    std::sync::Mutex<Option<iced::futures::channel::mpsc::UnboundedReceiver<Ask>>>,
);

fn asks_channel() -> &'static Asks {
    static ASKS: std::sync::OnceLock<Asks> = std::sync::OnceLock::new();
    ASKS.get_or_init(|| {
        let (tx, rx) = iced::futures::channel::mpsc::unbounded();
        (tx, std::sync::Mutex::new(Some(rx)))
    })
}

/// Do `ask` in the window: from any thread, at any time. One asked before the window
/// runs waits for it.
pub fn ask(ask: Ask) {
    let _ = asks_channel().0.unbounded_send(ask);
}

/// What was asked for with [`ask`], for the shell's subscription. Only the first call
/// gets them; a later one waits forever.
pub fn asks() -> impl iced::futures::Stream<Item = Ask> {
    use iced::futures::StreamExt;
    let rx = asks_channel().1.lock().ok().and_then(|mut r| r.take());
    match rx {
        Some(rx) => rx.left_stream(),
        None => iced::futures::stream::pending().right_stream(),
    }
}

/// What the Android activity does for the window, set once by `android_main`.
#[derive(Clone, Copy)]
pub struct Android {
    pub open: fn(&Path) -> Result<(), String>,
    pub reveal: fn(&Path) -> Result<(), String>,
    pub open_link: fn(&str) -> Result<(), String>,
    pub pick_folders: fn(&Path, &str) -> Vec<PathBuf>,
    /// A text size in sp as dp, with the person's text size (`text_size`).
    pub text_dp: fn(f32) -> f32,
    pub show_keyboard: fn(),
    pub empty_keyboard: fn(),
    /// Paint the system's bars (and what shows behind them) for the window's theme: whether
    /// it is the dark one, and its surface colour.
    pub set_dark: fn(bool, iced::Color),
    /// Keep the chosen theme for the app's start screen, and the name of its ground
    /// (`Look::ground`, `choose_theme`).
    pub choose_theme: fn(Option<bool>, &str),
    /// The system's accent colour, and whether it asks for more contrast (`look`).
    pub look: fn() -> System,
    /// Dim them for a bottom sheet, and cover the lower one with its colour (`shade`).
    pub shade: fn(f32, iced::Color, f32),
    /// Whether the system's animations are on (`animates`).
    pub animates: fn() -> bool,
    /// Go to the home screen, keeping the app as it is (Back with nothing left to close).
    pub leave: fn(),
    /// The long-press buzz (`haptic`).
    pub haptic: fn(),
    /// The system's app chooser for a file (`open_with`).
    pub open_with: fn(&Path) -> Result<(), String>,
    /// The share sheet for a file (`share`).
    pub share: fn(&Path) -> Result<(), String>,
    /// Hand a file to the app that asked for one (`choose`).
    pub choose: fn(i32, &Path) -> Result<(), String>,
    /// Go back to that app with none (`give_up`).
    pub give_up: fn(i32),
    /// Whether the app may read every file in shared storage (`files_allowed`).
    pub files_allowed: fn() -> bool,
    /// Open the system's page that allows it (`ask_files`).
    pub ask_files: fn(),
    /// The phone's icon for a folder (`true`) or a file extension, `dp` square
    /// (`type_icon`).
    pub type_icon: fn(&str, bool, f32) -> Option<Icon>,
    /// An app package's own icon, `dp` square (`package_icon`).
    pub package_icon: fn(&Path, f32) -> Option<Icon>,
}

/// An icon the system drew: `side` pixels square, straight (not premultiplied) RGBA.
#[derive(Clone, Debug)]
pub struct Icon {
    pub side: u32,
    pub rgba: Vec<u8>,
}

/// The phone's own icon for a folder or a file type (the Files app's, Android 10 and later),
/// `dp` square; `None` where it has none. Blocks: off the interface thread.
#[cfg(target_os = "android")]
pub fn type_icon(ext: &str, dir: bool, dp: f32) -> Option<Icon> {
    (android().ok()?.type_icon)(ext, dir, dp)
}

/// An app package's own icon (an `.apk` file's), `dp` square. Blocks, as `type_icon`.
#[cfg(target_os = "android")]
pub fn package_icon(path: &Path, dp: f32) -> Option<Icon> {
    (android().ok()?.package_icon)(path, dp)
}

static ANDROID: std::sync::OnceLock<Android> = std::sync::OnceLock::new();

/// Hand the window what the activity does; before [`crate::main`].
pub fn set_android(hooks: Android) {
    let _ = ANDROID.set(hooks);
}

#[cfg(target_os = "android")]
fn android() -> Result<&'static Android, String> {
    ANDROID
        .get()
        .ok_or_else(|| "The app's activity is not ready".to_string())
}

// ---------- what the right-click menu does to a file, beyond opening it ----------

/// Which of the file manager's own deeds this system lets the window do, so that the
/// right-click menu lists only those.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Deeds {
    /// Choose the program to open a file with (Windows' "Open with" dialog, the desktop
    /// portal's chooser on Linux, the app chooser on Android). Files only: a folder opens in
    /// the file manager.
    pub open_with: bool,
    /// Start an app with administrator rights (`elevates`): Windows only.
    pub run_as_admin: bool,
    /// Send a file to another app: the share sheet. Android only for now.
    pub share: bool,
    /// The system's properties window for the entry.
    pub properties: bool,
    /// Put the entry itself on the clipboard, to paste in the file manager.
    pub copy_file: bool,
    /// A terminal opened in a folder.
    pub terminal: bool,
    /// Move the entry to the Recycle Bin or Trash.
    pub trash: bool,
    /// Delete a file for good from its menu, after asking: for a system with no bin.
    pub delete: bool,
    /// The file manager's own menu for the entry, with what installed programs add to it
    /// (Explorer's, from a helper process: `shellmenu`).
    pub more_options: bool,
}

/// What this system can do (`Deeds`).
pub fn deeds() -> Deeds {
    if cfg!(windows) {
        Deeds {
            open_with: true,
            run_as_admin: true,
            share: false,
            properties: true,
            copy_file: true,
            terminal: true,
            trash: true,
            delete: false,
            more_options: true,
        }
    } else if cfg!(target_os = "linux") {
        // Copying a file for the file manager means owning the X11 or Wayland clipboard
        // with file-list types, which the window's text clipboard cannot do yet.
        Deeds {
            open_with: true,
            run_as_admin: false,
            share: false,
            properties: true,
            copy_file: false,
            terminal: true,
            trash: true,
            delete: false,
            more_options: false,
        }
    } else if cfg!(target_os = "android") {
        // A phone has no terminal or properties window. Android has no bin for any file but
        // media (and a file put there is gone in 30 days), so deleting is for good, after
        // the window asked.
        Deeds {
            open_with: true,
            share: true,
            delete: true,
            ..Deeds::default()
        }
    } else {
        Deeds::default()
    }
}

/// Whether `path` is of a kind that Windows can start as administrator: a program, a script
/// or a console of its own, a shortcut (which may lead to one), or an app with no file.
pub fn elevates(path: &Path) -> bool {
    const KINDS: [&str; 7] = ["exe", "com", "bat", "cmd", "lnk", "msc", "cpl"];
    path.to_string_lossy().starts_with(engine::apps::SHELL_APPS)
        || path
            .extension()
            .is_some_and(|e| KINDS.iter().any(|k| e.eq_ignore_ascii_case(k)))
}

/// Start `path` with administrator rights. Blocks while Windows asks for them. `Ok(false)`
/// when the person says no.
pub fn run_as_admin(path: &Path) -> Result<bool, String> {
    #[cfg(windows)]
    return crate::system_windows::run_as_admin(path);
    #[allow(unreachable_code)]
    Err(no(path))
}

/// Ask which program to open `path` with, and open it with the one chosen. Blocks while the
/// chooser is up: run it off the interface thread. Cancelling is not an error.
pub fn open_with(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    return crate::system_windows::open_with(path);
    #[cfg(target_os = "linux")]
    return crate::system_linux::open_with(path);
    #[cfg(target_os = "android")]
    return (android()?.open_with)(path);
    #[allow(unreachable_code)]
    Err(no(path))
}

/// Offer `path` to another app through the system's share sheet.
pub fn share(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "android")]
    return (android()?.share)(path);
    #[allow(unreachable_code)]
    Err(no(path))
}

/// Show the system's properties window for `path`.
pub fn properties(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    return crate::system_windows::properties(path);
    #[cfg(target_os = "linux")]
    return crate::system_linux::properties(path);
    #[allow(unreachable_code)]
    Err(no(path))
}

/// Put `path` itself on the clipboard, as the file manager's Copy does.
pub fn copy_file(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    return crate::system_windows::copy_file(path);
    #[allow(unreachable_code)]
    Err(no(path))
}

/// Open a terminal in the folder `dir`.
pub fn terminal(dir: &Path) -> Result<(), String> {
    #[cfg(windows)]
    return crate::system_windows::terminal(dir);
    #[cfg(target_os = "linux")]
    return crate::system_linux::terminal(dir);
    #[allow(unreachable_code)]
    Err(no(dir))
}

/// Run `command`, as it was typed, in a terminal in the person's home folder. The terminal stays
/// open when the command ends.
pub fn run_command(command: &str) -> Result<(), String> {
    let dir = std::env::home_dir().ok_or("Your home folder is not known")?;
    #[cfg(windows)]
    return crate::system_windows::run_command(command, &dir);
    #[cfg(target_os = "linux")]
    return crate::system_linux::run_command(command, &dir);
    #[allow(unreachable_code)]
    Err(format!("{command}: {}", no(&dir)))
}

/// Move `path` to the Recycle Bin or Trash; what neither takes stays where it is. Off the
/// interface thread: a large folder can take a while.
pub fn trash(path: &Path) -> Result<(), Stays> {
    crate::recycle::throw(path)
}

/// Delete `path` for good, a folder with all in it: no bin takes it back. Only after the person
/// said yes to it (`App::ask_delete`). `kept` reads the places whose folders stay.
pub fn delete(path: &Path, kept: impl FnOnce() -> Kept) -> Result<(), String> {
    let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if meta.is_dir() {
        if cfg!(target_os = "android") {
            return Err("folders are not deleted from here".to_string());
        }
        crate::recycle::hold(path, 0, 1, &kept())?;
    }
    crate::recycle::delete(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::PermissionDenied => "it may not be deleted".to_string(),
        _ => e.to_string(),
    })
}

/// Our menu opened on the entry at `path`, or closed: have the one that `more_options` shows
/// ready, where reading it takes a while.
pub fn ready_more_options(path: Option<PathBuf>) {
    // A test's own executable is no helper.
    #[cfg(windows)]
    if !cfg!(test) {
        crate::shellmenu::ready(path.filter(|_| !battery_saver()));
    }
    #[cfg(not(windows))]
    let _ = path;
}

/// Explorer's own menu for `path`, at the pointer (`shellmenu`).
pub fn more_options(path: &Path) -> Result<(), String> {
    #[cfg(windows)]
    return crate::shellmenu::show(path);
    #[allow(unreachable_code)]
    Err(no(path))
}

#[allow(dead_code)]
fn no(_: &Path) -> String {
    "Not on this system".to_string()
}

#[cfg(test)]
mod tests {
    use super::Curve;

    /// Android's curve, read at a few sizes, gives the sizes between them on the straight
    /// line between, and those past its ends in proportion to its first or last point.
    #[test]
    fn the_text_curve_runs_straight_between_its_points() {
        // Android 14's at 200%: small text doubles, large text grows less.
        let curve = Curve::through(|sp| if sp <= 14.0 { 2.0 * sp } else { sp + 14.0 });
        assert_eq!(curve.0.len(), Curve::AT.len());
        assert_eq!(curve.at(12.0), 24.0);
        assert_eq!(curve.at(16.0), 30.0);
        assert_eq!(curve.at(13.0), 26.0);
        assert_eq!(curve.at(4.0), 8.0);
        assert_eq!(curve.at(200.0), 228.0);
        // Points that are not sizes are left out; with none, text keeps its size.
        assert_eq!(Curve::through(|_| f32::NAN).at(12.0), 12.0);
    }
}
