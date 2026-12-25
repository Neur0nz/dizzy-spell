//! The Windows calls that the app and its helper share.

use std::ffi::OsStr;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FileIdType, OpenFileById, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_DESCRIPTOR,
    FILE_ID_DESCRIPTOR_0, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};

/// How long either side waits for the other to begin.
pub const PATIENCE: std::time::Duration = std::time::Duration::from_secs(30);

/// Reading, and writing without the right to make another end of the pipe
/// (`FILE_CREATE_PIPE_INSTANCE`): what the app asks of the pipe, and all it is given.
pub const PIPE_ACCESS: u32 = 0x0012_019b;

pub fn pipe_path(name: &str) -> String {
    format!(r"\\.\pipe\{name}")
}

/// The drive with this number, as Windows names it: with a `\` at its end the root folder,
/// without one the drive itself.
pub fn volume_path(volume: &[u8; 16]) -> String {
    let [a, b, c, d, e, f, g, h, rest @ ..] = volume;
    let first = u32::from_le_bytes([*a, *b, *c, *d]);
    let (second, third) = (u16::from_le_bytes([*e, *f]), u16::from_le_bytes([*g, *h]));
    let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let (fourth, last) = (hex(&rest[..2]), hex(&rest[2..]));
    format!(r"\\?\Volume{{{first:08x}-{second:04x}-{third:04x}-{fourth}-{last}}}")
}

/// The number in a name that `volume_path` gives, whatever follows it.
pub fn volume_number(path: &str) -> Option<[u8; 16]> {
    let guid = path.strip_prefix(r"\\?\Volume{")?.split('}').next()?;
    let digits: String = guid.split('-').collect();
    if digits.len() != 32 || !digits.is_ascii() {
        return None;
    }
    let mut n = [0; 16];
    for (i, b) in n.iter_mut().enumerate() {
        *b = u8::from_str_radix(&digits[2 * i..2 * i + 2], 16).ok()?;
    }
    n[..4].reverse();
    n[4..6].reverse();
    n[6..8].reverse();
    Some(n)
}

/// A handle that a call gave, or why it gave none.
pub fn owned(h: HANDLE) -> io::Result<OwnedHandle> {
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: open, and this owns it: every caller hands over what a call just made for it.
    Ok(unsafe { OwnedHandle::from_raw_handle(h) })
}

/// Open what is at `path`, as itself and shared with everyone.
pub fn open(path: impl AsRef<OsStr>, access: u32, flags: u32) -> io::Result<OwnedHandle> {
    let path = oskit::wide(path);
    // SAFETY: `path` is NUL-terminated and outlives the call; the rest is plain numbers, and
    // null where that is allowed.
    owned(unsafe {
        CreateFileW(
            path.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            flags,
            std::ptr::null_mut(),
        )
    })
}

/// Open the folder that the reference `id` is of, on the drive that `on` is an open file of.
pub fn open_by_id(on: &OwnedHandle, id: u64, access: u32) -> io::Result<OwnedHandle> {
    let id = FILE_ID_DESCRIPTOR {
        dwSize: size_of::<FILE_ID_DESCRIPTOR>() as u32,
        Type: FileIdType,
        Anonymous: FILE_ID_DESCRIPTOR_0 { FileId: id as i64 },
    };
    // SAFETY: `on` is open, and the descriptor is of the kind it says; both outlive the call.
    owned(unsafe {
        OpenFileById(
            on.as_raw_handle(),
            &id,
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            FILE_FLAG_BACKUP_SEMANTICS,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_volume_has_one_name_and_one_number() {
        let name = r"\\?\Volume{0a1b2c3d-4e5f-6071-8293-a4b5c6d7e8f9}";
        let n = volume_number(&format!(r"{name}\")).unwrap();
        assert_eq!(n[..8], [0x3d, 0x2c, 0x1b, 0x0a, 0x5f, 0x4e, 0x71, 0x60]);
        assert_eq!(volume_path(&n), name);
        for bad in [
            r"C:\",
            r"\\?\Volume{0a1b2c3d}\",
            r"\\?\Volume{0a1b2c3d-4e5f-6071-8293-a4b5c6d7e8fx}\",
            r"\\?\Volume{éa1b2c3d-4e5f-6071-8293-a4b5c6d7e8f}\",
        ] {
            assert_eq!(volume_number(bad), None, "{bad}");
        }
    }
}
