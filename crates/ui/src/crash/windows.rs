//! Crashes that are no panic, as Windows reports them: the program's unhandled-exception
//! filter, which writes each to the crash log.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::Diagnostics::Debug::{
    SetUnhandledExceptionFilter, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    LPTOP_LEVEL_EXCEPTION_FILTER,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleFileNameW, GetModuleHandleExW, GetModuleHandleW,
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, GetThreadDescription,
};

/// The filter that was there before ours, which ours hands each crash on to.
static EARLIER: OnceLock<LPTOP_LEVEL_EXCEPTION_FILTER> = OnceLock::new();
/// The thread inside `filter` now, or 0. Writing the log allocates and writes a file in a
/// process that just faulted, and may fault again: that crash comes back to the filter on
/// the same thread, which must then not try again.
static INSIDE: AtomicU32 = AtomicU32::new(0);

pub fn install() {
    // SAFETY: `filter` has the signature Windows calls, and stays for the program's life.
    let earlier = unsafe { SetUnhandledExceptionFilter(Some(filter)) };
    let _ = EARLIER.set(earlier);
}

/// Where the exe was loaded: its module handle is its base address.
pub fn exe_base() -> usize {
    // SAFETY: a null name asks for the exe's own handle, which needs no release.
    unsafe { GetModuleHandleW(std::ptr::null()) as usize }
}

/// The module (DLL or exe) `addr` is in: its path and its base address.
fn module_of(addr: *const core::ffi::c_void) -> Option<(String, usize)> {
    let mut module: HMODULE = std::ptr::null_mut();
    let mut buf = [0u16; 260];
    // SAFETY: with FROM_ADDRESS the name argument is read as an address, and with
    // UNCHANGED_REFCOUNT nothing needs releasing; `buf` is as long as we say.
    let len = unsafe {
        if GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
            addr.cast(),
            &mut module,
        ) == 0
        {
            return None;
        }
        GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32)
    };
    Some((
        String::from_utf16_lossy(&buf[..len as usize]),
        module as usize,
    ))
}

/// The calling thread's name as Windows knows it (the standard library gives it a named
/// thread's name), or `None` for a thread nobody named. Asked of Windows rather than of
/// `std::thread::current`, which panics once the thread's own data is gone, as it is when a
/// DLL faults while the thread ends; a panic here would abort.
fn thread_name() -> Option<String> {
    let mut name: windows_sys::core::PWSTR = std::ptr::null_mut();
    // SAFETY: on success Windows hands a string it allocated with `LocalAlloc`.
    let name = unsafe {
        if GetThreadDescription(GetCurrentThread(), &mut name) < 0 {
            return None;
        }
        crate::win::take_text(name)
    };
    name.filter(|n| !n.is_empty())
}

/// A crash nothing handled: into the log, then on to the filter before ours, or to
/// Windows' own handling (which ends the program and may tell Windows Error Reporting).
unsafe extern "system" fn filter(info: *const EXCEPTION_POINTERS) -> i32 {
    // SAFETY: GetCurrentThreadId has no preconditions.
    let me = unsafe { GetCurrentThreadId() };
    if INSIDE.load(Ordering::Acquire) == me {
        // A crash while writing about the last one.
        return EXCEPTION_CONTINUE_SEARCH;
    }
    // Another thread's crash at the same moment is only handed on, not written.
    if INSIDE
        .compare_exchange(0, me, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        // A panic in here must not unwind into Windows (it would abort before the
        // earlier filter ran); the hook has logged it.
        // SAFETY: Windows hands a valid record for the exception being raised.
        let _ = std::panic::catch_unwind(|| unsafe { record(info) });
        INSIDE.store(0, Ordering::Release);
    }
    match EARLIER.get().copied().flatten() {
        // SAFETY: the filter that was installed before ours, called as Windows would.
        Some(earlier) => unsafe { earlier(info) },
        None => EXCEPTION_CONTINUE_SEARCH,
    }
}

/// The crash `info` into the log, and the next start told; one in a graphics module on the
/// window's thread, on one that starts the graphics card, or on one nobody named (the
/// driver's own), switches to software. Another named one is the program's own worker: the
/// shell's thumbnail handlers it calls load Direct3D and the driver too, and their crash says
/// nothing of how the window draws.
///
/// SAFETY: `info` is the pointer Windows handed the filter.
unsafe fn record(info: *const EXCEPTION_POINTERS) {
    // SAFETY: Windows hands a valid record for the exception being raised.
    let (code, addr) = unsafe {
        let rec = &*(*info).ExceptionRecord;
        (rec.ExceptionCode as u32, rec.ExceptionAddress)
    };
    let (module, offset) = match module_of(addr) {
        Some((path, base)) => (path, format!("+{:#x}", addr as usize - base)),
        None => ("an unknown module".into(), String::new()),
    };
    let name = module.rsplit(['\\', '/']).next().unwrap_or(&module);
    let window = super::on_window_thread();
    let thread = thread_name();
    let graphical =
        super::graphics_module(name) && (window || super::starts_graphics(thread.as_deref()));
    let thread = match (window, thread) {
        (true, Some(t)) => format!("{t} (the window's)"),
        (true, None) => "the window's".into(),
        (false, Some(t)) => t,
        (false, None) => "unnamed".into(),
    };
    let mut entry = super::header("crash");
    entry.push_str(&format!(
        "thread: {thread}\nexception: {code:#010x} at {addr:p} in {module}{offset}\n\n",
    ));
    super::write_log(&entry);
    super::mark(
        &format!("exception {code:#010x} in {name}{offset}"),
        graphical.then_some("a crash in the graphics driver"),
    );
}
