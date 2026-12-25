//! "More options": Explorer's own right-click menu for a file, with everything installed
//! programs add to it (7-Zip, VS Code, Send to, Give access to, ...), at the pointer.
//!
//! Those entries come from shell extensions: other programs' code, loaded into whatever
//! process asks for the menu. A broken one can hang or crash it, so the window never asks:
//! it starts its own executable again as a helper (`dizzy-spell --shell-menu <path>`) that
//! shows the menu, runs the chosen command, stays while any window that command opened in
//! it is up (the Properties dialog lives in the process that asked for it), and exits.
//!
//! Loading those extensions is most of the wait, 0.6 to 2 s on Windows 11, and the same for every
//! file. So a helper starts when our own menu opens on an entry (`ready`), reads the menu, and
//! waits for the word to show it or to go.
//!
//! The menu comes from `IShellItem::BindToHandler(BHID_SFUIObject, IID_IContextMenu)`, as
//! Explorer gets it; `IContextMenu2`/`3` draw the submenus that fill in as they open (Send
//! to, Open with).

use std::ffi::c_void;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows::core::{IUnknown, IUnknown_Vtbl, Interface, GUID, HRESULT, PCSTR, PCWSTR};
use windows::Win32::Foundation::{self as typed, E_NOINTERFACE, S_OK};
use windows::Win32::UI::Shell::{
    BHID_SFUIObject, IContextMenu, IContextMenu2, IContextMenu3, IShellItem,
    SHCreateItemFromParsingName, CMF_EXTENDEDVERBS, CMF_NORMAL, CMIC_MASK_CONTROL_DOWN,
    CMIC_MASK_PTINVOKE, CMIC_MASK_SHIFT_DOWN, CMINVOKECOMMANDINFOEX,
};
use windows::Win32::UI::WindowsAndMessaging::HMENU;
use windows_sys::core::BOOL;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::Ole::{OleFlushClipboard, OleInitialize, OleUninitialize};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentProcessId, TerminateProcess,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, VK_CONTROL, VK_SHIFT,
};
use windows_sys::Win32::UI::Shell::SHSetInstanceExplorer;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow, DispatchMessageW,
    EnumWindows, GetCursorPos, GetWindowThreadProcessId, IsWindowVisible,
    MsgWaitForMultipleObjects, PeekMessageW, PostMessageW, RegisterClassW, SetForegroundWindow,
    TrackPopupMenuEx, TranslateMessage, MSG, PM_REMOVE, QS_ALLINPUT, SW_SHOWNORMAL, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR, WM_NULL,
    WNDCLASSW, WS_POPUP,
};

/// The helper's command-line switches: to show the menu, and to have it ready until told.
pub const SWITCH: &str = "--shell-menu";
pub const READY: &str = "--shell-menu-ready";

/// The word to a helper that has the menu ready.
const SHOW: u8 = b's';

/// How long after our own menu closed its helper is kept: "More options" closes the menu, and is
/// carried out after that.
const CLOSED: Duration = Duration::from_secs(2);

/// What the thread that starts and ends the helpers is asked.
enum Ask {
    /// Our menu opened on this entry.
    Ready(PathBuf),
    /// It closed.
    Closed,
    Show(PathBuf, Sender<Result<(), String>>),
    /// Something else is about to need the entry to itself.
    LetGo(Sender<()>),
}

/// Our own menu opened on the entry at `path`, or closed: have Explorer's ready, or not.
pub fn ready(path: Option<PathBuf>) {
    ask(path.map_or(Ask::Closed, Ask::Ready));
}

/// End the helper that has a menu ready, if there is one, and wait for that: what an extension
/// has open cannot be deleted.
pub fn let_go() {
    let (done, wait) = channel();
    ask(Ask::LetGo(done));
    let _ = wait.recv();
}

/// Show Explorer's menu for `path` from a helper process, at the pointer. Returns once the
/// helper started or was told; what it does after is its own.
pub fn show(path: &Path) -> Result<(), String> {
    let (done, wait) = channel();
    ask(Ask::Show(path.to_path_buf(), done));
    let lost = || Err("Could not open more options".to_string());
    wait.recv().unwrap_or_else(|_| lost())
}

fn ask(ask: Ask) {
    static TO: OnceLock<Sender<Ask>> = OnceLock::new();
    let to = TO.get_or_init(|| {
        let (to, asked) = channel();
        oskit::spawn("options", move || answer(&asked));
        to
    });
    let _ = to.send(ask);
}

/// A helper that has the menu of `path` ready, or soon will. Dropped, it is ended.
struct Helper {
    path: PathBuf,
    /// None once it was told to show the menu, from when on it ends by itself.
    child: Option<Child>,
}

impl Drop for Helper {
    fn drop(&mut self) {
        // It holds nothing that has to be closed: no command of the menu has run.
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn answer(asked: &Receiver<Ask>) {
    let mut helper: Option<Helper> = None;
    let mut closed = false;
    loop {
        let limit = if closed { CLOSED } else { Duration::MAX };
        let ask = match asked.recv_timeout(limit) {
            Ok(ask) => ask,
            Err(RecvTimeoutError::Timeout) => {
                (helper, closed) = (None, false);
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => return,
        };
        match ask {
            Ask::Ready(path) => {
                closed = false;
                if helper.as_ref().is_none_or(|h| h.path != path) {
                    // The one before goes first: two at once load the same things.
                    drop(helper.take());
                    // Without it "More options" takes as long as it does.
                    let child = start(READY, &path).ok();
                    helper = child.is_some().then_some(Helper { path, child });
                }
            }
            Ask::Closed => closed = helper.is_some(),
            Ask::Show(path, done) => {
                closed = false;
                let told = match helper.take() {
                    Some(h) if h.path == path => tell(h),
                    _ => false,
                };
                let _ = done.send(match told {
                    true => Ok(()),
                    false => start(SWITCH, &path).map(|child| in_front(&child)),
                });
            }
            Ask::LetGo(done) => {
                (helper, closed) = (None, false);
                let _ = done.send(());
            }
        }
    }
}

fn start(switch: &str, path: &Path) -> Result<Child, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    Command::new(exe)
        .arg(switch)
        .arg(path)
        .stdin(match switch {
            READY => Stdio::piped(),
            _ => Stdio::null(),
        })
        .spawn()
        .map_err(|e| format!("Could not open more options: {e}"))
}

/// Tell `helper` to show its menu, now or as soon as it has it. False where it is gone: an
/// extension may have ended it.
fn tell(mut helper: Helper) -> bool {
    let Some(child) = &mut helper.child else {
        return false;
    };
    in_front(child);
    let running = matches!(child.try_wait(), Ok(None));
    let to = child.stdin.as_mut().filter(|_| running);
    let told = to.is_some_and(|to| to.write_all(&[SHOW]).is_ok());
    if told {
        helper.child = None;
    }
    told
}

/// The window is in front; let the helper's menu come in front of it.
fn in_front(helper: &Child) {
    // SAFETY: a plain call with a process id.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(helper.id()) };
}

/// `CMIC_MASK_UNICODE` (`SEE_MASK_UNICODE`): `lpVerbW` and the other wide fields count.
const CMIC_MASK_UNICODE: u32 = 0x4000;
/// The command ids handed to the menu: `FIRST..=LAST`.
const FIRST: u32 = 1;
const LAST: u32 = 0x7fff;

/// What answers the submenus' messages: the menu's newest interface that can.
enum Handler {
    Two(IContextMenu2),
    Three(IContextMenu3),
}

thread_local! {
    /// The menu's, for the window procedure.
    static HANDLER: std::cell::RefCell<Option<Handler>> = const { std::cell::RefCell::new(None) };
}

/// The helper window's procedure: the submenus' own messages go to the menu's handler.
unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if matches!(
        msg,
        WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR
    ) {
        let (w, l) = (typed::WPARAM(wp), typed::LPARAM(lp));
        // IContextMenu3 gives each message's result; for IContextMenu2 a drawn or measured
        // item is TRUE, and its WM_MENUCHAR, which it cannot answer, goes on to the default.
        let result = HANDLER.with(|h| match h.borrow().as_ref()? {
            Handler::Three(menu) => {
                let mut result = typed::LRESULT(0);
                // SAFETY: the message as Windows sent it; `result` lives across the call.
                unsafe { menu.HandleMenuMsg2(msg, w, l, Some(&mut result)) }.ok()?;
                Some(result.0)
            }
            Handler::Two(menu) => {
                // SAFETY: the message as Windows sent it.
                unsafe { menu.HandleMenuMsg(msg, w, l) }.ok()?;
                (msg != WM_MENUCHAR)
                    .then_some(LRESULT::from(msg == WM_DRAWITEM || msg == WM_MEASUREITEM))
            }
        });
        if let Some(result) = result {
            return result;
        }
    }
    // SAFETY: the default for everything else.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// The helper: `dizzy-spell --shell-menu <path>`. Shows the menu at the pointer (when told to, if
/// it `waits`), runs the command chosen, waits for the windows it opened in this process, and
/// returns.
pub fn helper(path: &Path, waits: bool) {
    // Sharp at any scaling, as the window is (`fileicons::windows::dpi_aware`): the menu, its
    // icons and the dialogs its commands open.
    // SAFETY: a plain call; failing only leaves the system's scaling.
    unsafe {
        windows_sys::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows_sys::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    // SAFETY: OLE (COM, single-threaded, plus the OLE clipboard the Copy and Cut entries
    // use) for the life of this function; paired with OleUninitialize below.
    if unsafe { OleInitialize(std::ptr::null()) } < 0 {
        return;
    }
    // Commands that go on in a thread of their own (Send to > Compressed folder, a copy)
    // hold this process through the shell's host reference; it is released before OLE goes.
    // SAFETY: `HOST` is a static COM object that lives for the whole process.
    unsafe { SHSetInstanceExplorer(&raw const HOST as *mut c_void) };
    HOST_BASE.store(
        HOST_REFS.load(std::sync::atomic::Ordering::Acquire),
        std::sync::atomic::Ordering::Release,
    );
    run(path, waits);
    // SAFETY: as above; nothing new takes the reference once it is unset.
    unsafe { SHSetInstanceExplorer(std::ptr::null_mut()) };
    // The Copy and Cut entries put the files on the OLE clipboard as data this process
    // serves; flushing leaves it there after we exit.
    // SAFETY: OLE is up on this thread.
    unsafe {
        OleFlushClipboard();
        OleUninitialize();
    }
}

/// The entry's menu as Explorer asks for it, and a popup menu it filled with ids `FIRST..=LAST`,
/// for the caller to destroy. With `more`, the entries that Shift brings.
fn read_menu(path: &Path, more: bool) -> Option<(IContextMenu, HMENU)> {
    let wide = oskit::wide(path);
    // SAFETY: a NUL-ended path, then an item's menu.
    let menu: IContextMenu = unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        item.BindToHandler(None, &BHID_SFUIObject).ok()?
    };
    // SAFETY: a new, empty popup menu.
    let hmenu = unsafe { CreatePopupMenu() };
    if hmenu.is_null() {
        return None;
    }
    let flags = CMF_NORMAL | if more { CMF_EXTENDEDVERBS } else { 0 };
    // SAFETY: the menu fills our popup menu with ids FIRST..=LAST.
    let filled = unsafe { menu.QueryContextMenu(HMENU(hmenu), 0, FIRST, LAST, flags) };
    if filled.is_err() {
        // SAFETY: our menu, not shown.
        unsafe { DestroyMenu(hmenu) };
        return None;
    }
    Some((menu, HMENU(hmenu)))
}

/// Wait for the word to show the menu, on the pipe that is this process's input. The end of the
/// pipe, with the window that started this, ends this process, whatever an extension is at.
fn told_to_show(window: &Window) -> impl FnOnce() {
    static TOLD: AtomicBool = AtomicBool::new(false);
    let to = window.0 as usize;
    oskit::spawn("word", move || {
        let mut word = [0];
        if std::io::stdin().read_exact(&mut word).is_err() || word[0] != SHOW {
            // SAFETY: ends this process; it has nothing to put away.
            unsafe { TerminateProcess(GetCurrentProcess(), 0) };
        }
        TOLD.store(true, Ordering::Release);
        // SAFETY: a message that does nothing, for `pump` to wake for.
        unsafe { PostMessageW(to as HWND, WM_NULL, 0, 0) };
    });
    || {
        while !TOLD.load(Ordering::Acquire) {
            pump(Duration::from_secs(60));
        }
    }
}

fn run(path: &Path, waits: bool) -> Option<()> {
    let window = Window::new()?;
    let told = waits.then(|| told_to_show(&window));
    // As the keyboard is now, not as of this thread's last message: a helper that waits gets none.
    // SAFETY: a plain query.
    let shift = || unsafe { GetAsyncKeyState(VK_SHIFT.into()) < 0 };
    let mut more = shift();
    let mut read = read_menu(path, more);
    if let Some(told) = told {
        told();
        if shift() != more || read.is_none() {
            more = shift();
            if let Some((_, old)) = read.take() {
                // SAFETY: our menu, not shown.
                unsafe { DestroyMenu(old.0) };
            }
            read = read_menu(path, more);
        }
    }
    let (menu, HMENU(hmenu)) = read?;
    let chosen = {
        HANDLER.with(|h| {
            let three = menu.cast().map(Handler::Three);
            *h.borrow_mut() = three.or_else(|_| menu.cast().map(Handler::Two)).ok();
        });
        let mut at = POINT { x: 0, y: 0 };
        // SAFETY: plain user32 calls on our own window and menu. A menu of a window that is
        // not in front would not close on a click elsewhere; the WM_NULL after is the
        // documented fix for the menu that comes back at once (TrackPopupMenu remarks).
        unsafe {
            GetCursorPos(&mut at);
            SetForegroundWindow(window.0);
            let id = TrackPopupMenuEx(
                hmenu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                at.x,
                at.y,
                window.0,
                std::ptr::null(),
            );
            PostMessageW(window.0, WM_NULL, 0, 0);
            (id as u32 >= FIRST).then_some((id as u32 - FIRST, at))
        }
    };
    if let Some((offset, at)) = chosen {
        let mut mask = CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE;
        if key_down(VK_SHIFT) {
            mask |= CMIC_MASK_SHIFT_DOWN;
        }
        if key_down(VK_CONTROL) {
            mask |= CMIC_MASK_CONTROL_DOWN;
        }
        let info = CMINVOKECOMMANDINFOEX {
            cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
            fMask: mask,
            hwnd: typed::HWND(window.0),
            // MAKEINTRESOURCE: the command's offset from FIRST, as a pointer-sized number.
            lpVerb: PCSTR(offset as usize as *const u8),
            lpVerbW: PCWSTR(offset as usize as *const u16),
            nShow: SW_SHOWNORMAL,
            ptInvoke: typed::POINT { x: at.x, y: at.y },
            ..Default::default()
        };
        // SAFETY: `info` is filled as InvokeCommand wants it and outlives the call.
        let _ = unsafe { menu.InvokeCommand((&raw const info).cast()) };
        linger(&window);
    }
    HANDLER.with(|h| h.borrow_mut().take());
    // SAFETY: our menu, no longer shown.
    unsafe { DestroyMenu(hmenu) };
    Some(())
}

fn key_down(vk: u16) -> bool {
    // SAFETY: a plain query.
    unsafe { GetKeyState(vk as i32) < 0 }
}

/// After a command: keep this process (and its messages) going while any window of ours is
/// up, such as the Properties dialog or a confirmation, or a command holds the host
/// reference (`HOST`), and a moment more in case one is about to start; at most
/// `LINGER_MOST`.
fn linger(window: &Window) {
    // Over what the shell itself holds once the host is set (`HOST_BASE`).
    let base = HOST_BASE.load(std::sync::atomic::Ordering::Acquire);
    let held = || HOST_REFS.load(std::sync::atomic::Ordering::Acquire) > base;
    const SETTLE: Duration = Duration::from_secs(2);
    const LINGER_MOST: Duration = Duration::from_secs(60 * 60);
    let start = Instant::now();
    let mut quiet_since = Instant::now();
    while start.elapsed() < LINGER_MOST {
        pump(Duration::from_millis(250));
        if any_window_up(window.0) || held() {
            quiet_since = Instant::now();
        } else if quiet_since.elapsed() >= SETTLE {
            return;
        }
    }
}

/// Dispatch this thread's messages for up to `wait`.
fn pump(wait: Duration) {
    // SAFETY: the usual message loop on this thread.
    unsafe {
        MsgWaitForMultipleObjects(0, std::ptr::null(), 0, wait.as_millis() as u32, QS_ALLINPUT);
        let mut msg: MSG = std::mem::zeroed();
        while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

/// Whether a visible top-level window of this process other than `ours` is up.
fn any_window_up(ours: HWND) -> bool {
    struct Look {
        ours: HWND,
        pid: u32,
        found: bool,
    }
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> BOOL {
        // SAFETY: `lp` is the `Look` below, alive for the EnumWindows call.
        let look = unsafe { &mut *(lp as *mut Look) };
        let mut pid = 0;
        // SAFETY: plain queries on a window handle EnumWindows gave.
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid == look.pid && hwnd != look.ours && unsafe { IsWindowVisible(hwnd) } != 0 {
            look.found = true;
            return 0;
        }
        1
    }
    let mut look = Look {
        ours,
        // SAFETY: a plain query.
        pid: unsafe { GetCurrentProcessId() },
        found: false,
    };
    // SAFETY: `each` reads `look` only during the call.
    unsafe { EnumWindows(Some(each), &mut look as *mut Look as LPARAM) };
    look.found
}

/// The process's host object for the shell (`SHSetInstanceExplorer`): a bare IUnknown
/// whose references are counted in `HOST_REFS`. A command that works on in a thread of its
/// own takes one (`SHGetInstanceExplorer`) and lets it go when done, so the helper waits.
#[repr(C)]
struct Host {
    vtbl: *const IUnknown_Vtbl,
}

// SAFETY: the object is immutable; its count is an atomic.
unsafe impl Sync for Host {}

static HOST: Host = Host { vtbl: &HOST_VTBL };
static HOST_REFS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
/// The references held just after the host was set, which commands' own come on top of.
static HOST_BASE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static HOST_VTBL: IUnknown_Vtbl = IUnknown_Vtbl {
    QueryInterface: host_query,
    AddRef: host_add_ref,
    Release: host_release,
};

unsafe extern "system" fn host_query(
    this: *mut c_void,
    iid: *const GUID,
    out: *mut *mut c_void,
) -> HRESULT {
    // SAFETY: COM hands valid pointers.
    unsafe {
        if *iid == IUnknown::IID {
            *out = this;
            host_add_ref(this);
            S_OK
        } else {
            *out = std::ptr::null_mut();
            E_NOINTERFACE
        }
    }
}

unsafe extern "system" fn host_add_ref(_: *mut c_void) -> u32 {
    HOST_REFS.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1
}

unsafe extern "system" fn host_release(_: *mut c_void) -> u32 {
    // Never under 0: an extension that lets go once too often must not wrap the count and
    // keep the helper for its whole `LINGER_MOST`.
    let was = HOST_REFS
        .try_update(
            std::sync::atomic::Ordering::AcqRel,
            std::sync::atomic::Ordering::Acquire,
            |n| Some(n.saturating_sub(1)),
        )
        .unwrap_or(0);
    was.saturating_sub(1)
}

/// The hidden window that owns the menu and gets its messages.
struct Window(HWND);

impl Window {
    fn new() -> Option<Window> {
        let class = oskit::wide("DizzySpellShellMenu");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(proc),
            lpszClassName: class.as_ptr(),
            ..unsafe { std::mem::zeroed() }
        };
        // SAFETY: a class with our procedure, then a hidden popup of it; registering twice
        // fails harmlessly.
        let hwnd = unsafe {
            RegisterClassW(&wc);
            CreateWindowExW(
                0,
                class.as_ptr(),
                class.as_ptr(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        (!hwnd.is_null()).then_some(Window(hwnd))
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: our window.
        unsafe { DestroyWindow(self.0) };
    }
}
