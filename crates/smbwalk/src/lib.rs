//! The app's own way to list Windows shares: a listing-only SMB2/3 client that takes one round
//! trip per folder and keeps as many folders in flight as the server grants credits for.
//! The operating system's client opens, lists and closes a folder
//! in three or four round trips, one folder per waiting thread; here a folder is one compound
//! request (open, list, list again) whose second listing finds "no more files" for any folder
//! that fits the buffer, and the close follows without waiting for it.
//!
//! `Servers` keeps the connections to each server that the app's walk lists on, and `Lister`
//! lists over one of them, one folder per call, from many threads at once. A connection signs
//! in through `auth` as the user running the app, offers dialects 2.0.2 to 3.1.1, signs every
//! request with AES-CMAC when the server requires signing or `Want::sign` asks (SMB 3 only; 2.x
//! signing is not done: such a server refuses the session), and encrypts with AES-128-GCM or
//! -CCM (`crypt`) when the session or share requires it or `Want::encrypt` asks.
//!
//! The feature `lab` adds what only measurements and tests need: signing in with a password
//! (`auth::Ntlm`) and `walk`.

pub mod auth;
mod conn;
pub mod crypt;
mod lister;
#[cfg(feature = "lab")]
pub mod ntlm;
mod pool;
pub mod sign;
#[cfg(feature = "lab")]
mod walk;
pub mod wire;

pub use conn::{unreached, Conn, Unreached, Want};
pub use lister::{ends_session, server_busy, status_error, Keep, Lister, BUSY, LOST, SILENT};
pub use pool::{
    Connect, Listed, Servers, GROW_AT, MOST_WAIT, ODD_IN_ROW, REACH_AFTER, RETRY_AFTER,
};
#[cfg(feature = "lab")]
pub use walk::walk;

/// A number that differs between runs and processes: not secret, only unpredictable enough
/// for a client GUID, a preauthentication salt, nonce prefixes and a client challenge.
pub(crate) fn seed() -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    now.as_nanos() as u64 ^ (u64::from(std::process::id()) << 32)
}
