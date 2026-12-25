//! The right-click menu's deeds on Windows, through the shell's own calls: the "Open with"
//! dialog, the properties window, a file on the clipboard, Windows Terminal, and the
//! Recycle Bin.

use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

use crate::win::CANCELLED;
use oskit::wide;
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_CANCELLED, ERROR_SHARING_VIOLATION,
};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::Shell::{
    SHFileOperationW, SHObjectProperties, SHOpenWithDialog, ShellExecuteExW, FOF_ALLOWUNDO,
    FOF_NOCONFIRMATION, FOF_SILENT, FOF_WANTNUKEWARNING, FO_DELETE, OAIF_ALLOW_REGISTRATION,
    OAIF_EXEC, OAIF_REGISTER_EXT, OPENASINFO, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC,
    SHELLEXECUTEINFOW, SHFILEOPSTRUCTW, SHOP_FILEPATH,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowThreadProcessId, SW_SHOWNORMAL,
};

pub fn open_with(path: &Path) -> Result<(), String> {
    crate::winshell::com();
    let file = wide(path);
    let info = OPENASINFO {
        pcszFile: file.as_ptr(),
        pcszClass: std::ptr::null(),
        oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_REGISTER_EXT | OAIF_EXEC,
    };
    // SAFETY: `info` and the string it points to outlive the call, which returns once the
    // dialog closes.
    let hr = unsafe { SHOpenWithDialog(std::ptr::null_mut(), &info) };
    if hr >= 0 || hr == CANCELLED {
        Ok(())
    } else {
        Err(format!("The Open with dialog failed ({hr:#010x})"))
    }
}

/// Start `path` with administrator rights: `Ok(false)` when the person said no to Windows'
/// question.
pub fn run_as_admin(path: &Path) -> Result<bool, String> {
    crate::winshell::com();
    let (file, verb) = (wide(path), wide("runas"));
    // As Explorer does. An app with no file has no folder.
    let folder = path.parent().filter(|f| f.is_absolute()).map(wide);
    // Without a window of ours in front, the question waits in the taskbar.
    // SAFETY: plain calls; the window may be gone by the second, which then leaves 0.
    let window = unsafe {
        let window = GetForegroundWindow();
        let mut process = 0;
        GetWindowThreadProcessId(window, &mut process);
        if process == GetCurrentProcessId() {
            window
        } else {
            std::ptr::null_mut()
        }
    };
    // SAFETY: plain data, for which all zeros is a value.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    // The call may not leave work to this thread's messages, and an error goes to the notice.
    info.fMask = SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI;
    info.hwnd = window;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpDirectory = folder.as_ref().map_or(std::ptr::null(), |f| f.as_ptr());
    info.nShow = SW_SHOWNORMAL;
    // SAFETY: every string that `info` points to outlives the call, and the error is read
    // before anything else is called.
    let (ok, e) = unsafe {
        let ok = ShellExecuteExW(&mut info);
        (ok, std::io::Error::last_os_error())
    };
    match ok {
        0 if e.raw_os_error() == Some(ERROR_CANCELLED as i32) => Ok(false),
        0 => Err(e.to_string()),
        _ => Ok(true),
    }
}

pub fn properties(path: &Path) -> Result<(), String> {
    crate::winshell::com();
    let file = wide(path);
    // SAFETY: a NUL-ended path; the shell shows the window on a thread of its own.
    let ok = unsafe {
        SHObjectProperties(
            std::ptr::null_mut(),
            SHOP_FILEPATH as u32,
            file.as_ptr(),
            std::ptr::null(),
        )
    };
    if ok != 0 {
        Ok(())
    } else {
        Err("Windows could not show its properties".into())
    }
}

pub fn copy_file(path: &Path) -> Result<(), String> {
    let s = path.to_string_lossy();
    let _open = clipboard_win::Clipboard::new_attempts(10)
        .map_err(|e| format!("The clipboard is busy: {e}"))?;
    clipboard_win::raw::set_file_list_with(&[s.as_ref()], clipboard_win::options::DoClear)
        .map_err(|e| format!("Could not copy: {e}"))
}

/// Windows Terminal in the folder, as Explorer's "Open in Terminal" does; where it is not
/// installed, Command Prompt in its own window.
pub fn terminal(dir: &Path) -> Result<(), String> {
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    // The folder goes as the working directory, never on wt's command line: wt splits its
    // command line at every `;`, quoted or not, so a folder named `x; cmd` would run a
    // command of its own.
    if Command::new("wt.exe")
        .args(["-d", "."])
        .current_dir(dir)
        .spawn()
        .is_ok()
    {
        return Ok(());
    }
    Command::new("cmd.exe")
        .current_dir(dir)
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not start a terminal: {e}"))
}

/// Run `command` in a console of its own, by Command Prompt, and leave that open. Windows 11 shows
/// it in the terminal that is set as the default. (wt.exe would split the command at every `;`.)
pub fn run_command(command: &str, dir: &Path) -> Result<(), String> {
    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
    Command::new("cmd.exe")
        // With `/s` cmd takes the outer quotes off and leaves the command as it was typed.
        .raw_arg(format!("/s /k \"{command}\""))
        .current_dir(dir)
        .creation_flags(CREATE_NEW_CONSOLE)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not start a terminal: {e}"))
}

/// `path` into the Recycle Bin through `SHFileOperation`: slow (it starts the shell's whole copy
/// engine, and goes through every file of a folder), but it asks for administrator rights where
/// they are needed. Where there is no bin it asks before deleting for good
/// (`FOF_WANTNUKEWARNING`).
pub fn trash(path: &Path) -> Result<(), String> {
    // One name, and an empty one at the end.
    let mut from = wide(path);
    from.push(0);
    let mut op = SHFILEOPSTRUCTW {
        hwnd: std::ptr::null_mut(),
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        pTo: std::ptr::null(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING | FOF_SILENT) as _,
        fAnyOperationsAborted: 0,
        hNameMappings: std::ptr::null_mut(),
        lpszProgressTitle: std::ptr::null(),
    };
    // SAFETY: `from` is a double-NUL-ended list of paths and outlives the call.
    let r = unsafe { SHFileOperationW(&mut op) };
    /// `DE_ACCESSDENIEDSRC`, for a folder in which something is open too.
    const DENIED: i32 = 0x78;
    if r == DENIED || r == ERROR_ACCESS_DENIED as i32 || r == ERROR_SHARING_VIOLATION as i32 {
        Err("a program has it open, or something in it, or you may not delete it".into())
    } else if r != 0 {
        Err(format!(
            "Windows could not move it to the Recycle Bin (error {r:#x})"
        ))
    } else if op.fAnyOperationsAborted != 0 {
        Err("it was not moved to the Recycle Bin".into())
    } else {
        Ok(())
    }
}
