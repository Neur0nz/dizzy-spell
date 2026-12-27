//! Listing one folder at a time for callers on many threads, each call one folder, over one
//! connection that keeps every folder asked for in flight at once, as far as the credits
//! granted allow. A folder is one compound request (open, list, list again), and its close
//! follows without waiting for it: one round trip for a folder that fits the buffer, where the
//! operating system's client takes three or four, one folder per waiting thread.
//!
//! A walker that lists folders on threads of its own (the app's walk, which decides how many
//! listings are in flight) calls `Lister::list` from each; one thread per connection sends the
//! requests and reads the answers (`serve`). One connection serves every share of its server
//! (`Lister::list_in`), each connected to the first time a folder on it is asked for.
//!
//! A server that is short of resources says so with a status (`server_busy`) rather than by granting
//! fewer credits: Windows 10 and 11 allow 64 requests that may block at once (MS-SMB2,
//! product behavior note 243) and answer STATUS_INSUFFICIENT_RESOURCES past that, credits or
//! not. Such a folder fails with kind `BUSY`, so that the caller backs off and asks again
//! rather than list it some other way at once, which would add to the load the server just
//! refused. A status that ends the session (it expired, or the server dropped it) fails the
//! connection, as a lost socket does, so that the caller signs in again.
//!
//! An old NAS may also stop answering on a connection without closing it. A folder asked for on
//! one that has been silent for `SILENT_AFTER` fails with kind `SILENT` rather than wait out the
//! socket's timeout, and so does every folder after it until the server is heard again.

use crate::conn::{err, Conn};
use crate::wire::{self, Entry};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// The most closes sent as one compound.
const CLOSES_AT_ONCE: usize = 32;

/// Bytes the bundle's two listings ask for: most folders fit, and each costs one credit.
const FIRST: u32 = 65536;

/// While no folder is asked for, an ECHO this often keeps the connection: the socket's read
/// timeout (60 s) would end it, and the next walk or rescan would sign in again, its first
/// folder listed by the system's client meanwhile.
pub const ECHO_EVERY: Duration = Duration::from_secs(30);

/// How long a share the server refused is taken as refused, before it is asked for again: a
/// NAS that just started answers before its volumes are there, and an encrypted share is
/// refused until someone unlocks it.
const REFUSED_FOR: Duration = Duration::from_secs(60);

/// How long a connection is kept with no folder asked for. Then it is closed: a Windows PC
/// shares among everyone 20 sessions, which an idle one should not hold for long. The share
/// rescans of a share in use come sooner than this.
pub const KEEP_IDLE: Duration = Duration::from_secs(600);

/// How long a server may say nothing at all, with folders asked for, before those who wait list
/// them another way: the socket's timeout is a minute, in which a walk would list nothing. A NAS
/// that wakes its disks takes longer than this, and then its folders are asked for twice, once.
pub const SILENT_AFTER: Duration = Duration::from_secs(5);

/// A server that lets fewer requests than this be in flight on a connection grants few credits:
/// each is used as it comes, for a smaller bundle or for the open alone, rather than kept until
/// there are enough for a whole bundle.
const FEW_CREDITS: usize = 48;

/// Frames of answers after which the credits granted are taken as what the server grants.
const FRAMES_TO_KNOW: u64 = 16;

/// The most folders in flight on one connection: past what servers grant credits for
/// (Windows ~670 folders, Samba 8192 credits), so that the credits decide.
const MOST_IN_FLIGHT: usize = 4096;

/// What a listing failed with that is about the folder, not the connection.
pub const STATUS_ACCESS_DENIED: u32 = 0xC000_0022;
pub const STATUS_OBJECT_NAME_NOT_FOUND: u32 = 0xC000_0034;
pub const STATUS_OBJECT_PATH_NOT_FOUND: u32 = 0xC000_003A;
pub const STATUS_NOT_A_DIRECTORY: u32 = 0xC000_0103;

/// What a server answers when it is short of resources: worth asking again later, not at once
/// and not another way.
pub const STATUS_INSUFFICIENT_RESOURCES: u32 = 0xC000_009A;
pub const STATUS_NETWORK_BUSY: u32 = 0xC000_00BF;
pub const STATUS_REQUEST_NOT_ACCEPTED: u32 = 0xC000_00D0;
pub const STATUS_TOO_MANY_OPENED_FILES: u32 = 0xC000_011F;
pub const STATUS_INSUFF_SERVER_RESOURCES: u32 = 0xC000_0205;

/// What ends the session, or the share's connection: signing in again is the way on.
pub const STATUS_NETWORK_NAME_DELETED: u32 = 0xC000_00C9;
pub const STATUS_USER_SESSION_DELETED: u32 = 0xC000_0203;
pub const STATUS_NETWORK_SESSION_EXPIRED: u32 = 0xC000_035C;

/// The kind of error for a folder the server was too busy to list (`server_busy`).
pub const BUSY: io::ErrorKind = io::ErrorKind::ResourceBusy;

/// Whether `status` says the server is short of resources (`BUSY`).
pub fn server_busy(status: u32) -> bool {
    matches!(
        status,
        STATUS_INSUFFICIENT_RESOURCES
            | STATUS_NETWORK_BUSY
            | STATUS_REQUEST_NOT_ACCEPTED
            | STATUS_TOO_MANY_OPENED_FILES
            | STATUS_INSUFF_SERVER_RESOURCES
    )
}

/// Whether `status` ends the connection's session or share: every request after it fails
/// the same way until the caller signs in again.
pub fn ends_session(status: u32) -> bool {
    matches!(
        status,
        STATUS_NETWORK_NAME_DELETED | STATUS_USER_SESSION_DELETED | STATUS_NETWORK_SESSION_EXPIRED
    )
}

/// The error for a folder the server refused with `status`: permission denied, not found,
/// not a folder and busy by their kinds, so that a caller tells them apart as for its own
/// client; anything else as `Other`, naming the status.
pub fn status_error(status: u32) -> io::Error {
    match status {
        STATUS_ACCESS_DENIED => io::Error::from(io::ErrorKind::PermissionDenied),
        STATUS_OBJECT_NAME_NOT_FOUND | STATUS_OBJECT_PATH_NOT_FOUND => {
            io::Error::from(io::ErrorKind::NotFound)
        }
        STATUS_NOT_A_DIRECTORY => io::Error::from(io::ErrorKind::NotADirectory),
        s if server_busy(s) => {
            io::Error::new(BUSY, format!("the server is busy: status {s:#010x}"))
        }
        s => err(format!("the server answered status {s:#010x}")),
    }
}

/// A connection that lists folders for callers on any thread. Dropping it ends its thread
/// once the folders in flight are answered.
pub struct Lister {
    req: Sender<Req>,
    wake: Sender<io::Result<Vec<u8>>>,
    now: Arc<Now>,
    asked: AtomicUsize,
    silent_after: Duration,
}

/// How long a connection is kept, and waited for (`Lister::keeping`).
#[derive(Clone, Copy, Debug)]
pub struct Keep {
    /// An ECHO this often while no folder is asked for.
    pub echo_every: Duration,
    /// Closed after this long with no folder asked for.
    pub idle: Duration,
    /// Silent, with folders asked for, once nothing has been heard for this long.
    pub silent_after: Duration,
}

impl Default for Keep {
    fn default() -> Self {
        Keep {
            echo_every: ECHO_EVERY,
            idle: KEEP_IDLE,
            silent_after: SILENT_AFTER,
        }
    }
}

/// What the serving thread tells the callers of the connection.
struct Now {
    lost: AtomicBool,
    /// Closed for having been idle: `lost`, but nothing went wrong.
    idled: AtomicBool,
    /// Folders wait for credits on a server that grants few.
    starved: AtomicBool,
    born: Instant,
    /// Since when an answer is awaited, or the last frame came if that is later: in
    /// microseconds since `born`, at least 1. 0 while none is awaited.
    heard: AtomicU64,
}

impl Now {
    fn micros(&self) -> u64 {
        (self.born.elapsed().as_micros() as u64).max(1)
    }

    /// The server was heard, or is about to be asked with nothing awaited so far.
    fn hear(&self) {
        self.heard.store(self.micros(), Ordering::Relaxed);
    }

    /// How long an answer has been awaited with nothing heard.
    fn silence(&self) -> Duration {
        match self.heard.load(Ordering::Relaxed) {
            0 => Duration::ZERO,
            at => Duration::from_micros(self.micros().saturating_sub(at)),
        }
    }
}

struct Req {
    /// The share, or `None` for the one the connection was opened to.
    share: Option<String>,
    path: String,
    reply: SyncSender<io::Result<Vec<Entry>>>,
    /// Gone once the caller has stopped waiting (`SILENT`): not sent any more.
    wanted: Weak<()>,
}

/// A share as the serving thread knows it.
enum Tree {
    Up(u32),
    /// Its TREE_CONNECT is in flight; the folders asked for meanwhile.
    Connecting(Vec<Req>),
    /// Refused, with the status, and when: every folder on it fails the same way for
    /// `REFUSED_FOR`.
    Refused(u32, Instant),
}

/// The kind of error for every listing once the connection is lost: a caller then lists with
/// its own client instead.
pub const LOST: io::ErrorKind = io::ErrorKind::ConnectionAborted;

/// The kind of error for a listing on a connection the server has gone silent on
/// (`SILENT_AFTER`). The connection may be heard again.
pub const SILENT: io::ErrorKind = io::ErrorKind::TimedOut;

impl Lister {
    /// Serve listings over `c`, on a thread of its own. While nothing is asked for, an ECHO
    /// every `ECHO_EVERY` keeps the connection, for `KEEP_IDLE`; then it is closed, and
    /// counts as lost.
    pub fn new(c: Conn) -> io::Result<Lister> {
        Lister::keeping(c, Keep::default())
    }

    /// `new`, kept as `keep` says.
    pub fn keeping(c: Conn, keep: Keep) -> io::Result<Lister> {
        let (req, rx) = channel();
        let wake = c.waker();
        let now = Arc::new(Now {
            lost: AtomicBool::new(false),
            idled: AtomicBool::new(false),
            starved: AtomicBool::new(false),
            born: Instant::now(),
            heard: AtomicU64::new(0),
        });
        let n = now.clone();
        std::thread::Builder::new()
            .name("dizzy-smb".into())
            .spawn(move || serve(c, rx, &n, keep))?;
        Ok(Lister {
            req,
            wake,
            now,
            asked: AtomicUsize::new(0),
            silent_after: keep.silent_after,
        })
    }

    /// The entries of the folder at `path` in the share the connection was opened to (`a\b`,
    /// or "" for its top), `.` and `..` left out. A folder the server refuses fails with
    /// `status_error`'s kinds; every listing fails with kind `LOST` once the connection has
    /// failed, and with kind `SILENT` while the server says nothing on it.
    pub fn list(&self, path: &str) -> io::Result<Vec<Entry>> {
        self.ask(None, path)
    }

    /// `list`, for a folder on `share` of the same server: connected to on this connection
    /// the first time one of its folders is asked for. A share the server refuses fails each
    /// of its folders with `status_error`'s kinds.
    pub fn list_in(&self, share: &str, path: &str) -> io::Result<Vec<Entry>> {
        self.ask(Some(share), path)
    }

    fn ask(&self, share: Option<&str>, path: &str) -> io::Result<Vec<Entry>> {
        let lost = || io::Error::new(LOST, "the connection to the share was lost");
        let silent = || io::Error::new(SILENT, "the server says nothing on the connection");
        if self.lost() {
            return Err(lost());
        }
        if self.silent() {
            return Err(silent());
        }
        let (reply, answer) = sync_channel(1);
        let wanted = Arc::new(());
        self.asked.fetch_add(1, Ordering::Relaxed);
        let got = (|| {
            self.req
                .send(Req {
                    share: share.map(str::to_string),
                    path: path.to_string(),
                    reply,
                    wanted: Arc::downgrade(&wanted),
                })
                .map_err(|_| lost())?;
            // The thread may be waiting for an answer from the server: wake it to send this.
            let _ = self.wake.send(Ok(Vec::new()));
            loop {
                // Until the server could be silent for long enough, had it said its last now.
                let left = self.silent_after.saturating_sub(self.now.silence());
                match answer.recv_timeout(left.max(Duration::from_millis(1))) {
                    Ok(got) => return got,
                    Err(RecvTimeoutError::Disconnected) => return Err(lost()),
                    Err(RecvTimeoutError::Timeout) if self.silent() => return Err(silent()),
                    Err(RecvTimeoutError::Timeout) => {}
                }
            }
        })();
        self.asked.fetch_sub(1, Ordering::Relaxed);
        got
    }

    /// Folders asked for and not answered yet: how busy this connection is.
    pub fn in_flight(&self) -> usize {
        self.asked.load(Ordering::Relaxed)
    }

    /// Whether the connection failed: every listing fails from then on.
    pub fn lost(&self) -> bool {
        self.now.lost.load(Ordering::Relaxed)
    }

    /// Whether it is `lost` only for having been closed after a while with nothing to list.
    pub fn idled(&self) -> bool {
        self.now.idled.load(Ordering::Relaxed)
    }

    /// Whether folders were asked for and the server has said nothing for a while: every
    /// listing fails until it is heard again.
    pub fn silent(&self) -> bool {
        self.now.silence() >= self.silent_after
    }

    /// Whether folders wait because the server grants this connection few credits: another
    /// connection has credits of its own.
    pub fn starved(&self) -> bool {
        self.now.starved.load(Ordering::Relaxed)
    }
}

impl Drop for Lister {
    fn drop(&mut self) {
        // Ends the thread's wait for requests, or its wait for answers.
        let _ = self.wake.send(Ok(Vec::new()));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Create,
    /// The first listing of a bundle.
    First,
    /// A listing after which "no more files" ends the folder.
    Rest,
}

/// A request to list more of an open folder that waits for credits.
#[derive(Clone, Copy, Debug)]
struct Later {
    slot: usize,
    file_id: [u8; 16],
    flags: u8,
}

struct Folder {
    /// The tree ID of its share.
    tree: u32,
    reply: SyncSender<io::Result<Vec<Entry>>>,
    entries: Vec<Entry>,
    file_id: Option<[u8; 16]>,
    /// The status the server refused the folder with, or a malformed answer.
    failed: Option<io::Error>,
    /// Opened alone, its first listing still to be asked for: not even an open and one listing
    /// fitted the credits granted.
    plain: bool,
    /// Answers still awaited for its open and listings; its close waits for all of them.
    awaited: u32,
    ended: bool,
    more: Option<u8>,
}

fn serve(mut c: Conn, rx: Receiver<Req>, now: &Now, keep: Keep) {
    let mut slots: Vec<Option<Folder>> = Vec::new();
    let mut waiting: VecDeque<Req> = VecDeque::new();
    if let Err(e) = serve_on(&mut c, &rx, &mut slots, &mut waiting, now, keep) {
        now.lost.store(true, Ordering::Relaxed);
        // Closed now: the server counts the session until then, and the lister may be kept
        // long after.
        drop(c);
        let fail = |reply: SyncSender<io::Result<Vec<Entry>>>| {
            let _ = reply.send(Err(io::Error::new(LOST, e.to_string())));
        };
        for f in slots.into_iter().flatten() {
            fail(f.reply);
        }
        for r in waiting {
            fail(r.reply);
        }
        // Callers that sent before seeing `lost` are answered until the lister is dropped.
        while let Ok(r) = rx.recv() {
            fail(r.reply);
        }
    }
}

/// Answer the requests from `rx` until every sender is gone and nothing is in flight.
fn serve_on(
    c: &mut Conn,
    rx: &Receiver<Req>,
    slots: &mut Vec<Option<Folder>>,
    waiting: &mut VecDeque<Req>,
    now: &Now,
    keep: Keep,
) -> io::Result<()> {
    let buffer: u32 = if c.multi_credit() { 1 << 20 } else { 65536 };
    let buffer = buffer.clamp(1, c.max_transact.clamp(1, 16 << 20));
    let charge = (1 + (buffer - 1) / 65536) as u16;
    let first = buffer.min(FIRST);
    let mut free: Vec<usize> = Vec::new();
    let mut busy = 0usize;
    // What each request in flight is for; `None` for a close or an ECHO, which nothing waits on.
    let mut pending: HashMap<u64, Option<(usize, Kind)>> = HashMap::new();
    let mut later: VecDeque<Later> = VecDeque::new();
    let mut closes: Vec<(u32, [u8; 16])> = Vec::new();
    let mut parsed = Vec::new();
    let mut open = true;
    // Shares by their names in lower case (servers compare them so), and the TREE_CONNECTs
    // in flight by message ID.
    let mut trees: HashMap<String, Tree> = HashMap::new();
    let mut connecting: HashMap<u64, String> = HashMap::new();
    let own_tree = c.tree_id();
    let mut frames = 0u64;
    let mut most_granted = 0usize;
    // Since when nothing has been asked for, while nothing is.
    let mut quiet_since: Option<Instant> = None;
    loop {
        // Every request sent so far, without waiting.
        loop {
            match rx.try_recv() {
                Ok(r) => {
                    quiet_since = None;
                    waiting.push_back(r);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    open = false;
                    break;
                }
            }
        }
        if now.heard.load(Ordering::Relaxed) == 0 && !(waiting.is_empty() && pending.is_empty()) {
            now.hear();
        }
        // Whether the server grants few credits: the most seen at hand and in use together (a
        // request for a large listing uses several, and counts as one).
        most_granted = most_granted.max(c.credits() as usize + pending.len() + connecting.len());
        let few = most_granted < FEW_CREDITS;
        let granted = c.credits() as usize;
        // With folders to list, closes wait for a full batch: each batch is a round trip, which a
        // server that grants few credits takes instead of a folder.
        let idle =
            pending.is_empty() && connecting.is_empty() && waiting.is_empty() && later.is_empty();
        if (closes.len() >= CLOSES_AT_ONCE || (!closes.is_empty() && idle)) && granted >= 1 {
            let n = closes.len().min(granted).min(CLOSES_AT_ONCE);
            let bodies: Vec<(u32, Vec<u8>)> = closes
                .drain(..n)
                .map(|(tree, id)| (tree, wire::close(id)))
                .collect();
            let reqs: Vec<_> = bodies
                .iter()
                .map(|(tree, b)| (*tree, wire::CLOSE, 1, b.as_slice()))
                .collect();
            for id in c.send_each(&reqs, false)? {
                pending.insert(id, None);
            }
        }
        while let Some(&l) = later.front() {
            let credits = c.credits();
            let idle = pending.is_empty() && connecting.is_empty();
            let (cost, size) = if credits >= u32::from(charge) {
                (charge, buffer)
            } else if credits >= 1 && (idle || few) {
                // Nothing in flight will grant more credits, or not soon: list with what is
                // granted, as every other folder waits behind this one.
                let n = credits as u16;
                (n, buffer.min(u32::from(n) * 65536))
            } else {
                break;
            };
            later.pop_front();
            let tree = slots[l.slot].as_ref().map_or(own_tree, |f| f.tree);
            let body = wire::query_directory(l.file_id, l.flags, size);
            let ids = c.send_to(tree, &[(wire::QUERY_DIRECTORY, cost, body)], false)?;
            pending.insert(ids[0], Some((l.slot, Kind::Rest)));
        }
        while later.is_empty() && busy < MOST_IN_FLIGHT {
            let Some(r) = waiting.pop_front() else {
                break;
            };
            if r.wanted.strong_count() == 0 {
                continue;
            }
            // The folder's share: connected, refused, or to connect to first.
            let tree = match &r.share {
                None if own_tree != 0 => own_tree,
                None => {
                    let _ = r.reply.send(Err(err("no share named for the folder")));
                    continue;
                }
                Some(name) => {
                    let key = name.to_lowercase();
                    if matches!(trees.get(&key),
                        Some(Tree::Refused(_, at)) if at.elapsed() >= REFUSED_FOR)
                    {
                        trees.remove(&key);
                    }
                    match trees.get_mut(&key) {
                        Some(Tree::Up(id)) => *id,
                        Some(Tree::Refused(status, _)) => {
                            let _ = r.reply.send(Err(status_error(*status)));
                            continue;
                        }
                        Some(Tree::Connecting(asked)) => {
                            asked.push(r);
                            continue;
                        }
                        None => {
                            if c.credits() < 1 {
                                waiting.push_front(r);
                                break;
                            }
                            let body = c.tree_connect_request(name);
                            let ids = c.send_to(0, &[(wire::TREE_CONNECT, 1, body)], false)?;
                            connecting.insert(ids[0], key.clone());
                            trees.insert(key, Tree::Connecting(vec![r]));
                            continue;
                        }
                    }
                }
            };
            // The open and two listings; with fewer credits and no more to come soon, the open
            // and one listing, or the open alone.
            let idle = pending.is_empty() && connecting.is_empty();
            let bundle = match c.credits() {
                n @ (1 | 2) if idle || few => n,
                0..=2 => {
                    waiting.push_front(r);
                    break;
                }
                _ => 3,
            };
            let slot = free.pop().unwrap_or_else(|| {
                slots.push(None);
                slots.len() - 1
            });
            let open_req = (wire::CREATE, 1, wire::create_dir(&r.path));
            slots[slot] = Some(Folder {
                tree,
                reply: r.reply,
                entries: Vec::new(),
                file_id: None,
                failed: None,
                plain: bundle == 1,
                awaited: bundle,
                ended: false,
                more: None,
            });
            busy += 1;
            let q = |flags| {
                (
                    wire::QUERY_DIRECTORY,
                    1,
                    wire::query_directory(wire::RELATED_FILE, flags, first),
                )
            };
            let (reqs, kinds): (Vec<_>, &[Kind]) = match bundle {
                1 => (vec![open_req], &[Kind::Create]),
                2 => (
                    vec![open_req, q(wire::RESTART_SCANS)],
                    &[Kind::Create, Kind::Rest],
                ),
                _ => (
                    vec![open_req, q(wire::RESTART_SCANS), q(0)],
                    &[Kind::Create, Kind::First, Kind::Rest],
                ),
            };
            let ids = c.send_to(tree, &reqs, bundle > 1)?;
            pending.extend(ids.into_iter().zip(kinds.iter().map(|k| Some((slot, *k)))));
        }
        // The first answers grant the credits, so only later is a wait for them the server's way.
        let starved = few && frames >= FRAMES_TO_KNOW && !(waiting.is_empty() && later.is_empty());
        now.starved.store(starved, Ordering::Relaxed);
        if pending.is_empty() && connecting.is_empty() {
            if !closes.is_empty() && waiting.is_empty() && later.is_empty() && c.credits() >= 1 {
                // What waited has been let go of: the closes are next.
                continue;
            }
            if !later.is_empty() || busy > 0 {
                return Err(err(format!(
                    "nothing in flight and {} credits granted: {busy} folders open, {} \
                     requests waiting",
                    c.credits(),
                    later.len()
                )));
            }
            if !waiting.is_empty() {
                // No credits at all with nothing in flight: the server will grant none.
                return Err(err("the server granted no credits"));
            }
            if !open {
                return Ok(());
            }
            now.heard.store(0, Ordering::Relaxed);
            // Nothing to do: wait for a request (a wake-up frame comes with each), keeping the
            // connection with an ECHO now and then for a while.
            let since = *quiet_since.get_or_insert_with(Instant::now);
            match rx.recv_timeout(keep.echo_every) {
                Ok(r) => {
                    quiet_since = None;
                    waiting.push_back(r);
                }
                Err(RecvTimeoutError::Timeout) if since.elapsed() >= keep.idle => {
                    now.idled.store(true, Ordering::Relaxed);
                    return Err(io::Error::new(
                        LOST,
                        "closed after a while with nothing to list",
                    ));
                }
                Err(RecvTimeoutError::Timeout) => {
                    if c.credits() >= 1 {
                        let ids = c.send(&[(wire::ECHO, 1, wire::echo())], false)?;
                        // Answered like a batched close: nothing waits on it.
                        pending.insert(ids[0], None);
                    }
                }
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
            continue;
        }
        let frame = c.recv()?;
        if frame.is_empty() {
            continue;
        }
        now.hear();
        frames += 1;
        for r in wire::responses(&frame).map_err(err)? {
            if r.interim() {
                continue;
            }
            if ends_session(r.status) {
                return Err(io::Error::new(
                    LOST,
                    format!("the server ended the session: status {:#010x}", r.status),
                ));
            }
            if let Some(key) = connecting.remove(&r.message_id) {
                let (now, status) = match c.tree_connected(&r) {
                    Ok(id) => (Tree::Up(id), wire::STATUS_SUCCESS),
                    // A share that needs what this connection lacks (encryption) is refused as
                    // the server would refuse it.
                    Err(_) if r.status == wire::STATUS_SUCCESS => (
                        Tree::Refused(STATUS_ACCESS_DENIED, Instant::now()),
                        STATUS_ACCESS_DENIED,
                    ),
                    Err(_) => (Tree::Refused(r.status, Instant::now()), r.status),
                };
                // A share the server was too busy to connect to is asked for again with the
                // next folder on it, not refused for good.
                let was = if server_busy(status) {
                    trees.remove(&key)
                } else {
                    trees.insert(key, now)
                };
                if let Some(Tree::Connecting(asked)) = was {
                    if status == wire::STATUS_SUCCESS {
                        // Asked first, so listed first.
                        for a in asked.into_iter().rev() {
                            waiting.push_front(a);
                        }
                    } else {
                        for a in asked {
                            let _ = a.reply.send(Err(status_error(status)));
                        }
                    }
                }
                continue;
            }
            let Some(Some((slot, kind))) = pending.remove(&r.message_id) else {
                continue;
            };
            let Some(f) = slots[slot].as_mut() else {
                continue;
            };
            f.awaited -= 1;
            match kind {
                Kind::Create => {
                    let id = if r.status == wire::STATUS_SUCCESS {
                        r.body().get(64..80).map(|s| s.try_into().unwrap())
                    } else {
                        None
                    };
                    if id.is_some() {
                        f.file_id = id;
                        if f.plain {
                            f.more = Some(wire::RESTART_SCANS);
                        }
                    } else {
                        if f.failed.is_none() {
                            f.failed = Some(if r.status == wire::STATUS_SUCCESS {
                                err("an open answer too short to hold the file ID")
                            } else {
                                status_error(r.status)
                            });
                        }
                        f.ended = true;
                    }
                }
                Kind::First | Kind::Rest => {
                    if f.failed.is_none() {
                        match r.status {
                            wire::STATUS_SUCCESS => {
                                parsed.clear();
                                let off = r.u16_at(2) as usize;
                                let len = r.u32_at(4) as usize;
                                match wire::entries(r.buffer(off, len), &mut parsed) {
                                    Ok(()) => f.entries.append(&mut parsed),
                                    Err(e) => f.failed = Some(err(e)),
                                }
                            }
                            wire::STATUS_NO_MORE_FILES => {}
                            s => f.failed = Some(status_error(s)),
                        }
                    }
                    if kind == Kind::Rest {
                        if f.failed.is_some() || r.status != wire::STATUS_SUCCESS {
                            f.ended = true;
                        } else {
                            f.more = Some(0);
                        }
                    }
                }
            }
            if f.ended && f.awaited == 0 {
                // Listed to the end, or failed: answer now, close after.
                let got = match f.failed.take() {
                    Some(e) => Err(e),
                    None => Ok(std::mem::take(&mut f.entries)),
                };
                let _ = f.reply.send(got);
                closes.extend(f.file_id.map(|id| (f.tree, id)));
                slots[slot] = None;
                busy -= 1;
                free.push(slot);
            } else if let (false, Some(flags), Some(file_id)) = (f.ended, f.more, f.file_id) {
                f.more = None;
                f.awaited += 1;
                later.push_back(Later {
                    slot,
                    file_id,
                    flags,
                });
            }
        }
    }
}
