//! Where the running copy is reached: a socket or pipe that only this user can open.

use std::io;

/// On Unix a private folder holding the socket (and, for copies that start, a lock file); on
/// Windows a named pipe that only this user can open.
#[derive(Debug, Clone)]
pub struct Place {
    #[cfg(unix)]
    pub dir: std::path::PathBuf,
    #[cfg(windows)]
    pub pipe: String,
}

/// What a connection to the place is: a socket on Unix, a pipe opened as a file on Windows.
#[cfg(unix)]
pub type Conn = std::os::unix::net::UnixStream;
#[cfg(not(unix))]
pub type Conn = std::fs::File;

/// In a browser no other copy runs.
#[cfg(target_family = "wasm")]
impl Place {
    pub fn find() -> io::Result<Place> {
        Err(io::ErrorKind::Unsupported.into())
    }

    pub fn connect(&self) -> io::Result<Conn> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(unix)]
impl Place {
    /// This user's place, for a copy that will listen there: the runtime folder, or a private
    /// folder in the temporary one, made if it is not there.
    pub fn make() -> io::Result<Place> {
        Place::this_users(make_private_dir)
    }

    /// The same for whoever only asks the running copy: nothing is made, and the runtime folder
    /// is checked too. A shell opened with `su` still names the other user's.
    pub fn find() -> io::Result<Place> {
        let place = Place::this_users(private_dir)?;
        private_dir(&place.dir)?;
        Ok(place)
    }

    fn this_users(fallback: fn(&std::path::Path) -> io::Result<()>) -> io::Result<Place> {
        let dir = match std::env::var_os("XDG_RUNTIME_DIR") {
            // The runtime folder is the user's own, made by the system with mode 0700.
            Some(d) if !d.is_empty() => std::path::PathBuf::from(d),
            _ => {
                let user = std::env::var("USER").unwrap_or_else(|_| "user".into());
                let dir = std::env::temp_dir().join(format!("dizzy-spell-{user}"));
                fallback(&dir)?;
                dir
            }
        };
        if !dir.is_dir() {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(Place { dir })
    }

    pub fn socket(&self) -> std::path::PathBuf {
        self.dir.join("dizzy-spell.sock")
    }

    pub fn connect(&self) -> io::Result<Conn> {
        Conn::connect(self.socket())
    }
}

/// `dir`, made with mode 0700 if it is not there, checked as `private_dir` does.
#[cfg(unix)]
fn make_private_dir(dir: &std::path::Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    private_dir(dir)
}

/// Anyone can make a folder in the temporary one, so `dir` is used only if it is a real folder
/// (not a link), this user's, and closed to everyone else.
#[cfg(unix)]
fn private_dir(dir: &std::path::Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::symlink_metadata(dir)?;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let me = unsafe { libc::geteuid() };
    if meta.file_type().is_dir() && meta.uid() == me && meta.mode() & 0o077 == 0 {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not a private folder of this user", dir.display()),
        ))
    }
}

#[cfg(windows)]
impl Place {
    /// This user's pipe, named with the user's SID.
    pub fn make() -> io::Result<Place> {
        let sid = win::user_sid().ok_or_else(|| io::Error::other("no user SID"))?;
        Ok(Place {
            pipe: format!("dizzy-spell-{sid}"),
        })
    }

    /// The same: a pipe is there only while a copy listens on it.
    pub fn find() -> io::Result<Place> {
        Place::make()
    }

    /// Open the pipe for identification only, so that whatever answers cannot act as this
    /// user, and only if this user made it.
    pub fn connect(&self) -> io::Result<Conn> {
        use std::os::windows::fs::OpenOptionsExt;
        use std::time::Duration;
        use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;
        use windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION;
        let path = format!(r"\\.\pipe\{}", self.pipe);
        let mut busy = 0;
        let pipe = loop {
            let open = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .security_qos_flags(SECURITY_IDENTIFICATION)
                .open(&path);
            match open {
                // Between two connections the listener has no free instance for a moment.
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) && busy < 20 => {
                    busy += 1;
                    std::thread::sleep(Duration::from_millis(50));
                }
                open => break open?,
            }
        };
        if !win::owned_by_me(&pipe) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the pipe is another user's",
            ));
        }
        Ok(pipe)
    }
}

#[cfg(windows)]
pub use win::{owner_of_file, user_sid};

/// This user's SID and who owns a pipe, a file or a folder, from the Windows security API.
#[cfg(windows)]
mod win {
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
    pub fn user_sid() -> Option<&'static str> {
        static SID: OnceLock<Option<String>> = OnceLock::new();
        SID.get_or_init(read_user_sid).as_deref()
    }

    fn read_user_sid() -> Option<String> {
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
        unsafe { sid_text((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid) }
    }

    /// # Safety
    /// `sid` must point to a valid SID.
    unsafe fn sid_text(sid: PSID) -> Option<String> {
        let mut text: PWSTR = null_mut();
        // SAFETY: by the caller, `sid` is valid; `text` gets a LocalAlloc'd string, read up to its
        // NUL and freed once.
        unsafe {
            if ConvertSidToStringSidW(sid, &mut text) == 0 {
                return None;
            }
            let len = (0..).take_while(|&i| *text.add(i) != 0).count();
            let sid = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
            LocalFree(text.cast());
            Some(sid)
        }
    }

    /// Whether this user owns the pipe that `pipe` is open on.
    pub fn owned_by_me(pipe: &File) -> bool {
        let owner = owner(pipe, SE_KERNEL_OBJECT);
        owner.is_some() && owner.as_deref() == user_sid()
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
        let owner = unsafe { sid_text(owner) };
        // SAFETY: allocated by GetSecurityInfo, freed once.
        unsafe { LocalFree(sd) };
        owner
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn the_fallback_folder_must_be_a_private_folder_of_this_user() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let base = testkit::TempDir::new();
        let fresh = base.join("fresh");
        // Who only asks makes none.
        assert!(private_dir(&fresh).is_err() && !fresh.exists());
        assert!(make_private_dir(&fresh).is_ok());
        assert_eq!(std::fs::metadata(&fresh).unwrap().mode() & 0o777, 0o700);
        // Again, as it is there now.
        assert!(make_private_dir(&fresh).is_ok());

        let open = base.join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(make_private_dir(&open).is_err());

        let link = base.join("link");
        std::os::unix::fs::symlink(&fresh, &link).unwrap();
        assert!(make_private_dir(&link).is_err());

        // Another user's: only root can make one to try.
        let theirs = base.join("theirs");
        std::fs::create_dir(&theirs).unwrap();
        std::fs::set_permissions(&theirs, std::fs::Permissions::from_mode(0o700)).unwrap();
        if std::os::unix::fs::chown(&theirs, Some(4242), None).is_ok() {
            assert!(make_private_dir(&theirs).is_err());
        }
    }
}
