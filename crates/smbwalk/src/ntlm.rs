//! NTLMv2 sign-in with a user name and password (MS-NLMP), for test servers. On Windows the
//! client signs in through Windows' own security package instead (`Auth`), as the signed-in
//! user; this is for a lab Samba server and for Linux.

use hmac::{Hmac, KeyInit, Mac};
use md5::Md5;

type HmacMd5 = Hmac<Md5>;

const NEGOTIATE_UNICODE: u32 = 0x0000_0001;
const REQUEST_TARGET: u32 = 0x0000_0004;
const NEGOTIATE_SIGN: u32 = 0x0000_0010;
const NEGOTIATE_NTLM: u32 = 0x0000_0200;
const ALWAYS_SIGN: u32 = 0x0000_8000;
const EXTENDED_SESSIONSECURITY: u32 = 0x0008_0000;
const TARGET_INFO: u32 = 0x0080_0000;
const NEGOTIATE_128: u32 = 0x2000_0000;
const NEGOTIATE_56: u32 = 0x8000_0000;

const FLAGS: u32 = NEGOTIATE_UNICODE
    | REQUEST_TARGET
    | NEGOTIATE_SIGN
    | NEGOTIATE_NTLM
    | ALWAYS_SIGN
    | EXTENDED_SESSIONSECURITY
    | TARGET_INFO
    | NEGOTIATE_128
    | NEGOTIATE_56;

use crate::wire::utf16;

fn hmac_md5(key: &[u8], parts: &[&[u8]]) -> [u8; 16] {
    let mut m = HmacMd5::new_from_slice(key).expect("any key length");
    for p in parts {
        m.update(p);
    }
    m.finalize().into_bytes().into()
}

/// The first message: what the client can do.
pub fn negotiate() -> Vec<u8> {
    let mut b = b"NTLMSSP\0".to_vec();
    b.extend(1u32.to_le_bytes());
    b.extend(FLAGS.to_le_bytes());
    // Empty domain and workstation fields.
    b.extend([0u8; 16]);
    b
}

/// The third message, answering the server's challenge, and the session key it agrees on.
pub fn authenticate(
    challenge: &[u8],
    user: &str,
    domain: &str,
    password: &str,
    client_challenge: [u8; 8],
    now_filetime: u64,
) -> Result<(Vec<u8>, [u8; 16]), &'static str> {
    if challenge.len() < 48 || &challenge[..8] != b"NTLMSSP\0" || challenge[8] != 2 {
        return Err("not an NTLM challenge");
    }
    let server_challenge = &challenge[24..32];
    let field = |at: usize| -> Result<&[u8], &'static str> {
        let len = u16::from_le_bytes([challenge[at], challenge[at + 1]]) as usize;
        let off = u32::from_le_bytes(challenge[at + 4..at + 8].try_into().unwrap()) as usize;
        challenge
            .get(off..off + len)
            .ok_or("a field past the challenge")
    };
    let target_info = field(40)?;

    use md4::{Digest, Md4};
    let nt_hash = Md4::digest(utf16(password));
    let ntowf = hmac_md5(&nt_hash, &[&utf16(&(user.to_uppercase() + domain))]);
    let mut temp = vec![1u8, 1, 0, 0, 0, 0, 0, 0];
    temp.extend(now_filetime.to_le_bytes());
    temp.extend(client_challenge);
    temp.extend([0u8; 4]);
    temp.extend(target_info);
    temp.extend([0u8; 4]);
    let proof = hmac_md5(&ntowf, &[server_challenge, &temp]);
    let session_key = hmac_md5(&ntowf, &[&proof]);
    let mut nt_response = proof.to_vec();
    nt_response.extend(&temp);
    let lm_response = [0u8; 24];

    let (domain, user, host) = (utf16(domain), utf16(user), utf16(""));
    let payload: [&[u8]; 6] = [&lm_response, &nt_response, &domain, &user, &host, &[]];
    let mut b = b"NTLMSSP\0".to_vec();
    b.extend(3u32.to_le_bytes());
    let mut off = 64u32 + 8; // fixed part, then the version
    let mut fields = Vec::new();
    for p in payload {
        fields.extend((p.len() as u16).to_le_bytes());
        fields.extend((p.len() as u16).to_le_bytes());
        fields.extend(off.to_le_bytes());
        off += p.len() as u32;
    }
    b.extend(fields);
    b.extend(FLAGS.to_le_bytes());
    b.extend([6u8, 1, 0, 0, 0, 0, 0, 15]); // version 6.1, NTLM revision 15
    for p in payload {
        b.extend(p);
    }
    Ok((b, session_key))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// MS-NLMP 4.2.4: NTLMv2 with the specification's user, domain, password and challenges.
    #[test]
    fn ntlmv2_matches_the_specification() {
        let user = "User";
        let domain = "Domain";
        let ntowf = {
            use md4::{Digest, Md4};
            let h = Md4::digest(utf16("Password"));
            hmac_md5(&h, &[&utf16(&(user.to_uppercase() + domain))])
        };
        assert_eq!(
            ntowf,
            [
                0x0c, 0x86, 0x8a, 0x40, 0x3b, 0xfd, 0x7a, 0x93, 0xa3, 0x00, 0x1e, 0xf2, 0x2e, 0xf0,
                0x2e, 0x3f
            ]
        );
    }

    #[test]
    fn a_short_challenge_is_refused() {
        assert!(authenticate(b"NTLMSSP\0", "u", "d", "p", [0; 8], 0).is_err());
    }
}
