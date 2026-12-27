//! Encrypting SMB 3 messages (MS-SMB2 3.1.4.3): a TRANSFORM_HEADER around one message or a
//! whole compound, sealed with AES-128-GCM (3.1.1, when the server picks it) or AES-128-CCM,
//! with keys derived from the session key as the signing key is.

use aes::cipher::{array::ArraySize, Array};
use aes::Aes128;
use aes_gcm::aead::{AeadInOut, KeyInit};
use aes_gcm::Aes128Gcm;
use ccm::consts::{U11, U16};

type Aes128Ccm = ccm::Ccm<Aes128, U16, U11>;

/// SMB2_ENCRYPTION_CAPABILITIES cipher IDs.
pub const AES_128_CCM: u16 = 0x0001;
pub const AES_128_GCM: u16 = 0x0002;

/// The transform header's length; its last 32 bytes (from the nonce on) are the associated
/// data the tag covers.
pub const TRANSFORM: usize = 52;

pub struct Crypt {
    cipher: u16,
    /// Client to server, and server to client.
    enc: [u8; 16],
    dec: [u8; 16],
    /// Nonces are a per-connection random prefix and a counter, never reused under one key.
    prefix: u32,
    counter: u64,
}

impl Crypt {
    /// Keys for a session: `dialect` 0x0311 derives them with the preauthentication hash.
    pub fn new(
        cipher: u16,
        session_key: &[u8],
        dialect: u16,
        preauth: &[u8; 64],
        seed: u64,
    ) -> Crypt {
        let k = &session_key[..session_key.len().min(16)];
        let (enc, dec) = if dialect >= 0x0311 {
            (
                crate::sign::kdf(k, b"SMBC2SCipherKey\0", preauth),
                crate::sign::kdf(k, b"SMBS2CCipherKey\0", preauth),
            )
        } else {
            (
                crate::sign::kdf(k, b"SMB2AESCCM\0", b"ServerIn \0"),
                crate::sign::kdf(k, b"SMB2AESCCM\0", b"ServerOut\0"),
            )
        };
        Crypt {
            cipher,
            enc,
            dec,
            prefix: seed as u32 ^ (seed >> 32) as u32,
            counter: 0,
        }
    }

    /// The server's side of the session: the same keys, each for the other direction.
    #[cfg(any(test, feature = "lab"))]
    pub fn other_side(self) -> Crypt {
        Crypt {
            enc: self.dec,
            dec: self.enc,
            ..self
        }
    }

    fn nonce_len(&self) -> usize {
        if self.cipher == AES_128_GCM {
            12
        } else {
            11
        }
    }

    /// One message or compound, sealed in a transform header for `session_id`.
    pub fn seal(&mut self, session_id: u64, msg: &[u8]) -> Vec<u8> {
        let mut out = vec![0u8; TRANSFORM];
        out[..4].copy_from_slice(b"\xfdSMB");
        self.counter += 1;
        // Nonce: counter then prefix; the rest of its 16 bytes stay zero (MS-SMB2 2.2.41).
        out[20..28].copy_from_slice(&self.counter.to_le_bytes());
        let n = self.nonce_len();
        out[28..20 + n].copy_from_slice(&self.prefix.to_le_bytes()[..n - 8]);
        out[36..40].copy_from_slice(&(msg.len() as u32).to_le_bytes());
        out[42..44].copy_from_slice(&1u16.to_le_bytes()); // Flags: encrypted
        out[44..52].copy_from_slice(&session_id.to_le_bytes());
        let mut body = msg.to_vec();
        let (head, _) = out.split_at_mut(TRANSFORM);
        let nonce = &head[20..20 + n];
        let tag = if self.cipher == AES_128_GCM {
            Aes128Gcm::new_from_slice(&self.enc)
                .unwrap()
                .encrypt_inout_detached(of_size(nonce), &head[20..], body.as_mut_slice().into())
                .expect("a message under 64 GB")
                .to_vec()
        } else {
            Aes128Ccm::new_from_slice(&self.enc)
                .unwrap()
                .encrypt_inout_detached(of_size(nonce), &head[20..], body.as_mut_slice().into())
                .expect("a message under the CCM limit")
                .to_vec()
        };
        out[4..20].copy_from_slice(&tag);
        out.extend(body);
        out
    }

    /// The message or compound inside a transform header, checked against its tag.
    pub fn open(&self, frame: &[u8]) -> Result<Vec<u8>, String> {
        if frame.len() < TRANSFORM || &frame[..4] != b"\xfdSMB" {
            return Err("not a transform header".into());
        }
        let size = u32::from_le_bytes(frame[36..40].try_into().unwrap()) as usize;
        if size != frame.len() - TRANSFORM {
            return Err(format!(
                "a transform header for {size} bytes around {}",
                frame.len() - TRANSFORM
            ));
        }
        let n = self.nonce_len();
        let nonce = &frame[20..20 + n];
        let aad = &frame[20..TRANSFORM];
        let tag = &frame[4..20];
        let mut body = frame[TRANSFORM..].to_vec();
        let ok = if self.cipher == AES_128_GCM {
            Aes128Gcm::new_from_slice(&self.dec)
                .unwrap()
                .decrypt_inout_detached(
                    of_size(nonce),
                    aad,
                    body.as_mut_slice().into(),
                    of_size(tag),
                )
                .is_ok()
        } else {
            Aes128Ccm::new_from_slice(&self.dec)
                .unwrap()
                .decrypt_inout_detached(
                    of_size(nonce),
                    aad,
                    body.as_mut_slice().into(),
                    of_size(tag),
                )
                .is_ok()
        };
        if ok {
            Ok(body)
        } else {
            Err("an encrypted answer that does not decrypt".into())
        }
    }
}

/// `bytes` as the nonce or tag of a cipher, whose size they have.
fn of_size<N: ArraySize>(bytes: &[u8]) -> &Array<u8, N> {
    bytes.try_into().expect("bytes of the cipher's size")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What one side seals, the other opens; a changed byte does not open.
    fn round_trip(cipher: u16, dialect: u16) {
        let pre = [3u8; 64];
        let mut client = Crypt::new(cipher, &[9u8; 16], dialect, &pre, 42);
        let server = Crypt::new(cipher, &[9u8; 16], dialect, &pre, 7).other_side();
        let msg: Vec<u8> = (0..200u8).collect();
        let sealed = client.seal(0x1122, &msg);
        assert_eq!(&sealed[44..52], &0x1122u64.to_le_bytes());
        assert_ne!(&sealed[TRANSFORM..], msg.as_slice());
        assert_eq!(server.open(&sealed).unwrap(), msg);
        let mut bad = sealed.clone();
        bad[TRANSFORM + 5] ^= 1;
        assert!(server.open(&bad).is_err());
        let mut bad = sealed.clone();
        bad[45] ^= 1; // the session ID is in the associated data
        assert!(server.open(&bad).is_err());
        // Each message gets its own nonce.
        let again = client.seal(0x1122, &msg);
        assert_ne!(&again[20..36], &sealed[20..36]);
    }

    #[test]
    fn gcm_round_trips() {
        round_trip(AES_128_GCM, 0x0311);
    }

    #[test]
    fn ccm_round_trips() {
        round_trip(AES_128_CCM, 0x0300);
    }
}
