//! SMB2 messages (MS-SMB2 2.2): the few a listing needs, built and read by hand.

pub const NEGOTIATE: u16 = 0x00;
pub const SESSION_SETUP: u16 = 0x01;
pub const TREE_CONNECT: u16 = 0x03;
pub const CREATE: u16 = 0x05;
pub const CLOSE: u16 = 0x06;
pub const ECHO: u16 = 0x0D;
pub const QUERY_DIRECTORY: u16 = 0x0E;

pub const STATUS_SUCCESS: u32 = 0;
pub const STATUS_PENDING: u32 = 0x0000_0103;
pub const STATUS_NO_MORE_FILES: u32 = 0x8000_0006;
pub const STATUS_MORE_PROCESSING_REQUIRED: u32 = 0xC000_0016;

pub const FLAG_RESPONSE: u32 = 0x1;
pub const FLAG_ASYNC: u32 = 0x2;
pub const FLAG_RELATED: u32 = 0x4;

pub const HEADER: usize = 64;

/// What a request's header carries.
#[derive(Clone, Copy, Debug, Default)]
pub struct Hdr {
    pub command: u16,
    pub credit_charge: u16,
    pub credit_request: u16,
    pub flags: u32,
    pub message_id: u64,
    pub tree_id: u32,
    pub session_id: u64,
}

pub fn put_header(b: &mut Vec<u8>, h: &Hdr) {
    b.extend(b"\xfeSMB");
    b.extend(64u16.to_le_bytes());
    b.extend(h.credit_charge.to_le_bytes());
    b.extend(0u32.to_le_bytes());
    b.extend(h.command.to_le_bytes());
    b.extend(h.credit_request.to_le_bytes());
    b.extend(h.flags.to_le_bytes());
    b.extend(0u32.to_le_bytes()); // NextCommand, set when compounding
    b.extend(h.message_id.to_le_bytes());
    b.extend(0xFEFFu32.to_le_bytes());
    b.extend(h.tree_id.to_le_bytes());
    b.extend(h.session_id.to_le_bytes());
    b.extend([0u8; 16]);
}

/// One response, borrowed from the frame it came in.
#[derive(Debug)]
pub struct Resp<'a> {
    pub status: u32,
    pub command: u16,
    pub credits: u16,
    pub flags: u32,
    pub message_id: u64,
    pub session_id: u64,
    /// The whole message, header first: offsets in bodies count from its start.
    pub msg: &'a [u8],
}

impl Resp<'_> {
    pub fn body(&self) -> &[u8] {
        &self.msg[HEADER.min(self.msg.len())..]
    }
    pub fn u16_at(&self, at: usize) -> u16 {
        let b = self.body();
        b.get(at..at + 2)
            .map_or(0, |s| u16::from_le_bytes([s[0], s[1]]))
    }
    pub fn u32_at(&self, at: usize) -> u32 {
        let b = self.body();
        b.get(at..at + 4)
            .map_or(0, |s| u32::from_le_bytes(s.try_into().unwrap()))
    }
    /// A buffer given by offset (from the header's start) and length.
    pub fn buffer(&self, off: usize, len: usize) -> &[u8] {
        self.msg.get(off..off + len).unwrap_or(&[])
    }
    pub fn interim(&self) -> bool {
        self.flags & FLAG_ASYNC != 0 && self.status == STATUS_PENDING
    }
}

fn u32le(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

/// The responses in one transport frame: one, or a chain linked by NextCommand.
pub fn responses(frame: &[u8]) -> Result<Vec<Resp<'_>>, String> {
    let mut out = Vec::new();
    let mut at = 0;
    loop {
        let m = &frame[at..];
        if m.len() < HEADER || &m[..4] != b"\xfeSMB" {
            // No offset in the text: formatting one is most of what a proof of this function
            // costs the solver, and "first" or "chained" is what tells the two cases apart.
            return Err(if at == 0 {
                "not an SMB2 message".into()
            } else {
                "a chained message that isn't SMB2".into()
            });
        }
        let next = u32le(m, 20) as usize;
        let len = if next == 0 { m.len() } else { next };
        if len < HEADER || len > m.len() {
            return Err("a NextCommand past the frame".into());
        }
        let msg = &m[..len];
        out.push(Resp {
            status: u32le(msg, 8),
            command: u16::from_le_bytes([msg[12], msg[13]]),
            credits: u16::from_le_bytes([msg[14], msg[15]]),
            flags: u32le(msg, 16),
            message_id: u64::from_le_bytes(msg[24..32].try_into().unwrap()),
            session_id: u64::from_le_bytes(msg[40..48].try_into().unwrap()),
            msg,
        });
        if next == 0 {
            return Ok(out);
        }
        at += next;
    }
}

pub fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// The body of a NEGOTIATE request offering 2.0.2 up to `max_dialect` (at most 3.1.1), with the
/// contexts 3.1.1 needs: preauthentication integrity (SHA-512 and `salt`) and encryption
/// (AES-128-GCM, then AES-128-CCM).
pub fn negotiate(client_guid: [u8; 16], salt: [u8; 32], max_dialect: u16) -> Vec<u8> {
    let dialects: Vec<u16> = [0x0202u16, 0x0210, 0x0300, 0x0302, 0x0311]
        .into_iter()
        .filter(|&d| d <= max_dialect)
        .collect();
    let mut b = Vec::new();
    b.extend(36u16.to_le_bytes());
    b.extend((dialects.len() as u16).to_le_bytes());
    b.extend(1u16.to_le_bytes()); // signing enabled
    b.extend(0u16.to_le_bytes());
    // LARGE_MTU: requests may cost more than one credit; ENCRYPTION: for 3.0 and 3.0.2.
    b.extend(0x44u32.to_le_bytes());
    b.extend(client_guid);
    // Negotiate contexts only with 3.1.1 offered: otherwise these 8 bytes are ClientStartTime,
    // reserved (zero).
    let contexts = dialects.contains(&0x0311);
    b.extend(0u32.to_le_bytes()); // NegotiateContextOffset, set below
    b.extend(if contexts { 2u16 } else { 0 }.to_le_bytes()); // NegotiateContextCount
    b.extend(0u16.to_le_bytes());
    for d in &dialects {
        b.extend(d.to_le_bytes());
    }
    if !contexts {
        return b;
    }
    let align = |b: &mut Vec<u8>| {
        while !(HEADER + b.len()).is_multiple_of(8) {
            b.push(0);
        }
    };
    align(&mut b);
    let at = (HEADER + b.len()) as u32;
    b[28..32].copy_from_slice(&at.to_le_bytes());
    b.extend(1u16.to_le_bytes()); // SMB2_PREAUTH_INTEGRITY_CAPABILITIES
    b.extend(38u16.to_le_bytes());
    b.extend(0u32.to_le_bytes());
    b.extend(1u16.to_le_bytes()); // one hash algorithm
    b.extend(32u16.to_le_bytes()); // salt length
    b.extend(1u16.to_le_bytes()); // SHA-512
    b.extend(salt);
    align(&mut b);
    b.extend(2u16.to_le_bytes()); // SMB2_ENCRYPTION_CAPABILITIES
    b.extend(6u16.to_le_bytes());
    b.extend(0u32.to_le_bytes());
    b.extend(2u16.to_le_bytes()); // two ciphers, preferred first
    b.extend(crate::crypt::AES_128_GCM.to_le_bytes());
    b.extend(crate::crypt::AES_128_CCM.to_le_bytes());
    b
}

/// The cipher a NEGOTIATE answer picked: from its encryption context for 3.1.1, AES-128-CCM
/// for 3.0 and 3.0.2 when the server announces encryption, none otherwise (0).
pub fn negotiated_cipher(r: &Resp<'_>) -> u16 {
    let dialect = r.u16_at(4);
    if dialect < 0x0300 {
        return 0;
    }
    if dialect < 0x0311 {
        return if r.u32_at(24) & 0x40 != 0 {
            crate::crypt::AES_128_CCM
        } else {
            0
        };
    }
    let count = r.u16_at(6) as usize;
    let mut at = r.u32_at(60) as usize;
    for _ in 0..count {
        let Some(h) = r.msg.get(at..at + 8) else {
            return 0;
        };
        let kind = u16::from_le_bytes([h[0], h[1]]);
        let len = u16::from_le_bytes([h[2], h[3]]) as usize;
        let Some(data) = r.msg.get(at + 8..at + 8 + len) else {
            return 0;
        };
        if kind == 2 && len >= 4 && u16::from_le_bytes([data[0], data[1]]) == 1 {
            return u16::from_le_bytes([data[2], data[3]]);
        }
        at = (at + 8 + len + 7) & !7;
    }
    0
}

/// The body of a SESSION_SETUP request carrying `token`; an error if the token is longer than
/// its 16-bit length field can say.
pub fn session_setup(token: &[u8]) -> std::io::Result<Vec<u8>> {
    let len = u16::try_from(token.len()).map_err(|_| {
        std::io::Error::other(format!(
            "a security token of {} bytes, over the 65535 a session setup carries",
            token.len()
        ))
    })?;
    let mut b = Vec::new();
    b.extend(25u16.to_le_bytes());
    b.push(0);
    b.push(1); // signing enabled
    b.extend(0u32.to_le_bytes());
    b.extend(0u32.to_le_bytes());
    b.extend(((HEADER + 24) as u16).to_le_bytes());
    b.extend(len.to_le_bytes());
    b.extend(0u64.to_le_bytes());
    b.extend(token);
    Ok(b)
}

pub fn tree_connect(unc: &str) -> Vec<u8> {
    let path = utf16(unc);
    let mut b = Vec::new();
    b.extend(9u16.to_le_bytes());
    b.extend(0u16.to_le_bytes());
    b.extend(((HEADER + 8) as u16).to_le_bytes());
    b.extend((path.len() as u16).to_le_bytes());
    b.extend(path);
    b
}

/// Open a folder to list it: FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | SYNCHRONIZE, shared
/// every way, FILE_OPEN, FILE_DIRECTORY_FILE.
pub fn create_dir(name: &str) -> Vec<u8> {
    let name = utf16(name);
    let mut b = Vec::new();
    b.extend(57u16.to_le_bytes());
    b.push(0);
    b.push(0); // no oplock
    b.extend(2u32.to_le_bytes()); // impersonation
    b.extend(0u64.to_le_bytes());
    b.extend(0u64.to_le_bytes());
    b.extend(0x0010_0081u32.to_le_bytes());
    b.extend(0u32.to_le_bytes());
    b.extend(7u32.to_le_bytes());
    b.extend(1u32.to_le_bytes());
    b.extend(1u32.to_le_bytes());
    b.extend(((HEADER + 56) as u16).to_le_bytes());
    b.extend((name.len() as u16).to_le_bytes());
    b.extend(0u32.to_le_bytes());
    b.extend(0u32.to_le_bytes());
    if name.is_empty() {
        b.push(0); // the buffer is never empty
    }
    b.extend(name);
    b
}

/// FileFullDirectoryInformation: no 8.3 name, the reparse tag in EaSize.
pub const FULL_DIRECTORY_INFORMATION: u8 = 0x02;
pub const RESTART_SCANS: u8 = 0x01;

/// The file ID of the open just before this request in a related compound.
pub const RELATED_FILE: [u8; 16] = [0xFF; 16];

pub fn query_directory(file_id: [u8; 16], flags: u8, output: u32) -> Vec<u8> {
    let pattern = utf16("*");
    let mut b = Vec::new();
    b.extend(33u16.to_le_bytes());
    b.push(FULL_DIRECTORY_INFORMATION);
    b.push(flags);
    b.extend(0u32.to_le_bytes());
    b.extend(file_id);
    b.extend(((HEADER + 32) as u16).to_le_bytes());
    b.extend((pattern.len() as u16).to_le_bytes());
    b.extend(output.to_le_bytes());
    b.extend(pattern);
    b
}

/// The body of an ECHO request: asks nothing, and keeps the connection from counting as idle.
pub fn echo() -> Vec<u8> {
    let mut b = Vec::new();
    b.extend(4u16.to_le_bytes());
    b.extend(0u16.to_le_bytes());
    b
}

pub fn close(file_id: [u8; 16]) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend(24u16.to_le_bytes());
    b.extend(0u16.to_le_bytes());
    b.extend(0u32.to_le_bytes());
    b.extend(file_id);
    b
}

/// One entry of a FileFullDirectoryInformation answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The name; one that is not valid UTF-16 has U+FFFD in place of what is not.
    pub name: String,
    /// Whether `name` is the entry's name as it is, and one a path can hold: a server could
    /// send an empty name, or one with a separator in it that would lead out of its folder.
    pub exact: bool,
    pub attributes: u32,
    pub size: u64,
    /// 100 ns intervals since 1601.
    pub modified: u64,
    pub created: u64,
    pub accessed: u64,
    pub reparse_tag: u32,
}

pub const ATTRIBUTE_DIRECTORY: u32 = 0x10;
pub const ATTRIBUTE_REPARSE_POINT: u32 = 0x400;

impl Entry {
    /// A folder the walk goes into: not a link.
    pub fn descend(&self) -> bool {
        self.attributes & ATTRIBUTE_DIRECTORY != 0 && self.attributes & ATTRIBUTE_REPARSE_POINT == 0
    }
}

/// The entries of a QUERY_DIRECTORY answer, `.` and `..` left out.
pub fn entries(data: &[u8], out: &mut Vec<Entry>) -> Result<(), String> {
    records(data, |e, name| {
        let units: Vec<u16> = name
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        let (name, exact) = match String::from_utf16(&units) {
            Ok(n) => {
                let whole = !n.is_empty() && !n.contains(['\\', '/', '\0']);
                (n, whole)
            }
            Err(_) => (String::from_utf16_lossy(&units), false),
        };
        if name != "." && name != ".." {
            let attributes = u32le(e, 56);
            let u64_at = |at: usize| u64::from_le_bytes(e[at..at + 8].try_into().unwrap());
            out.push(Entry {
                exact,
                attributes,
                size: u64_at(40),
                modified: u64_at(24),
                created: u64_at(8),
                accessed: u64_at(16),
                reparse_tag: if attributes & ATTRIBUTE_REPARSE_POINT != 0 {
                    u32le(e, 64)
                } else {
                    0
                },
                name,
            });
        }
    })
    .map_err(String::from)
}

/// Each record of a QUERY_DIRECTORY answer, given to `each` as the record from its start (at
/// least its 68 fixed bytes) and its name's bytes, following NextEntryOffset to the last.
/// Apart from `entries` so that a proof can walk any answer without decoding names, which
/// is the standard library's work and costs the solver most of its memory.
fn records(data: &[u8], mut each: impl FnMut(&[u8], &[u8])) -> Result<(), &'static str> {
    let mut at = 0usize;
    loop {
        let e = data
            .get(at..)
            .filter(|e| e.len() >= 68)
            .ok_or("an entry past the answer")?;
        let next = u32le(e, 0) as usize;
        let name_len = u32le(e, 60) as usize;
        let name = e.get(68..68 + name_len).ok_or("a name past the answer")?;
        each(e, name);
        if next == 0 {
            return Ok(());
        }
        if next < 68 {
            return Err("an entry pointing backwards");
        }
        at += next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A name that would lead out of its folder, or to the folder itself, is not taken as it
    /// is, nor is one that is not text.
    #[test]
    fn a_name_no_path_can_hold_is_not_exact() {
        let exact = |name: &[u16]| {
            let mut e = vec![0; 68];
            e[60..64].copy_from_slice(&(name.len() as u32 * 2).to_le_bytes());
            e.extend(name.iter().flat_map(|u| u.to_le_bytes()));
            let mut out = Vec::new();
            entries(&e, &mut out).unwrap();
            out[0].exact
        };
        let named = |name: &str| exact(&name.encode_utf16().collect::<Vec<_>>());
        assert!(named("a b.txt") && named("..a") && named("\u{5d0}"));
        for name in ["", r"..\up", "a/b", r"\\other\share", "a\0b"] {
            assert!(!named(name), "{name:?}");
        }
        assert!(!exact(&[0xd800, 0x61]));
    }
}

/// Bounded proofs, run with `cargo kani -p smbwalk` (the deep tier): what a server sends is
/// read without a panic, whatever its bytes, up to a length that crosses every bound once.
#[cfg(kani)]
mod proofs {
    use super::*;

    /// Any frame of up to two headers and a bit: never a panic, and every response found is
    /// a whole message inside the frame, header first, the chain covering the frame end to
    /// end.
    #[kani::proof]
    // 5: the magic's 4-byte comparison (memcmp) loops once per byte, and once more to end.
    #[kani::unwind(5)]
    fn any_frame_splits_into_whole_messages_or_fails() {
        const N: usize = 2 * HEADER + 8;
        let bytes: [u8; N] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= N);
        let frame = &bytes[..len];
        if let Ok(rs) = responses(frame) {
            assert!(!rs.is_empty());
            let mut covered = 0;
            for r in &rs {
                assert!(r.msg.len() >= HEADER);
                assert_eq!(&r.msg[..4], b"\xfeSMB");
                assert_eq!(r.msg.as_ptr(), frame[covered..].as_ptr());
                covered += r.msg.len();
            }
            assert_eq!(covered, frame.len());
        }
    }

    /// Any directory listing of up to two records and a bit: never a panic, every name inside
    /// its record and the answer, and never more records than 68-byte ones fit in it.
    #[kani::proof]
    #[kani::unwind(5)]
    fn any_listing_walks_whole_records_or_fails() {
        const N: usize = 2 * 68 + 8;
        let bytes: [u8; N] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= N);
        let data = &bytes[..len];
        let end = data.as_ptr() as usize + len;
        let mut n = 0;
        let _ = records(data, |e, name| {
            n += 1;
            assert!(e.len() >= 68);
            assert_eq!(name.as_ptr(), e[68..].as_ptr());
            assert!(name.as_ptr() as usize + name.len() <= end);
        });
        assert!(n <= len / 68);
    }

    /// Any NEGOTIATE answer: picking the cipher never panics, and an answer for a dialect
    /// before 3.0 has none.
    #[kani::proof]
    // Each context the loop reads takes 8 bytes or more of the answer, so at most N / 8 are
    // read before one would run past it, whatever count the answer claims.
    #[kani::unwind(21)]
    fn any_negotiate_answer_gives_a_cipher_or_none() {
        const N: usize = HEADER + 64 + 24;
        let bytes: [u8; N] = kani::any();
        let len: usize = kani::any();
        kani::assume(len <= N);
        let msg = &bytes[..len];
        let r = Resp {
            status: 0,
            command: 0,
            credits: 0,
            flags: 0,
            message_id: 0,
            session_id: 0,
            msg,
        };
        let c = negotiated_cipher(&r);
        if r.u16_at(4) < 0x0300 {
            assert_eq!(c, 0);
        }
    }
}
