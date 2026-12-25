//! A connection to a server: negotiate, sign in, connect to one share or more, and send
//! requests within the credits granted, signed or encrypted as the session needs.

use crate::{auth, crypt, sign, wire};
use std::io::{self, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::{channel, Receiver, Sender};
use wire::{Hdr, Resp};

pub(crate) fn err(s: impl Into<String>) -> io::Error {
    io::Error::other(s.into())
}

/// Why `Conn::connect` could not reach the server at all (no name, no route, no answer, the
/// connection refused): before anything was sent, so the server saw no sign-in.
#[derive(Debug)]
pub struct Unreached(pub(crate) io::Error);

impl std::fmt::Display for Unreached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the server could not be reached: {}", self.0)
    }
}

impl std::error::Error for Unreached {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

/// Whether `e` is `Conn::connect` failing to reach the server (`Unreached`).
pub fn unreached(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<Unreached>())
}

/// A signed-in connection to a server, and the share `open` connected to.
pub struct Conn {
    w: TcpStream,
    /// The server's name as connected to, for the paths of shares (`\\host\share`).
    host: String,
    rx: Receiver<io::Result<Vec<u8>>>,
    /// Into `rx` from elsewhere than the socket: an empty frame wakes a `recv` that waits.
    wake: Sender<io::Result<Vec<u8>>>,
    next_id: u64,
    credits: u32,
    session_id: u64,
    tree_id: u32,
    pub dialect: u16,
    pub max_transact: u32,
    /// The server's SMB2_GLOBAL_CAP_LARGE_MTU: requests may cost more than one credit.
    large_mtu: bool,
    /// The signing key, once signed in, when requests are signed.
    key: Option<[u8; 16]>,
    /// The session's encryption keys, when the server can encrypt (SMB 3).
    crypt: Option<crypt::Crypt>,
    /// Requests are encrypted: the session or the share requires it, or `Want::encrypt`.
    encrypting: bool,
    /// The message ID of the first encrypted request, once `encrypting`.
    encrypted_from: u64,
    /// The last request's message, as sent (for the preauthentication hash).
    last_sent: Vec<u8>,
}

/// What a connection asks of the server beyond listing.
#[derive(Clone, Copy, Debug)]
pub struct Want {
    /// Sign requests even where the server does not require it.
    pub sign: bool,
    /// Encrypt requests even where the server does not require it.
    pub encrypt: bool,
    /// The highest dialect offered: 0x0311 for all, lower to test an older server's ways.
    pub max_dialect: u16,
}

impl Default for Want {
    fn default() -> Self {
        Want {
            sign: false,
            encrypt: false,
            max_dialect: 0x0311,
        }
    }
}

/// What a request asks of the server's credits: the server grants up to its own limit.
const CREDIT_REQUEST: u16 = 64;

/// How long the connection may stay silent before it is taken as lost: a socket timeout, so it
/// counts idle time too (a `Conn` left unused this long fails its next request). As long as
/// Windows' own client waits for an answer: a NAS that wakes its disks takes ten to thirty
/// seconds, and one that lost its power never says so.
const READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// How long connecting to each of the server's addresses may take: the system's own limit is
/// 21 s on Windows and minutes on Linux, and every folder of the walk waits meanwhile.
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Connect to the first of the server's addresses that answers.
fn reach(host: &str, port: u16) -> io::Result<TcpStream> {
    let mut last = io::Error::new(io::ErrorKind::NotFound, "the name has no address");
    for a in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&a, CONNECT_TIMEOUT) {
            Ok(s) => return Ok(s),
            Err(e) => last = e,
        }
    }
    Err(last)
}

impl Conn {
    /// Connect to `host:port`, sign in through `auth` and connect to `share`. Requests are
    /// signed and encrypted as the server requires, or as `want` asks.
    pub fn open(
        host: &str,
        port: u16,
        share: &str,
        auth: &mut dyn auth::Auth,
        want: Want,
    ) -> io::Result<Conn> {
        let mut c = Conn::connect(host, port, auth, want)?;
        c.tree_id = c.tree_connect(share)?;
        Ok(c)
    }

    /// Connect to `host:port` and sign in through `auth`, connected to no share yet: one
    /// session serves every share on the server (`tree_connect`, or a `Lister`'s
    /// `list_in`), so that walking several shares of one server takes no more connections
    /// and sign-ins than walking one.
    pub fn connect(
        host: &str,
        port: u16,
        auth: &mut dyn auth::Auth,
        want: Want,
    ) -> io::Result<Conn> {
        let s = reach(host, port).map_err(|e| io::Error::new(e.kind(), Unreached(e)))?;
        s.set_nodelay(true)?;
        // A server that stops answering ends the walk with an error instead of hanging it.
        s.set_read_timeout(Some(READ_TIMEOUT))?;
        s.set_write_timeout(Some(READ_TIMEOUT))?;
        let mut r = s.try_clone()?;
        let (tx, rx) = channel();
        let wake = tx.clone();
        let answers = std::thread::Builder::new().name("dizzy-smb-in".into());
        answers.spawn(move || loop {
            let mut len = [0u8; 4];
            let got = r
                .read_exact(&mut len)
                .and_then(|_| {
                    let n = u32::from_be_bytes([0, len[1], len[2], len[3]]) as usize;
                    let mut frame = vec![0u8; n];
                    r.read_exact(&mut frame)?;
                    Ok(frame)
                })
                .map_err(|e| match e.kind() {
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => err(format!(
                        "no answer from the server in {} s",
                        READ_TIMEOUT.as_secs()
                    )),
                    _ => e,
                });
            let end = got.is_err();
            if tx.send(got).is_err() || end {
                return;
            }
        })?;
        let mut c = Conn {
            w: s,
            host: host.to_string(),
            rx,
            wake,
            next_id: 0,
            credits: 1,
            session_id: 0,
            tree_id: 0,
            dialect: 0,
            max_transact: 65536,
            large_mtu: false,
            key: None,
            crypt: None,
            encrypting: false,
            encrypted_from: 0,
            last_sent: Vec::new(),
        };

        let seed = crate::seed();
        let mut guid = [0u8; 16];
        guid[..8].copy_from_slice(&seed.to_le_bytes());
        guid[8..].copy_from_slice(&seed.rotate_left(29).to_le_bytes());
        let mut salt = [0u8; 32];
        for (i, ch) in salt.chunks_mut(8).enumerate() {
            ch.copy_from_slice(
                &seed
                    .wrapping_mul(0x9E37_79B9_7F4A_7C15 ^ i as u64)
                    .to_le_bytes(),
            );
        }
        let mut preauth = sign::Preauth::new();
        let frame = c.call(
            wire::NEGOTIATE,
            wire::negotiate(guid, salt, want.max_dialect),
        )?;
        preauth.add(&c.last_sent);
        let r = one(&frame)?;
        check(&r, wire::STATUS_SUCCESS)?;
        preauth.add(r.msg);
        c.dialect = r.u16_at(4);
        c.large_mtu = r.u32_at(24) & 0x4 != 0;
        c.max_transact = r.u32_at(28);
        let signing_required = r.u16_at(2) & 0x2 != 0;
        let cipher = wire::negotiated_cipher(&r);

        let mut server: Option<Vec<u8>> = None;
        loop {
            let token = auth.step(server.as_deref())?;
            let frame = c.call(wire::SESSION_SETUP, wire::session_setup(&token)?)?;
            preauth.add(&c.last_sent);
            let r = one(&frame)?;
            c.session_id = r.session_id;
            let reply = r
                .buffer(r.u16_at(4) as usize, r.u16_at(6) as usize)
                .to_vec();
            match r.status {
                wire::STATUS_MORE_PROCESSING_REQUIRED => {
                    preauth.add(r.msg);
                    server = Some(reply);
                }
                wire::STATUS_SUCCESS => {
                    let session_flags = r.u16_at(2);
                    // SMB2_SESSION_FLAG_IS_GUEST, SMB2_SESSION_FLAG_IS_NULL: no session key,
                    // so nothing can be signed, and the listing would be the guest's.
                    if session_flags & 0x1 != 0 {
                        return Err(err(
                            "the server signed in as guest; check user and password",
                        ));
                    }
                    if session_flags & 0x2 != 0 {
                        return Err(err("the server gave an anonymous session"));
                    }
                    // SMB2_SESSION_FLAG_ENCRYPT_DATA: every request after this one is
                    // encrypted, the tree connect too.
                    let encrypt = session_flags & 0x4 != 0 || want.encrypt;
                    if encrypt && cipher == 0 {
                        return Err(err(if want.encrypt {
                            "the server offers no encryption".to_string()
                        } else {
                            format!(
                                "the server requires encryption, and dialect {:#06x} has none",
                                c.dialect
                            )
                        }));
                    }
                    // A last token from the server (Kerberos' mutual authentication) finishes
                    // the sign-in on this side, and may change the session key.
                    if !reply.is_empty() && !auth.done() {
                        auth.step(Some(&reply))?;
                    }
                    // 3.1.1 servers refuse an unsigned tree connect (MS-SMB2 3.3.5.7), so
                    // a 3.1.1 session always signs.
                    if (signing_required || want.sign || c.dialect >= 0x0311) && c.dialect >= 0x0300
                    {
                        let key = auth.session_key()?;
                        let k = sign::signing_key(&key, c.dialect, &preauth.0);
                        // The server signs its last answer: a check of the key. A 3.1.1 server
                        // must sign it (MS-SMB2 3.2.5.3.1); unsigned, it may not be the server
                        // that took the sign-in.
                        if r.flags & sign::FLAG_SIGNED != 0 {
                            if !sign::verify(&k, r.msg) {
                                return Err(err("the session setup answer's signature is wrong"));
                            }
                        } else if c.dialect >= 0x0311 {
                            return Err(err("the session setup answer is not signed"));
                        }
                        c.key = Some(k);
                    } else if signing_required {
                        return Err(err("the server requires SMB 2 signing, not done here"));
                    }
                    // Keys for encryption whenever the server can encrypt: a share may ask
                    // for it at tree connect.
                    if cipher != 0 {
                        let key = auth.session_key()?;
                        c.crypt =
                            Some(crypt::Crypt::new(cipher, &key, c.dialect, &preauth.0, seed));
                        if encrypt {
                            c.encrypt_from_now();
                        }
                    }
                    break;
                }
                _ => {
                    check(&r, wire::STATUS_SUCCESS)?;
                }
            }
        }

        Ok(c)
    }

    /// Connect to `share` on this connection's server, waiting for the answer: only while
    /// nothing else is in flight. Returns the share's tree ID.
    pub fn tree_connect(&mut self, share: &str) -> io::Result<u32> {
        let frame = self.call(wire::TREE_CONNECT, self.tree_connect_request(share))?;
        let r = one(&frame)?;
        self.tree_connected(&r)
    }

    /// The body of a TREE_CONNECT request for `share` on this connection's server, for a
    /// caller that sends it among other requests (`send_to` with tree 0).
    pub fn tree_connect_request(&self, share: &str) -> Vec<u8> {
        wire::tree_connect(&format!(r"\\{}\{share}", self.host))
    }

    /// The tree ID a TREE_CONNECT answer gives. A share that requires encryption makes
    /// every request after it encrypted, to every share: a session with keys may encrypt
    /// requests to a share that does not require it.
    pub fn tree_connected(&mut self, r: &Resp<'_>) -> io::Result<u32> {
        check(r, wire::STATUS_SUCCESS)?;
        let id = r
            .msg
            .get(36..40)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
            .ok_or_else(|| err("a tree connect answer too short to hold its tree ID"))?;
        // SMB2_SHAREFLAG_ENCRYPT_DATA: the server would refuse unencrypted requests.
        if r.u32_at(4) & 0x8000 != 0 {
            if self.crypt.is_none() {
                return Err(err(format!(
                    "the share requires encryption, and dialect {:#06x} has none",
                    self.dialect
                )));
            }
            self.encrypt_from_now();
        }
        Ok(id)
    }

    /// Encrypt every request after those sent so far, which may be answered unencrypted.
    fn encrypt_from_now(&mut self) {
        if !self.encrypting {
            self.encrypting = true;
            self.encrypted_from = self.next_id;
        }
    }

    /// The tree ID of the share `open` connected to (0 after `connect`).
    pub fn tree_id(&self) -> u32 {
        self.tree_id
    }

    /// Whether requests are signed (encrypted ones are not: the encryption's tag covers them).
    pub fn signing(&self) -> bool {
        self.key.is_some() && !self.encrypting
    }

    /// Whether requests are encrypted.
    pub fn encrypting(&self) -> bool {
        self.encrypting
    }

    /// Credits free now: how many more requests may be sent before an answer.
    pub fn credits(&self) -> u32 {
        self.credits
    }

    /// Whether a request may cost more than one credit (a buffer over 64 KB): the server
    /// announced LARGE_MTU in its NEGOTIATE answer.
    pub fn multi_credit(&self) -> bool {
        self.large_mtu
    }

    /// Send requests as one compound (related: each acts on the file the one before opened),
    /// or one alone. Returns each request's message ID.
    pub fn send(&mut self, reqs: &[(u16, u16, Vec<u8>)], related: bool) -> io::Result<Vec<u64>> {
        self.send_to(self.tree_id, reqs, related)
    }

    /// `send`, to the share with tree ID `tree` (`tree_connected`).
    pub fn send_to(
        &mut self,
        tree: u32,
        reqs: &[(u16, u16, Vec<u8>)],
        related: bool,
    ) -> io::Result<Vec<u64>> {
        let each: Vec<_> = reqs
            .iter()
            .map(|(command, charge, body)| (tree, *command, *charge, body.as_slice()))
            .collect();
        self.send_each(&each, related)
    }

    /// `send`, each request to its own share: (tree ID, command, credit charge, body). Only
    /// unrelated requests may go to different shares.
    pub fn send_each(
        &mut self,
        reqs: &[(u32, u16, u16, &[u8])],
        related: bool,
    ) -> io::Result<Vec<u64>> {
        // A request past the credits granted is a message ID outside the server's window,
        // for which Windows drops the connection.
        let total: u32 = reqs.iter().map(|r| u32::from(r.2.max(1))).sum();
        if self.dialect != 0 && total > self.credits {
            return Err(err(format!(
                "{total} credits wanted, {} granted",
                self.credits
            )));
        }
        let mut out = Vec::new();
        let mut ids = Vec::new();
        for (i, &(tree, command, charge, body)) in reqs.iter().enumerate() {
            let start = out.len();
            let charge = charge.max(1);
            let h = Hdr {
                command,
                credit_charge: if self.multi_credit() { charge } else { 0 },
                credit_request: CREDIT_REQUEST,
                flags: if related && i > 0 {
                    wire::FLAG_RELATED
                } else {
                    0
                },
                message_id: self.next_id,
                tree_id: tree,
                session_id: self.session_id,
            };
            ids.push(self.next_id);
            self.next_id += u64::from(charge);
            self.credits = self.credits.saturating_sub(u32::from(charge));
            wire::put_header(&mut out, &h);
            out.extend(body);
            if i + 1 < reqs.len() {
                while !(out.len() - start).is_multiple_of(8) {
                    out.push(0);
                }
                let next = (out.len() - start) as u32;
                out[start + 20..start + 24].copy_from_slice(&next.to_le_bytes());
            }
        }
        if let (Some(k), false) = (&self.key, self.encrypting) {
            let mut at = 0;
            while at < out.len() {
                let next = u32::from_le_bytes(out[at + 20..at + 24].try_into().unwrap()) as usize;
                let end = if next == 0 { out.len() } else { at + next };
                sign::sign(k, &mut out[at..end]);
                at = end;
            }
        }
        if reqs.len() == 1 {
            self.last_sent.clone_from(&out);
        }
        if self.encrypting {
            out = self
                .crypt
                .as_mut()
                .expect("keys to encrypt with")
                .seal(self.session_id, &out);
        }
        let mut frame = (out.len() as u32).to_be_bytes().to_vec();
        frame.extend(out);
        self.w.write_all(&frame)?;
        Ok(ids)
    }

    /// Something to make a `recv` that waits return an empty frame, from any thread.
    pub(crate) fn waker(&self) -> Sender<io::Result<Vec<u8>>> {
        self.wake.clone()
    }

    /// The next frame of responses; adds the credits they grant. An empty frame is a wake-up
    /// (`waker`), not from the server.
    pub fn recv(&mut self) -> io::Result<Vec<u8>> {
        let mut frame = self.rx.recv().map_err(|_| err("the connection closed"))??;
        if frame.is_empty() {
            return Ok(frame);
        }
        let encrypted = frame.starts_with(b"\xfdSMB");
        if encrypted {
            let Some(k) = &self.crypt else {
                return Err(err("an encrypted answer on a session without keys"));
            };
            frame = k.open(&frame).map_err(err)?;
        }
        for r in wire::responses(&frame).map_err(err)? {
            // Encrypted answers are covered by the encryption's tag instead.
            if !encrypted {
                if self.encrypting && r.message_id >= self.encrypted_from && !may_be_bare(&r) {
                    return Err(err("an unencrypted answer to an encrypted request"));
                }
                if let Some(k) = &self.key {
                    signed_rightly(k, &r).map_err(err)?;
                }
            }
            self.credits += u32::from(r.credits);
        }
        Ok(frame)
    }

    /// One request, waiting for its final answer.
    fn call(&mut self, command: u16, body: Vec<u8>) -> io::Result<Vec<u8>> {
        self.send(&[(command, 1, body)], false)?;
        loop {
            let f = self.recv()?;
            if !one(&f)?.interim() {
                return Ok(f);
            }
        }
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        // Ends the reader thread's wait on the socket now, not at its timeout.
        let _ = self.w.shutdown(std::net::Shutdown::Both);
    }
}

/// Whether a server may send an answer neither signed nor encrypted on a session that does
/// either: an interim answer, a notification, or one that ends the session, which the
/// session's keys no longer cover.
fn may_be_bare(r: &Resp<'_>) -> bool {
    r.interim() || r.message_id == u64::MAX || crate::lister::ends_session(r.status)
}

/// Whether an answer on a session that signs may be taken: signed, rightly; or one a server
/// does not sign (`may_be_bare`). Without this a listing could be changed on the way
/// unseen: the requests' signatures protect only what the server is asked. MS-SMB2 3.2.5.1.3.
fn signed_rightly(key: &[u8; 16], r: &Resp<'_>) -> Result<(), &'static str> {
    if r.flags & sign::FLAG_SIGNED != 0 {
        if sign::verify(key, r.msg) {
            Ok(())
        } else {
            Err("an answer's signature is wrong: changed on the way, or not from the server")
        }
    } else if may_be_bare(r) {
        Ok(())
    } else {
        Err("an unsigned answer on a session that signs")
    }
}

pub(crate) fn one(frame: &[u8]) -> io::Result<Resp<'_>> {
    wire::responses(frame)
        .map_err(err)?
        .into_iter()
        .next()
        .ok_or_else(|| err("an empty frame"))
}

fn check(r: &Resp<'_>, want: u32) -> io::Result<()> {
    if r.status == want {
        Ok(())
    } else {
        Err(err(format!(
            "command {:#x}: status {:#010x}",
            r.command, r.status
        )))
    }
}
