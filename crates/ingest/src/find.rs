//! Listing a folder on Windows with a handle of our own: on a share with large buffers, and
//! on a local disk opened by its name in its parent's open folder.
//!
//! `std::fs::read_dir` calls `FindFirstFileExW` with no flags, so the SMB redirector asks the
//! server for one 4 KB buffer of names at a time: about 28 entries a round trip. A folder of
//! 2,000 photos then takes some 70 round trips. The redirector asks for as much as the caller's
//! buffer holds (MS-SMB2 3.2.4.17: OutputBufferLength "is set to the maximum output buffer
//! that the calling application will accept"), and `FIND_FIRST_EX_LARGE_FETCH` only raises
//! that to 64 KB, about 500 entries. So folders on a share are listed here with
//! `GetFileInformationByHandleEx(FileFullDirectoryInfo)` on a handle of our own, into a buffer
//! that starts at 64 KB and grows to `Tuning::max_buffer` (1 MiB, about 8,000 entries) for a folder
//! that fills it: most folders then take one query of entries and one that finds no more,
//! and up to 256 listings in flight hold 64 KB each unless their folders are large. A server
//! that refuses the larger buffer (an old one capped at 64 KB) is asked for 64 KB again for
//! the rest of that folder. An answer that does not parse fails the listing whole, as a
//! broken-off one does, rather than ending it early. No count
//! of entries is asked first: SMB has no such request, and a buffer larger than the answer
//! costs nothing on the wire. Locally none of this gains anything (Raymond Chen, The Old New
//! Thing, 2013-10-24). The listing reads what std's does: `FindExInfoBasic` is
//! `FileFullDirectoryInformation` (no 8.3 names; the reparse tag in `EaSize`), each entry's
//! metadata from it, links not followed.
//!
//! On a local disk what a listing costs is mostly opening the folder: `FindFirstFileExW`
//! takes the whole path, which the kernel parses and looks up a component at a time, and
//! then asks for the first entries in a query of its own. A folder the walk goes into is
//! opened here instead by its name in its parent's folder, through the handle its parent was
//! listed with (`read_dir_in`, `NtCreateFile` with that handle as `RootDirectory`), as a
//! minimal walker does (`examples/floorwalk.rs`, `nt-rel`). On C: (4.2M entries, 8 threads,
//! 2026-12-13) that walker took 7.1 s against 7.8 s for one that opens each folder by its
//! path with `FindFirstFileExW`.

use crate::list::{EntryMeta, ListEntry};
use crate::path::system_time;
use crate::tuning::tuning;
use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::sync::Arc;
use std::time::SystemTime;
use windows_sys::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows_sys::Wdk::Storage::FileSystem::{
    NtCreateFile, FILE_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_FOR_BACKUP_INTENT,
    FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, RtlNtStatusToDosError, ERROR_DIRECTORY, ERROR_FILE_NOT_FOUND,
    ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, FILETIME, HANDLE, INVALID_HANDLE_VALUE,
    UNICODE_STRING,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FileBasicInfo, FileFullDirectoryInfo, FileIdBothDirectoryInfo, FindClose,
    FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW, GetFileInformationByHandleEx,
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FULL_DIR_INFO, FILE_ID_BOTH_DIR_INFO, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    SYNCHRONIZE, WIN32_FIND_DATAW,
};
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

/// The first query's buffer, in bytes: what `FIND_FIRST_EX_LARGE_FETCH` asks for.
const FIRST_BUFFER: usize = 64 * 1024;

thread_local! {
    /// The buffer of this thread's last listing, `FIRST_BUFFER` long, for its next one:
    /// making and zeroing 64 KiB for every folder cost about 3 us a folder (docs/perf/floors.md).
    static SPARE: std::cell::Cell<Vec<u64>> = const { std::cell::Cell::new(Vec::new()) };
}

/// The most a query asks for whatever `Tuning::max_buffer` says: past what any server takes, and
/// well within the `u32` the call takes.
const CEILING: usize = 16 * 1024 * 1024;

/// The bytes a query asks for: `FIRST_BUFFER`, or `max` when `big`, within bounds and a
/// multiple of 8, so that it fits the `Vec<u64>` that holds it.
fn query_bytes(big: bool, max: usize) -> usize {
    if big {
        max.clamp(FIRST_BUFFER, CEILING) / 8 * 8
    } else {
        FIRST_BUFFER
    }
}

/// An open folder: the listing's handle, which the folders listed in it are opened from
/// (`read_dir_in`) while any of them waits to be listed. Closed with its last reference.
#[derive(Debug)]
pub(crate) struct Dir(HANDLE);

// SAFETY: a handle is a number the kernel looks up; any thread may use it or close it, and
// nothing here changes the open file's state (each query is made by the one listing).
unsafe impl Send for Dir {}
// SAFETY: as above: shared, it is only named as the folder to open a child folder from.
unsafe impl Sync for Dir {}

impl Drop for Dir {
    fn drop(&mut self) {
        // SAFETY: a handle this owns, closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// The entries of `dir`, without `.` and `..`. Fails as `fs::read_dir` does: at once if the
/// folder cannot be opened, or with an entry's error if the listing breaks off.
pub(crate) fn read_dir(dir: &Path) -> io::Result<ReadDir> {
    let path = oskit::wide(verbatim(dir));
    // SAFETY: `path` is NUL-terminated and outlives the call.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            // CreateFileW asks for FILE_READ_ATTRIBUTES on its own; named here because
            // `is_file` needs it.
            FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        // SAFETY: no other call in between.
        return Err(io::Error::from_raw_os_error(
            unsafe { GetLastError() } as i32
        ));
    }
    Ok(ReadDir::of(Dir(handle), dir))
}

/// `read_dir` of the folder `name` in the open folder `parent`, whose path `dir` is: opened by
/// that name alone, as `FindFirstFileExW` opens one by its path (the same access, sharing and
/// options), so it fails where that would. A link is opened as itself, never followed; the
/// walk goes into none.
pub(crate) fn read_dir_in(parent: &Dir, name: &std::ffi::OsStr, dir: &Path) -> io::Result<ReadDir> {
    let name: Vec<u16> = name.encode_wide().collect();
    let bytes = name.len() * 2;
    if bytes == 0 || bytes > usize::from(u16::MAX) {
        return Err(io::Error::from(io::ErrorKind::InvalidInput));
    }
    let us = UNICODE_STRING {
        Length: bytes as u16,
        MaximumLength: bytes as u16,
        Buffer: name.as_ptr().cast_mut(),
    };
    let oa = OBJECT_ATTRIBUTES {
        Length: std::mem::size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.0,
        ObjectName: &us,
        // OBJ_CASE_INSENSITIVE, as Win32 opens by path.
        Attributes: 0x40,
        SecurityDescriptor: std::ptr::null(),
        SecurityQualityOfService: std::ptr::null(),
    };
    let mut h: HANDLE = std::ptr::null_mut();
    // SAFETY: plain data, for which all zeros is a value.
    let mut io: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
    // SAFETY: `oa` and the name it points to outlive the call; `parent` is open.
    let status = unsafe {
        NtCreateFile(
            &mut h,
            FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            &oa,
            &mut io,
            std::ptr::null(),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            FILE_OPEN,
            FILE_DIRECTORY_FILE
                | FILE_SYNCHRONOUS_IO_NONALERT
                | FILE_OPEN_FOR_BACKUP_INTENT
                | FILE_OPEN_REPARSE_POINT,
            std::ptr::null(),
            0,
        )
    };
    if status < 0 {
        // SAFETY: a plain conversion of a status code.
        let code = unsafe { RtlNtStatusToDosError(status) };
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    Ok(ReadDir::of(Dir(h), dir))
}

/// What a listing of its folder says of the entry at `path`, without the rest of the folder.
pub(crate) fn one(path: &Path) -> io::Result<FindMeta> {
    let path = oskit::wide(verbatim(path));
    // SAFETY: plain data, for which all zeros is a value.
    let mut d: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    // SAFETY: `path` is NUL-terminated and outlives the call, and `d` is what `FindExInfoBasic`
    // fills.
    let h = unsafe {
        FindFirstFileExW(
            path.as_ptr(),
            FindExInfoBasic,
            (&raw mut d).cast(),
            FindExSearchNameMatch,
            std::ptr::null(),
            0,
        )
    };
    if h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a search handle from the call above, closed once.
    unsafe { FindClose(h) };
    let both = |high: u32, low: u32| u64::from(high) << 32 | u64::from(low);
    let t = |t: FILETIME| both(t.dwHighDateTime, t.dwLowDateTime);
    Ok(FindMeta::from_parts(
        d.dwFileAttributes,
        d.dwReserved0,
        both(d.nFileSizeHigh, d.nFileSizeLow),
        t(d.ftCreationTime),
        t(d.ftLastAccessTime),
        t(d.ftLastWriteTime),
    ))
}

/// A path past what Windows takes as it is (std's threshold, 248 characters) in its
/// verbatim form, `\\?\UNC\server\share\x` for a share, as std makes it; shorter ones as
/// they are, so that both list the same folder.
fn verbatim(p: &Path) -> OsString {
    let w: Vec<u16> = p.as_os_str().encode_wide().collect();
    let bs = u16::from(b'\\');
    let q = |c: u8| w.get(2) == Some(&u16::from(c));
    if w.len() >= 248 && w.get(1) == Some(&u16::from(b':')) && q(b'\\') {
        let mut out: Vec<u16> = r"\\?\".encode_utf16().collect();
        out.extend_from_slice(&w);
        return OsString::from_wide(&out);
    }
    if w.len() < 248 || !w.starts_with(&[bs, bs]) || q(b'?') || q(b'.') {
        return p.as_os_str().to_owned();
    }
    let mut out: Vec<u16> = r"\\?\UNC\".encode_utf16().collect();
    out.extend_from_slice(&w[2..]);
    OsString::from_wide(&out)
}

pub(crate) struct ReadDir {
    /// Shared with the folders listed in it that wait to be listed (`ReadDir::dir`).
    handle: Option<Arc<Dir>>,
    /// The last query's answer, 8-byte aligned as the entries are, in its first `len` words.
    /// Kept at the largest size the folder needed, so going back to `FIRST_BUFFER` only asks
    /// for less of it.
    buf: Vec<u64>,
    /// The words of `buf` the last query was given.
    len: usize,
    /// Where the next entry in `buf` starts, in bytes; `None` when `buf` is used up.
    at: Option<usize>,
    /// Whether the next query asks for `Tuning::max_buffer`: the last one filled most of its buffer,
    /// so the folder holds more than it took.
    big: bool,
    /// Whether the server refused a query larger than `FIRST_BUFFER`: the rest of the folder
    /// is asked for in `FIRST_BUFFER`s.
    capped: bool,
    /// Whether no query was made yet.
    first: bool,
    /// Whether each entry comes with its file's number (`with_ids`).
    ids: bool,
    /// The folder's path, shared by its entries (`Entry::path`).
    dir: Arc<Path>,
}

impl Drop for ReadDir {
    fn drop(&mut self) {
        self.close();
    }
}

impl ReadDir {
    fn of(handle: Dir, dir: &Path) -> ReadDir {
        ReadDir {
            handle: Some(Arc::new(handle)),
            buf: Vec::new(),
            len: 0,
            at: None,
            big: false,
            capped: false,
            first: true,
            ids: false,
            dir: Arc::from(dir),
        }
    }

    /// Ask for each file's number too, for the measure, which counts a file with two names
    /// once. A file system that has none is listed without.
    pub(crate) fn with_ids(mut self) -> ReadDir {
        self.ids = true;
        self
    }

    /// The open folder, to open the folders in it from (`read_dir_in`); `None` once the
    /// listing ended.
    pub(crate) fn dir(&self) -> Option<Arc<Dir>> {
        self.handle.clone()
    }

    /// Let go of the handle: closed here unless a folder listed in it still holds it. The
    /// buffer goes back to this thread's spare, for its next listing.
    fn close(&mut self) {
        self.handle = None;
        if !self.buf.is_empty() && self.buf.len() * 8 <= FIRST_BUFFER {
            SPARE.set(std::mem::take(&mut self.buf));
        }
    }

    /// The next buffer of entries into `buf`: `Ok(false)` at the end of the folder.
    fn query(&mut self, h: HANDLE) -> io::Result<bool> {
        let bytes = query_bytes(self.big && !self.capped, tuning().max_buffer);
        if self.buf.is_empty() {
            self.buf = SPARE.take();
        }
        if self.buf.len() * 8 < bytes {
            self.buf = vec![0u64; bytes / 8];
        }
        self.len = bytes / 8;
        // A call that succeeds without writing an entry leaves a zero name length here, which
        // `entry` refuses, rather than the last answer's entries read again.
        self.buf[..HEADER / 8].fill(0);
        // SAFETY: `buf` holds at least `bytes` bytes (a multiple of 8, at most `CEILING`),
        // aligned for FILE_FULL_DIR_INFO; `h` is open.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                h,
                if self.ids {
                    FileIdBothDirectoryInfo
                } else {
                    FileFullDirectoryInfo
                },
                self.buf.as_mut_ptr().cast(),
                bytes as u32,
            )
        };
        let first = std::mem::replace(&mut self.first, false);
        if ok == 0 {
            // SAFETY: no other call in between.
            let code = unsafe { GetLastError() };
            return match code {
                ERROR_NO_MORE_FILES => Ok(false),
                // No entry at all: an empty folder with no `.` (the root of some shares).
                ERROR_FILE_NOT_FOUND if first => Ok(false),
                // A file opens too with backup semantics; FindFirstFileExW, and so std, says
                // this of a path that is not a folder.
                ERROR_INVALID_PARAMETER if first && is_file(h) => {
                    Err(io::Error::from_raw_os_error(ERROR_DIRECTORY as i32))
                }
                // Not known to every file system: go on without the numbers.
                _ if first && self.ids => {
                    self.ids = false;
                    self.first = true;
                    self.query(h)
                }
                // A server that takes no more than 64 KB a transaction (SMB 2.0.2 may) refuses
                // the larger buffer: ask again, and for the rest of the folder, in 64 KB.
                ERROR_INVALID_PARAMETER if bytes > FIRST_BUFFER => {
                    self.capped = true;
                    self.query(h)
                }
                _ => Err(io::Error::from_raw_os_error(code as i32)),
            };
        }
        // An answer within one long name of the end of the buffer was cut by the buffer: ask
        // for the most next time. One that left more room most likely ended the folder, and
        // the query that finds no more needs no large buffer. Walking the answer here also
        // checks all of it before any entry is handed out.
        self.big = used(&self.buf[..self.len], self.ids)? + BIGGEST_ENTRY > bytes;
        self.at = Some(0);
        Ok(true)
    }
}

/// Whether the open `h` is not a folder; `false` when that cannot be read.
fn is_file(h: HANDLE) -> bool {
    // SAFETY: plain data, for which all zeros is a value.
    let mut info: FILE_BASIC_INFO = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is a FILE_BASIC_INFO of the size given; `h` is open.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            h,
            FileBasicInfo,
            (&raw mut info).cast(),
            std::mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    };
    ok != 0 && info.FileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0
}

/// The most bytes one entry takes: its fixed part and a name of 255 UTF-16 units, aligned.
const BIGGEST_ENTRY: usize = std::mem::size_of::<FILE_ID_BOTH_DIR_INFO>() + 2 * 255 + 8;

/// The bytes of `buf` that the last query filled: up to the end of its last entry.
fn used(buf: &[u64], ids: bool) -> io::Result<usize> {
    let mut at = 0;
    loop {
        let (e, _, _, next) = entry(buf, at, ids)?;
        match next {
            Some(n) => at = n,
            None => return Ok(at + name_at(ids) + e.FileNameLength as usize),
        }
    }
}

/// Where an entry's name starts, after its fixed part.
const fn name_at(ids: bool) -> usize {
    if ids {
        std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName)
    } else {
        std::mem::offset_of!(FILE_FULL_DIR_INFO, FileName)
    }
}

/// An entry with its file's number begins as one without does.
const _: () = assert!(
    std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, EaSize)
        == std::mem::offset_of!(FILE_FULL_DIR_INFO, EaSize)
        && std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, AllocationSize)
            == std::mem::offset_of!(FILE_FULL_DIR_INFO, AllocationSize)
);

/// An entry's fixed part, its file's number (0 without), its name and where the next starts.
type Parsed<'a> = (FILE_FULL_DIR_INFO, u64, &'a [u16], Option<usize>);

/// The bytes read of each entry: its fixed part and the first unit of its name, padded.
const HEADER: usize = std::mem::size_of::<FILE_FULL_DIR_INFO>();

/// The entry at byte `at` of `buf`, listed with file numbers if `ids`. An entry that
/// does not fit `buf`, or a name that is empty or longer than Windows allows, is the answer
/// broken: `InvalidData`.
fn entry(buf: &[u64], at: usize, ids: bool) -> io::Result<Parsed<'_>> {
    let bad = |what: &str| {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("a malformed folder listing: {what} at byte {at}"),
        ))
    };
    let bytes = buf.len() * 8;
    if !at.is_multiple_of(8) || at.checked_add(HEADER).is_none_or(|end| end > bytes) {
        return bad("an entry out of the buffer");
    }
    // SAFETY: in bounds and 8-byte aligned (checked above); read by value, so no reference
    // outlives `buf`.
    let e = unsafe {
        buf.as_ptr()
            .cast::<u8>()
            .add(at)
            .cast::<FILE_FULL_DIR_INFO>()
            .read()
    };
    let name_bytes = e.FileNameLength as usize;
    if name_bytes == 0 || name_bytes > 2 * 255 || !name_bytes.is_multiple_of(2) {
        return bad("a name length out of range");
    }
    let end = at + name_at(ids) + name_bytes;
    if end > bytes {
        return bad("a name out of the buffer");
    }
    let next = match e.NextEntryOffset as usize {
        0 => None,
        n if at.saturating_add(n) < end => return bad("an entry over the next one"),
        n => Some(at + n),
    };
    // SAFETY: in bounds (checked above); u16 alignment holds at an 8-aligned entry's name.
    let name = unsafe {
        std::slice::from_raw_parts(
            buf.as_ptr()
                .cast::<u8>()
                .add(at + name_at(ids))
                .cast::<u16>(),
            name_bytes / 2,
        )
    };
    let id = if ids {
        // Before the name, so in bounds, and 8-byte aligned.
        buf[(at + std::mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileId)) / 8]
    } else {
        0
    };
    Ok((e, id, name, next))
}

impl Iterator for ReadDir {
    type Item = io::Result<Entry>;

    fn next(&mut self) -> Option<io::Result<Entry>> {
        loop {
            let at = match self.at {
                Some(at) => at,
                None => {
                    let h = self.handle.as_ref()?.0;
                    match self.query(h) {
                        Ok(true) => 0,
                        Ok(false) => {
                            self.close();
                            return None;
                        }
                        Err(e) => {
                            self.close();
                            return Some(Err(e));
                        }
                    }
                }
            };
            let (e, id, name, next) = match entry(&self.buf[..self.len], at, self.ids) {
                Ok(x) => x,
                Err(e) => {
                    self.at = None;
                    self.close();
                    return Some(Err(e));
                }
            };
            self.at = next;
            let dot = u16::from(b'.');
            if name == [dot] || name == [dot, dot] {
                continue;
            }
            return Some(Ok(Entry {
                name: OsString::from_wide(name),
                dir: self.dir.clone(),
                meta: FindMeta {
                    id,
                    ..FindMeta::of(&e)
                },
            }));
        }
    }
}

pub(crate) struct Entry {
    name: OsString,
    dir: Arc<Path>,
    meta: FindMeta,
}

impl Entry {
    /// An entry of `dir` that was not read here (`smb`).
    pub fn read_elsewhere(dir: &Arc<Path>, name: OsString, meta: FindMeta) -> Entry {
        Entry {
            name,
            dir: dir.clone(),
            meta,
        }
    }
}

impl ListEntry for Entry {
    type Meta = FindMeta;
    fn file_name(&self) -> OsString {
        self.name.clone()
    }
    fn path(&self) -> std::path::PathBuf {
        self.dir.join(&self.name)
    }
    fn metadata(&self) -> io::Result<FindMeta> {
        #[cfg(test)]
        crate::net::fault(&self.path())?;
        Ok(self.meta)
    }
}

/// What std's `DirEntry::metadata` reads from the same find data on Windows.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FindMeta {
    attributes: u32,
    reparse_tag: u32,
    len: u64,
    created: u64,
    accessed: u64,
    modified: u64,
    allocated: u64,
    /// 0 where it was not asked for or is not known.
    id: u64,
}

impl FindMeta {
    /// From the fields of a FileFullDirectoryInformation entry read elsewhere (`smb`): the
    /// times in 100 ns intervals since 1601, the reparse tag as `EaSize` holds it.
    pub(crate) fn from_parts(
        attributes: u32,
        reparse_tag: u32,
        len: u64,
        created: u64,
        accessed: u64,
        modified: u64,
    ) -> FindMeta {
        FindMeta {
            attributes,
            reparse_tag: if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                reparse_tag
            } else {
                0
            },
            len,
            created,
            accessed,
            modified,
            allocated: len,
            id: 0,
        }
    }

    fn of(d: &FILE_FULL_DIR_INFO) -> FindMeta {
        // The bits as they are, as std reads a FILETIME and a file size.
        let t = |f: i64| f as u64;
        FindMeta {
            attributes: d.FileAttributes,
            // `EaSize` holds the reparse tag when the entry is a reparse point (MS-FSCC
            // 2.4.14), as `dwReserved0` does in std's find data.
            reparse_tag: if d.FileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                d.EaSize
            } else {
                0
            },
            len: d.EndOfFile as u64,
            created: t(d.CreationTime),
            accessed: t(d.LastAccessTime),
            modified: t(d.LastWriteTime),
            allocated: d.AllocationSize as u64,
            id: 0,
        }
    }
}

impl EntryMeta for FindMeta {
    /// As std: a reparse point whose tag is a name surrogate (a symbolic link or a junction) is
    /// a link, and a link is not a folder.
    fn is_dir(&self) -> bool {
        !self.is_symlink() && self.attributes & FILE_ATTRIBUTE_DIRECTORY != 0
    }
    fn is_symlink(&self) -> bool {
        const NAME_SURROGATE: u32 = 0x2000_0000;
        self.attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0
            && self.reparse_tag & NAME_SURROGATE != 0
    }
    fn len(&self) -> u64 {
        self.len
    }
    fn modified(&self) -> io::Result<SystemTime> {
        Ok(system_time(self.modified))
    }
    fn created(&self) -> io::Result<SystemTime> {
        Ok(system_time(self.created))
    }
    fn accessed(&self) -> io::Result<SystemTime> {
        Ok(system_time(self.accessed))
    }
    fn owner(&self) -> u32 {
        index_core::Attrs::UNKNOWN_OWNER
    }
    fn flags(&self, _: &[u8]) -> u8 {
        crate::list::flags_of_attributes(self.attributes)
    }
    fn attributes(&self) -> u32 {
        self.attributes
    }
    fn allocated(&self) -> u64 {
        self.allocated
    }
    /// Within the one drive that is measured. Whether it has another name is not said.
    fn linked(&self) -> Option<(u64, u64)> {
        (self.id != 0).then_some((0, self.id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::list::meta_of;
    use index_core::AttrSet;

    /// The large-buffer listing reads the same entries and metadata as std's.
    #[test]
    fn lists_as_std_does() {
        let d = testkit::TempDir::new();
        std::fs::write(d.path().join("a.txt"), b"abc").unwrap();
        std::fs::create_dir(d.path().join("sub")).unwrap();
        let ro = d.path().join("ro");
        std::fs::write(&ro, vec![7u8; 70_000]).unwrap();
        let mut p = std::fs::metadata(&ro).unwrap().permissions();
        p.set_readonly(true);
        std::fs::set_permissions(&ro, p).unwrap();
        for i in 0..300 {
            std::fs::write(
                d.path().join(format!("many-{i:04}-{}", "x".repeat(60))),
                b"",
            )
            .unwrap();
        }
        let all = AttrSet::CREATED
            .union(AttrSet::ACCESSED)
            .union(AttrSet::FLAGS);
        let mut ours: Vec<_> = read_dir(d.path())
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                let n = e.file_name();
                let m = meta_of(&e.metadata().unwrap(), n.as_encoded_bytes(), all);
                (n, m, e.path())
            })
            .collect();
        let mut std: Vec<_> = std::fs::read_dir(d.path())
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                let n = e.file_name();
                let m = meta_of(&e.metadata().unwrap(), n.as_encoded_bytes(), all);
                (n, m, e.path())
            })
            .collect();
        ours.sort_by(|a, b| a.0.cmp(&b.0));
        std.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(ours.len(), 303);
        assert_eq!(ours, std);
        let mut p = std::fs::metadata(&ro).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        p.set_readonly(false);
        std::fs::set_permissions(&ro, p).unwrap();
    }

    /// A folder larger than the most one query asks for takes several queries of the most,
    /// and loses nothing between them.
    #[test]
    fn a_folder_past_the_largest_buffer_lists_whole() {
        let d = testkit::TempDir::new();
        let long = "y".repeat(100);
        for i in 0..5000 {
            std::fs::write(d.path().join(format!("{i:05}-{long}")), b"").unwrap();
        }
        let mut names: Vec<OsString> = read_dir(d.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        names.sort();
        let want: Vec<OsString> = (0..5000)
            .map(|i| OsString::from(format!("{i:05}-{long}")))
            .collect();
        assert_eq!(names, want);
    }

    /// A file is not a folder, as std says.
    #[test]
    fn a_file_is_not_a_folder() {
        let d = testkit::TempDir::new();
        let f = d.path().join("f");
        std::fs::write(&f, b"x").unwrap();
        let ours = read_dir(&f).and_then(|mut r| r.next().transpose()).err();
        let std = std::fs::read_dir(&f).err();
        assert_eq!(
            ours.map(|e| e.raw_os_error()),
            std.map(|e| e.raw_os_error())
        );
    }

    /// A query asks for a multiple of 8 bytes within bounds, whatever `Tuning::max_buffer` says.
    #[test]
    fn query_sizes_stay_in_bounds() {
        assert_eq!(query_bytes(false, 1 << 30), FIRST_BUFFER);
        assert_eq!(query_bytes(true, 1024 * 1024), 1024 * 1024);
        assert_eq!(query_bytes(true, 100_003), 100_000);
        assert_eq!(query_bytes(true, 0), FIRST_BUFFER);
        assert_eq!(query_bytes(true, usize::MAX), CEILING);
    }

    /// Writes an entry's next offset, name length and name at byte `at` of `buf`.
    fn put(buf: &mut [u64], at: usize, next: u32, name_len: u32, name: &[u16]) {
        // SAFETY: a view of `buf`'s own bytes, used while nothing else reads it.
        let b =
            unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr().cast::<u8>(), buf.len() * 8) };
        b[at..at + 4].copy_from_slice(&next.to_ne_bytes());
        let len_at = at + std::mem::offset_of!(FILE_FULL_DIR_INFO, FileNameLength);
        b[len_at..len_at + 4].copy_from_slice(&name_len.to_ne_bytes());
        for (i, u) in name.iter().enumerate() {
            let n = at + name_at(false) + 2 * i;
            b[n..n + 2].copy_from_slice(&u.to_ne_bytes());
        }
    }

    fn invalid<T>(r: io::Result<T>) -> bool {
        r.is_err_and(|e| e.kind() == io::ErrorKind::InvalidData)
    }

    /// A well-formed answer of two entries reads as such.
    #[test]
    fn entries_parse() {
        let mut buf = vec![0u64; 64];
        let ab: Vec<u16> = "ab".encode_utf16().collect();
        put(&mut buf, 0, 80, 4, &ab);
        put(&mut buf, 80, 0, 2, &ab[..1]);
        let (_, _, name, next) = entry(&buf, 0, false).unwrap();
        assert_eq!((name, next), (&ab[..], Some(80)));
        let (_, _, name, next) = entry(&buf, 80, false).unwrap();
        assert_eq!((name, next), (&ab[..1], None));
        assert_eq!(used(&buf, false).unwrap(), 80 + name_at(false) + 2);
    }

    /// A malformed answer is an error, never a panic or an endless walk.
    #[test]
    fn malformed_entries_are_invalid_data() {
        let a = [u16::from(b'a')];
        let words = HEADER / 8 + 2;
        let case = |next: u32, name_len: u32| {
            let mut buf = vec![0u64; words];
            put(&mut buf, 0, next, name_len, &a);
            used(&buf, false)
        };
        // A query that wrote nothing: the zeroed header.
        assert!(invalid(used(&vec![0u64; words], false)));
        assert!(invalid(case(0, 0)));
        assert!(invalid(case(0, 3)));
        assert!(invalid(case(0, 2 * 256)));
        // A name past the end of the buffer.
        assert!(invalid(case(0, 2 * 255)));
        // An entry that points into itself, at an unaligned one, or past the buffer.
        assert!(invalid(case(8, 2)));
        assert!(invalid(case(HEADER as u32 + 4, 2)));
        assert!(invalid(case(HEADER as u32, 2)));
        assert!(invalid(case(u32::MAX, 2)));
        // An entry whose fixed part runs past the end.
        assert!(invalid(entry(&[0u64; HEADER / 8 - 1], 0, false)));
    }

    #[test]
    fn a_missing_folder_fails() {
        let d = testkit::TempDir::new();
        assert!(read_dir(&d.path().join("nope")).is_err());
    }

    #[test]
    fn long_paths_go_verbatim() {
        let short = Path::new(r"\\nas\share\a");
        assert_eq!(verbatim(short), short.as_os_str());
        let long = format!(r"\\nas\share\{}", "d".repeat(260));
        assert_eq!(
            verbatim(Path::new(&long)),
            OsString::from(format!(r"\\?\UNC\nas\share\{}", "d".repeat(260)))
        );
        let long = format!(r"C:\a\{}", "d".repeat(260));
        assert_eq!(
            verbatim(Path::new(&long)),
            OsString::from(format!(r"\\?\{long}"))
        );
    }
}
