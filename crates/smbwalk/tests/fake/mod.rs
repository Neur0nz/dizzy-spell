//! An SMB server of a few hundred lines on this machine, serving folders held in memory, that
//! misbehaves as told (`Ways`): so that every way the client takes is tested without a real
//! server.

use smbwalk::crypt::{Crypt, AES_128_CCM};
use smbwalk::{sign, wire};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

const SESSION: u64 = 0x5E55;
const SESSION_KEY: [u8; 16] = [7; 16];
/// The most bytes one request may ask for.
const MAX_TRANSACT: u32 = 1 << 20;

/// How the server behaves.
#[derive(Clone)]
pub struct Ways {
    pub dialect: u16,
    /// Signs its answers, and requires signed requests (3.0 or later).
    pub sign: bool,
    /// Requires encryption of the whole session (3.0 or later).
    pub encrypt: bool,
    /// The most credits a connection holds at once; 0 grants none after the sign-in.
    pub credits: u32,
    /// Requests may cost more than one credit.
    pub large_mtu: bool,
    /// Answers the requests at hand last first, each in a frame of its own.
    pub backwards: bool,
    /// Changes a byte of every listing after signing it.
    pub tamper: bool,
    /// Answers listings unencrypted and unsigned, on any session.
    pub bare: bool,
    /// Closes each connection after this many frames.
    pub cut_after: Option<usize>,
    /// Says nothing, on any connection, while this is set.
    pub mute: Arc<AtomicBool>,
}

impl Default for Ways {
    fn default() -> Self {
        Ways {
            dialect: 0x0210,
            sign: false,
            encrypt: false,
            credits: 512,
            large_mtu: true,
            backwards: false,
            tamper: false,
            bare: false,
            cut_after: None,
            mute: Arc::default(),
        }
    }
}

#[derive(Default)]
pub struct Share {
    /// Each folder by its path (`a\b`, "" for the top): names, sizes, and whether a folder.
    pub folders: BTreeMap<String, Vec<(String, u64, bool)>>,
    /// Folders whose open fails with a status.
    pub refused: HashMap<String, u32>,
    /// The status its TREE_CONNECT fails with.
    pub connect: Option<u32>,
    /// Its folders are only served encrypted.
    pub encrypt: bool,
}

impl Share {
    /// A share with these folders and files: a path ending in `\` is a folder.
    pub fn of(paths: &[&str]) -> Share {
        let mut s = Share::default();
        s.folders.insert(String::new(), Vec::new());
        for p in paths {
            s.add(p);
        }
        s
    }

    pub fn add(&mut self, path: &str) {
        let (path, folder) = match path.strip_suffix('\\') {
            Some(p) => (p, true),
            None => (path, false),
        };
        let (dir, name) = path.rsplit_once('\\').unwrap_or(("", path));
        self.folders.get_mut(dir).expect("its folder first").push((
            name.into(),
            if folder { 0 } else { path.len() as u64 },
            folder,
        ));
        if folder {
            self.folders.insert(path.into(), Vec::new());
        }
    }
}

/// What the server saw.
#[derive(Default)]
pub struct Seen {
    /// Requests by command.
    pub requests: HashMap<u16, usize>,
    /// Connections made, those whose client closed them, and folders open now.
    pub connections: usize,
    pub closed: usize,
    pub open: usize,
    /// What a client must never do, in words.
    pub wrong: Vec<String>,
}

pub struct Fake {
    pub port: u16,
    shares: Arc<Mutex<BTreeMap<String, Share>>>,
    seen: Arc<Mutex<Seen>>,
}

impl Fake {
    pub fn new<const N: usize>(ways: Ways, shares: [(&str, Share); N]) -> Fake {
        let l = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let fake = Fake {
            port: l.local_addr().unwrap().port(),
            shares: Arc::new(Mutex::new(
                shares.into_iter().map(|(n, s)| (n.into(), s)).collect(),
            )),
            seen: Arc::default(),
        };
        let (shares, seen) = (fake.shares.clone(), fake.seen.clone());
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                s.set_nodelay(true).unwrap();
                let (ways, shares, seen) = (ways.clone(), shares.clone(), seen.clone());
                std::thread::spawn(move || {
                    seen.lock().unwrap().connections += 1;
                    let end = Session::new(ways, shares, seen.clone(), s).serve();
                    let mut seen = seen.lock().unwrap();
                    if end.is_ok() {
                        seen.closed += 1;
                    }
                });
            }
        });
        fake
    }

    /// A signed-in connection, to no share.
    pub fn connect(&self) -> io::Result<smbwalk::Conn> {
        smbwalk::Conn::connect("127.0.0.1", self.port, &mut Fixed, smbwalk::Want::default())
    }

    pub fn lister(&self) -> smbwalk::Lister {
        smbwalk::Lister::new(self.connect().unwrap()).unwrap()
    }

    /// Change a share while the server runs.
    pub fn change(&self, share: &str, f: impl FnOnce(&mut Share)) {
        f(self.shares.lock().unwrap().get_mut(share).unwrap());
    }

    pub fn seen(&self) -> MutexGuard<'_, Seen> {
        self.seen.lock().unwrap()
    }

    pub fn requests(&self, command: u16) -> usize {
        self.seen().requests.get(&command).copied().unwrap_or(0)
    }

    /// Wait up to a few seconds for `done` to hold of what the server saw.
    pub fn wait_for(&self, done: impl Fn(&Seen) -> bool) -> bool {
        for _ in 0..500 {
            if done(&self.seen()) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }
}

/// A sign-in the server always takes.
struct Fixed;

impl smbwalk::auth::Auth for Fixed {
    fn step(&mut self, _: Option<&[u8]>) -> io::Result<Vec<u8>> {
        Ok(vec![1])
    }
    fn session_key(&self) -> io::Result<Vec<u8>> {
        Ok(SESSION_KEY.to_vec())
    }
    fn done(&self) -> bool {
        true
    }
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(b[at..at + 2].try_into().unwrap())
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

/// The text at `off` (from the message's start), `len` bytes of UTF-16.
fn text(msg: &[u8], off: u16, len: u16) -> String {
    let units: Vec<u16> = msg[off as usize..][..len as usize]
        .chunks(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    String::from_utf16(&units).unwrap()
}

/// A body of `len` bytes, zeros but for its structure size and the values put at offsets.
fn body(size: u16, len: usize, put: &[(usize, &[u8])]) -> Vec<u8> {
    let mut b = vec![0; len];
    b[..2].copy_from_slice(&size.to_le_bytes());
    for (at, v) in put {
        b[*at..at + v.len()].copy_from_slice(v);
    }
    b
}

fn read_frame(s: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut len = [0; 4];
    s.read_exact(&mut len)?;
    let mut frame = vec![0; u32::from_be_bytes(len) as usize];
    s.read_exact(&mut frame)?;
    Ok(frame)
}

struct Open {
    share: String,
    path: String,
    /// The next entry to list.
    at: usize,
}

struct Session {
    ways: Ways,
    shares: Arc<Mutex<BTreeMap<String, Share>>>,
    seen: Arc<Mutex<Seen>>,
    socket: TcpStream,
    signing: Option<[u8; 16]>,
    crypt: Option<Crypt>,
    trees: Vec<String>,
    opens: HashMap<u64, Open>,
    next_open: u64,
    /// Message IDs granted and not used.
    window: HashSet<u64>,
    granted: u64,
}

impl Session {
    fn new(
        ways: Ways,
        shares: Arc<Mutex<BTreeMap<String, Share>>>,
        seen: Arc<Mutex<Seen>>,
        socket: TcpStream,
    ) -> Session {
        Session {
            ways,
            shares,
            seen,
            socket,
            signing: None,
            crypt: None,
            trees: Vec::new(),
            opens: HashMap::new(),
            next_open: 1,
            window: HashSet::from([0]),
            granted: 1,
        }
    }

    /// Answer until the client closes the connection (`Ok`) or breaks the protocol.
    fn serve(mut self) -> io::Result<()> {
        let (tx, rx) = channel();
        let mut r = self.socket.try_clone()?;
        std::thread::spawn(move || {
            while let Ok(f) = read_frame(&mut r) {
                if tx.send(f).is_err() {
                    return;
                }
            }
        });
        let mut frames = 0;
        while let Ok(frame) = rx.recv() {
            while self.ways.mute.load(Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
            }
            frames += 1;
            if self.ways.cut_after.is_some_and(|n| frames > n) {
                let _ = self.socket.shutdown(Shutdown::Both);
                break;
            }
            if let Err(e) = self.take(frame, &rx) {
                self.seen.lock().unwrap().wrong.push(e.to_string());
                let _ = self.socket.shutdown(Shutdown::Both);
                return Err(e);
            }
        }
        self.seen.lock().unwrap().open -= self.opens.len();
        Ok(())
    }

    /// Answer a frame, and with `backwards` those that come right after it.
    fn take(&mut self, frame: Vec<u8>, rx: &Receiver<Vec<u8>>) -> io::Result<()> {
        let mut answers = self.answer_all(frame)?;
        if self.ways.backwards {
            while let Ok(f) = rx.recv_timeout(Duration::from_millis(2)) {
                answers.extend(self.answer_all(f)?);
            }
            answers.reverse();
        }
        for a in answers {
            let mut out = (a.len() as u32).to_be_bytes().to_vec();
            out.extend(a);
            // The client may have closed: the next read says so.
            let _ = self.socket.write_all(&out);
        }
        Ok(())
    }

    /// The answers to a frame's requests, each as it goes on the wire.
    fn answer_all(&mut self, frame: Vec<u8>) -> io::Result<Vec<Vec<u8>>> {
        let encrypted = frame.starts_with(b"\xfdSMB");
        let frame = match (&self.crypt, encrypted) {
            (Some(k), true) => k.open(&frame).map_err(io::Error::other)?,
            (None, true) => return Err(io::Error::other("encrypted without keys")),
            (_, false) => frame,
        };
        let mut out = Vec::new();
        let mut at = 0;
        // The file the compound's requests act on, or why its open failed.
        let mut related = Err(wire::STATUS_NO_MORE_FILES);
        loop {
            let next = u32_at(&frame, at + 20) as usize;
            let msg = &frame[at..if next == 0 { frame.len() } else { at + next }];
            let (status, body) = self.answer(msg, encrypted, &mut related)?;
            out.push(self.wrap(msg, status, &body, encrypted)?);
            if u16_at(msg, 12) == wire::SESSION_SETUP {
                self.keys();
            }
            if next == 0 {
                return Ok(out);
            }
            at += next;
        }
    }

    /// The keys of the session just signed in to.
    fn keys(&mut self) {
        let d = self.ways.dialect;
        if self.ways.sign {
            self.signing = Some(sign::signing_key(&SESSION_KEY, d, &[0; 64]));
        }
        if d >= 0x0300 {
            self.crypt = Some(Crypt::new(AES_128_CCM, &SESSION_KEY, d, &[0; 64], 9).other_side());
        }
    }

    /// The answer to one request as it goes on the wire: with its credits, signed or
    /// encrypted.
    fn wrap(
        &mut self,
        msg: &[u8],
        status: u32,
        body: &[u8],
        encrypted: bool,
    ) -> io::Result<Vec<u8>> {
        // The message IDs it costs must have been granted, as Windows checks.
        let id = u64_at(msg, 24);
        for i in 0..u64::from(u16_at(msg, 6).max(1)) {
            if !self.window.remove(&(id + i)) {
                return Err(io::Error::other(format!("message {id} was not granted")));
            }
        }
        let command = u16_at(msg, 12);
        // The sign-in and the share's connection are granted a credit whatever `credits` says.
        let most = match command {
            wire::NEGOTIATE | wire::SESSION_SETUP => self.ways.credits.max(1),
            _ => self.ways.credits,
        };
        let room = most.saturating_sub(self.window.len() as u32);
        let grant = room.min(u32::from(u16_at(msg, 14)));
        for _ in 0..grant {
            self.window.insert(self.granted);
            self.granted += 1;
        }
        let mut out = Vec::new();
        wire::put_header(
            &mut out,
            &wire::Hdr {
                command,
                credit_charge: u16_at(msg, 6),
                credit_request: grant as u16,
                flags: wire::FLAG_RESPONSE,
                message_id: id,
                tree_id: u32_at(msg, 36),
                session_id: SESSION,
            },
        );
        out[8..12].copy_from_slice(&status.to_le_bytes());
        out.extend(body);
        // A TREE_CONNECT's answer carries the tree's ID in its header.
        if command == wire::TREE_CONNECT {
            out[36..40].copy_from_slice(&(self.trees.len() as u32).to_le_bytes());
        }
        let listing = command == wire::QUERY_DIRECTORY && status == wire::STATUS_SUCCESS;
        if listing && self.ways.bare {
            return Ok(out);
        }
        if let (Some(k), false) = (&self.signing, encrypted) {
            sign::sign(k, &mut out);
        }
        if listing && self.ways.tamper {
            *out.last_mut().unwrap() ^= 0x20;
        }
        if encrypted {
            out = self.crypt.as_mut().unwrap().seal(SESSION, &out);
        }
        Ok(out)
    }

    fn answer(
        &mut self,
        msg: &[u8],
        encrypted: bool,
        related: &mut Result<u64, u32>,
    ) -> io::Result<(u32, Vec<u8>)> {
        let command = u16_at(msg, 12);
        let b = &msg[wire::HEADER..];
        let signed_in = !matches!(command, wire::NEGOTIATE | wire::SESSION_SETUP);
        if signed_in && self.ways.encrypt && !encrypted {
            return Err(io::Error::other("a request not encrypted"));
        }
        if let (Some(k), true, false) = (&self.signing, signed_in, encrypted) {
            if !sign::verify(k, msg) {
                return Err(io::Error::other("a request not signed"));
            }
        }
        *self
            .seen
            .lock()
            .unwrap()
            .requests
            .entry(command)
            .or_default() += 1;
        let error = |status| Ok((status, body(9, 9, &[])));
        // The file a request names, in a related compound the one opened before it.
        let file =
            |at: usize, related: &Result<u64, u32>| match b[at..at + 16] == wire::RELATED_FILE {
                true => *related,
                false => Ok(u64_at(b, at)),
            };
        match command {
            wire::NEGOTIATE => {
                let caps = if self.ways.large_mtu { 0x4u32 } else { 0 }
                    | if self.ways.dialect >= 0x0300 { 0x40 } else { 0 };
                let security = if self.ways.sign { 3u16 } else { 1 };
                let put: [(usize, &[u8]); 4] = [
                    (2, &security.to_le_bytes()),
                    (4, &self.ways.dialect.to_le_bytes()),
                    (24, &caps.to_le_bytes()),
                    (28, &MAX_TRANSACT.to_le_bytes()),
                ];
                Ok((wire::STATUS_SUCCESS, body(65, 65, &put)))
            }
            wire::SESSION_SETUP => {
                let flags = if self.ways.encrypt { 4u16 } else { 0 };
                Ok((
                    wire::STATUS_SUCCESS,
                    body(9, 9, &[(2, &flags.to_le_bytes())]),
                ))
            }
            wire::TREE_CONNECT => {
                let unc = text(msg, u16_at(b, 4), u16_at(b, 6));
                let name = unc.rsplit('\\').next().unwrap().to_lowercase();
                let shares = self.shares.lock().unwrap();
                let Some(share) = shares.get(&name) else {
                    return error(0xC000_00CC); // STATUS_BAD_NETWORK_NAME
                };
                if let Some(status) = share.connect {
                    return error(status);
                }
                self.trees.push(name);
                let flags = if share.encrypt { 0x8000u32 } else { 0 };
                Ok((
                    wire::STATUS_SUCCESS,
                    body(16, 16, &[(2, &[1]), (4, &flags.to_le_bytes())]),
                ))
            }
            wire::CREATE => {
                let name = self.trees[u32_at(msg, 36) as usize - 1].clone();
                let path = text(msg, u16_at(b, 44), u16_at(b, 46));
                let shares = self.shares.lock().unwrap();
                let share = &shares[&name];
                if share.encrypt && !encrypted {
                    return Err(io::Error::other("a request not encrypted to its share"));
                }
                let status = match share.refused.get(&path) {
                    Some(status) => *status,
                    None if share.folders.contains_key(&path) => {
                        let id = self.next_open;
                        self.next_open += 1;
                        self.opens.insert(
                            id,
                            Open {
                                share: name,
                                path,
                                at: 0,
                            },
                        );
                        self.seen.lock().unwrap().open += 1;
                        *related = Ok(id);
                        let put: [(usize, &[u8]); 1] = [(64, &id.to_le_bytes())];
                        return Ok((wire::STATUS_SUCCESS, body(89, 89, &put)));
                    }
                    None => 0xC000_0034, // STATUS_OBJECT_NAME_NOT_FOUND
                };
                *related = Err(status);
                error(status)
            }
            wire::QUERY_DIRECTORY => {
                let id = match file(8, related) {
                    Ok(id) => id,
                    Err(status) => return error(status),
                };
                let most = u32_at(b, 28);
                if most > 65536 * u32::from(u16_at(msg, 6).max(1)) || most > MAX_TRANSACT {
                    return Err(io::Error::other("more bytes asked for than paid for"));
                }
                let Some(open) = self.opens.get_mut(&id) else {
                    return Err(io::Error::other("a listing of a closed folder"));
                };
                if b[3] & wire::RESTART_SCANS != 0 {
                    open.at = 0;
                }
                let shares = self.shares.lock().unwrap();
                let data = listing(
                    &shares[&open.share].folders[&open.path],
                    &mut open.at,
                    most as usize,
                );
                if data.is_empty() {
                    return error(wire::STATUS_NO_MORE_FILES);
                }
                let off = (wire::HEADER + 8) as u16;
                let len = data.len() as u32;
                let mut out = body(9, 8, &[(2, &off.to_le_bytes()), (4, &len.to_le_bytes())]);
                out.extend(data);
                Ok((wire::STATUS_SUCCESS, out))
            }
            wire::CLOSE => {
                let id = file(8, related).expect("a close names its file");
                if self.opens.remove(&id).is_none() {
                    return Err(io::Error::other("a close of a closed folder"));
                }
                self.seen.lock().unwrap().open -= 1;
                Ok((wire::STATUS_SUCCESS, body(60, 60, &[])))
            }
            wire::ECHO => Ok((wire::STATUS_SUCCESS, body(4, 4, &[]))),
            c => Err(io::Error::other(format!("command {c:#x}"))),
        }
    }
}

/// The entries from `at` on that fit `most` bytes, `.` and `..` first.
fn listing(entries: &[(String, u64, bool)], at: &mut usize, most: usize) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut last = 0;
    loop {
        let (name, size, folder) = match *at {
            0 => (".", 0, true),
            1 => ("..", 0, true),
            n => match entries.get(n - 2) {
                Some((name, size, folder)) => (name.as_str(), *size, *folder),
                None => break,
            },
        };
        let name = wire::utf16(name);
        let start = out.len().next_multiple_of(8);
        if start + 68 + name.len() > most {
            break;
        }
        if start > 0 {
            out.resize(start, 0);
            out[last..last + 4].copy_from_slice(&((start - last) as u32).to_le_bytes());
        }
        last = start;
        out.resize(start + 68, 0);
        out[start + 40..start + 48].copy_from_slice(&size.to_le_bytes());
        let attributes = if folder {
            wire::ATTRIBUTE_DIRECTORY
        } else {
            0x80
        };
        out[start + 56..start + 60].copy_from_slice(&attributes.to_le_bytes());
        out[start + 60..start + 64].copy_from_slice(&(name.len() as u32).to_le_bytes());
        out.extend(name);
        *at += 1;
    }
    out
}
