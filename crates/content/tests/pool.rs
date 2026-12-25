//! The helper pool against real helper processes: the crate's own tool, started as the app
//! starts itself, and its misbehaving fakes.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use content::pool::{
    Config, Outcome, Pool, Share, Unread, SHARE_AT_LEAST, SHARE_AT_ONCE, SHARE_BYTES,
};
use content::skip::{SkipList, Why};
use content::{Refusal, Text};
use ingest::Flight;

const TOOL: &str = env!("CARGO_BIN_EXE_dizzy-content");

fn file(dir: &testkit::TempDir, name: &str, body: &str) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, body).unwrap();
    p
}

fn config() -> Config {
    let mut c = Config::new(PathBuf::from(TOOL));
    c.helpers = 2;
    c.timeout = Duration::from_secs(10);
    c
}

/// A pool whose helpers misbehave on files whose names do not begin with "good".
fn fake(mode: &str, timeout: Duration) -> Pool {
    let mut c = config();
    c.prefix = vec![OsString::from("fake"), OsString::from(mode)];
    c.timeout = timeout;
    c.helpers = 1;
    Pool::new(c)
}

/// Files on a share whose server takes `n` at once.
fn flight(n: usize) -> Flight {
    Flight::new(n, n, n)
}

fn on(flight: &Flight, size: u64) -> Option<Share<'_>> {
    Some(Share { flight, size })
}

fn text(s: &str) -> Outcome {
    Ok(Text {
        text: s.into(),
        cut: false,
        scans: false,
    })
}

#[test]
fn helpers_read_files_and_are_kept_between_them() {
    let d = testkit::TempDir::new();
    let pool = Pool::new(config());
    for i in 0..10 {
        let f = file(&d, &format!("{i}.txt"), &format!("file number {i}"));
        assert_eq!(pool.extract(&f), text(&format!("file number {i}")));
    }
    assert_eq!(
        pool.helpers_started(),
        1,
        "one helper served every file in turn"
    );
    assert_eq!(
        pool.extract(&d.join("photo.jpg")),
        Err(Unread::Refused(Refusal::Unsupported))
    );
    assert!(matches!(
        pool.extract(&d.join("missing.txt")),
        Err(Unread::Refused(Refusal::Io(_)))
    ));
    #[cfg(any(target_os = "linux", windows))]
    assert!(pool.peak_memory() > 0);
}

/// Helpers nobody uses end, and the next file starts one again.
#[test]
fn idle_helpers_end_after_a_while() {
    let d = testkit::TempDir::new();
    let f = file(&d, "a.txt", "x");
    let mut c = config();
    let keep = Duration::from_millis(200);
    c.keep = keep;
    let pool = Pool::new(c);
    let (server, skips) = (flight(1), Mutex::new(SkipList::in_memory()));
    // The one for files on shares too.
    for (round, share) in [(1, false), (2, false), (3, true), (4, true)] {
        let began = Instant::now();
        let share = share.then(|| on(&server, 1)).flatten();
        assert_eq!(pool.read(&f, share, &skips, &|| false).0, text("x"));
        assert_eq!(pool.helpers_started(), round);
        // Kept meanwhile, unless this thread was held up for longer than that.
        assert!(pool.helpers_alive() == 1 || began.elapsed() >= keep);
        let began = Instant::now();
        while pool.helpers_alive() > 0 {
            assert!(began.elapsed() < Duration::from_secs(20), "still alive");
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn several_threads_share_the_helpers() {
    let d = testkit::TempDir::new();
    let pool = Pool::new(config());
    let files: Vec<PathBuf> = (0..40)
        .map(|i| file(&d, &format!("{i}.md"), &format!("# note {i}")))
        .collect();
    std::thread::scope(|s| {
        for chunk in files.chunks(10) {
            let pool = &pool;
            s.spawn(move || {
                for f in chunk {
                    let want = format!("# note {}", f.file_stem().unwrap().to_str().unwrap());
                    assert_eq!(pool.extract(f), text(&want));
                }
            });
        }
    });
    assert!(
        pool.helpers_started() <= 2,
        "never more helpers than configured"
    );
}

fn ends_soon(started: Instant, limit: Duration) {
    assert!(
        started.elapsed() < limit + Duration::from_secs(5),
        "took {:?}",
        started.elapsed()
    );
}

#[test]
fn a_hung_helper_is_killed_at_the_timeout() {
    let d = testkit::TempDir::new();
    let f = file(&d, "a.txt", "x");
    let pool = fake("hang", Duration::from_millis(500));
    let t = Instant::now();
    assert_eq!(pool.extract(&f), Err(Unread::TimedOut));
    ends_soon(t, Duration::from_millis(500));
}

#[test]
fn a_crashed_helper_is_reported_and_replaced() {
    let d = testkit::TempDir::new();
    let f = file(&d, "a.txt", "x");
    let pool = fake("crash", Duration::from_secs(10));
    assert!(matches!(pool.extract(&f), Err(Unread::Crashed(_))));
    assert!(matches!(pool.extract(&f), Err(Unread::Crashed(_))));
    assert_eq!(pool.helpers_started(), 2, "each crash costs one helper");
}

#[test]
fn garbage_from_a_helper_counts_as_a_crash() {
    let d = testkit::TempDir::new();
    let f = file(&d, "a.txt", "x");
    let pool = fake("garbage", Duration::from_secs(10));
    let t = Instant::now();
    assert!(matches!(pool.extract(&f), Err(Unread::Crashed(_))));
    ends_soon(t, Duration::ZERO);
}

#[cfg(any(target_os = "linux", windows))]
#[test]
fn a_helper_past_its_memory_limit_dies_alone() {
    let d = testkit::TempDir::new();
    let f = file(&d, "a.txt", "x");
    let mut pool = fake("alloc", Duration::from_secs(20));
    // Rebuilt with a small limit, so the test holds little memory before the helper dies.
    let mut c = pool.config().clone();
    c.setup.memory = 256 << 20;
    pool = Pool::new(c);
    assert!(matches!(pool.extract(&f), Err(Unread::Crashed(_))));
}

#[test]
fn a_file_that_failed_is_skipped_until_it_changes() {
    let d = testkit::TempDir::new();
    let f = file(&d, "a.txt", "x");
    let skips = Mutex::new(SkipList::in_memory());
    let hang = fake("hang", Duration::from_millis(300));
    assert_eq!(
        hang.read(&f, None, &skips, &|| false).0,
        Err(Unread::TimedOut)
    );
    let good = Pool::new(config());
    assert_eq!(
        good.read(&f, None, &skips, &|| false).0,
        Err(Unread::Skipped(Why::TimedOut))
    );
    // The file changes: tried again.
    std::fs::write(&f, "fixed now").unwrap();
    assert_eq!(good.read(&f, None, &skips, &|| false).0, text("fixed now"));
}

#[test]
fn a_file_saved_again_while_it_failed_is_not_skipped() {
    let d = testkit::TempDir::new();
    let f = file(&d, "a.txt", "x");
    let skips = Mutex::new(SkipList::in_memory());
    let hang = fake("hang", Duration::from_secs(1));
    let start = Instant::now();
    let save = || {
        if start.elapsed() > Duration::from_millis(500) {
            std::fs::write(&f, "fixed now").unwrap();
        }
        false
    };
    assert_eq!(hang.read(&f, None, &skips, &save).0, Err(Unread::TimedOut));
    let good = Pool::new(config());
    assert_eq!(good.read(&f, None, &skips, &|| false).0, text("fixed now"));
}

/// Where a share is gone, opening a file on it waits for good. Only a helper may do that.
#[test]
fn a_file_that_does_not_open_times_out() {
    let d = testkit::TempDir::new();
    let f = file(&d, "a.txt", "x");
    let skips = Mutex::new(SkipList::in_memory());
    let stuck = fake("stuck", Duration::from_millis(300));
    let server = flight(2);
    for share in [None, on(&server, 1)] {
        let read = stuck.read(&f, share, &skips, &|| false);
        assert_eq!(read, (Err(Unread::TimedOut), None));
    }
    // Which version of it was at fault is not known.
    assert!(skips.lock().unwrap().is_empty());
}

#[test]
fn a_file_on_a_share_that_timed_out_is_not_skipped() {
    let d = testkit::TempDir::new();
    let f = file(&d, "a.txt", "x");
    let skips = Mutex::new(SkipList::in_memory());
    let hang = fake("hang", Duration::from_millis(300));
    let server = flight(2);
    let share = on(&server, 1);
    assert_eq!(
        hang.read(&f, share, &skips, &|| false).0,
        Err(Unread::TimedOut)
    );
    assert!(skips.lock().unwrap().is_empty());
    // Unchanged, it is still tried again, and read by a helper that works.
    let good = Pool::new(config());
    assert_eq!(good.read(&f, share, &skips, &|| false).0, text("x"));
    // A crash is the file's own fault, wherever it is.
    let crash = fake("crash", Duration::from_secs(10));
    assert!(matches!(
        crash.read(&f, share, &skips, &|| false).0,
        Err(Unread::Crashed(_))
    ));
    assert_eq!(
        good.read(&f, share, &skips, &|| false).0,
        Err(Unread::Skipped(Why::Crashed))
    );
}

#[test]
fn a_missing_program_leaves_the_pool_unavailable_not_the_file_bad() {
    let mut c = config();
    c.program = Path::new(TOOL).with_file_name("no-such-helper");
    let pool = Pool::new(c);
    assert!(matches!(
        pool.extract(Path::new("a.txt")),
        Err(Unread::Unavailable(_))
    ));
    // And it can still try again.
    assert!(matches!(
        pool.extract(Path::new("a.txt")),
        Err(Unread::Unavailable(_))
    ));
}

/// Requests nobody wants any more give up their place: those waiting for a helper at once, and
/// the one being read soon after, without the file being held against.
#[test]
fn a_stopped_request_makes_way() {
    let d = testkit::TempDir::new();
    let f = file(&d, "a.txt", "x");
    let pool = fake("hang", Duration::from_secs(60));
    let skips = Mutex::new(SkipList::in_memory());
    let stop = AtomicBool::new(false);
    let start = Instant::now();
    let stopped = || stop.load(Ordering::Relaxed);
    std::thread::scope(|s| {
        let stale: Vec<_> = (0..3)
            .map(|_| s.spawn(|| pool.read(&f, None, &skips, &stopped)))
            .collect();
        while pool.helpers_started() == 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        stop.store(true, Ordering::Relaxed);
        for t in stale {
            assert_eq!(t.join().unwrap().0, Err(Unread::Stopped));
        }
    });
    ends_soon(start, Duration::from_secs(1));
    assert_eq!(pool.helpers_started(), 1, "those waiting took none");
    let good = Pool::new(config());
    assert_eq!(
        good.read(&f, None, &skips, &|| false).0,
        text("x"),
        "not skipped"
    );
}

/// `name`d files, each with its own name for its text, read at once.
fn read_at_once(pool: &Pool, dir: &testkit::TempDir, names: &[&str]) -> Vec<Outcome> {
    let skips = Mutex::new(SkipList::in_memory());
    let server = flight(names.len());
    let read = |name: &&str| {
        let f = file(dir, name, name);
        pool.read(&f, on(&server, 1), &skips, &|| false).0
    };
    std::thread::scope(|s| {
        let all: Vec<_> = names.iter().map(|n| s.spawn(|| read(n))).collect();
        all.into_iter().map(|t| t.join().unwrap()).collect()
    })
}

#[test]
fn one_helper_reads_many_files_on_shares_at_once() {
    let d = testkit::TempDir::new();
    let names: Vec<String> = (0..SHARE_AT_ONCE).map(|i| format!("{i}.txt")).collect();
    let names: Vec<&str> = names.iter().map(|n| &**n).collect();
    // It reads none before all are open.
    let pool = fake("meet", Duration::from_secs(20));
    let want: Vec<_> = names.iter().map(|n| text(n)).collect();
    for _ in 0..2 {
        assert_eq!(read_at_once(&pool, &d, &names), want);
    }
    assert_eq!((pool.helpers_started(), pool.helpers_alive()), (1, 1));
}

const SIX: [&str; 6] = [
    "good1.txt",
    "good2.txt",
    "bad.txt",
    "good3.txt",
    "good4.txt",
    "good5.txt",
];

#[test]
fn a_file_on_a_share_that_hangs_costs_no_other() {
    let d = testkit::TempDir::new();
    let pool = fake("hang", Duration::from_millis(700));
    let mut want = SIX.map(text);
    want[2] = Err(Unread::TimedOut);
    assert_eq!(read_at_once(&pool, &d, &SIX), want);
    // The next go to another helper.
    assert_eq!((pool.helpers_started(), pool.helpers_alive()), (1, 0));
    assert_eq!(read_at_once(&pool, &d, &SIX[..2]), want[..2]);
    assert_eq!((pool.helpers_started(), pool.helpers_alive()), (2, 1));
}

#[test]
fn a_crash_is_laid_to_the_file_on_a_share_that_caused_it() {
    let d = testkit::TempDir::new();
    let pool = fake("crash", Duration::from_secs(20));
    for _ in 0..5 {
        let got = read_at_once(&pool, &d, &SIX);
        for (name, got) in SIX.iter().zip(got) {
            match *name {
                "bad.txt" => assert!(matches!(got, Err(Unread::Crashed(_))), "{got:?}"),
                name => assert_eq!(got, text(name)),
            }
        }
    }
}

/// Other files may crash the helper for all of them again and again.
#[test]
fn a_file_goes_on_when_the_shared_helper_ends_before_it_is_asked() {
    let d = testkit::TempDir::new();
    let skips = Mutex::new(SkipList::in_memory());
    let pool = fake("solo", Duration::from_secs(20));
    let server = flight(1);
    let read = |f: &Path| pool.read(f, on(&server, 1), &skips, &|| false).0;
    // Too long for the pipe, so that the asking ends when the helper does.
    let long = format!("{}a.txt", "good/".repeat(100_000));
    let refused = read(Path::new(&long));
    assert!(
        matches!(refused, Err(Unread::Refused(Refusal::Io(_)))),
        "{refused:?}"
    );
    assert_eq!(read(&file(&d, "good.txt", "good")), text("good"));
}

fn wait_for(what: &str, done: impl Fn() -> bool) {
    let start = Instant::now();
    while !done() {
        assert!(start.elapsed() < Duration::from_secs(20), "{what}");
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// The threads of the one helper may all be stuck on a server that is gone.
#[test]
fn a_server_that_is_gone_costs_no_file_of_another() {
    let d = testkit::TempDir::new();
    let skips = Mutex::new(SkipList::in_memory());
    let pool = fake("hang", Duration::from_secs(3));
    let (bad, good) = (file(&d, "bad.txt", "x"), file(&d, "good.txt", "good"));
    let (gone, fine) = (flight(SHARE_AT_ONCE), flight(1));
    let stop = AtomicBool::new(false);
    let stopped = || stop.load(Ordering::Relaxed);
    std::thread::scope(|s| {
        for _ in 0..SHARE_AT_ONCE {
            s.spawn(|| pool.read(&bad, on(&gone, 1), &skips, &stopped));
        }
        wait_for("asked", || gone.now().in_flight == SHARE_AT_ONCE);
        // Asked too, and not only about to be.
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(pool.helpers_started(), 1);
        let start = Instant::now();
        let read = pool.read(&good, on(&fine, 1), &skips, &|| false).0;
        stop.store(true, Ordering::Relaxed);
        assert_eq!(read, text("good"));
        assert!(start.elapsed() < Duration::from_secs(2));
    });
}

/// The files of a search that was stopped are soon done: one helper is enough.
#[test]
fn searches_that_overlap_start_no_helper_each() {
    let d = testkit::TempDir::new();
    let skips = Mutex::new(SkipList::in_memory());
    let pool = Pool::new(config());
    let f = file(&d, "a.txt", "x");
    let servers = [flight(SHARE_AT_ONCE), flight(SHARE_AT_ONCE)];
    std::thread::scope(|s| {
        for i in 0..2 * SHARE_AT_ONCE {
            let (server, pool, f, skips) = (&servers[i % 2], &pool, &f, &skips);
            s.spawn(move || {
                for _ in 0..20 {
                    let read = pool.read(f, on(server, 1), skips, &|| false).0;
                    assert_eq!(read, text("x"));
                }
            });
        }
    });
    assert_eq!(pool.helpers_started(), 1);
}

/// A big file waits for the ones asked for before it, and for no others.
#[test]
fn files_on_shares_get_room_in_the_order_they_came() {
    let d = testkit::TempDir::new();
    let skips = Mutex::new(SkipList::in_memory());
    let pool = fake("hang", Duration::from_secs(20));
    let server = flight(8);
    // The first is read, and the others wait.
    let files = [
        ("bad.txt", SHARE_BYTES / 2),
        ("bad.txt", SHARE_BYTES),
        ("bad.txt", SHARE_BYTES),
        ("good1.txt", 1),
        ("good2.txt", 1),
    ];
    let waits = files.map(|_| AtomicBool::new(false));
    let stops = files.map(|_| AtomicBool::new(false));
    let done = Mutex::new(Vec::new());
    let is_done = || done.lock().unwrap().clone();
    let a_moment = || std::thread::sleep(Duration::from_millis(100));
    std::thread::scope(|s| {
        for (i, (name, size)) in files.into_iter().enumerate() {
            let f = file(&d, name, name);
            let (waits, stop) = (&waits[i], &stops[i]);
            let (pool, server, skips, done) = (&pool, &server, &skips, &done);
            s.spawn(move || {
                // Asked while it waits.
                let stopped = || {
                    waits.store(true, Ordering::Relaxed);
                    stop.load(Ordering::Relaxed)
                };
                pool.read(&f, on(server, size), skips, &stopped).0.ok();
                done.lock().unwrap().push(i);
            });
            wait_for(name, || waits.load(Ordering::Relaxed));
        }
        a_moment();
        assert_eq!(is_done(), [], "none goes past the big ones");
        stops[1].store(true, Ordering::Relaxed);
        wait_for("the first in line leaves", || is_done() == [1]);
        stops[0].store(true, Ordering::Relaxed);
        wait_for("the first is done", || is_done().len() == 2);
        a_moment();
        assert_eq!(is_done(), [1, 0], "the other big one is read, alone");
        assert_eq!(server.now().in_flight, 1);
        stops[2].store(true, Ordering::Relaxed);
        wait_for("all are done", || is_done().len() == files.len());
    });
}

/// So that a slow network brings the first ones in time.
#[test]
fn only_so_many_bytes_of_files_on_shares_are_asked_for_at_once() {
    let d = testkit::TempDir::new();
    let skips = Mutex::new(SkipList::in_memory());
    let hang = fake("hang", Duration::from_secs(60));
    // A presentation is mostly pictures, which are not read.
    for (name, size, at_once) in [
        ("a.txt", SHARE_BYTES / 2, 2),
        ("a.txt", SHARE_BYTES * 3, 1),
        ("a.pptx", SHARE_BYTES * 3, 5),
    ] {
        let f = file(&d, name, "x");
        let (server, stop) = (flight(5), AtomicBool::new(false));
        let stopped = || stop.load(Ordering::Relaxed);
        std::thread::scope(|s| {
            let read = || hang.read(&f, on(&server, size), &skips, &stopped).0;
            let all: Vec<_> = (0..5).map(|_| s.spawn(read)).collect();
            let start = Instant::now();
            while server.now().in_flight < at_once {
                assert!(start.elapsed() < Duration::from_secs(20), "{name} {size}");
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(60));
            assert_eq!(server.now().in_flight, at_once, "{name} {size}");
            stop.store(true, Ordering::Relaxed);
            for t in all {
                assert_eq!(t.join().unwrap(), Err(Unread::Stopped));
            }
            ends_soon(start, Duration::ZERO);
        });
    }
}

#[test]
fn a_share_that_is_gone_is_not_waited_for_file_by_file() {
    let d = testkit::TempDir::new();
    let skips = Mutex::new(SkipList::in_memory());
    let f = file(&d, "a.txt", "x");
    let server = flight(8);
    let stuck = fake("stuck", Duration::from_millis(300));
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                for _ in 0..100 {
                    let read = stuck.read(&f, on(&server, 1), &skips, &|| false);
                    assert_eq!(read, (Err(Unread::TimedOut), None));
                }
            });
        }
    });
    // Those who gave up first may each have tried one more file before the others did.
    let tried = stuck.helpers_started();
    assert!(tried <= 2, "{tried} rounds");
    assert!(server.known_down());
    // It is back.
    let good = Pool::new(config());
    let start = Instant::now();
    while good.read(&f, on(&server, 1), &skips, &|| false).0 != text("x") {
        ends_soon(start, Duration::from_secs(1));
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!server.known_down());
}

/// The processor may be busy with all that goes before it.
#[test]
fn a_helper_behind_the_others_gets_longer_for_a_file() {
    let d = testkit::TempDir::new();
    let f = file(&d, "a.txt", "x");
    let mut behind = fake("late", Duration::from_millis(500)).config().clone();
    assert_eq!(Pool::new(behind.clone()).extract(&f), Err(Unread::TimedOut));
    behind.setup.background = true;
    assert_eq!(Pool::new(behind).extract(&f), text("x"));
}

/// Where no other file waits for it, one on a share does too, once it is open.
#[test]
fn a_file_on_a_share_gets_longer_once_open_when_none_waits_behind_it() {
    let d = testkit::TempDir::new();
    let f = file(&d, "a.txt", "x");
    let skips = Mutex::new(SkipList::in_memory());
    let took = |mode, alone| {
        let mut c = fake(mode, Duration::from_millis(300)).config().clone();
        c.setup.background = true;
        c.alone = alone;
        let start = Instant::now();
        let (read, _) = Pool::new(c).read(&f, on(&flight(1), 1), &skips, &|| false);
        assert_eq!(read, Err(Unread::TimedOut));
        start.elapsed() >= Duration::from_millis(2400)
    };
    assert!(took("hang", true));
    assert!(!took("hang", false));
    assert!(!took("stuck", true), "never open: its server may be gone");
}

/// Off a VPN, say, each open fails at once, and there is no timeout to tell by.
#[test]
fn a_share_whose_files_fail_to_open_for_want_of_an_answer_is_gone() {
    let d = testkit::TempDir::new();
    let skips = Mutex::new(SkipList::in_memory());
    let f = file(&d, "a.txt", "x");
    let server = flight(8);
    let away = fake("away", Duration::from_secs(20));
    let read = || away.read(&f, on(&server, 1), &skips, &|| false);
    let no_answer = Err(Unread::Refused(Refusal::Away("host is down".into())));
    assert_eq!(read(), (no_answer.clone(), None));
    let more = (0..10).take_while(|_| read().0 == no_answer).count();
    assert_eq!(
        (more, server.known_down()),
        (4, true),
        "four in a row, and one to be sure"
    );
    assert_eq!(away.helpers_started(), 1);
}

/// As many as are read at once at least are enough to tell.
#[test]
fn a_share_is_known_to_be_gone_once_the_first_files_time_out() {
    let d = testkit::TempDir::new();
    let skips = Mutex::new(SkipList::in_memory());
    let f = file(&d, "a.txt", "x");
    let server = flight(SHARE_AT_LEAST);
    let stuck = fake("stuck", Duration::from_millis(300));
    std::thread::scope(|s| {
        for _ in 0..SHARE_AT_LEAST {
            s.spawn(|| {
                let read = stuck.read(&f, on(&server, 1), &skips, &|| false);
                assert_eq!(read, (Err(Unread::TimedOut), None));
            });
        }
    });
    assert_eq!(stuck.helpers_started(), 1);
    assert!(server.is_down());
}

/// Only an answer ends an outage, and not a file that was open before it.
#[test]
fn a_file_given_up_does_not_say_that_its_server_answers() {
    let d = testkit::TempDir::new();
    let skips = Mutex::new(SkipList::in_memory());
    let f = file(&d, "a.txt", "x");
    let hang = fake("hang", Duration::from_secs(60));
    // Until the helper had time enough to open it.
    let opened = [100, 400, 1600, 6400].into_iter().find(|ms| {
        let server = flight(1);
        let start = Instant::now();
        let stopped = || {
            let stop = start.elapsed() > Duration::from_millis(*ms);
            if stop && !server.known_down() {
                (0..4).for_each(|_| server.timed_out());
            }
            stop
        };
        let (read, opened) = hang.read(&f, on(&server, 1), &skips, &stopped);
        if opened.is_some() {
            assert_eq!(read, Err(Unread::Stopped));
            assert!(server.known_down());
        }
        opened.is_some()
    });
    assert!(opened.is_some());
}

/// It is refused as soon as it is open, so it waits for no others to be done.
#[test]
fn a_file_too_big_to_read_waits_for_no_room() {
    let d = testkit::TempDir::new();
    let skips = Mutex::new(SkipList::in_memory());
    let pool = fake("hang", Duration::from_secs(20));
    let (bad, good) = (file(&d, "bad.txt", "x"), file(&d, "good.txt", "good"));
    let server = flight(8);
    let stop = AtomicBool::new(false);
    let stopped = || stop.load(Ordering::Relaxed);
    std::thread::scope(|s| {
        s.spawn(|| pool.read(&bad, on(&server, 1), &skips, &stopped));
        wait_for("asked", || server.now().in_flight == 1);
        let start = Instant::now();
        let size = pool.config().setup.limits.max_file + 1;
        let read = pool.read(&good, on(&server, size), &skips, &|| {
            start.elapsed().as_secs() > 9
        });
        stop.store(true, Ordering::Relaxed);
        assert_eq!(read.0, text("good"));
    });
}

/// A big file on a slow network takes long, but more of it comes all the time.
#[test]
fn a_file_has_its_time_for_each_piece_of_it() {
    let d = testkit::TempDir::new();
    let skips = Mutex::new(SkipList::in_memory());
    let f = file(&d, "a.txt", "x");
    let slow = fake("slow", Duration::from_millis(600));
    let server = flight(1);
    for share in [None, on(&server, 1)] {
        let start = Instant::now();
        assert_eq!(slow.read(&f, share, &skips, &|| false).0, text("x"));
        assert!(start.elapsed() >= Duration::from_secs(1));
    }
}
