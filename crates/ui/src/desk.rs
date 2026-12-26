//! The program on the desktop: one running copy, the global hotkey that summons the search,
//! and the tray icon.
//!
//! - **One running copy.** The first copy listens on a local socket (a file in the runtime
//!   folder on Linux, a named pipe on Windows). A later `dizzy-spell` hands its request to
//!   the running copy and stops: `--summon` shows or hides the summon window, anything else
//!   shows the full window. On Wayland, where a program cannot take a key for itself, this is
//!   how the hotkey works: bind `dizzy-spell --summon` in the desktop's shortcut settings, and
//!   `dizzy-spell --processes` for the running programs.
//!   Only the same user reaches the socket (a private folder; a pipe that only the user can
//!   open, checked to be the user's before anything is sent). A copy that is stopping says so,
//!   and the later one waits for it to be gone and starts; one that does not answer in time is
//!   left alone, and the later one runs on its own. The shell's `dz` asks there too, and is
//!   answered from the index without the windows knowing (`appcore::running`).
//! - **The hotkey**, Alt+Space, on Windows, macOS and X11. On X11 a thread of this program's
//!   own waits for it (`desk/desktop/x11.rs`), so a press is heard at once; global-hotkey, which
//!   looks every 50 ms there, is the fallback when that cannot start, and what Windows and
//!   macOS use. A second one, for the running programs, is off until it is set in Settings.
//! - **The Windows key**, tapped on its own, on Windows: off until it is turned on in Settings,
//!   and beside the hotkey, not in its place (`desk/desktop/win_key.rs`).
//! - **The tray icon**: a click summons the search; its menu opens the full window or quits.
//!   With a tray icon, closing the windows leaves the program running there.
//!
//! Everything reaches the shell as a [`Cmd`] through one channel, read by a subscription.

use iced::futures::channel::mpsc::{self, UnboundedReceiver, UnboundedSender};
use iced::futures::lock::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

// The one running copy, the hotkey and the tray: what only a desktop has. Android starts one
// copy of the app itself and has neither hotkey nor tray (`desk/android.rs`).
#[cfg(not(target_os = "android"))]
mod desktop;
#[cfg(not(target_os = "android"))]
pub use desktop::*;
#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
pub use android::*;

/// What the desktop asks of the program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
// Android sends none of these yet: no tray, no second copy.
#[cfg_attr(target_os = "android", allow(dead_code))]
pub enum Cmd {
    /// Show the summon window, or put it away if it shows.
    Summon,
    /// Show the running programs in the summon window, or put it away if it shows them.
    Processes,
    /// Show them in the full window.
    ProcessesFull,
    /// Show the full window.
    Show,
    /// Show the disk space window.
    Space,
    /// Nothing to show: a start at sign-in (`--background`) when a copy already runs.
    Wake,
    Quit,
}

/// What a hotkey opens, in the summon window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    Search,
    /// The running programs. None until one is set.
    Processes,
}

/// A hotkey as it stands, in words ("Alt+Space").
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hotkey {
    /// The one set, or the one asked for when it could not be set; empty for none.
    pub words: String,
    /// Why it is not set, when it should have been.
    pub trouble: Option<String>,
}

/// Whether a tap of the Windows key alone summons the search too.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WinKey {
    pub on: bool,
    /// Why it could not be turned on.
    pub trouble: Option<String>,
}

/// The hotkey a first run sets, in words. It shadows the Windows window menu (Alt+Space opens
/// it in every window) and PowerToys Run's default. It is a setting.
pub const DEFAULT_HOTKEY: &str = "Alt+Space";

type Inbox = (UnboundedSender<Cmd>, Arc<Mutex<UnboundedReceiver<Cmd>>>);

fn inbox() -> &'static Inbox {
    static INBOX: OnceLock<Inbox> = OnceLock::new();
    INBOX.get_or_init(|| {
        let (tx, rx) = mpsc::unbounded();
        (tx, Arc::new(Mutex::new(rx)))
    })
}

#[cfg_attr(target_os = "android", allow(dead_code))]
fn send(cmd: Cmd) {
    let _ = inbox().0.unbounded_send(cmd);
}

/// Quit as the tray menu does, asked from any thread.
#[cfg_attr(target_os = "android", allow(dead_code))]
pub fn ask_to_quit() {
    send(Cmd::Quit);
}

/// The desktop's requests as a stream. Waits without a thread: one blocked here would hold up
/// quitting until it woke.
pub fn commands() -> impl iced::futures::Stream<Item = Cmd> {
    iced::stream::channel(
        4,
        async move |mut out: iced::futures::channel::mpsc::Sender<Cmd>| {
            use iced::futures::{SinkExt, StreamExt};
            let mut rx = inbox().1.lock().await;
            while let Some(cmd) = rx.next().await {
                if out.send(cmd).await.is_err() {
                    return;
                }
            }
        },
    )
}

/// Set once this copy starts to stop. Later copies are told so, and wait for it to be gone.
static STOPPING: AtomicBool = AtomicBool::new(false);

/// This copy is stopping: a later copy waits for it to be gone and then starts, instead of
/// handing its request to a copy that will not show it.
pub fn stopping() {
    STOPPING.store(true, Ordering::SeqCst);
}

/// The window icon, 64 pixels square, as RGBA: the spiral wand in spark amber on a spell-blue
/// rounded square. Drawn by `assets/icon/make_icon.py`, which also writes the .ico and PNGs.
pub const WINDOW_ICON: &[u8; 64 * 64 * 4] = include_bytes!("../assets/icon/window-64.rgba");
