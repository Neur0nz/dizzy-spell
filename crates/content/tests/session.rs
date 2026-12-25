//! The session reader against real helper processes: texts kept and given back without a
//! helper, refusals kept, changed files read again, and the store deleted at the end.

use std::path::{Path, PathBuf};
use std::time::Duration;

use content::index::{Id, Index, Told, Words};
use content::pool::{Config, Pool, Unread, SHARE_AT_LEAST};
use content::session::{Asked, Learned, Session};
use content::skip::{SkipList, Why};
use content::Refusal;

const TOOL: &str = env!("CARGO_BIN_EXE_dizzy-content");

fn session(dir: &testkit::TempDir, keep: Option<u64>) -> Session {
    let mut c = Config::new(PathBuf::from(TOOL));
    c.helpers = 2;
    c.timeout = Duration::from_secs(10);
    let s = Session::new(
        Pool::new(c),
        SkipList::in_memory(),
        Some(&dir.join("texts")),
    );
    match keep {
        Some(b) => s.keeping(b),
        None => s,
    }
}

/// The whole text of a file as the index has it.
fn read(s: &Session, path: &Path, size: u64, modified: i64) -> Result<String, Unread> {
    read_from(s, path, size, modified, false)
}

fn read_from(
    s: &Session,
    path: &Path,
    size: u64,
    modified: i64,
    share: bool,
) -> Result<String, Unread> {
    let file = Asked {
        path,
        size,
        modified,
        server: share.then_some("nas"),
    };
    let mut text = String::new();
    let mut take = |piece: &str| {
        text.push_str(piece);
        true
    };
    s.read(file, &|| false, &mut take).map(|()| text)
}

/// Files that need no decoder are read as they are now, with no helper and nothing kept.
#[test]
fn plain_text_is_read_in_place() {
    let dir = testkit::TempDir::new();
    let s = session(&dir, None);
    let (text, page) = (dir.join("a.txt"), dir.join("a.html"));
    std::fs::write(&page, "<p>Fish &amp; chips</p>").unwrap();
    for now in ["one", "two"] {
        std::fs::write(&text, now).unwrap();
        assert_eq!(read(&s, &text, 3, 5).unwrap(), now);
        assert_eq!(read(&s, &page, 23, 5).unwrap(), "Fish & chips\n");
    }
    // Longer than a document's text may be.
    let long = "a line of a log\n".repeat((20 << 20) / 16);
    std::fs::write(&text, &long).unwrap();
    assert!(read(&s, &text, 3, 5).unwrap() == long);
    // A pipe would keep its reader waiting for good.
    #[cfg(unix)]
    {
        let pipe = dir.join("pipe.txt");
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        let refused = read(&s, &pipe, 1, 1);
        assert!(matches!(refused, Err(Unread::Refused(Refusal::Broken(_)))));
    }
    assert_eq!((s.pool().helpers_started(), s.texts_kept()), (0, 0));
}

/// Opening a link may wait on a share that is gone, and markup that grew is read as a whole:
/// a helper can be ended, and has a limit to its memory.
#[test]
fn a_helper_reads_what_may_not_be_a_small_local_file() {
    let dir = testkit::TempDir::new();
    let s = session(&dir, None);
    let page = dir.join("a.html");
    std::fs::write(&page, "<p>word</p>".repeat(500_000)).unwrap();
    let text = read(&s, &page, 11, 5).unwrap();
    assert_eq!(text.len(), 5 * 500_000);
    assert_eq!((s.pool().helpers_started(), s.texts_kept()), (1, 1));
    #[cfg(unix)]
    {
        let (file, link) = (dir.join("b"), dir.join("b.txt"));
        std::os::unix::fs::symlink(&file, &link).unwrap();
        // The link stays as it is when the file it leads to changes, so its text is not kept.
        for now in ["one", "two"] {
            std::fs::write(&file, now).unwrap();
            assert_eq!(read(&s, &link, 1, 5).unwrap(), now);
        }
        assert_eq!(s.texts_kept(), 1);
    }
}

/// Reading ends with the piece that is enough, or once nobody wants the text.
#[test]
fn plain_text_is_read_no_further_than_wanted() {
    let dir = testkit::TempDir::new();
    let s = session(&dir, None);
    let path = dir.join("a.log");
    std::fs::write(&path, vec![b'x'; 8 << 20]).unwrap();
    let file = Asked {
        path: &path,
        size: 8 << 20,
        modified: 1,
        server: None,
    };
    let mut pieces = 0;
    let mut one = |_: &str| {
        pieces += 1;
        false
    };
    assert_eq!(s.read(file, &|| false, &mut one), Ok(()));
    assert_eq!(pieces, 1);
    let asked = std::cell::Cell::new(0);
    let third = || {
        asked.set(asked.get() + 1);
        asked.get() == 3
    };
    let mut got = 0;
    let mut all = |_: &str| {
        got += 1;
        true
    };
    assert_eq!(s.read(file, &third, &mut all), Err(Unread::Stopped));
    assert_eq!(got, 2);
}

#[test]
fn a_text_read_once_comes_from_the_store() {
    let dir = testkit::TempDir::new();
    let file = dir.join("a.txt");
    std::fs::write(&file, "the budget for 2027").unwrap();
    let s = session(&dir, None);
    assert_eq!(
        read_from(&s, &file, 19, 5, true).unwrap(),
        "the budget for 2027"
    );
    assert_eq!(s.pool().helpers_started(), 1);
    assert_eq!(s.texts_kept(), 1);
    // Gone from disk, the text still comes back as it was read: no helper asked.
    std::fs::remove_file(&file).unwrap();
    assert_eq!(
        read_from(&s, &file, 19, 5, true).unwrap(),
        "the budget for 2027"
    );
    // Another size or time is another file.
    assert!(matches!(
        read_from(&s, &file, 20, 5, true),
        Err(Unread::Refused(Refusal::Io(_)))
    ));
    drop(s);
    assert!(
        !dir.join("texts").exists(),
        "the store goes with the session"
    );
}

#[test]
fn refusals_are_kept_but_not_failures_to_open() {
    let dir = testkit::TempDir::new();
    let bin = dir.join("b.txt");
    std::fs::write(&bin, b"\0\0\0binary\0").unwrap();
    let s = session(&dir, None);
    assert_eq!(read(&s, &bin, 11, 1), Err(Unread::Refused(Refusal::Binary)));
    std::fs::write(&bin, "now text").unwrap();
    assert_eq!(
        read(&s, &bin, 11, 1),
        Err(Unread::Refused(Refusal::Binary)),
        "kept"
    );
    let missing = dir.join("missing.txt");
    assert!(matches!(
        read(&s, &missing, 1, 1),
        Err(Unread::Refused(Refusal::Io(_)))
    ));
    std::fs::write(&missing, "here now").unwrap();
    assert_eq!(read(&s, &missing, 1, 1).unwrap(), "here now");
}

#[test]
fn a_file_on_a_share_that_timed_out_is_not_read_again_this_session() {
    let dir = testkit::TempDir::new();
    let file = dir.join("a.txt");
    std::fs::write(&file, "x").unwrap();
    let mut c = Config::new(PathBuf::from(TOOL));
    c.prefix = vec!["fake".into(), "hang".into()];
    c.timeout = Duration::from_millis(300);
    c.helpers = 1;
    let s = Session::new(
        Pool::new(c),
        SkipList::in_memory(),
        Some(&dir.join("texts")),
    );
    assert_eq!(read_from(&s, &file, 1, 1, true), Err(Unread::TimedOut));
    assert_eq!(
        read_from(&s, &file, 1, 1, true),
        Err(Unread::Skipped(Why::TimedOut))
    );
    assert_eq!(s.pool().helpers_started(), 1, "not tried again");
}

/// A server that went away is to blame for its files, also for those it had opened: all are
/// asked for again.
#[test]
fn files_of_a_server_that_went_away_are_not_given_up() {
    let dir = testkit::TempDir::new();
    // Each helper opens one file, and gets no answer from then on.
    let mut c = Config::new(PathBuf::from(TOOL));
    c.prefix = vec!["fake".into(), "leave".into()];
    c.timeout = Duration::from_millis(400);
    let s = Session::new(Pool::new(c), SkipList::in_memory(), None);
    // Four at once: with the second four, enough did not open to tell that the server is gone.
    let files = (0..2 * SHARE_AT_LEAST).map(|i| dir.join(format!("{i}.txt")));
    let files: Vec<PathBuf> = files.collect();
    for f in &files {
        std::fs::write(f, "x").unwrap();
    }
    let read_all = || -> Vec<_> {
        std::thread::scope(|scope| {
            let mut all = Vec::new();
            for f in &files {
                all.push(scope.spawn(|| read_from(&s, f, 1, 1, true)));
            }
            all.into_iter().map(|t| t.join().unwrap()).collect()
        })
    };
    let timed_out = vec![Err(Unread::TimedOut); files.len()];
    assert_eq!(read_all(), timed_out);
    assert!(s.pool().helpers_started() >= 2);
    assert_eq!(read_all(), timed_out, "and not skipped");
}

#[test]
fn past_its_budget_the_store_keeps_no_more() {
    let dir = testkit::TempDir::new();
    let s = session(&dir, Some(1));
    // The first block is sealed to disk only once it fills; one big text does that.
    let big: String = (0..300_000).map(|i| format!("{i} ")).collect();
    let files: Vec<PathBuf> = (0..3)
        .map(|i| {
            let f = dir.join(format!("{i}.txt"));
            std::fs::write(&f, &big).unwrap();
            f
        })
        .collect();
    let first: Vec<String> = files
        .iter()
        .map(|f| read_from(&s, f, 1, 1, true).unwrap())
        .collect();
    assert!(s.texts_kept() < files.len(), "{}", s.texts_kept());
    // Kept or read again, each text is the same.
    for (f, t) in files.iter().zip(&first) {
        assert_eq!(&read_from(&s, f, 1, 1, true).unwrap(), t);
    }
}

/// A file saved again and again while the app runs is kept once, as it is now.
#[test]
fn a_file_that_changes_is_kept_once() {
    let dir = testkit::TempDir::new();
    let file = dir.join("log.txt");
    let s = session(&dir, None);
    for i in 1..=10 {
        std::fs::write(&file, format!("version {i}")).unwrap();
        assert_eq!(
            read_from(&s, &file, 9, i, true).unwrap(),
            format!("version {i}")
        );
    }
    assert_eq!(s.texts_kept(), 1);
}

/// What an index is told of a file is so for as long as the file is as it was.
#[test]
fn an_index_learns_only_what_stays_so() {
    learns_only_what_stays_so(None);
}

#[test]
fn an_index_learns_only_what_stays_so_on_a_share() {
    learns_only_what_stays_so(Some("nas"));
}

fn learns_only_what_stays_so(server: Option<&str>) {
    use Learned::*;
    let dir = testkit::TempDir::new();
    let s = session(&dir, None).learning_behind();
    let index = Index::open(&dir.join("index")).unwrap();
    let unix = |t: std::time::SystemTime| ingest::seconds(Ok(t));
    let write = |name: &str, bytes: &[u8], ago: u64| {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        let at = std::time::SystemTime::now() - Duration::from_secs(ago);
        file.set_modified(at).unwrap();
        (path, bytes.len() as u64, unix(at))
    };
    let learn_in = |(path, size, modified): &(PathBuf, u64, i64), words: &mut _, stop: bool| {
        let file = Asked {
            path,
            size: *size,
            modified: *modified,
            server,
        };
        s.learn(&index, file, words, &|| stop).unwrap()
    };
    let learn = |file: &_, stop| learn_in(file, &mut Words::default(), stop);
    let text = write("a.txt", b"some words", 60);
    let binary = write("b.txt", &[0, 1, 0, 2, 0], 60);
    let big = write("c.txt", &b"word ".repeat(5 << 20), 60);
    let page = write("d.docx", b"not a document", 60);
    let numbers: String = (0..2_000_000).map(|n| format!("{n} ")).collect();
    let numbers = write("n.csv", numbers.as_bytes(), 60);
    let mut words = Words::default();
    assert_eq!(learn_in(&numbers, &mut words, false), Kept);
    assert!(words.bytes() < 17 << 20, "{}", words.bytes());
    assert_eq!(learn(&text, true), Later, "stopped");
    for f in [&text, &binary, &big, &page] {
        assert_eq!(learn(f, false), Kept, "{f:?}");
    }
    // It may change again within the second, unseen.
    assert_eq!(learn(&write("e.txt", b"words", 0), false), Later);
    // Not as the index of names has it, or not there.
    let (path, size, modified) = text.clone();
    assert_eq!(learn(&(path.clone(), size + 1, modified), false), Later);
    assert_eq!(learn(&(path.clone(), size, modified - 1), false), Later);
    assert_eq!(learn(&(dir.join("f.txt"), size, modified), false), Later);
    let told = |(path, size, modified): &(PathBuf, u64, i64)| {
        index.flush().unwrap();
        let answer = index.find(&["word".into()], 1, &|| false).unwrap();
        answer.of(Id::of(path, *size, *modified))
    };
    use Told::*;
    assert_eq!(
        [&text, &binary, &big, &page, &numbers].map(told),
        [Holds, Unread, Unknown, Unread, Unknown]
    );
    assert_eq!(
        s.pool().helpers_started(),
        0,
        "a search's own are left alone"
    );
    #[cfg(unix)]
    {
        let link = dir.join("link.txt");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let past = libc::timespec {
            tv_sec: 1_000_000,
            tv_nsec: 0,
        };
        let name = std::ffi::CString::new(link.as_os_str().as_encoded_bytes()).unwrap();
        let times = [past, past];
        // SAFETY: the name ends in a zero byte, and there are two times.
        let set = unsafe {
            libc::utimensat(
                libc::AT_FDCWD,
                name.as_ptr(),
                times.as_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        assert_eq!(set, 0);
        let len = std::fs::symlink_metadata(&link).unwrap().len();
        let link = (link, len, 1_000_000);
        assert_eq!(learn(&link, false), Kept);
        assert_eq!(told(&link), Unknown, "what it leads to may change");
    }
}
