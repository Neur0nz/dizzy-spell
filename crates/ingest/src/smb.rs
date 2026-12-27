//! Listing folders on a Windows share with our own SMB client (`smbwalk::Lister`) instead of
//! Windows' own, when `OWN_SMB` is on (the default).
//!
//! Windows' client opens, lists and closes a folder in three or four round trips, each
//! answered before the next is sent, and the walk's threads wait on them one folder each. Ours
//! sends a folder as one compound (open, list, list again) over a connection that carries
//! every folder the walk's threads ask for at once, so a folder that fits the buffer costs one
//! round trip and almost no CPU here: on Windows' loopback share of C:\Windows it listed in
//! 4.4 s and 4.9 CPU-s what Windows' client listed in 6.7 s and 23.6 CPU-s (2026-12-06), and
//! a NAS that serves each connection with one process (Samba) lists on as many of its cores
//! as there are connections (`Tuning::smb_connections`).
//!
//! It signs in as the user running the app (SSPI), as Windows' client does for a share the
//! user did not map with other credentials. One connection serves every share on a server,
//! and a long walk adds more, up to `Tuning::smb_connections` a server; a server that refused us is left
//! alone for a while, then twice as long (`smbwalk::Servers`), so that a NAS counting failed
//! sign-ins does not block this PC. Anything it does not do the way Windows does is listed by
//! Windows' client instead, so nothing changes but the speed:
//! - a share it cannot connect or sign in to (SMB 1 only, another port, a mapping made with
//!   other credentials that our sign-in is refused for), while the server is left alone;
//! - a connection that fails later, until a new one is made: at once if the old one lasted,
//!   and after longer and longer waits on a server that keeps dropping them;
//! - folders on a server that says nothing for a few seconds, for a while;
//! - a share whose every folder fails with us, for a while;
//! - any folder it does not list to the end: refused (no permission, not found, a DFS link),
//!   or with a name that is not valid UTF-16. Those are rare, and Windows' client gives the
//!   answer the walk has always had for them.
//!
//! One answer is not handed to Windows' client: a server that says it is too busy
//! (`smbwalk::BUSY`) while other folders of ours are in flight. Listing the folder again at
//! once, another way, would add to the load it just refused; the walk's failure fails it
//! instead, which halves the listings in flight and lists it again after a wait, as for a share
//! that dropped for a moment.

use crate::find::Entry;
use crate::tuning::tuning;
use std::io;
use std::path::{Component, Path, Prefix};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};

/// Whether folders on a share are listed with our own client. On: anything it cannot list
/// falls back to Windows' client (module docs), so it changes only the speed. The settings'
/// `own_smb_client` sets it.
pub static OWN_SMB: AtomicBool = AtomicBool::new(true);

fn servers() -> &'static smbwalk::Servers {
    static SERVERS: OnceLock<smbwalk::Servers> = OnceLock::new();
    SERVERS.get_or_init(|| {
        smbwalk::Servers::new(Box::new(|server: &str| {
            let mut auth = smbwalk::auth::Sspi::new(server)?;
            smbwalk::Conn::connect(server, 445, &mut auth, smbwalk::Want::default())
        }))
    })
}

/// `\\server\share\a\b` (or its `\\?\UNC\` form) as the server, the share and `a\b`.
fn split(dir: &Path) -> Option<(String, String, String)> {
    let mut c = dir.components();
    let (server, share) = match c.next()? {
        Component::Prefix(p) => match p.kind() {
            Prefix::UNC(s, h) | Prefix::VerbatimUNC(s, h) => (s.to_str()?, h.to_str()?),
            _ => return None,
        },
        _ => return None,
    };
    let mut rest = String::new();
    for x in c {
        match x {
            Component::RootDir => {}
            Component::Normal(n) => {
                if !rest.is_empty() {
                    rest.push('\\');
                }
                rest.push_str(n.to_str()?);
            }
            // A path the walk made is normalised; anything else is left to Windows.
            _ => return None,
        }
    }
    Some((server.to_string(), share.to_string(), rest))
}

/// The entries of `dir` on a share, listed by our own client: `None` when it is not one, or
/// our client did not list it to the end (the caller then lists it with Windows' client). A
/// server too busy to list it fails it with `smbwalk::BUSY`.
pub(crate) fn read_dir(dir: &Path) -> Option<io::Result<std::vec::IntoIter<io::Result<Entry>>>> {
    if !OWN_SMB.load(Relaxed) {
        return None;
    }
    let (server, share, rest) = split(dir)?;
    let most = tuning().smb_connections;
    let got = match servers().list(&server, &share, &rest, most) {
        smbwalk::Listed::Done(Ok(got)) => got,
        smbwalk::Listed::Done(Err(e)) if e.kind() == smbwalk::BUSY => return Some(Err(e)),
        // Refused, gone, or no connection: Windows' client gives the answer.
        smbwalk::Listed::Done(Err(_)) | smbwalk::Listed::Unavailable => return None,
    };
    if got.iter().any(|e| !e.exact) {
        return None;
    }
    let dir: Arc<Path> = Arc::from(dir);
    let entries: Vec<io::Result<Entry>> = got
        .into_iter()
        .map(|e| {
            Ok(Entry::read_elsewhere(
                &dir,
                e.name.into(),
                crate::find::FindMeta::from_parts(
                    e.attributes,
                    e.reparse_tag,
                    e.size,
                    e.created,
                    e.accessed,
                    e.modified,
                ),
            ))
        })
        .collect();
    Some(Ok(entries.into_iter()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_share_path_splits_into_server_share_and_folder() {
        let s = |p: &str| split(Path::new(p));
        let t = |a: &str, b: &str, c: &str| Some((a.to_string(), b.to_string(), c.to_string()));
        assert_eq!(s(r"\\nas\media"), t("nas", "media", ""));
        assert_eq!(s(r"\\nas\media\"), t("nas", "media", ""));
        assert_eq!(s(r"\\nas\media\a\b c"), t("nas", "media", r"a\b c"));
        assert_eq!(s(r"\\?\UNC\nas\media\a"), t("nas", "media", "a"));
        assert_eq!(s(r"C:\a"), None);
        assert_eq!(s(r"\\nas\media\a\..\b"), None);
    }
}
