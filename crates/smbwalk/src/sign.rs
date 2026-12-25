//! Signing SMB 3 messages (MS-SMB2 3.1.4.1): AES-128-CMAC with a key derived from the session
//! key (SP800-108 counter mode, HMAC-SHA256), and the preauthentication hash of SMB 3.1.1 that
//! the key derivation takes as its context.

use aes::Aes128;
use cmac::Cmac;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256, Sha512};

/// SP800-108 in counter mode with HMAC-SHA256, 128 bits out, as SMB 3 derives its keys.
pub fn kdf(key: &[u8], label: &[u8], context: &[u8]) -> [u8; 16] {
    let mut m = Hmac::<Sha256>::new_from_slice(key).expect("any key length");
    m.update(&1u32.to_be_bytes());
    m.update(label);
    m.update(&[0]);
    m.update(context);
    m.update(&128u32.to_be_bytes());
    let out = m.finalize().into_bytes();
    out[..16].try_into().unwrap()
}

/// The signing key for a session: `dialect` 0x0311 uses the preauthentication hash.
pub fn signing_key(session_key: &[u8], dialect: u16, preauth: &[u8; 64]) -> [u8; 16] {
    // The session key is at most its first 16 bytes (Kerberos gives longer ones).
    let k = &session_key[..session_key.len().min(16)];
    if dialect >= 0x0311 {
        kdf(k, b"SMBSigningKey\0", preauth)
    } else {
        kdf(k, b"SMB2AESCMAC\0", b"SmbSign\0")
    }
}

pub const FLAG_SIGNED: u32 = 0x8;

/// Sign one message in place: set the signed flag, zero the signature, and put the CMAC of
/// the whole message (header, body and any padding up to the next message) there.
pub fn sign(key: &[u8; 16], msg: &mut [u8]) {
    let flags = u32::from_le_bytes(msg[16..20].try_into().unwrap()) | FLAG_SIGNED;
    msg[16..20].copy_from_slice(&flags.to_le_bytes());
    let tag = signature(key, msg);
    msg[48..64].copy_from_slice(&tag);
}

/// Whether a signed message's signature is right.
pub fn verify(key: &[u8; 16], msg: &[u8]) -> bool {
    // Compared without stopping at the first difference.
    let diff = signature(key, msg)
        .iter()
        .zip(&msg[48..64])
        .fold(0, |d, (a, b)| d | (a ^ b));
    diff == 0
}

/// The CMAC of a message with its signature field taken as zeros.
fn signature(key: &[u8; 16], msg: &[u8]) -> [u8; 16] {
    let mut m = <Cmac<Aes128> as cmac::Mac>::new_from_slice(key).expect("a 16-byte key");
    m.update(&msg[..48]);
    m.update(&[0; 16]);
    m.update(&msg[64..]);
    m.finalize().into_bytes().into()
}

/// The SMB 3.1.1 preauthentication integrity hash: SHA-512 over the negotiate and session
/// setup messages so far.
#[derive(Clone)]
pub struct Preauth(pub [u8; 64]);

impl Preauth {
    pub fn new() -> Preauth {
        Preauth([0; 64])
    }
    pub fn add(&mut self, msg: &[u8]) {
        let mut h = Sha512::new();
        h.update(self.0);
        h.update(msg);
        self.0 = h.finalize().into();
    }
}

impl Default for Preauth {
    fn default() -> Self {
        Preauth::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AES-CMAC from RFC 4493, example 2 (16 bytes), through `cmac`.
    #[test]
    fn cmac_matches_rfc_4493() {
        let key: [u8; 16] = [
            0x2b, 0x7e, 0x15, 0x16, 0x28, 0xae, 0xd2, 0xa6, 0xab, 0xf7, 0x15, 0x88, 0x09, 0xcf,
            0x4f, 0x3c,
        ];
        let msg: [u8; 16] = [
            0x6b, 0xc1, 0xbe, 0xe2, 0x2e, 0x40, 0x9f, 0x96, 0xe9, 0x3d, 0x7e, 0x11, 0x73, 0x93,
            0x17, 0x2a,
        ];
        let mut m = <Cmac<Aes128> as cmac::Mac>::new_from_slice(&key).unwrap();
        m.update(&msg);
        let tag = m.finalize().into_bytes();
        assert_eq!(
            tag.as_slice(),
            &[
                0x07, 0x0a, 0x16, 0xb4, 0x6b, 0x4d, 0x41, 0x44, 0xf7, 0x9b, 0xdd, 0x9d, 0xd0, 0x4a,
                0x28, 0x7c
            ]
        );
    }

    #[test]
    fn a_signed_message_verifies_and_a_changed_one_does_not() {
        let key = [7u8; 16];
        let mut msg = vec![0u8; 100];
        msg[..4].copy_from_slice(b"\xfeSMB");
        msg[70] = 9;
        sign(&key, &mut msg);
        assert!(verify(&key, &msg));
        msg[70] = 8;
        assert!(!verify(&key, &msg));
    }
}
