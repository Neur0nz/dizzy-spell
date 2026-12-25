//! `Lister` and `Servers` against a server in this process (`fake`), in each way a server may
//! behave.

mod fake;

use fake::{Fake, Share, Ways};
use smbwalk::{wire, BUSY, LOST};
use std::collections::BTreeSet;
use std::io::{self, ErrorKind};
use std::sync::Mutex;
use std::time::Duration;

/// A share with folders inside folders, empty ones, and one that takes several listings of
/// even the largest buffer.
fn tree() -> Share {
    let mut s = Share::of(&[
        "a\\",
        "a\\b\\",
        "a\\b\\c\\",
        "a\\b\\c\\deep.txt",
        "empty\\",
        "top.txt",
    ]);
    for i in 0..60 {
        s.add(&format!("dir{i}\\"));
        s.add(&format!("dir{i}\\file{i}"));
    }
    s.add("many\\");
    let long = "x".repeat(200);
    for i in 0..3000 {
        s.add(&format!("many\\{i}-{long}"));
    }
    s
}

/// (folder, name, size, whether a folder)
type Found = BTreeSet<(String, String, u64, bool)>;

fn held(s: &Share) -> Found {
    s.folders
        .iter()
        .flat_map(|(dir, es)| {
            es.iter()
                .map(|(name, size, folder)| (dir.clone(), name.clone(), *size, *folder))
        })
        .collect()
}

/// Everything `list` finds from 16 threads, and the folders that failed.
fn walked(
    list: impl Fn(&str) -> io::Result<Vec<wire::Entry>> + Sync,
) -> (Found, Vec<(String, io::Error)>) {
    let out = Mutex::new((Found::new(), Vec::new()));
    smbwalk::walk("", 16, &list, &|dir, got| {
        let mut out = out.lock().unwrap();
        match got {
            Ok(es) => {
                for e in es {
                    let folder = e.descend();
                    assert!(
                        out.0.insert((dir.into(), e.name, e.size, folder)),
                        "listed twice"
                    );
                }
            }
            Err(e) => out.1.push((dir.into(), e)),
        }
    });
    out.into_inner().unwrap()
}

/// The whole of share `s` is listed, right, every folder is closed after, and the client never
/// broke the protocol.
fn lists_all(ways: Ways) -> Fake {
    let fake = Fake::new(ways, [("s", tree())]);
    let lister = fake.lister();
    let (found, failed) = walked(|dir| lister.list_in("s", dir));
    assert!(failed.is_empty(), "{failed:?}");
    assert!(found == held(&tree()), "another tree than the server's");
    assert!(fake.wait_for(|s| s.open == 0), "folders left open");
    assert_eq!(fake.seen().wrong, [""; 0]);
    fake
}

#[test]
fn every_folder_is_listed_whole() {
    let fake = lists_all(Ways::default());
    assert_eq!(fake.requests(wire::CREATE), 66);
}

#[test]
fn few_credits_list_the_plain_way() {
    for credits in [1, 2, 3, 4, 7] {
        for large_mtu in [false, true] {
            lists_all(Ways {
                credits,
                large_mtu,
                ..Ways::default()
            });
        }
    }
}

#[test]
fn answers_out_of_order_are_put_together() {
    for credits in [2, 5, 512] {
        lists_all(Ways {
            credits,
            backwards: true,
            ..Ways::default()
        });
    }
}

#[test]
fn signed_and_encrypted_sessions_list() {
    for dialect in [0x0300, 0x0302] {
        for (sign, encrypt) in [(true, false), (false, true), (true, true)] {
            lists_all(Ways {
                dialect,
                sign,
                encrypt,
                ..Ways::default()
            });
        }
    }
}

/// A share that requires encryption turns it on for the connection while listings of another
/// share are in flight unencrypted.
#[test]
fn a_share_that_requires_encryption_lists_beside_one_that_does_not() {
    for sign in [false, true] {
        let secret = Share {
            encrypt: true,
            ..tree()
        };
        let ways = Ways {
            dialect: 0x0302,
            sign,
            backwards: true,
            ..Ways::default()
        };
        let fake = Fake::new(ways, [("plain", tree()), ("secret", secret)]);
        let lister = fake.lister();
        std::thread::scope(|s| {
            for share in ["plain", "secret"] {
                let lister = &lister;
                s.spawn(move || {
                    let (found, failed) = walked(|dir| lister.list_in(share, dir));
                    assert!(failed.is_empty(), "{share}: {failed:?}");
                    assert!(found == held(&tree()), "{share}: another tree");
                });
            }
        });
        assert_eq!(fake.seen().wrong, [""; 0]);
    }
}

/// Someone on the way who changes an answer, or sends one that the session's keys do not
/// cover, ends the connection rather than put a wrong name in the index.
#[test]
fn a_forged_answer_fails_the_connection() {
    let base = Ways {
        dialect: 0x0302,
        ..Ways::default()
    };
    for (sign, encrypt, tamper) in [
        (true, false, true),
        (true, false, false),
        (false, true, false),
        (true, true, false),
    ] {
        let fake = Fake::new(
            Ways {
                sign,
                encrypt,
                tamper,
                bare: !tamper,
                ..base.clone()
            },
            [("s", tree())],
        );
        let lister = fake.lister();
        let e = lister
            .list_in("s", "")
            .expect_err("a forged listing was taken");
        assert_eq!(e.kind(), LOST, "{e}");
        assert!(lister.lost());
    }
    // A session with no keys has nothing to tell by.
    let fake = Fake::new(Ways { bare: true, ..base }, [("s", tree())]);
    assert!(fake.lister().list_in("s", "").is_ok());
}

/// Each folder the server refuses fails by its kind, and the others list.
#[test]
fn a_refused_folder_fails_alone() {
    let mut share = tree();
    for (path, status) in [
        ("a", 0xC000_0022u32),  // STATUS_ACCESS_DENIED
        ("dir1", 0xC000_009A),  // STATUS_INSUFFICIENT_RESOURCES
        ("dir2", 0xC000_0103),  // STATUS_NOT_A_DIRECTORY
        ("empty", 0xC000_0185), // STATUS_IO_DEVICE_ERROR
    ] {
        share.refused.insert(path.into(), status);
    }
    for credits in [1, 512] {
        let fake = Fake::new(
            Ways {
                credits,
                ..Ways::default()
            },
            [(
                "s",
                Share {
                    refused: share.refused.clone(),
                    ..tree()
                },
            )],
        );
        let lister = fake.lister();
        let (found, mut failed) = walked(|dir| lister.list_in("s", dir));
        failed.sort_by(|a, b| a.0.cmp(&b.0));
        let failed: Vec<_> = failed.iter().map(|(d, e)| (d.as_str(), e.kind())).collect();
        assert_eq!(
            failed,
            [
                ("a", ErrorKind::PermissionDenied),
                ("dir1", BUSY),
                ("dir2", ErrorKind::NotADirectory),
                ("empty", ErrorKind::Other),
            ]
        );
        let mut expect = held(&tree());
        expect.retain(|(dir, ..)| {
            !["a", "dir1", "dir2", "empty"].contains(&dir.as_str()) && !dir.starts_with("a\\")
        });
        assert!(found == expect, "another tree");
        let e = lister.list_in("s", "gone").unwrap_err();
        assert_eq!(e.kind(), ErrorKind::NotFound);
        assert!(!lister.lost());
        assert!(fake.wait_for(|s| s.open == 0), "folders left open");
        assert_eq!(fake.seen().wrong, [""; 0]);
    }
}

/// A share the server refuses is not asked for again at once; one it was too busy for is.
#[test]
fn a_refused_share_fails_alone() {
    let refused = Share {
        connect: Some(0xC000_0022),
        ..tree()
    };
    let busy = Share {
        connect: Some(0xC000_00D0), // STATUS_REQUEST_NOT_ACCEPTED
        ..tree()
    };
    let fake = Fake::new(
        Ways::default(),
        [("s", tree()), ("refused", refused), ("busy", busy)],
    );
    let lister = fake.lister();
    for _ in 0..2 {
        let e = lister.list_in("refused", "").unwrap_err();
        assert_eq!(e.kind(), ErrorKind::PermissionDenied);
    }
    assert_eq!(fake.requests(wire::TREE_CONNECT), 1);
    assert_eq!(lister.list_in("busy", "").unwrap_err().kind(), BUSY);
    fake.change("busy", |s| s.connect = None);
    assert!(lister.list_in("busy", "").is_ok());
    // One share by any case of its name.
    assert!(lister.list_in("s", "").is_ok());
    assert!(lister.list_in("S", "").is_ok());
    assert_eq!(fake.requests(wire::TREE_CONNECT), 4);
    // A connection with no share of its own names one for each folder.
    let e = lister.list("").unwrap_err();
    assert_ne!(e.kind(), LOST, "{e}");
    assert!(!lister.lost());
}

/// A server that ends the session, or grants no credits, fails the connection, and every
/// folder asked for on it.
#[test]
fn a_connection_that_cannot_go_on_is_lost() {
    let mut share = tree();
    share.refused.insert("a".into(), 0xC000_0203); // STATUS_USER_SESSION_DELETED
    let fake = Fake::new(Ways::default(), [("s", share)]);
    let lister = fake.lister();
    assert!(lister.list_in("s", "").is_ok());
    assert_eq!(lister.list_in("s", "a").unwrap_err().kind(), LOST);
    assert!(lister.lost());
    assert_eq!(lister.list_in("s", "").unwrap_err().kind(), LOST);

    let none = Ways {
        credits: 0,
        ..Ways::default()
    };
    let fake = Fake::new(none, [("s", tree())]);
    let lister = fake.lister();
    assert_eq!(lister.list_in("s", "").unwrap_err().kind(), LOST);
}

/// A lost connection is closed at once, though its lister is kept: the server counts the
/// session until then.
#[test]
fn a_lost_connection_is_closed_while_its_lister_is_kept() {
    let mut share = tree();
    share.refused.insert("a".into(), 0xC000_0203);
    let fake = Fake::new(Ways::default(), [("s", share)]);
    let lister = fake.lister();
    assert!(lister.list_in("s", "a").is_err());
    assert!(lister.lost());
    assert!(fake.wait_for(|s| s.closed == 1), "still open");
    drop(lister);
}

/// An idle connection is kept with ECHOs, and closed once idle too long.
#[test]
fn an_idle_connection_is_kept_with_echoes_then_closed() {
    let ms = Duration::from_millis;
    let fake = Fake::new(Ways::default(), [("s", tree())]);
    let lister = smbwalk::Lister::keeping(fake.connect().unwrap(), ms(50), ms(600)).unwrap();
    assert!(lister.list_in("s", "").is_ok());
    let t = std::time::Instant::now();
    assert!(fake.wait_for(|s| s.requests.get(&wire::ECHO) >= Some(&3)));
    assert!(!lister.lost());
    assert!(fake.wait_for(|s| s.closed == 1), "still open");
    assert!(t.elapsed() >= ms(500), "closed after {:?}", t.elapsed());
    assert!(lister.lost());
}

/// `Servers` lists every share of a server on one connection, and signs in again after it is
/// lost.
#[test]
fn a_pool_connects_again_after_a_lost_connection() {
    let fake = Fake::new(Ways::default(), [("s", tree()), ("t", tree())]);
    let fake = std::sync::Arc::new(fake);
    let connect = fake.clone();
    let servers = smbwalk::Servers::new(Box::new(move |_: &str| connect.connect()));
    let list = |share: &str, dir: &str| servers.list("127.0.0.1", share, dir, 1);
    for share in ["s", "t"] {
        assert!(matches!(list(share, ""), smbwalk::Listed::Done(Ok(_))));
    }
    assert_eq!(fake.seen().connections, 1);
    fake.change("s", |s| {
        s.refused.insert("a".into(), 0xC000_035C); // STATUS_NETWORK_SESSION_EXPIRED
    });
    assert!(matches!(list("s", "a"), smbwalk::Listed::Unavailable));
    assert_eq!(servers.connections("127.0.0.1"), 0);
    assert!(matches!(list("t", ""), smbwalk::Listed::Done(Ok(_))));
    assert_eq!(fake.seen().connections, 2);
}
