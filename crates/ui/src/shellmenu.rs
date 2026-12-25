//! "More options": Explorer's own right-click menu for a file, with everything installed
//! programs add to it (7-Zip, VS Code, Send to, Give access to, ...), at the pointer.
//!
//! Those entries come from shell extensions: other programs' code, loaded into whatever
//! process asks for the menu. A broken one can hang or crash it, so the window never asks:
//! it starts its own executable again as a helper (`dizzy-spell --shell-menu <path>`) that
//! shows the menu, runs the chosen command, stays while any window that command opened in
//! it is up (the Properties dialog lives in the process that asked for it), and exits.
//!
//! The menu comes from `IShellItem::BindToHandler(BHID_SFUIObject, IID_IContextMenu)`, as
//! Explorer gets it; `IContextMenu2`/`3` draw the submenus that fill in as they open (Send
//! to, Open with).

use std::ffi::c_void;
use std::path::Path;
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
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_SHIFT};
use windows_sys::Win32::UI::Shell::SHSetInstanceExplorer;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow, DispatchMessageW,
    EnumWindows, GetCursorPos, GetWindowThreadProcessId, IsWindowVisible,
    MsgWaitForMultipleObjects, PeekMessageW, PostMessageW, RegisterClassW, SetForegroundWindow,
    TrackPopupMenuEx, TranslateMessage, MSG, PM_REMOVE, QS_ALLINPUT, SW_SHOWNORMAL, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR, WM_NULL,
    WNDCLASSW, WS_POPUP,
};

/// The helper's command-line switch.
pub const SWITCH: &str = "--shell-menu";

/// Show Explorer's menu for `path` from a helper process, at the pointer. Returns once the
/// helper started; what it does after is its own.
pub fn show(path: &Path) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let child = std::process::Command::new(exe)
        .arg(SWITCH)
        .arg(path)
        .spawn()
        .map_err(|e| format!("Could not open more options: {e}"))?;
    // The window is in front; let the helper's menu come in front of it.
    // SAFETY: a plain call with a process id.
    unsafe { windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(child.id()) };
    Ok(())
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

/// The helper: `dizzy-spell --shell-menu <path>`. Shows the menu at the pointer, runs the
/// command chosen, waits for the windows it opened in this process, and returns.
pub fn helper(path: &Path) {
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
    run(path);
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

fn run(path: &Path) -> Option<()> {
    let wide = oskit::wide(path);
    // SAFETY: a NUL-ended path, then an item's menu as Explorer asks for it.
    let menu: IContextMenu = unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        item.BindToHandler(None, &BHID_SFUIObject).ok()?
    };
    let window = Window::new()?;
    // SAFETY: a new, empty popup menu, destroyed below.
    let hmenu = unsafe { CreatePopupMenu() };
    if hmenu.is_null() {
        return None;
    }
    let shift = key_down(VK_SHIFT);
    let flags = CMF_NORMAL | if shift { CMF_EXTENDEDVERBS } else { 0 };
    // SAFETY: the menu fills our popup menu with ids FIRST..=LAST.
    let filled = unsafe { menu.QueryContextMenu(HMENU(hmenu), 0, FIRST, LAST, flags) };
    let chosen = if filled.is_ok() {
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
    } else {
        None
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
