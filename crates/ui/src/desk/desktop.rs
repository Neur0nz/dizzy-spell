//! The desktop's part of [`super`]: the one running copy over a local socket or pipe, the
//! global hotkey and the tray icon.

use super::*;

use global_hotkey::hotkey::HotKey;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[cfg(unix)]
use interprocess::local_socket::GenericFilePath;
#[cfg(windows)]
use interprocess::local_socket::GenericNamespaced;
use interprocess::local_socket::{prelude::*, Listener, ListenerOptions, Stream};

#[cfg(target_os = "linux")]
mod x11;

// ---------- one running copy ----------

/// A request in words, as it crosses the socket.
impl Cmd {
    fn word(self) -> &'static str {
        match self {
            Cmd::Summon => "summon",
            Cmd::Processes => "processes",
            Cmd::ProcessesFull => "processes-full",
            Cmd::Show => "show",
            Cmd::Space => "space",
            Cmd::Wake => "wake",
            Cmd::Quit => "quit",
        }
    }

    fn from_word(w: &str) -> Option<Cmd> {
        match w.trim() {
            "summon" => Some(Cmd::Summon),
            "processes" => Some(Cmd::Processes),
            "processes-full" => Some(Cmd::ProcessesFull),
            "show" => Some(Cmd::Show),
            "space" => Some(Cmd::Space),
            "wake" => Some(Cmd::Wake),
            "quit" => Some(Cmd::Quit),
            _ => None,
        }
    }
}

/// How long a later copy waits for the running one to answer before it starts on its own.
const ANSWER_WAIT: Duration = Duration::from_secs(2);

/// How long a later copy waits for a copy that is stopping (saving the index, letting opens
/// finish) to be gone before it starts.
const STOP_WAIT: Duration = Duration::from_secs(10);

/// What the socket said to a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Answer {
    /// A running copy took the request.
    Took,
    /// The copy there is stopping.
    Stopping,
    /// Nothing listens there: no copy runs, or one that crashed left its socket file.
    Nobody,
    /// Something is there but did not answer as a running copy does, in time or at all, or it
    /// is not this user's.
    Odd,
}

/// Where the copies meet. On Unix a private folder holding the socket and a lock file; on
/// Windows a named pipe that only this user can open.
#[derive(Debug, Clone)]
struct Place {
    #[cfg(unix)]
    dir: std::path::PathBuf,
    #[cfg(windows)]
    pipe: String,
}

/// This user's place: the runtime folder, or a private folder in the temporary one.
#[cfg(unix)]
fn place() -> io::Result<Place> {
    let dir = match std::env::var_os("XDG_RUNTIME_DIR") {
        // The runtime folder is the user's own, made by the system with mode 0700.
        Some(d) if !d.is_empty() => std::path::PathBuf::from(d),
        _ => {
            let user = std::env::var("USER").unwrap_or_else(|_| "user".into());
            private_dir(&std::env::temp_dir().join(format!("dizzy-spell-{user}")))?
        }
    };
    if !dir.is_dir() {
        return Err(io::ErrorKind::NotFound.into());
    }
    Ok(Place { dir })
}

/// This user's pipe, named with the user's SID.
#[cfg(windows)]
fn place() -> io::Result<Place> {
    let sid = win::user_sid().ok_or_else(|| io::Error::other("no user SID"))?;
    Ok(Place {
        pipe: format!("dizzy-spell-{sid}"),
    })
}

/// `dir`, made with mode 0700 if it is not there. Anyone can make a folder in the temporary
/// one, so it is used only if it is a real folder (not a link), this user's, and closed to
/// everyone else.
#[cfg(unix)]
fn private_dir(dir: &std::path::Path) -> io::Result<std::path::PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    match std::fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    let meta = std::fs::symlink_metadata(dir)?;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let me = unsafe { libc::geteuid() };
    if meta.file_type().is_dir() && meta.uid() == me && meta.mode() & 0o077 == 0 {
        Ok(dir.to_path_buf())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} is not a private folder of this user", dir.display()),
        ))
    }
}

/// What a connection to the place is: a socket on Unix, a pipe opened as a file on Windows.
#[cfg(unix)]
type Conn = std::os::unix::net::UnixStream;
#[cfg(windows)]
type Conn = std::fs::File;

#[cfg(unix)]
impl Place {
    fn socket(&self) -> std::path::PathBuf {
        self.dir.join("dizzy-spell.sock")
    }

    fn connect(&self) -> io::Result<Conn> {
        Conn::connect(self.socket())
    }

    /// Listen, once nothing answered: a socket file left there is a crashed copy's. Called with
    /// the lock held, so that no other copy is binding at the same moment.
    fn listen(&self) -> io::Result<Listener> {
        let path = self.socket();
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        ListenerOptions::new()
            .name(path.as_path().to_fs_name::<GenericFilePath>()?)
            .create_sync()
    }

    /// Take the lock that lets one starting copy at a time decide whether to run, within
    /// `wait`. Held until the returned file is dropped.
    fn lock(&self, wait: Duration) -> io::Result<std::fs::File> {
        use std::os::unix::fs::OpenOptionsExt;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(self.dir.join("dizzy-spell.lock"))?;
        let since = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(std::fs::TryLockError::WouldBlock) if since.elapsed() < wait => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    return Err(io::ErrorKind::WouldBlock.into())
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(e),
            }
        }
    }
}

#[cfg(windows)]
impl Place {
    /// Open the pipe for identification only, so that whatever answers cannot act as this
    /// user, and only if this user made it.
    fn connect(&self) -> io::Result<Conn> {
        use std::os::windows::fs::OpenOptionsExt;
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

    /// Listen on a pipe that this user owns and alone can open. Creating it fails if the name
    /// is taken, by a running copy or by anyone else.
    fn listen(&self) -> io::Result<Listener> {
        use interprocess::os::windows::{
            local_socket::ListenerOptionsExt, security_descriptor::SecurityDescriptor,
        };
        let sid = win::user_sid().ok_or_else(|| io::Error::other("no user SID"))?;
        let sddl = widestring::U16CString::from_str(format!("O:{sid}D:P(A;;GA;;;{sid})"))
            .map_err(io::Error::other)?;
        ListenerOptions::new()
            .name(self.pipe.as_str().to_ns_name::<GenericNamespaced>()?)
            .security_descriptor(SecurityDescriptor::deserialize(&sddl)?)
            .create_sync()
    }
}

/// Hand `cmd` to whatever listens at `place`, waiting at most [`ANSWER_WAIT`] for its answer.
fn hand(place: &Place, cmd: Cmd) -> Answer {
    let (tx, rx) = mpsc::channel();
    let at = place.clone();
    let asked = std::thread::Builder::new()
        .name("dizzy-hand".into())
        .spawn(move || {
            let _ = tx.send(exchange(&at, cmd));
        });
    if asked.is_err() {
        return Answer::Odd;
    }
    // A copy that does not answer is left waiting: the thread ends with this program.
    rx.recv_timeout(ANSWER_WAIT).unwrap_or(Answer::Odd)
}

fn exchange(place: &Place, cmd: Cmd) -> Answer {
    let mut conn = match place.connect() {
        Ok(c) => c,
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Answer::Nobody
        }
        Err(_) => return Answer::Odd,
    };
    if writeln!(conn, "{}", cmd.word())
        .and_then(|_| conn.flush())
        .is_err()
    {
        return Answer::Odd;
    }
    let mut answer = String::new();
    match BufReader::new(conn.take(64)).read_line(&mut answer) {
        Ok(_) => match answer.trim() {
            "ok" => Answer::Took,
            "stopping" => Answer::Stopping,
            _ => Answer::Odd,
        },
        Err(_) => Answer::Odd,
    }
}

/// What starting found.
pub enum Instance {
    /// Another copy is running and took the request: stop.
    Handed,
    /// This is the first copy: later ones reach it, unless the socket could not be set up,
    /// and then this copy runs alone.
    First,
}

/// Become the one running copy, or hand `cmd` to the one that is.
pub fn claim(cmd: Cmd) -> Instance {
    match place() {
        Ok(place) => claim_at(&place, cmd, &STOPPING, STOP_WAIT),
        Err(_) => Instance::First,
    }
}

/// [`claim`] at `place`, answering "stopping" once `stop` is set, and waiting at most
/// `stop_wait` for a copy that is stopping.
fn claim_at(place: &Place, cmd: Cmd, stop: &'static AtomicBool, stop_wait: Duration) -> Instance {
    // One starting copy at a time decides, so that two started together cannot both listen.
    #[cfg(unix)]
    let _lock = match place.lock(stop_wait + ANSWER_WAIT * 3) {
        Ok(lock) => lock,
        Err(_) => return Instance::First,
    };
    let since = Instant::now();
    loop {
        match hand(place, cmd) {
            Answer::Took => return Instance::Handed,
            Answer::Nobody => break,
            Answer::Stopping if since.elapsed() < stop_wait => {
                std::thread::sleep(Duration::from_millis(100));
            }
            // A copy that takes too long to stop, or something there that does not answer as
            // a copy does: run alone, and leave it its place.
            Answer::Stopping | Answer::Odd => return Instance::First,
        }
    }
    let listener = match place.listen() {
        Ok(l) => l,
        // On Windows another copy started at the same moment may have won.
        Err(_) if hand(place, cmd) == Answer::Took => return Instance::Handed,
        Err(_) => return Instance::First,
    };
    let _ = std::thread::Builder::new()
        .name("dizzy-instance".into())
        .spawn(move || {
            for conn in listener.incoming().flatten() {
                // A thread for each, so that a caller that never writes holds up no other.
                let _ = std::thread::Builder::new()
                    .name("dizzy-request".into())
                    .spawn(move || answer(conn, stop));
            }
        });
    LISTENING.store(true, Ordering::SeqCst);
    Instance::First
}

/// Whether this copy listens as the one running copy: not when it runs alone because another
/// copy took too long to stop or answered oddly.
static LISTENING: AtomicBool = AtomicBool::new(false);

/// Whether [`claim`] made this the one running copy that later ones reach, so that no other
/// copy is alive (one still stopping makes it run alone instead).
pub fn listening() -> bool {
    LISTENING.load(Ordering::SeqCst)
}

/// Read one request and answer it: "ok" once it is passed on, "stopping" if this copy is.
fn answer(conn: Stream, stop: &AtomicBool) {
    let mut reader = BufReader::new(conn);
    let mut line = String::new();
    // A request is one short word.
    if reader.by_ref().take(64).read_line(&mut line).is_err() {
        return;
    }
    let Some(cmd) = Cmd::from_word(&line) else {
        return;
    };
    let reply: &[u8] = if stop.load(Ordering::SeqCst) {
        b"stopping\n"
    } else {
        send(cmd);
        b"ok\n"
    };
    let conn = reader.get_mut();
    let _ = conn.write_all(reply).and_then(|_| conn.flush());
}

/// This user's SID and who owns a pipe, from the Windows security API.
#[cfg(windows)]
mod win {
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null_mut;
    use std::sync::OnceLock;

    use windows_sys::core::PWSTR;
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, HANDLE};
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, GetSecurityInfo, SE_KERNEL_OBJECT,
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
        // SAFETY: by the caller, `sid` is valid; `text` gets a LocalAlloc'd string.
        unsafe {
            if ConvertSidToStringSidW(sid, &mut text) == 0 {
                return None;
            }
            crate::win::take_text(text)
        }
    }

    /// Whether this user owns the pipe that `pipe` is open on.
    pub fn owned_by_me(pipe: &std::fs::File) -> bool {
        let Some(me) = user_sid() else {
            return false;
        };
        let mut owner: PSID = null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = null_mut();
        // SAFETY: an open handle; `owner` points into `sd`, which is freed below.
        let err = unsafe {
            GetSecurityInfo(
                pipe.as_raw_handle(),
                SE_KERNEL_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                null_mut(),
                null_mut(),
                &mut sd,
            )
        };
        if err != 0 {
            return false;
        }
        // SAFETY: `owner` is the valid SID GetSecurityInfo returned.
        let mine = unsafe { sid_text(owner) }.is_some_and(|s| s == me);
        // SAFETY: allocated by GetSecurityInfo, freed once.
        unsafe { LocalFree(sd) };
        mine
    }
}

// ---------- hotkey and tray ----------

/// The ids of the hotkeys, 0 for none, by `Shortcut`; read by their event handler.
static HOTKEY_IDS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

/// What each hotkey sends.
const PRESSED: [Cmd; 2] = [Cmd::Summon, Cmd::Processes];

/// The hotkeys and the tray icon, alive while this is.
pub struct Desk {
    manager: Option<Keys>,
    /// Why there is no hotkey manager, to say when someone sets a hotkey.
    no_manager: Option<String>,
    /// The hotkeys set, and as they stand, by `Shortcut`. Trouble is none where no hotkey can be
    /// expected (Wayland); `hotkey` gives the settings that advice too.
    keys: [Option<HotKey>; 2],
    hotkeys: [Hotkey; 2],
    /// The tray menu's Search line, which names the hotkey.
    search_item: Option<tray_icon::menu::MenuItem>,
    _tray: Option<tray_icon::TrayIcon>,
    /// Whether the tray icon is up, so that closing the windows can leave the program
    /// running.
    pub tray: bool,
}

impl Desk {
    /// Set the hotkeys (in words, as `set_hotkey` takes them; none for no such hotkey) and put up
    /// the tray icon. On Windows this must run on the thread of the window event loop, as the
    /// shell's boot does.
    pub fn start(search: &str, processes: Option<&str>) -> Desk {
        let mut desk = Desk::begin(manager(), search);
        if let Some(words) = processes {
            if let Err(trouble) = desk.set_hotkey(Shortcut::Processes, Some(words)) {
                let expected = desk.manager.is_none();
                desk.hotkeys[Shortcut::Processes as usize] = Hotkey {
                    words: words.to_string(),
                    trouble: (!expected).then_some(trouble),
                };
            }
        }
        if let Some((tray, search)) = tray() {
            desk._tray = Some(tray);
            desk.search_item = Some(search);
            desk.tray = true;
            desk.label_search();
        }
        desk
    }

    /// Nothing: for tests and headless runs.
    pub fn none() -> Desk {
        Desk::begin(
            Err(NoManager {
                why: "No hotkeys in this run".into(),
                expected: true,
            }),
            DEFAULT_HOTKEY,
        )
    }

    /// As if the hotkey manager had failed to start, for `why`.
    #[cfg(test)]
    pub fn failed(why: &str) -> Desk {
        Desk::begin(
            Err(NoManager {
                why: why.into(),
                expected: false,
            }),
            DEFAULT_HOTKEY,
        )
    }

    /// Set the search's hotkey with `manager`, or keep why there is none; no tray icon yet.
    fn begin(manager: Result<Keys, NoManager>, hotkey: &str) -> Desk {
        // Where no hotkey can be set and that is not expected, the full window says so as it
        // opens.
        let (manager, no_manager, trouble) = match manager {
            Ok(m) => (Some(m), None, None),
            Err(n) => {
                let trouble = (!n.expected).then(|| n.why.clone());
                (None, Some(n.why), trouble)
            }
        };
        let words = hotkey.to_string();
        let mut desk = Desk {
            manager,
            no_manager,
            keys: [None; 2],
            hotkeys: [Hotkey { words, trouble }, Hotkey::default()],
            search_item: None,
            _tray: None,
            tray: false,
        };
        if desk.manager.is_some() {
            if let Err(trouble) = desk.set_hotkey(Shortcut::Search, Some(hotkey)) {
                desk.hotkeys[0].trouble = Some(trouble);
            }
        }
        desk
    }

    /// Make `words` ("Alt+Space", "ctrl + shift + k") the hotkey of `which`, in place of the one
    /// set; none for no hotkey. Its tidy words, or why it could not be set; then the one set
    /// before stays.
    pub fn set_hotkey(&mut self, which: Shortcut, words: Option<&str>) -> Result<String, String> {
        let (key, tidy) = match words.map(parse_hotkey).transpose()? {
            Some((key, tidy)) => (Some(key), tidy),
            None => (None, String::new()),
        };
        let at = which as usize;
        let Some(manager) = &mut self.manager else {
            // There is none to turn off, but the one kept for a desktop that has hotkeys.
            if key.is_none() {
                self.hotkeys[at] = Hotkey::default();
                return Ok(tidy);
            }
            let why = self.no_manager.clone();
            return Err(why.unwrap_or_else(|| "No hotkeys here".into()));
        };
        if key.is_some() && key == self.keys[1 - at] {
            return Err(format!("{tidy} is Dizzy Spell's other shortcut"));
        }
        if self.keys[at] != key {
            if let Err(e) = manager.swap(which, key, self.keys[at]) {
                return Err(format!("{tidy} is taken by another program ({e})"));
            }
            self.keys[at] = key;
            HOTKEY_IDS[at].store(key.map_or(0, |k| k.id()), Relaxed);
        }
        self.hotkeys[at] = Hotkey {
            words: tidy.clone(),
            trouble: None,
        };
        self.label_search();
        Ok(tidy)
    }

    /// The hotkey of `which` as it stands. Its trouble is what there was with setting it.
    pub fn hotkey(&self, which: Shortcut) -> &Hotkey {
        &self.hotkeys[which as usize]
    }

    /// The same for the settings to show: where no hotkey can be set, they say why not, and what
    /// to do.
    pub fn hotkey_shown(&self, which: Shortcut) -> Hotkey {
        let Hotkey { words, trouble } = self.hotkey(which).clone();
        let why = || {
            let why = self.no_manager.clone()?;
            Some(match which {
                Shortcut::Search => why,
                Shortcut::Processes => why.replace("--summon", "--processes"),
            })
        };
        Hotkey {
            words,
            trouble: trouble.or_else(why),
        }
    }

    /// The tray menu's Search line names the hotkey while one is set.
    fn label_search(&self) {
        if let Some(item) = &self.search_item {
            item.set_text(if self.keys[0].is_some() {
                format!("Search\t{}", self.hotkeys[0].words)
            } else {
                "Search".to_string()
            });
        }
    }
}

/// A hotkey in words: the key and the words tidied ("ctrl + k" is "Ctrl+K"), or why it is not
/// one.
pub fn parse_hotkey(words: &str) -> Result<(global_hotkey::hotkey::HotKey, String), String> {
    let bad = || {
        format!(
            "“{}” is not a key combination, such as Alt+Space",
            words.trim()
        )
    };
    let parts: Vec<&str> = words.split('+').map(str::trim).collect();
    if parts.iter().any(|p| p.is_empty()) {
        return Err(bad());
    }
    let key: global_hotkey::hotkey::HotKey = parts.join("+").parse().map_err(|_| bad())?;
    // A bare key would be taken from every program; some (such as "`") would also get the id
    // 0 that means no hotkey, and never summon.
    if key.mods.is_empty() {
        return Err(format!(
            "“{}” needs Ctrl, Alt, Shift or Super with a key, such as Alt+Space",
            words.trim()
        ));
    }
    let tidy: Vec<String> = parts
        .iter()
        .map(|p| match p.to_uppercase().as_str() {
            "CONTROL" | "CTRL" => "Ctrl".to_string(),
            "OPTION" | "ALT" => "Alt".to_string(),
            "SHIFT" => "Shift".to_string(),
            "COMMAND" | "CMD" | "SUPER" | "META" => "Super".to_string(),
            _ => {
                let mut c = p.chars();
                c.next()
                    .map(|f| f.to_uppercase().chain(c).collect())
                    .unwrap_or_default()
            }
        })
        .collect();
    Ok((key, tidy.join("+")))
}

/// Whether this session is Wayland's, where a program cannot take a key for itself.
fn wayland() -> bool {
    cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some()
}

/// Why there is no hotkey manager.
struct NoManager {
    why: String,
    /// Expected here (Wayland), so `why` is advice for the settings rather than trouble to
    /// show at start.
    expected: bool,
}

/// What takes the hotkeys from the desktop.
enum Keys {
    /// global-hotkey: on Windows and macOS, and on X11 when `x11::Grabber` could not start.
    Global(global_hotkey::GlobalHotKeyManager),
    /// This program's own threads, waiting on the X server: one for each hotkey, the second only
    /// while there is one.
    #[cfg(target_os = "linux")]
    X11(x11::Grabber, Option<x11::Grabber>),
}

impl Keys {
    /// Take `key` for `which` in place of `old`; or why not, and then `old` stays.
    #[cfg_attr(not(target_os = "linux"), allow(unused_variables))]
    fn swap(
        &mut self,
        which: Shortcut,
        key: Option<HotKey>,
        old: Option<HotKey>,
    ) -> Result<(), String> {
        match self {
            Keys::Global(m) => {
                if let Some(key) = key {
                    m.register(key).map_err(|e| e.to_string())?;
                }
                if let Some(old) = old {
                    let _ = m.unregister(old);
                }
                Ok(())
            }
            // Each knows the key it holds, and lets that go itself.
            #[cfg(target_os = "linux")]
            Keys::X11(search, processes) => match (which, key) {
                (Shortcut::Search, Some(key)) => search.set(key),
                (Shortcut::Search, None) => Err("the search keeps one".into()),
                (Shortcut::Processes, None) => {
                    *processes = None;
                    Ok(())
                }
                (Shortcut::Processes, Some(key)) => {
                    if let Some(g) = processes {
                        return g.set(key);
                    }
                    let g = x11::Grabber::start(|| send(PRESSED[1]))?;
                    g.set(key)?;
                    *processes = Some(g);
                    Ok(())
                }
            },
        }
    }
}

/// Whether an X server is named, for `x11::Grabber` to try.
#[cfg(target_os = "linux")]
fn x11_display() -> bool {
    std::env::var_os("DISPLAY").is_some_and(|d| !d.is_empty())
}

/// What takes the hotkeys, sending what each is for; or why there is nothing.
fn manager() -> Result<Keys, NoManager> {
    use global_hotkey::{GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState};
    if wayland() {
        // An X11 hotkey under Wayland only fires while an X11 window has the focus: not set,
        // rather than set and unreliable. The desktop's own shortcut settings run
        // `dizzy-spell --summon` instead.
        return Err(NoManager {
            why: "Under Wayland, set the shortcut in your desktop's settings to run \
                  dizzy-spell --summon"
                .into(),
            expected: true,
        });
    }
    #[cfg(target_os = "linux")]
    if x11_display() {
        // Its thread summons as the handler below does, for the key it holds.
        if let Ok(grabber) = x11::Grabber::start(|| send(PRESSED[0])) {
            return Ok(Keys::X11(grabber, None));
        }
    }
    let manager = GlobalHotKeyManager::new().map_err(|e| NoManager {
        why: format!("No hotkey: {e}"),
        expected: false,
    })?;
    GlobalHotKeyEvent::set_event_handler(Some(|e: GlobalHotKeyEvent| {
        let is = |id: &AtomicU32| id.load(Relaxed) == e.id() && e.id() != 0;
        let at = HOTKEY_IDS.iter().position(is);
        if let Some(at) = at.filter(|_| e.state() == HotKeyState::Pressed) {
            send(PRESSED[at]);
        }
    }));
    Ok(Keys::Global(manager))
}

/// The tray icon and its menu's Search line.
fn tray() -> Option<(tray_icon::TrayIcon, tray_icon::menu::MenuItem)> {
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
    if std::env::var_os("DIZZY_NO_TRAY").is_some() || !tray_shown() {
        return None;
    }
    let search = MenuItem::with_id("summon", "Search", true, None);
    let menu = Menu::new();
    menu.append_items(&[
        &search,
        &MenuItem::with_id("show", "Open Dizzy Spell", true, None),
        &MenuItem::with_id("space", "Disk space", true, None),
    ])
    .ok()?;
    if crate::procs::offered() {
        let word = Cmd::ProcessesFull.word();
        menu.append(&MenuItem::with_id(word, "Processes", true, None))
            .ok()?;
    }
    menu.append_items(&[
        &PredefinedMenuItem::separator(),
        &MenuItem::with_id("quit", "Quit", true, None),
    ])
    .ok()?;
    let icon = tray_icon::Icon::from_rgba(TRAY_ICON.to_vec(), 32, 32).ok()?;
    let tray = TrayIconBuilder::new()
        .with_id("dizzy-spell")
        .with_title("Dizzy Spell")
        .with_tooltip("Dizzy Spell")
        .with_icon(icon)
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .build()
        .ok()?;
    TrayIconEvent::set_event_handler(Some(|e: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = e
        {
            send(Cmd::Summon);
        }
    }));
    MenuEvent::set_event_handler(Some(std::sync::Arc::new(|e: MenuEvent| {
        if let Some(cmd) = Cmd::from_word(e.id().as_ref()) {
            send(cmd);
        }
    })));
    Some((tray, search))
}

/// Whether something on this desktop shows tray icons. On Linux the icon is put up even when
/// nothing shows it (GNOME without an extension), and then closing the windows must stop the
/// program instead of leaving it running out of sight.
#[cfg(target_os = "linux")]
fn tray_shown() -> bool {
    let Ok(bus) = zbus::blocking::Connection::session() else {
        return false;
    };
    bus.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "NameHasOwner",
        &("org.kde.StatusNotifierWatcher",),
    )
    .ok()
    .and_then(|r| r.body().deserialize::<bool>().ok())
    .unwrap_or(false)
}

#[cfg(not(target_os = "linux"))]
fn tray_shown() -> bool {
    true
}

/// The tray icon, 32 pixels square, as RGBA: the simpler drawing of the spiral, which stays
/// legible when the tray shows it at 16 to 24 pixels.
pub const TRAY_ICON: &[u8; 32 * 32 * 4] = include_bytes!("../../assets/icon/tray-32.rgba");

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkeys_are_read_from_words_and_tidied() {
        let tidy = |w: &str| parse_hotkey(w).map(|(_, t)| t);
        assert_eq!(tidy("Alt+Space").as_deref(), Ok("Alt+Space"));
        assert_eq!(tidy("alt+space").as_deref(), Ok("Alt+Space"));
        assert_eq!(tidy(" ctrl + shift + k ").as_deref(), Ok("Ctrl+Shift+K"));
        assert_eq!(tidy("control+alt+F5").as_deref(), Ok("Ctrl+Alt+F5"));
        assert_eq!(
            parse_hotkey("alt+space").unwrap().0,
            parse_hotkey(DEFAULT_HOTKEY).unwrap().0
        );
        for bad in ["", "Ctrl+", "Ctrl++K", "nonsense", "Ctrl+K+J"] {
            assert!(tidy(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_hotkey_needs_a_modifier() {
        // A bare key would be taken from every program; "`" would also get the id 0 that
        // means no hotkey, so it would never summon.
        for bare in ["K", "space", "F5", "`"] {
            let why = parse_hotkey(bare).map(|(_, t)| t).unwrap_err();
            assert!(why.contains("Ctrl, Alt, Shift or Super"), "{bare:?}: {why}");
        }
        assert_eq!(
            parse_hotkey("shift+`").map(|(_, t)| t).as_deref(),
            Ok("Shift+`")
        );
    }

    #[test]
    fn with_no_hotkey_manager_the_reason_is_trouble_unless_it_is_expected() {
        let failed = Desk::begin(
            Err(NoManager {
                why: "No hotkey: no display".into(),
                expected: false,
            }),
            DEFAULT_HOTKEY,
        );
        assert_eq!(
            failed.hotkey(Shortcut::Search).trouble.as_deref(),
            Some("No hotkey: no display")
        );
        assert_eq!(
            failed.hotkey_shown(Shortcut::Search).trouble.as_deref(),
            Some("No hotkey: no display")
        );
        // Under Wayland: nothing to show at start, but the settings give the advice.
        let wayland = Desk::begin(
            Err(NoManager {
                why: "Under Wayland, set the shortcut".into(),
                expected: true,
            }),
            DEFAULT_HOTKEY,
        );
        assert_eq!(wayland.hotkey(Shortcut::Search).trouble, None);
        assert_eq!(
            wayland.hotkey_shown(Shortcut::Search).trouble.as_deref(),
            Some("Under Wayland, set the shortcut")
        );
    }

    #[test]
    fn with_no_hotkeys_here_a_new_one_is_refused_and_the_old_words_stay() {
        let mut d = Desk::none();
        assert!(d.set_hotkey(Shortcut::Search, Some("Ctrl+K")).is_err());
        assert_eq!(d.hotkey(Shortcut::Search).words, DEFAULT_HOTKEY);
        assert!(d
            .set_hotkey(Shortcut::Search, Some("nonsense"))
            .unwrap_err()
            .contains("not a key combination"));
    }

    #[test]
    fn the_programs_have_no_hotkey_until_one_is_set_and_can_go_without_again() {
        let mut d = Desk::none();
        let words = |d: &Desk| d.hotkey(Shortcut::Processes).words.clone();
        assert_eq!(words(&d), "");
        assert!(d.set_hotkey(Shortcut::Processes, Some("Ctrl+K")).is_err());
        // One set before, on a desktop that takes no hotkeys, can be turned off all the same.
        d.hotkeys[1].words = "Ctrl+K".into();
        assert!(d.set_hotkey(Shortcut::Processes, None).is_ok());
        assert_eq!(words(&d), "");
    }

    /// With an X server (`DISPLAY` set, as under xvfb-run).
    #[cfg(target_os = "linux")]
    #[test]
    fn the_two_hotkeys_are_held_apart() {
        if !x11_display() || wayland() {
            return;
        }
        let mut d = Desk::begin(manager(), "Ctrl+Alt+F9");
        assert_eq!(d.hotkey(Shortcut::Search).trouble, None);
        let same = d.set_hotkey(Shortcut::Processes, Some("ctrl+alt+f9"));
        assert!(same.unwrap_err().contains("other shortcut"));
        let held = |key| {
            let g = x11::Grabber::start(|| {}).unwrap();
            g.set(parse_hotkey(key).unwrap().0).is_err()
        };
        d.set_hotkey(Shortcut::Processes, Some("Ctrl+Alt+F10"))
            .unwrap();
        assert!(held("Ctrl+Alt+F9") && held("Ctrl+Alt+F10"));
        d.set_hotkey(Shortcut::Processes, None).unwrap();
        assert!(held("Ctrl+Alt+F9") && !held("Ctrl+Alt+F10"));
    }

    #[test]
    fn commands_cross_the_socket_as_words() {
        for c in [
            Cmd::Summon,
            Cmd::Processes,
            Cmd::ProcessesFull,
            Cmd::Show,
            Cmd::Space,
            Cmd::Wake,
            Cmd::Quit,
        ] {
            assert_eq!(Cmd::from_word(&format!("{}\n", c.word())), Some(c));
        }
        assert_eq!(Cmd::from_word("rm -rf"), None);
    }

    #[test]
    fn the_icons_are_opaque_inside_and_clear_at_the_corners() {
        for (px, n) in [(&WINDOW_ICON[..], 64), (&TRAY_ICON[..], 32)] {
            let at = |x: usize, y: usize| px[(y * n + x) * 4 + 3];
            assert_eq!(at(0, 0), 0, "the corner is cut");
            assert_eq!(at(n / 2, n / 2), 255);
        }
    }

    /// A place of the test's own, never the real copy's.
    struct TestPlace {
        place: Place,
        _dir: testkit::TempDir,
    }

    impl std::ops::Deref for TestPlace {
        type Target = Place;
        fn deref(&self) -> &Place {
            &self.place
        }
    }

    fn test_place() -> TestPlace {
        let dir = testkit::TempDir::new();
        #[cfg(unix)]
        let place = Place {
            dir: private_dir(&dir.join("place")).unwrap(),
        };
        // No other test has a folder of this name while this one runs.
        #[cfg(windows)]
        let place = Place {
            pipe: dir.file_name().unwrap().to_str().unwrap().to_string(),
        };
        TestPlace { place, _dir: dir }
    }

    /// A stopping flag of the test's own.
    fn flag() -> &'static AtomicBool {
        Box::leak(Box::new(AtomicBool::new(false)))
    }

    #[test]
    fn a_second_copy_hands_its_request_to_the_first() {
        let place = test_place();
        let stop = flag();
        assert!(matches!(
            claim_at(&place, Cmd::Show, stop, STOP_WAIT),
            Instance::First
        ));
        assert!(matches!(
            claim_at(&place, Cmd::Summon, stop, STOP_WAIT),
            Instance::Handed
        ));
        // Other tests' requests may arrive too.
        let mut rx = inbox().1.try_lock().unwrap();
        let since = Instant::now();
        while rx.try_recv().ok() != Some(Cmd::Summon) {
            assert!(since.elapsed() < Duration::from_secs(5), "no summon came");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_caller_that_never_writes_holds_up_no_other() {
        let place = test_place();
        assert!(matches!(
            claim_at(&place, Cmd::Show, flag(), STOP_WAIT),
            Instance::First
        ));
        let _silent = place.connect().unwrap();
        assert_eq!(hand(&place, Cmd::Show), Answer::Took);
    }

    #[test]
    fn a_copy_that_does_not_answer_is_left_its_place_and_this_one_runs_alone() {
        let place = test_place();
        let listener = place.listen().unwrap();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            for (i, conn) in listener.incoming().flatten().enumerate() {
                if i == 0 {
                    // The first caller gets no answer at all.
                    held.push(conn);
                } else {
                    let _ = (&conn).write_all(b"what\n");
                    held.push(conn);
                }
            }
        });
        let since = Instant::now();
        assert!(matches!(
            claim_at(&place, Cmd::Show, flag(), STOP_WAIT),
            Instance::First
        ));
        assert!(
            since.elapsed() < ANSWER_WAIT * 2,
            "waited {:?}",
            since.elapsed()
        );
        // Still the silent copy's place, not taken over.
        assert_eq!(hand(&place, Cmd::Show), Answer::Odd);
    }

    #[test]
    fn a_copy_that_is_stopping_says_so_and_takes_no_request() {
        let place = test_place();
        let stop = flag();
        assert!(matches!(
            claim_at(&place, Cmd::Show, stop, STOP_WAIT),
            Instance::First
        ));
        stop.store(true, Ordering::SeqCst);
        assert_eq!(hand(&place, Cmd::Quit), Answer::Stopping);
    }

    #[test]
    fn a_later_copy_waits_for_one_that_is_stopping_and_then_takes_over() {
        let place = test_place();
        let listener = place.listen().unwrap();
        let (ready, gone) = mpsc::channel();
        // The old copy, stopping: it answers as a copy does (reading each request before
        // its answer, so no caller finds the line closed under it), three times, then goes.
        // Counted, not timed, so a slow machine gives the same run.
        std::thread::spawn(move || {
            let stopping: &'static AtomicBool = Box::leak(Box::new(AtomicBool::new(true)));
            for conn in listener.incoming().flatten().take(3) {
                answer(conn, stopping);
            }
            drop(listener);
            let _ = ready.send(());
        });
        assert!(matches!(
            claim_at(&place, Cmd::Show, flag(), Duration::from_secs(30)),
            Instance::First
        ));
        assert!(
            gone.recv_timeout(Duration::from_secs(30)).is_ok(),
            "the old copy was gone first"
        );
        assert_eq!(hand(&place, Cmd::Show), Answer::Took);
    }

    #[test]
    fn two_copies_started_together_do_not_both_listen() {
        let place = test_place();
        let stop = flag();
        let runs: Vec<_> = (0..2)
            .map(|_| {
                let place = place.place.clone();
                std::thread::spawn(move || {
                    matches!(
                        claim_at(&place, Cmd::Show, stop, STOP_WAIT),
                        Instance::First
                    )
                })
            })
            .collect();
        let firsts = runs
            .into_iter()
            .map(|r| r.join().unwrap())
            .filter(|first| *first)
            .count();
        assert_eq!(firsts, 1);
        assert_eq!(hand(&place, Cmd::Show), Answer::Took);
    }

    #[cfg(unix)]
    #[test]
    fn a_socket_file_left_by_a_crashed_copy_is_replaced() {
        let place = test_place();
        // Bound and dropped: the file stays, and nothing listens.
        drop(std::os::unix::net::UnixListener::bind(place.socket()).unwrap());
        assert_eq!(hand(&place, Cmd::Show), Answer::Nobody);
        assert!(matches!(
            claim_at(&place, Cmd::Show, flag(), STOP_WAIT),
            Instance::First
        ));
        assert_eq!(hand(&place, Cmd::Show), Answer::Took);
    }

    #[cfg(unix)]
    #[test]
    fn the_fallback_folder_must_be_a_private_folder_of_this_user() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let base = testkit::TempDir::new();
        let fresh = base.join("fresh");
        assert!(private_dir(&fresh).is_ok());
        assert_eq!(std::fs::metadata(&fresh).unwrap().mode() & 0o777, 0o700);
        // Again, as it is there now.
        assert!(private_dir(&fresh).is_ok());

        let open = base.join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(private_dir(&open).is_err());

        let link = base.join("link");
        std::os::unix::fs::symlink(&fresh, &link).unwrap();
        assert!(private_dir(&link).is_err());

        // Another user's: only root can make one to try.
        let theirs = base.join("theirs");
        std::fs::create_dir(&theirs).unwrap();
        std::fs::set_permissions(&theirs, std::fs::Permissions::from_mode(0o700)).unwrap();
        if std::os::unix::fs::chown(&theirs, Some(4242), None).is_ok() {
            assert!(private_dir(&theirs).is_err());
        }
    }
}
