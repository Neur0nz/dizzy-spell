//! Pieces of the Windows API that more than one module uses.

use windows_sys::core::PWSTR;
use windows_sys::Win32::Foundation::{LocalFree, FILETIME};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SYSTEM_PARAMETERS_INFO_ACTION,
};

/// The cancelled-by-the-user HRESULT (`HRESULT_FROM_WIN32(ERROR_CANCELLED)`).
pub const CANCELLED: i32 = 0x8007_04C7_u32 as i32;
pub const ERROR_FILE_NOT_FOUND: u32 = 2;

/// The text of a string that Windows allocated for the caller, which is freed. `None` for null.
///
/// # Safety
/// `text` is null, or NUL-ended, allocated with `LocalAlloc` and not used again.
pub unsafe fn take_text(text: PWSTR) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: by the caller; read up to its terminating NUL and then freed once.
    unsafe {
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        Some(s)
    }
}

/// A setting of the system's that `SystemParametersInfoW` writes as one BOOL or UINT, such as
/// `SPI_GETCLIENTAREAANIMATION`.
pub fn parameter(which: SYSTEM_PARAMETERS_INFO_ACTION) -> Option<u32> {
    // As large as the largest structure any action writes, should `which` be of another kind.
    let mut value = [0u32; 256];
    // SAFETY: the call writes to the pointer given, which has room for what it asks for.
    let ok = unsafe { SystemParametersInfoW(which, 0, value.as_mut_ptr().cast(), 0) };
    (ok != 0).then_some(value[0])
}

/// Of this process, in units of 100 ns.
pub struct ProcessTimes {
    /// When it was made, counted from 1601.
    pub created: u64,
    /// Processor time so far, user and kernel, all threads.
    pub used: u64,
}

pub fn process_times() -> Option<ProcessTimes> {
    let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
    // SAFETY: GetCurrentProcess returns a pseudo-handle that needs no closing; the call writes
    // one FILETIME into each of the four, which live across the call.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut created,
            &mut exited,
            &mut kernel,
            &mut user,
        )
    };
    let ticks = |f: FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
    (ok != 0).then(|| ProcessTimes {
        created: ticks(created),
        used: ticks(kernel) + ticks(user),
    })
}

/// This user's SID and who owns a file or a pipe, from the Windows security API.
pub mod user {
    use std::fs::File;
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null_mut;
    use std::sync::OnceLock;

    use windows_sys::core::PWSTR;
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, GetSecurityInfo, SE_FILE_OBJECT, SE_KERNEL_OBJECT, SE_OBJECT_TYPE,
    };
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenUser, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
        TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    /// This user's SID as text, such as `S-1-5-21-…`.
    pub fn sid() -> Option<&'static str> {
        static SID: OnceLock<Option<String>> = OnceLock::new();
        SID.get_or_init(read).as_deref()
    }

    fn read() -> Option<String> {
        let mut token: HANDLE = null_mut();
        // SAFETY: the current process's pseudo-handle; `token` gets a handle, closed below.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return None;
        }
        let mut len = 0u32;
        // SAFETY: asks only for the size, with no buffer.
        unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len) };
        // In u64s, for TOKEN_USER's alignment.
        let mut buf = vec![0u64; (len as usize).div_ceil(8)];
        // SAFETY: `buf` holds at least `len` bytes.
        let read = unsafe {
            GetTokenInformation(token, TokenUser, buf.as_mut_ptr().cast(), len, &mut len)
        };
        // SAFETY: `token` is open and closed once.
        unsafe { CloseHandle(token) };
        if read == 0 {
            return None;
        }
        // SAFETY: on success `buf` starts with a TOKEN_USER whose SID points into `buf`.
        unsafe { text((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid) }
    }

    /// # Safety
    /// `sid` must point to a valid SID.
    unsafe fn text(sid: PSID) -> Option<String> {
        let mut text: PWSTR = null_mut();
        // SAFETY: by the caller, `sid` is valid; `text` gets a LocalAlloc'd string.
        unsafe {
            if ConvertSidToStringSidW(sid, &mut text) == 0 {
                return None;
            }
            super::take_text(text)
        }
    }

    /// Whether this user owns the pipe that `pipe` is open on.
    pub fn owns_pipe(pipe: &File) -> bool {
        let owner = owner(pipe, SE_KERNEL_OBJECT);
        owner.is_some() && owner.as_deref() == sid()
    }

    /// The SID of who owns the file or folder that `file` is open on, with `READ_CONTROL`.
    pub fn owner_of_file(file: &File) -> Option<String> {
        owner(file, SE_FILE_OBJECT)
    }

    fn owner(of: &File, kind: SE_OBJECT_TYPE) -> Option<String> {
        let mut owner: PSID = null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: an open handle; `owner` points into `sd`, which is freed below.
        let err = unsafe {
            GetSecurityInfo(
                of.as_raw_handle(),
                kind,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut sd,
            )
        };
        if err != 0 {
            return None;
        }
        // SAFETY: `owner` is the valid SID GetSecurityInfo returned.
        let owner = unsafe { text(owner) };
        // SAFETY: allocated by GetSecurityInfo, freed once.
        unsafe { LocalFree(sd) };
        owner
    }
}

/// Single values of the registry. A failure is Windows' error number.
pub mod reg {
    use oskit::wide;
    use windows_sys::Win32::System::Registry::{RegGetValueW, RegSetKeyValueW, HKEY};

    /// The bytes of the value `name` of `key`. `flags` are the types it may have (`RRF_...`).
    pub fn bytes(root: HKEY, key: &str, name: &str, flags: u32) -> Result<Vec<u8>, u32> {
        const ERROR_MORE_DATA: u32 = 234;
        let (key, name) = (wide(key), wide(name));
        let mut buf = vec![0u8; 512];
        loop {
            let mut len = buf.len() as u32;
            // SAFETY: NUL-ended strings, and `buf` holds `len` bytes, as the call is told.
            let e = unsafe {
                RegGetValueW(
                    root,
                    key.as_ptr(),
                    name.as_ptr(),
                    flags,
                    std::ptr::null_mut(),
                    buf.as_mut_ptr().cast(),
                    &mut len,
                )
            };
            match e {
                0 => {
                    buf.truncate(len as usize);
                    return Ok(buf);
                }
                // `len` is what it takes now, which may have grown by the next call.
                ERROR_MORE_DATA => buf.resize(buf.len().max(len as usize) * 2, 0),
                e => return Err(e),
            }
        }
    }

    /// The text of the value `name` of `key`.
    pub fn text(root: HKEY, key: &str, name: &str, flags: u32) -> Result<String, u32> {
        let bytes = bytes(root, key, name, flags)?;
        let units = bytes.as_chunks::<2>().0.iter();
        let units = units.map(|&u| u16::from_le_bytes(u));
        let text: Vec<u16> = units.take_while(|&u| u != 0).collect();
        Ok(String::from_utf16_lossy(&text))
    }

    /// Write `text` as the value `name` of `key`, of the type `kind` (`REG_SZ` or
    /// `REG_EXPAND_SZ`).
    pub fn set_text(root: HKEY, key: &str, name: &str, kind: u32, text: &str) -> Result<(), u32> {
        let (key, name, text) = (wide(key), wide(name), wide(text));
        // SAFETY: NUL-ended strings, the last of the length given, in bytes.
        let e = unsafe {
            RegSetKeyValueW(
                root,
                key.as_ptr(),
                name.as_ptr(),
                kind,
                text.as_ptr().cast(),
                size_of_val(&*text) as u32,
            )
        };
        match e {
            0 => Ok(()),
            e => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Registry::{
        RegDeleteKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
    };

    #[test]
    fn a_registry_text_of_any_length_reads_back() {
        const KEY: &str = r"Software\Dizzy Spell tests";
        let name = format!("text-{}", std::process::id());
        let read = || reg::text(HKEY_CURRENT_USER, KEY, &name, RRF_RT_REG_SZ);
        assert_eq!(read(), Err(ERROR_FILE_NOT_FOUND));
        for text in ["", "short é", &"long".repeat(5000)] {
            reg::set_text(HKEY_CURRENT_USER, KEY, &name, REG_SZ, text).unwrap();
            assert_eq!(read().as_deref(), Ok(text));
        }
        let (key, name) = (oskit::wide(KEY), oskit::wide(&name));
        // SAFETY: NUL-ended strings.
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
    }
}
