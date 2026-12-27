//! `Lister` and `Servers` against a server in this process (`fake`), in each way a server may
//! behave.

mod fake;

use fake::{Fake, Share, Ways};
use smbwalk::{wire, Keep, Listed, Servers, BUSY, LOST, ODD_IN_ROW, REACH_AFTER, SILENT};
use std::collections::BTreeSet;
use std::io::{self, ErrorKind};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
    let lister = smbwalk::Lister::keeping(
        fake.connect().unwrap(),
        Keep {
            echo_every: ms(50),
            idle: ms(600),
            ..Keep::default()
        },
    )
    .unwrap();
    assert!(lister.list_in("s", "").is_ok());
    let t = std::time::Instant::now();
    assert!(fake.wait_for(|s| s.requests.get(&wire::ECHO) >= Some(&3)));
    assert!(!lister.lost());
    assert!(fake.wait_for(|s| s.closed == 1), "still open");
    assert!(t.elapsed() >= ms(500), "closed after {:?}", t.elapsed());
    assert!(lister.lost());
}

fn pool(fake: &Arc<Fake>, keep: Keep) -> Servers {
    let connect = fake.clone();
    Servers::keeping(Box::new(move |_: &str| connect.connect()), keep)
}

/// `Servers` lists every share of a server on one connection, and signs in again after it is
/// lost.
#[test]
fn a_pool_connects_again_after_a_lost_connection() {
    let fake = Fake::new(Ways::default(), [("s", tree()), ("t", tree())]);
    let fake = Arc::new(fake);
    let servers = pool(&fake, Keep::default());
    let mut now = Instant::now();
    let list = |share: &str, dir: &str, now| servers.list_at("127.0.0.1", share, dir, 1, now);
    for share in ["s", "t"] {
        assert!(matches!(list(share, "", now), Listed::Done(Ok(_))));
    }
    assert_eq!(fake.seen().connections, 1);
    fake.change("s", |s| {
        s.refused.insert("a".into(), 0xC000_035C); // STATUS_NETWORK_SESSION_EXPIRED
    });
    assert!(matches!(list("s", "a", now), Listed::Unavailable));
    assert_eq!(servers.connections("127.0.0.1"), 0);
    assert!(matches!(list("t", "", now), Listed::Unavailable));
    now += REACH_AFTER;
    assert!(matches!(list("t", "", now), Listed::Done(Ok(_))));
    assert_eq!(fake.seen().connections, 2);
}

/// A server that takes every sign-in and then drops the connection is signed in to less and
/// less often, whatever is asked: 5 times in 16 minutes here.
#[test]
fn a_server_that_drops_every_connection_is_left_alone() {
    let fake = Arc::new(Fake::new(
        Ways {
            // The sign-in, the share's connection and a folder.
            cut_after: Some(4),
            ..Ways::default()
        },
        [("s", tree())],
    ));
    let servers = pool(&fake, Keep::default());
    let t0 = Instant::now();
    for s in 0..16 * 60 {
        let now = t0 + Duration::from_secs(s);
        let _ = servers.list_at("nas", "s", "", 4, now);
        let _ = servers.list_at("nas", "s", "a", 4, now);
    }
    // At 0 s and after waits of 30, 60, 120, 240 and 480 s, give or take the folders each lists.
    let n = fake.seen().connections;
    assert!((5..=6).contains(&n), "{n} connections");
}

/// A server that stops answering holds no folder longer than `Keep::silent_after`, is left
/// alone for a while though it is heard again meanwhile, and longer if it does it again; then it
/// is listed on, on the same connection.
#[test]
fn a_server_that_goes_silent_is_left_alone() {
    let mute = Arc::new(AtomicBool::new(false));
    let fake = Arc::new(Fake::new(
        Ways {
            mute: mute.clone(),
            ..Ways::default()
        },
        [("s", tree())],
    ));
    let silent_after = Duration::from_millis(500);
    let servers = pool(
        &fake,
        Keep {
            silent_after,
            ..Keep::default()
        },
    );
    let mut now = Instant::now();
    let list = |dir: &str, now| servers.list_at("nas", "s", dir, 4, now);
    assert!(matches!(list("", now), Listed::Done(Ok(_))));
    for wait in [REACH_AFTER, 2 * REACH_AFTER] {
        mute.store(true, Relaxed);
        let t = Instant::now();
        assert!(matches!(list("a", now), Listed::Unavailable));
        // Less than all of it: the silence counts from the last answer heard, a moment before
        // `t`, when the close of the folder before is still awaited.
        assert!(t.elapsed() >= silent_after / 2, "after {:?}", t.elapsed());
        mute.store(false, Relaxed);
        let asked = fake.requests(wire::CREATE);
        assert!(fake.wait_for(|s| s.open == 0));
        let t = Instant::now();
        for _ in 0..100 {
            let within = now + wait - Duration::from_secs(1);
            assert!(matches!(list("a", within), Listed::Unavailable));
        }
        assert!(t.elapsed() < silent_after, "waited {:?}", t.elapsed());
        assert!(fake.requests(wire::CREATE) <= asked + 1, "asked meanwhile");
        now += wait;
        assert!((0..500).any(|_| {
            std::thread::sleep(Duration::from_millis(10));
            matches!(list("a", now), Listed::Done(Ok(_)))
        }));
    }
    assert_eq!(fake.seen().connections, 1);

    let lister = smbwalk::Lister::keeping(
        fake.connect().unwrap(),
        Keep {
            silent_after,
            ..Keep::default()
        },
    )
    .unwrap();
    mute.store(true, Relaxed);
    assert_eq!(lister.list_in("s", "").unwrap_err().kind(), SILENT);
    assert!(lister.silent() && !lister.lost());
    mute.store(false, Relaxed);
}

/// Folders do not wait for a connection that takes long to make, and list on it once it is
/// there.
#[test]
fn a_slow_sign_in_holds_no_folder_up() {
    let fake = Arc::new(Fake::new(Ways::default(), [("s", tree())]));
    let connect = fake.clone();
    let go = Arc::new(AtomicBool::new(false));
    let gate = go.clone();
    let slow = move |_: &str| {
        while !gate.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(1));
        }
        connect.connect()
    };
    let keep = Keep {
        // One answer slower than this, on a busy machine, and the server is left alone.
        silent_after: Duration::from_secs(1),
        ..Keep::default()
    };
    let servers = Servers::keeping(Box::new(slow), keep);
    let t = Instant::now();
    for _ in 0..100 {
        assert!(matches!(
            servers.list("nas", "s", "", 4),
            Listed::Unavailable
        ));
    }
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    go.store(true, Relaxed);
    assert!((0..500).any(|_| {
        std::thread::sleep(Duration::from_millis(10));
        matches!(servers.list("nas", "s", "", 4), Listed::Done(Ok(_)))
    }));
    assert_eq!(fake.seen().connections, 1);
}

/// A share whose folders all fail with a status that is not about the folder is left alone
/// after a few, and tried again later; the server's other shares list on.
#[test]
fn a_share_that_fails_every_folder_is_left_alone() {
    let mut bad = tree();
    for dir in bad.folders.keys() {
        bad.refused.insert(dir.clone(), 0xC000_000D); // STATUS_INVALID_PARAMETER
    }
    let fake = Arc::new(Fake::new(Ways::default(), [("bad", bad), ("s", tree())]));
    let servers = pool(&fake, Keep::default());
    let now = Instant::now();
    let list = |share: &str, now| servers.list_at("nas", share, "a", 4, now);
    for _ in 0..ODD_IN_ROW {
        assert!(matches!(list("bad", now), Listed::Done(Err(_))));
    }
    assert!(matches!(list("BAD", now), Listed::Unavailable));
    assert_eq!(fake.requests(wire::CREATE), ODD_IN_ROW as usize);
    assert!(matches!(list("s", now), Listed::Done(Ok(_))));
    let later = now + REACH_AFTER;
    assert!(matches!(list("bad", later), Listed::Done(Err(_))));
    assert!(matches!(list("bad", later), Listed::Unavailable));
    // A folder that lists says the share is fine.
    fake.change("bad", |s| s.refused.clear());
    let later = later + 2 * REACH_AFTER;
    for _ in 0..2 {
        assert!(matches!(list("bad", later), Listed::Done(Ok(_))));
    }
}

/// A server too busy for the one folder asked for is not busy with us: another client lists it.
#[test]
fn a_server_too_busy_for_one_folder_is_passed_over() {
    let mut share = tree();
    share.refused.insert("a".into(), 0xC000_009A); // STATUS_INSUFFICIENT_RESOURCES
    let fake = Arc::new(Fake::new(Ways::default(), [("s", share)]));
    let servers = pool(&fake, Keep::default());
    assert!(matches!(
        servers.list("nas", "s", "a", 4),
        Listed::Unavailable
    ));
}

/// On a server that grants few credits a walk gets another connection, with credits of its own,
/// though it never has many folders in flight on one.
#[test]
fn few_credits_call_for_another_connection() {
    let ways = Ways {
        credits: 2,
        ..Ways::default()
    };
    let fake = Arc::new(Fake::new(ways, [("s", tree())]));
    let servers = pool(&fake, Keep::default());
    let (found, failed) = walked(|dir| match servers.list("nas", "s", dir, 4) {
        Listed::Done(got) => got,
        Listed::Unavailable => Err(io::Error::from(LOST)),
    });
    assert!(failed.is_empty(), "{failed:?}");
    assert!(found == held(&tree()));
    assert!(fake.wait_for(|s| s.connections == 2), "one connection");
}
