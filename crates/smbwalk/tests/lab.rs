//! Against a real server, named by `SMB_TEST_SHARES="host port user password share share
//! refused"` (two shares the user can list and one it cannot; a Samba lab, say):
//! `cargo test -p smbwalk --test lab -- --ignored`.

use smbwalk::{auth::Ntlm, wire::Entry, Conn, Listed, Lister, Servers, Want, LOST};
use std::collections::BTreeSet;
use std::io;
use std::sync::Mutex;

struct Lab {
    host: String,
    port: u16,
    user: String,
    password: String,
    shares: [String; 2],
    refused: String,
}

fn lab() -> Lab {
    let spec = std::env::var("SMB_TEST_SHARES").expect("SMB_TEST_SHARES names the server");
    let a: Vec<&str> = spec.split_whitespace().collect();
    Lab {
        host: a[0].into(),
        port: a[1].parse().unwrap(),
        user: a[2].into(),
        password: a[3].into(),
        shares: [a[4].into(), a[5].into()],
        refused: a[6].into(),
    }
}

impl Lab {
    fn connect(&self, want: Want) -> io::Result<Conn> {
        let (domain, user) = self.user.split_once('\\').unwrap_or(("", &self.user));
        let mut auth = Ntlm::new(user, domain, &self.password);
        Conn::connect(&self.host, self.port, &mut auth, want)
    }
}

/// Every (folder, name, size, modified) that `list` finds from `threads` threads.
fn walked(
    threads: usize,
    list: impl Fn(&str) -> io::Result<Vec<Entry>> + Sync,
) -> BTreeSet<(String, String, u64, u64)> {
    let out = Mutex::new((BTreeSet::new(), Vec::new()));
    smbwalk::walk("", threads, &list, &|dir, got| {
        let mut out = out.lock().unwrap();
        match got {
            Ok(es) => out.0.extend(
                es.into_iter()
                    .map(|e| (dir.to_string(), e.name, e.size, e.modified)),
            ),
            Err(e) => out.1.push((dir.to_string(), e)),
        }
    });
    let (found, failed) = out.into_inner().unwrap();
    assert!(failed.is_empty(), "{failed:?}");
    assert!(!found.is_empty());
    found
}

/// The same tree in every dialect, signed and encrypted; one connection lists every share,
/// and a share the server refuses fails alone.
#[test]
#[ignore = "needs a server: SMB_TEST_SHARES"]
fn every_dialect_lists_the_same() {
    let lab = lab();
    let [one, two] = &lab.shares;
    let list = |want: Want| {
        let l = Lister::new(lab.connect(want).unwrap()).unwrap();
        let e = l.list_in(&lab.refused, "").unwrap_err();
        assert_ne!(e.kind(), LOST, "{e}");
        let found = [one, two].map(|s| walked(16, |dir| l.list_in(s, dir)));
        assert!(!l.lost());
        found
    };
    let first = list(Want::default());
    for max_dialect in [0x0300, 0x0302, 0x0311] {
        for (sign, encrypt) in [(true, false), (false, true)] {
            let want = Want {
                sign,
                encrypt,
                max_dialect,
            };
            assert!(list(want) == first, "{want:?}");
        }
    }
}

/// `Servers` lists both shares on connections it makes itself, no more than the most it is
/// given.
#[test]
#[ignore = "needs a server: SMB_TEST_SHARES"]
fn servers_list_every_share_within_the_most_connections() {
    let lab = std::sync::Arc::new(lab());
    let connect = lab.clone();
    let servers = Servers::new(Box::new(move |_: &str| connect.connect(Want::default())));
    for share in &lab.shares {
        walked(64, |dir| match servers.list(&lab.host, share, dir, 2) {
            Listed::Done(got) => got,
            Listed::Unavailable => Err(io::Error::new(LOST, "no connection")),
        });
    }
    let n = servers.connections(&lab.host);
    assert!((1..=2).contains(&n), "{n} connections");
}
