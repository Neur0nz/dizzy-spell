//! Signing in: the security tokens a session setup carries, and the session key they agree on.
//!
//! On Windows, `Sspi` asks Windows' own Negotiate package, which signs in as the user running
//! the program (Kerberos in a domain, NTLM otherwise) with no password asked or kept, as
//! Explorer does. `Ntlm` signs in with a user name and password, for a lab server (feature
//! `lab`).

use std::io;

/// One side of a sign-in: tokens out, the server's tokens in.
pub trait Auth {
    /// The next token to send: `None` for the first, then each token the server answered.
    fn step(&mut self, server: Option<&[u8]>) -> io::Result<Vec<u8>>;
    /// The key both sides agreed on, once signed in.
    fn session_key(&self) -> io::Result<Vec<u8>>;
    /// Whether the sign-in has ended on this side (a server's last token may still follow).
    fn done(&self) -> bool;
}

/// NTLMv2 with a user name and password.
#[cfg(feature = "lab")]
pub struct Ntlm {
    pub user: String,
    pub domain: String,
    pub password: String,
    key: Option<[u8; 16]>,
}

#[cfg(feature = "lab")]
impl Ntlm {
    pub fn new(user: &str, domain: &str, password: &str) -> Ntlm {
        Ntlm {
            user: user.into(),
            domain: domain.into(),
            password: password.into(),
            key: None,
        }
    }
}

#[cfg(feature = "lab")]
impl Auth for Ntlm {
    fn step(&mut self, server: Option<&[u8]>) -> io::Result<Vec<u8>> {
        let Some(challenge) = server else {
            return Ok(crate::ntlm::negotiate());
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap();
        let filetime = now.as_nanos() as u64 / 100 + 116_444_736_000_000_000;
        let client_challenge = crate::seed()
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .to_le_bytes();
        let (token, key) = crate::ntlm::authenticate(
            challenge,
            &self.user,
            &self.domain,
            &self.password,
            client_challenge,
            filetime,
        )
        .map_err(io::Error::other)?;
        self.key = Some(key);
        Ok(token)
    }
    fn session_key(&self) -> io::Result<Vec<u8>> {
        self.key
            .map(|k| k.to_vec())
            .ok_or_else(|| io::Error::other("not signed in"))
    }
    fn done(&self) -> bool {
        self.key.is_some()
    }
}

#[cfg(windows)]
pub use sspi::Sspi;

#[cfg(windows)]
mod sspi {
    use super::Auth;
    use std::io;
    use windows_sys::Win32::Foundation::{SEC_E_OK, SEC_I_CONTINUE_NEEDED};
    use windows_sys::Win32::Security::Authentication::Identity::{
        AcquireCredentialsHandleW, DeleteSecurityContext, FreeContextBuffer, FreeCredentialsHandle,
        InitializeSecurityContextW, QueryContextAttributesW, SecBuffer, SecBufferDesc,
        SecPkgContext_SessionKey, ISC_REQ_ALLOCATE_MEMORY, ISC_REQ_INTEGRITY, ISC_REQ_MUTUAL_AUTH,
        SECBUFFER_TOKEN, SECBUFFER_VERSION, SECPKG_ATTR_SESSION_KEY, SECPKG_CRED_OUTBOUND,
        SECURITY_NATIVE_DREP,
    };
    use windows_sys::Win32::Security::Credentials::SecHandle;

    /// Windows' Negotiate package, as the signed-in user, for the server `cifs/<host>`.
    pub struct Sspi {
        cred: SecHandle,
        ctx: Option<SecHandle>,
        target: Vec<u16>,
        done: bool,
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn failed(what: &str, code: i32) -> io::Error {
        io::Error::other(format!("{what}: {code:#010x}"))
    }

    impl Sspi {
        pub fn new(host: &str) -> io::Result<Sspi> {
            let package = wide("Negotiate");
            let mut cred = SecHandle::default();
            // SAFETY: a NUL-terminated package name; no principal, logon ID or auth data,
            // so the signed-in user's credentials are used; `cred` is written.
            let r = unsafe {
                AcquireCredentialsHandleW(
                    std::ptr::null(),
                    package.as_ptr(),
                    SECPKG_CRED_OUTBOUND,
                    std::ptr::null(),
                    std::ptr::null(),
                    None,
                    std::ptr::null(),
                    &mut cred,
                    std::ptr::null_mut(),
                )
            };
            if r != SEC_E_OK {
                return Err(failed("AcquireCredentialsHandle", r));
            }
            Ok(Sspi {
                cred,
                ctx: None,
                target: wide(&format!("cifs/{host}")),
                done: false,
            })
        }
    }

    impl Drop for Sspi {
        fn drop(&mut self) {
            // SAFETY: handles from the calls above, freed once.
            unsafe {
                if let Some(c) = self.ctx.take() {
                    DeleteSecurityContext(&c);
                }
                FreeCredentialsHandle(&self.cred);
            }
        }
    }

    impl Auth for Sspi {
        fn step(&mut self, server: Option<&[u8]>) -> io::Result<Vec<u8>> {
            let mut input_buf = SecBuffer {
                cbBuffer: server.map_or(0, |s| s.len() as u32),
                BufferType: SECBUFFER_TOKEN,
                pvBuffer: server.map_or(std::ptr::null_mut(), |s| s.as_ptr() as *mut _),
            };
            let input = SecBufferDesc {
                ulVersion: SECBUFFER_VERSION,
                cBuffers: 1,
                pBuffers: &mut input_buf,
            };
            let mut out_buf = SecBuffer {
                cbBuffer: 0,
                BufferType: SECBUFFER_TOKEN,
                pvBuffer: std::ptr::null_mut(),
            };
            let mut output = SecBufferDesc {
                ulVersion: SECBUFFER_VERSION,
                cBuffers: 1,
                pBuffers: &mut out_buf,
            };
            let mut new_ctx = self.ctx.unwrap_or_default();
            let mut attrs = 0u32;
            // SAFETY: the buffers outlive the call; ALLOCATE_MEMORY makes SSPI allocate the
            // output token, freed below with FreeContextBuffer.
            let r = unsafe {
                InitializeSecurityContextW(
                    &self.cred,
                    self.ctx
                        .as_ref()
                        .map_or(std::ptr::null(), |c| c as *const _),
                    self.target.as_ptr(),
                    ISC_REQ_ALLOCATE_MEMORY | ISC_REQ_MUTUAL_AUTH | ISC_REQ_INTEGRITY,
                    0,
                    SECURITY_NATIVE_DREP,
                    if server.is_some() {
                        &input
                    } else {
                        std::ptr::null()
                    },
                    0,
                    &mut new_ctx,
                    &mut output,
                    &mut attrs,
                    std::ptr::null_mut(),
                )
            };
            if r != SEC_E_OK && r != SEC_I_CONTINUE_NEEDED {
                return Err(failed("InitializeSecurityContext", r));
            }
            self.ctx = Some(new_ctx);
            self.done = r == SEC_E_OK;
            let token = if out_buf.pvBuffer.is_null() {
                Vec::new()
            } else {
                // SAFETY: SSPI wrote cbBuffer bytes there, freed once after copying.
                let t = unsafe {
                    std::slice::from_raw_parts(
                        out_buf.pvBuffer as *const u8,
                        out_buf.cbBuffer as usize,
                    )
                    .to_vec()
                };
                unsafe { FreeContextBuffer(out_buf.pvBuffer) };
                t
            };
            Ok(token)
        }

        fn session_key(&self) -> io::Result<Vec<u8>> {
            let ctx = self.ctx.ok_or_else(|| io::Error::other("not signed in"))?;
            let mut k = SecPkgContext_SessionKey::default();
            // SAFETY: `k` is the struct this attribute fills; its key is freed once below.
            let r = unsafe {
                QueryContextAttributesW(&ctx, SECPKG_ATTR_SESSION_KEY, (&raw mut k).cast())
            };
            if r != SEC_E_OK {
                return Err(failed("QueryContextAttributes(SESSION_KEY)", r));
            }
            if k.SessionKey.is_null() {
                return Err(io::Error::other("Windows gave no session key"));
            }
            let key = if k.SessionKeyLength == 0 {
                Vec::new()
            } else {
                // SAFETY: a non-null buffer of SessionKeyLength bytes, filled by the call above.
                unsafe {
                    std::slice::from_raw_parts(k.SessionKey, k.SessionKeyLength as usize).to_vec()
                }
            };
            // SAFETY: allocated by QueryContextAttributesW, freed once.
            unsafe { FreeContextBuffer(k.SessionKey.cast()) };
            if key.is_empty() {
                return Err(io::Error::other("Windows gave an empty session key"));
            }
            Ok(key)
        }

        fn done(&self) -> bool {
            self.done
        }
    }
}
