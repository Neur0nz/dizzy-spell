//! The helper process: reads file paths on stdin, writes each file's text on stdout.
//!
//! The app starts copies of its own executable as helpers ([`crate::pool::Pool`]); the first
//! thing its `main` does is [`serve_if_asked`], which serves and exits when the process was
//! started as a helper and returns at once otherwise.
//!
//! A helper reads one file at a time, or several ([`Setup::at_once`]), each on a thread of its
//! own that takes the next request, and answers in the order it is done with them.
//!
//! Frames, little-endian. A request is a number (u32) for its answer to bear, the path's length
//! (u32) and its bytes in the platform's own form (UTF-16 code units on Windows, bytes
//! elsewhere), then whether the file failed before (u8) and which version of it (size u64,
//! modified u128), which is not read again. The helper exits at the end of its input.
//!
//! An answer is the request's number (u32), a tag (u8), the helper's peak memory (u64) as of its
//! last look, which may be 31 files ago, and a payload's length (u32) and bytes: the text in
//! UTF-8 for tags 0 (whole) and 1 (cut short), or 11 and 12 where pages that are pictures were not
//! read; otherwise the refusal ([`Refusal`]) and its
//! detail. Before it, once the file is open, comes a frame that says what it is ([`Opened`]):
//! only the helper asks the file system about a file, as on a share that is gone the answer may
//! never come. Then, for a file read in several pieces, one for each but the last (tag 9): the
//! app gives up on a file when nothing comes of it, not when it is big and the network slow.

use std::ffi::OsString;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use oskit::path;

use crate::skip::Version;
use crate::{Kind, Limits, Open, Refusal, Scans, Text};

/// The first argument that makes a process a helper.
pub const ARG: &str = "--content-worker";

/// How a helper is set up, passed on its command line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Setup {
    pub limits: Limits,
    /// The most memory the helper may hold, in bytes; 0 for no limit.
    pub memory: u64,
    /// Read ahead, for nobody who waits: below normal priority, and a link, or a file whose
    /// bytes its server would fetch first, is opened and not read.
    pub background: bool,
    /// How many files to read at once.
    pub at_once: usize,
}

impl Setup {
    pub fn args(&self) -> Vec<String> {
        vec![
            ARG.to_string(),
            self.limits.max_file.to_string(),
            self.limits.max_inflate.to_string(),
            self.limits.max_text.to_string(),
            self.memory.to_string(),
            (self.background as u8).to_string(),
            self.at_once.to_string(),
        ]
    }

    fn parse(args: &[OsString]) -> Option<Setup> {
        let n = |i: usize| -> Option<u64> { args.get(i)?.to_str()?.parse().ok() };
        Some(Setup {
            limits: Limits {
                max_file: n(0)?,
                max_inflate: n(1)?,
                max_text: n(2)? as usize,
            },
            memory: n(3)?,
            background: n(4)? != 0,
            at_once: n(5)? as usize,
        })
    }
}

/// Serves as a helper and exits if this process was started as one; returns otherwise. Call it
/// first in `main`.
pub fn serve_if_asked() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.first().map(|a| a.as_os_str()) != Some(ARG.as_ref()) {
        return;
    }
    let setup = start(&args);
    let served = pipes().and_then(|(input, output)| serve(input, output, &setup, &|_, _| (), None));
    std::process::exit(served.is_err() as i32);
}

/// This process's input and output as a helper, without the standard library's buffers: those of stdout
/// would cut each answer in two at its last line's end, and wake the app for each.
pub fn pipes() -> io::Result<(File, File)> {
    #[cfg(unix)]
    use std::os::fd::AsFd;
    #[cfg(windows)]
    use std::os::windows::io::AsHandle;
    let (input, output) = (io::stdin(), io::stdout());
    #[cfg(unix)]
    let (input, output) = (input.as_fd(), output.as_fd());
    #[cfg(windows)]
    let (input, output) = (input.as_handle(), output.as_handle());
    Ok((
        input.try_clone_to_owned()?.into(),
        output.try_clone_to_owned()?.into(),
    ))
}

/// Sets up this process as a helper from its arguments (the first being [`ARG`]): its limits
/// and the watch on its parent. Exits on arguments it cannot read.
pub fn start(args: &[OsString]) -> Setup {
    let Some(setup) = args.get(1..).and_then(Setup::parse) else {
        eprintln!("{ARG}: bad arguments");
        std::process::exit(2);
    };
    crate::sys::limit_self(setup.memory);
    watch_parent();
    setup
}

/// Exits when the parent goes away. On Windows the parent's job object does this (and a
/// closed stdin does it on every system for a helper that is waiting); on Unix a helper busy
/// in a decoder checks once a second that its parent is still the one that started it.
fn watch_parent() {
    #[cfg(unix)]
    {
        let parent = std::os::unix::process::parent_id();
        oskit::spawn("parent", move || loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            if std::os::unix::process::parent_id() != parent {
                std::process::exit(3);
            }
        });
    }
}

/// Files between two looks at the helper's peak memory.
const PEAK_EVERY: u32 = 32;

/// The stack of a thread that reads files, as deep as the first thread's on Linux.
const STACK: usize = 8 << 20;

/// What a helper is to do between opening a file and reading it: nothing, but for the helpers
/// of tests, which fail there as a decoder does. It gets what to call when a piece of the file
/// has come.
pub type Before<'a> = &'a (dyn Fn(&Path, &dyn Fn()) + Sync);

/// The helper's work: one answer per request, until the end of the input. `scans` reads the pages of
/// PDFs that are pictures; without it they are only noted.
pub fn serve(
    input: impl Read + Send,
    output: impl Write + Send,
    setup: &Setup,
    before: Before,
    scans: Option<Scans>,
) -> io::Result<()> {
    let input = Mutex::new(BufReader::new(input));
    let output = Mutex::new(BufWriter::new(output));
    let read_files = || read_files(&input, &output, setup, before, scans);
    thread::scope(|s| {
        for _ in 1..setup.at_once {
            thread::Builder::new()
                .stack_size(STACK)
                .spawn_scoped(s, || {
                    // As a panic of the first thread ends the helper, for the app to see.
                    if catch_unwind(AssertUnwindSafe(read_files)).is_err() {
                        std::process::abort();
                    }
                })?;
        }
        read_files()
    })
}

/// One thread's work: takes the next request, and answers it.
fn read_files(
    input: &Mutex<impl Read>,
    output: &Mutex<impl Write>,
    setup: &Setup,
    before: Before,
    scans: Option<Scans>,
) -> io::Result<()> {
    if setup.background {
        // As a walk of a hard drive, whatever the disk: nobody waits for this. In the thread, not
        // for the process: Windows holds a process in background mode to 32 MB of memory at
        // hand, and a big document would be read back from disk over and over.
        ingest::lower_this_thread(true);
    }
    let mut peak = 0;
    for n in 0.. {
        let Some(request) = read_request(&mut *input.lock().unwrap())? else {
            break;
        };
        let r = match Kind::of(&request.path) {
            None => Err(Refusal::Unsupported),
            Some(kind) => match request.open(output, setup.background)? {
                Ok(Some(open)) => {
                    let piece = || {
                        // The app may be gone: then the next answer tells.
                        let output = &mut *output.lock().unwrap();
                        let _ = write_frame(output, request.number, READ, 0, &[]);
                    };
                    before(&request.path, &piece);
                    crate::extract_open(kind, open, &setup.limits, &piece, scans)
                }
                Ok(None) => Ok(Text::default()),
                Err(r) => Err(r),
            },
        };
        // Not after each file: Linux writes /proc/self/status anew each time, which took 3.5%
        // of the helpers' time on small PDFs (2026-12-23). `getrusage` would be quicker, but
        // counts the app's memory too: a helper shares it until its own program starts.
        if n % PEAK_EVERY == 0 {
            peak = crate::sys::peak_memory();
        }
        write_response(&mut *output.lock().unwrap(), request.number, &r, peak)?;
    }
    Ok(())
}

/// A file as a helper found it when it opened it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Opened {
    pub version: Version,
    /// Its path is a link, whose own size and time say nothing of the file's.
    pub link: bool,
    /// Its bytes are elsewhere, and are fetched once it is read.
    pub elsewhere: bool,
    /// How long that took: what the server of a network share takes to answer.
    pub took: Duration,
}

impl Opened {
    const TAG: u8 = 8;
    const LEN: usize = VERSION + 2 + 4;

    fn to_bytes(self) -> [u8; Opened::LEN] {
        let mut b = [0; Opened::LEN];
        b[..VERSION].copy_from_slice(&version_bytes(self.version));
        b[VERSION] = self.link as u8;
        b[VERSION + 1] = self.elsewhere as u8;
        let took = u32::try_from(self.took.as_micros()).unwrap_or(u32::MAX);
        b[VERSION + 2..].copy_from_slice(&took.to_le_bytes());
        b
    }

    fn from_bytes(b: &[u8; Opened::LEN]) -> Opened {
        let took = u32::from_le_bytes(b[VERSION + 2..].try_into().unwrap());
        Opened {
            version: version_from(b[..VERSION].try_into().unwrap()),
            link: b[VERSION] != 0,
            elsewhere: b[VERSION + 1] != 0,
            took: Duration::from_micros(took.into()),
        }
    }
}

/// The tag of a frame that says a piece of the file has come, and more is to.
const READ: u8 = 9;

/// The bytes of a [`Version`].
const VERSION: usize = 24;

fn version_bytes(v: Version) -> [u8; VERSION] {
    let mut b = [0; VERSION];
    b[..8].copy_from_slice(&v.size.to_le_bytes());
    b[8..].copy_from_slice(&v.modified.to_le_bytes());
    b
}

fn version_from(b: &[u8; VERSION]) -> Version {
    Version {
        size: u64::from_le_bytes(b[..8].try_into().unwrap()),
        modified: u128::from_le_bytes(b[8..].try_into().unwrap()),
    }
}

/// What a helper is asked for.
#[derive(Debug, PartialEq, Eq)]
pub struct Request {
    number: u32,
    path: PathBuf,
    /// The version of the file that a helper hung or crashed on.
    failed: Option<Version>,
}

impl Request {
    /// Opens the file and says so on `output`; `None` for the version that failed before, and
    /// for what is not read `ahead`.
    fn open(
        &self,
        output: &Mutex<impl Write>,
        ahead: bool,
    ) -> io::Result<Result<Option<Open>, Refusal>> {
        let began = Instant::now();
        let open = match crate::open(&self.path) {
            Ok(open) => open,
            Err(r) => return Ok(Err(r)),
        };
        let opened = Opened {
            version: Version::of(&open.meta),
            link: open.link,
            elsewhere: crate::sys::is_elsewhere(&open.meta),
            took: began.elapsed(),
        };
        // Now, and not with the answer: there may be none.
        let output = &mut *output.lock().unwrap();
        write_frame(output, self.number, Opened::TAG, 0, &opened.to_bytes())?;
        let left = ahead && (opened.link || opened.elsewhere);
        let read = !left && self.failed != Some(opened.version);
        Ok(Ok(read.then_some(open)))
    }
}

/// Asks a helper for a file's text, unless it still is the version that `failed`.
pub(crate) fn write_request(
    w: &mut impl Write,
    number: u32,
    path: &Path,
    failed: Option<Version>,
) -> io::Result<()> {
    let b = path::to_bytes(path);
    let len = u32::try_from(b.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
    // In one write: the pipe is not buffered, and two would wake the helper twice.
    let version = failed.map_or([0; VERSION], version_bytes);
    let frame = [
        &number.to_le_bytes(),
        &len.to_le_bytes(),
        &*b,
        &[failed.is_some() as u8],
        &version,
    ];
    w.write_all(&frame.concat())
}

/// The next request; `None` at the end of the input.
pub fn read_request(r: &mut impl Read) -> io::Result<Option<Request>> {
    let mut number = [0; 4];
    match r.read_exact(&mut number) {
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        r => r?,
    }
    let mut len = [0; 4];
    r.read_exact(&mut len)?;
    let mut b = vec![0; u32::from_le_bytes(len) as usize];
    r.read_exact(&mut b)?;
    let path = path::from_bytes(&b).ok_or(io::ErrorKind::InvalidData)?;
    let (mut is_some, mut version) = ([0], [0; VERSION]);
    r.read_exact(&mut is_some)?;
    r.read_exact(&mut version)?;
    Ok(Some(Request {
        number: u32::from_le_bytes(number),
        path,
        failed: (is_some != [0]).then(|| version_from(&version)),
    }))
}

/// What a helper says of a file it was asked for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Said {
    Opened(Opened),
    /// More of it came.
    Read,
    /// The last it says of it.
    Done(Response),
}

/// What a helper sent back for one file.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Response {
    pub result: Result<Text, Refusal>,
    pub peak_memory: u64,
}

fn write_response(
    w: &mut impl Write,
    number: u32,
    r: &Result<Text, Refusal>,
    peak: u64,
) -> io::Result<()> {
    let too_big;
    let (tag, payload): (u8, &[u8]) = match r {
        Ok(t) => (t.cut as u8 + 11 * t.scans as u8, t.text.as_bytes()),
        Err(Refusal::Unsupported) => (2, &[]),
        Err(Refusal::TooBig(n)) => {
            too_big = n.to_le_bytes();
            (3, &too_big)
        }
        Err(Refusal::Binary) => (4, &[]),
        Err(Refusal::Encrypted) => (5, &[]),
        Err(Refusal::Broken(why)) => (6, why.as_bytes()),
        Err(Refusal::Io(why)) => (7, why.as_bytes()),
        Err(Refusal::Away(why)) => (10, why.as_bytes()),
    };
    write_frame(w, number, tag, peak, payload)
}

fn write_frame(
    w: &mut impl Write,
    number: u32,
    tag: u8,
    peak: u64,
    payload: &[u8],
) -> io::Result<()> {
    w.write_all(&number.to_le_bytes())?;
    w.write_all(&[tag])?;
    w.write_all(&peak.to_le_bytes())?;
    w.write_all(&(payload.len() as u32).to_le_bytes())?;
    w.write_all(payload)?;
    w.flush()
}

/// The longest payload a helper sends: text is cut at [`Limits::max_text`], well under this.
const MAX_PAYLOAD: u64 = 1 << 30;

/// The next frame, and the number of the request it is about; an error when the helper's output
/// ends or is malformed: the helper died.
pub(crate) fn read_answer(r: &mut impl Read) -> io::Result<(u32, Said)> {
    let mut head = [0; 17];
    r.read_exact(&mut head)?;
    let number = u32::from_le_bytes(head[..4].try_into().unwrap());
    let tag = head[4];
    let peak_memory = u64::from_le_bytes(head[5..13].try_into().unwrap());
    let len = u32::from_le_bytes(head[13..].try_into().unwrap()) as u64;
    if tag == Opened::TAG && len == Opened::LEN as u64 {
        let mut b = [0; Opened::LEN];
        r.read_exact(&mut b)?;
        return Ok((number, Said::Opened(Opened::from_bytes(&b))));
    }
    if tag == READ && len == 0 {
        return Ok((number, Said::Read));
    }
    // A helper whose output is not frames is broken: say so now rather than wait for bytes
    // that a garbled length asks for.
    if !matches!(tag, 0..=7 | 10..=12) || len > MAX_PAYLOAD {
        return Err(io::ErrorKind::InvalidData.into());
    }
    // Room for a text of the usual size at once; a length far past any text is not believed.
    let mut payload = Vec::with_capacity(len.min(1 << 20) as usize);
    r.take(len).read_to_end(&mut payload)?;
    if payload.len() as u64 != len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let text = |p: Vec<u8>| {
        String::from_utf8(p).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    };
    let result = match tag {
        0 | 1 | 11 | 12 => Ok(Text {
            text: text(payload)?,
            cut: matches!(tag, 1 | 12),
            scans: tag >= 11,
        }),
        2 => Err(Refusal::Unsupported),
        3 => Err(Refusal::TooBig(u64::from_le_bytes(
            payload
                .try_into()
                .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?,
        ))),
        4 => Err(Refusal::Binary),
        5 => Err(Refusal::Encrypted),
        6 => Err(Refusal::Broken(text(payload)?)),
        7 => Err(Refusal::Io(text(payload)?)),
        10 => Err(Refusal::Away(text(payload)?)),
        _ => return Err(io::ErrorKind::InvalidData.into()),
    };
    let response = Response {
        result,
        peak_memory,
    };
    Ok((number, Said::Done(response)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_round_trips_through_arguments() {
        let s = Setup {
            limits: Limits {
                max_file: 1,
                max_inflate: 2,
                max_text: 3,
            },
            memory: 4 << 30,
            background: true,
            at_once: 5,
        };
        let args: Vec<OsString> = s.args().into_iter().map(OsString::from).collect();
        assert_eq!(args[0], ARG);
        assert_eq!(Setup::parse(&args[1..]), Some(s));
        assert_eq!(Setup::parse(&args[1..3]), None);
    }

    #[test]
    fn every_result_round_trips_through_a_frame() {
        let all = [
            Ok(Text {
                text: "שלום\nworld".into(),
                cut: false,
                scans: true,
            }),
            Ok(Text {
                text: String::new(),
                cut: true,
                scans: false,
            }),
            Ok(Text {
                text: String::new(),
                cut: true,
                scans: true,
            }),
            Err(Refusal::Unsupported),
            Err(Refusal::TooBig(300 << 20)),
            Err(Refusal::Binary),
            Err(Refusal::Encrypted),
            Err(Refusal::Broken("bad xref".into())),
            Err(Refusal::Io("denied".into())),
            Err(Refusal::Away("host is down".into())),
        ];
        for r in all {
            let mut buf = Vec::new();
            write_response(&mut buf, 7, &r, 12345).unwrap();
            let done = Said::Done(Response {
                result: r,
                peak_memory: 12345,
            });
            assert_eq!(read_answer(&mut &buf[..]).unwrap(), (7, done));
        }
    }

    fn read_error(frame: &[u8]) -> io::ErrorKind {
        read_answer(&mut &*frame).unwrap_err().kind()
    }

    #[test]
    fn a_frame_with_a_bad_tag_or_length_fails_at_once() {
        let mut bad_tag = vec![0, 0, 0, 0, 13];
        bad_tag.extend([0; 12]);
        assert_eq!(read_error(&bad_tag), io::ErrorKind::InvalidData);
        let mut huge = vec![0; 13];
        huge.extend(u32::MAX.to_le_bytes());
        assert_eq!(read_error(&huge), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_short_frame_means_the_helper_died() {
        let mut buf = Vec::new();
        write_response(
            &mut buf,
            0,
            &Ok(Text {
                text: "abc".into(),
                cut: false,
                scans: false,
            }),
            0,
        )
        .unwrap();
        buf.pop();
        assert_eq!(read_error(&buf), io::ErrorKind::UnexpectedEof);
    }

    fn setup(at_once: usize) -> Setup {
        Setup {
            limits: Limits::default(),
            memory: 0,
            background: false,
            at_once,
        }
    }

    /// What a helper says when asked for all of `files` before it answers any.
    fn answers(files: &[(&Path, Option<Version>)], at_once: usize) -> Vec<(u32, Said)> {
        let (mut input, mut output) = (Vec::new(), Vec::new());
        for (number, (path, failed)) in files.iter().enumerate() {
            write_request(&mut input, number as u32, path, *failed).unwrap();
        }
        serve(&input[..], &mut output, &setup(at_once), &|_, _| (), None).unwrap();
        let mut r = &output[..];
        std::iter::from_fn(|| (!r.is_empty()).then(|| read_answer(&mut r).unwrap())).collect()
    }

    #[test]
    fn a_helper_answers_each_request_in_order_until_its_input_ends() {
        let dir = testkit::TempDir::new();
        let a = dir.join("a.txt");
        std::fs::write(&a, "first file").unwrap();
        let version = Version::of(&std::fs::metadata(&a).unwrap());
        let older = Version { size: 1, ..version };
        let (missing, photo) = (dir.join("missing.txt"), dir.join("photo.jpg"));
        let files = [
            (&*a, None),
            (&*a, Some(older)),
            (&*a, Some(version)),
            (&*missing, None),
            (&*photo, None),
            (Path::new(""), None),
        ];
        let said = answers(&files, 1);
        // Files opened before their answers, and the answers' texts.
        let mut got = said.iter().map(|(number, said)| match said {
            Said::Opened(o) => {
                assert_eq!((o.version, o.link), (version, false));
                (*number, None)
            }
            Said::Read => panic!("read in one piece"),
            Said::Done(r) => (*number, Some(r.result.clone().map(|t| t.text))),
        });
        // The last version is not read: it failed as it is.
        for (number, text) in [(0, "first file"), (1, "first file"), (2, "")] {
            assert_eq!(got.next(), Some((number, None)));
            assert_eq!(got.next(), Some((number, Some(Ok(text.into())))));
        }
        let (number, gone) = got.next().unwrap();
        assert!(number == 3 && matches!(gone, Some(Err(Refusal::Io(_)))));
        for number in [4, 5] {
            let refused = Some(Err(Refusal::Unsupported));
            assert_eq!(got.next(), Some((number, refused)));
        }
        assert_eq!(got.next(), None);
    }

    #[test]
    fn a_helper_with_several_threads_answers_each_request_once() {
        let dir = testkit::TempDir::new();
        let files: Vec<PathBuf> = (0..200)
            .map(|i| {
                let path = dir.join(format!("{i}.txt"));
                std::fs::write(&path, format!("{i} ").repeat(i * 10)).unwrap();
                path
            })
            .collect();
        // One that is read in three pieces.
        std::fs::write(&files[7], "7 ".repeat(300_000)).unwrap();
        let (mut pieces, text) = (0, |i: usize| match i {
            7 => "7 ".repeat(300_000),
            i => format!("{i} ").repeat(i * 10),
        });
        let asked: Vec<_> = files.iter().map(|p| (&**p, None)).collect();
        let mut opened = vec![false; files.len()];
        let mut read = vec![false; files.len()];
        for (number, said) in answers(&asked, 7) {
            let i = number as usize;
            match said {
                Said::Opened(_) => assert!(!std::mem::replace(&mut opened[i], true)),
                Said::Read => {
                    assert!(i == 7 && opened[i] && !read[i]);
                    pieces += 1;
                }
                Said::Done(r) => {
                    assert_eq!(r.result.unwrap().text, text(i));
                    assert!(opened[i] && !std::mem::replace(&mut read[i], true));
                }
            }
        }
        assert!(read.iter().all(|r| *r));
        assert_eq!(pieces, 2);
    }
}
