//! Helper processes that read files' text, so that a file that hangs a decoder, exhausts its
//! memory or crashes it costs one helper and not the app.
//!
//! Each helper is a copy of the app's executable started with [`worker::ARG`]. It reads one
//! file at a time; the pool gives it [`Config::timeout`] for each piece of the file, and to find
//! its text, and kills it past that. Its memory is capped ([`worker::Setup::memory`]: a job
//! object on Windows, which also kills the helper if the app dies, and the address-space limit
//! on Linux). A helper that dies or is killed is replaced on the next request. Helpers are kept
//! between files: starting one costs a process launch, and a helper that has read one PDF has
//! its fonts and code warm. Once no file was read for [`Config::keep`], they end: four idle
//! helpers held about 9 MB for as long as the app ran.
//!
//! Files on network shares have a helper of their own, which reads up to [`SHARE_AT_ONCE`] of
//! them at once: the time goes into waiting for the server, and a process each would hold
//! memory only to wait. How many it is given is found per server, by how fast it opens files
//! ([`Flight`]), and all of them together are [`SHARE_BYTES`] at most. When one takes too long,
//! or nobody wants it any more, or all are stuck, the next files go to a new helper, and the old
//! one is killed once the others it reads are done. When it dies, which file it died of is not
//! known: each is read again on its own.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use ingest::Flight;

use crate::skip::{SkipList, Version, Why};
use crate::worker::{self, Opened, Response, Said, Setup};
use crate::{Kind, Limits, Refusal, Text};

#[derive(Clone, Debug)]
pub struct Config {
    /// The executable to start as a helper: the app's own (`std::env::current_exe()`), whose
    /// `main` calls [`worker::serve_if_asked`] first.
    pub program: PathBuf,
    /// Arguments before the helper's own (tests use them to start misbehaving helpers).
    pub prefix: Vec<OsString>,
    pub setup: Setup,
    /// The most helpers running at once, but for the one that reads files on shares.
    pub helpers: usize,
    /// How long a file may take to open, each piece of it to be read, and then its text to be
    /// found. So a big file on a slow network is not cut off for the network's sake.
    pub timeout: Duration,
    /// How long helpers with nothing to read are kept.
    pub keep: Duration,
    /// Nobody waits for its turn behind a file: once open, one on a share gets the longer time of
    /// a background pool too.
    pub alone: bool,
}

/// The most files on network shares read at once. With 32, a server 2 ms away gave 7,400
/// documents in 2.2 s over a gigabit network that carries their 210 MB in 1.7 s; 16 took
/// 3.6 s, and two 28 s (simulated, 2026-12-23).
pub const SHARE_AT_ONCE: usize = 32;

/// How many are read at once however slow the server is to open them: it takes round trips to
/// read a file, so that four of them have about one request each at the server. When none of
/// them opens, that is enough to tell that the server is gone ([`Flight::timed_out`]).
pub const SHARE_AT_LEAST: usize = 4;

/// The most bytes of files on shares that are read at once, as the one helper holds them all. A
/// bigger file is read alone, in a helper of its own.
pub const SHARE_BYTES: u64 = 64 << 20;

/// What of an Office file is counted for that: only its text is read, not its pictures.
const OFFICE_BYTES: u64 = 1 << 20;

/// A file on a network share, for [`Pool::read`].
#[derive(Clone, Copy)]
pub struct Share<'a> {
    /// How many files to read from its server at once.
    pub flight: &'a Flight,
    /// The file's size, as far as known.
    pub size: u64,
}

impl Config {
    pub fn new(program: PathBuf) -> Config {
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        Config {
            program,
            prefix: Vec::new(),
            // 1 GiB holds the biggest file read (256 MiB) and the decoder's work on it.
            setup: Setup {
                limits: Limits::default(),
                memory: 1 << 30,
                background: false,
                at_once: 1,
            },
            helpers: cores.clamp(1, 4),
            // The slowest of 2,500 test PDFs took 0.27 s; MuPDF's slowest, 3.1 s.
            timeout: Duration::from_secs(15),
            // Longer than a person takes to change the words of a search.
            keep: Duration::from_secs(60),
            alone: false,
        }
    }
}

/// What became of one file.
pub type Outcome = Result<Text, Unread>;

/// Why a file gave no text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unread {
    Refused(Refusal),
    /// Took longer than [`Config::timeout`]; its helper was killed.
    TimedOut,
    /// Its helper died while reading it (out of memory, a crash in a decoder).
    Crashed(String),
    /// Skipped because it timed out or crashed before and has not changed since.
    Skipped(Why),
    /// Nobody wanted it any more (the caller's `stop`); says nothing about the file.
    Stopped,
    /// No helper could be started; says nothing about the file.
    Unavailable(String),
}

/// How often a request that waits asks whether it is still wanted.
const ASK_STOP: Duration = Duration::from_millis(50);
/// Two looks further apart than this had the computer asleep between them.
const ASLEEP: Duration = Duration::from_secs(5);
/// How many times the time a helper of a background pool has for a file.
const BEHIND: u32 = 8;
/// How long a helper may go on with a file nobody wants any more before it is killed: most
/// files end sooner, and a helper kept is a process launch saved.
const STOP_GRACE: Duration = Duration::from_millis(500);

pub struct Pool {
    cfg: Config,
    state: Arc<Mutex<State>>,
    /// Held to start the helper that files on shares go to, which others wait for. Not `state`,
    /// which files on this machine need.
    starting: Mutex<()>,
    /// Told of helpers that come free.
    freed: Condvar,
    /// Told of files on shares that are done, or wait no more ([`Pool::room`]).
    done: Condvar,
}

#[derive(Default)]
struct State {
    idle: Vec<Helper>,
    /// Helpers alive, idle or busy, but for `sharing`.
    live: usize,
    /// The helper that the next files on shares go to.
    sharing: Option<Arc<Helper>>,
    /// Bytes of the files on shares being read.
    share_bytes: u64,
    /// The files that wait to be read, by number, in the order they came; and the next number.
    line: VecDeque<u64>,
    next: u64,
    started: usize,
    peak_memory: u64,
    /// When a file was last done with.
    used: Option<Instant>,
    /// Whether a thread waits to end the idle helpers (`end_when_idle`).
    ending: bool,
}

/// A helper process. Dropped, it is killed if it has files to read, and else ends by itself,
/// as its input does.
struct Helper {
    stdin: Mutex<ChildStdin>,
    heard: Arc<Heard>,
    #[cfg(windows)]
    _job: crate::sys::Job,
}

/// What a helper's users share with the thread that hears it.
struct Heard {
    child: Mutex<Child>,
    asked: Mutex<Asked>,
}

/// The files a helper was asked for and has not answered yet.
#[derive(Default)]
struct Asked {
    files: Vec<Reading>,
    next: u32,
    /// How the helper ended, once it has.
    ended: Option<String>,
}

/// A file a helper reads. That it is open, and that more of it came, is noted here, for whoever
/// waits for it to look: to wake them each time took a quarter of the app's CPU on small
/// documents (2026-12-23).
struct Reading {
    number: u32,
    opened: Option<Opened>,
    /// When the helper last said anything of it.
    heard: Instant,
    tell: SyncSender<Answer>,
}

/// What comes of a file in the end.
struct Answer {
    /// `None` when the helper ended instead.
    response: Option<Response>,
    opened: Option<Opened>,
}

/// A file asked for, for whoever asked.
struct Waiting {
    number: u32,
    answer: Receiver<Answer>,
}

impl Helper {
    fn ask(&self, path: &Path, failed: Option<Version>) -> io::Result<Waiting> {
        // Room for the one answer, so that telling it never waits.
        let (tell, answer) = mpsc::sync_channel(1);
        let number = {
            let mut asked = self.heard.asked.lock().unwrap();
            if asked.ended.is_some() {
                return Err(io::ErrorKind::BrokenPipe.into());
            }
            asked.next = asked.next.wrapping_add(1);
            let number = asked.next;
            asked.files.push(Reading {
                number,
                opened: None,
                heard: Instant::now(),
                tell,
            });
            number
        };
        worker::write_request(&mut *self.stdin.lock().unwrap(), number, path, failed)?;
        Ok(Waiting { number, answer })
    }

    /// What is known of a file that has no answer yet.
    fn so_far(&self, number: u32) -> Option<(Option<Opened>, Instant)> {
        let asked = self.heard.asked.lock().unwrap();
        let file = asked.files.iter().find(|f| f.number == number)?;
        Some((file.opened, file.heard))
    }

    /// How it ended, once an answer said that it has.
    fn ended(&self) -> String {
        let asked = self.heard.asked.lock().unwrap();
        asked.ended.clone().unwrap_or_default()
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        if self.heard.asked.lock().unwrap().files.is_empty() {
            return;
        }
        // Not waited for here: one that waits for a share that is gone may take long to end.
        // While another holds the lock, it has ended.
        if let Ok(mut child) = self.heard.child.try_lock() {
            let _ = child.kill();
        }
    }
}

impl Heard {
    /// Passes on what the helper says, until it ends or makes no sense.
    fn hear(&self, stdout: ChildStdout) {
        let mut stdout = BufReader::new(stdout);
        while let Ok((number, said)) = worker::read_answer(&mut stdout) {
            let mut asked = self.asked.lock().unwrap();
            let Some(i) = asked.files.iter().position(|f| f.number == number) else {
                break;
            };
            asked.files[i].heard = Instant::now();
            match said {
                Said::Opened(o) => asked.files[i].opened = Some(o),
                Said::Read => {}
                Said::Done(response) => asked.files.swap_remove(i).tell(Some(response)),
            }
        }
        // It may only have closed its output.
        let how = match end(&mut self.child.lock().unwrap()) {
            Ok(status) => format!("helper ended: {status}"),
            Err(_) => "helper ended".to_string(),
        };
        let mut asked = self.asked.lock().unwrap();
        asked.ended = Some(how);
        for file in asked.files.drain(..) {
            file.tell(None);
        }
    }
}

impl Reading {
    fn tell(self, response: Option<Response>) {
        let opened = self.opened;
        // Whoever asked may have left.
        let _ = self.tell.send(Answer { response, opened });
    }
}

/// What came of waiting for a helper's answer.
enum Waited {
    Done(Response),
    /// It took too long, or was not wanted any more: the helper may still be at it.
    Left(Unread),
    /// The helper ended.
    Ended,
}

impl Pool {
    pub fn new(cfg: Config) -> Pool {
        assert!(cfg.helpers > 0);
        Pool {
            cfg,
            state: Arc::default(),
            starting: Mutex::default(),
            freed: Condvar::new(),
            done: Condvar::new(),
        }
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    /// Helpers started so far, replacements included.
    pub fn helpers_started(&self) -> usize {
        self.state.lock().unwrap().started
    }

    /// Helpers alive now, idle or busy.
    pub fn helpers_alive(&self) -> usize {
        let s = self.state.lock().unwrap();
        s.live + usize::from(s.sharing.is_some())
    }

    /// The most memory any helper has held, as the helpers report it (0 where the system does
    /// not say).
    pub fn peak_memory(&self) -> u64 {
        self.state.lock().unwrap().peak_memory
    }

    /// Reads a file's text in a helper. Safe to call from several threads: each call takes its
    /// own helper, and waits for one when all are busy.
    pub fn extract(&self, path: &Path) -> Outcome {
        self.ask(path, None, None, &|| false).0
    }

    /// [`Pool::extract`], skipping a file that timed out or crashed a helper before and has not
    /// changed since, and remembering one that does so now. Gives up once `stop` says that
    /// nobody wants the file any more. Also says what the helper found on opening the file, if
    /// it came to that.
    ///
    /// For a file on a network share, or behind a link, a timeout is not remembered, since a slow
    /// or busy network is no fault of the file's. A crash is: decoders crash on what a file
    /// holds. Once several files in a row on a share did not even open, its server is gone, and
    /// is tried again only now and then: the others time out at once.
    ///
    /// The file system is asked about the file in the helper alone: where a share is gone, the
    /// answer may never come, and only a process can be ended then.
    pub fn read(
        &self,
        path: &Path,
        share: Option<Share<'_>>,
        skips: &Mutex<SkipList>,
        stop: &dyn Fn() -> bool,
    ) -> (Outcome, Option<Opened>) {
        let failed = skips.lock().unwrap().failed(path);
        let version = failed.map(|f| f.0);
        let (out, opened) = match share {
            Some(share) => self.ask_sharing(path, share, version, stop),
            None => self.ask(path, None, version, stop),
        };
        let Some(found) = opened else {
            return (out, opened);
        };
        if let Some((_, why)) = failed.filter(|f| f.0 == found.version) {
            return (out.and(Err(Unread::Skipped(why))), opened);
        }
        // As the file was before it was read: one saved again meanwhile may be fine.
        let why = match out {
            Err(Unread::TimedOut) if share.is_none() && !found.link => Why::TimedOut,
            Err(Unread::Crashed(_)) => Why::Crashed,
            _ => return (out, opened),
        };
        skips.lock().unwrap().remember(path, found.version, why);
        (out, opened)
    }

    /// Has a helper of its own read a file, unless it still is the version that `failed`. The
    /// helper is killed past the file's time, or [`STOP_GRACE`] after `stop` says that nobody
    /// wants the file any more; a request still waiting for a helper then leaves without one.
    fn ask(
        &self,
        path: &Path,
        share: Option<&Flight>,
        failed: Option<Version>,
        stop: &dyn Fn() -> bool,
    ) -> (Outcome, Option<Opened>) {
        let (helper, file) = match self.asked(path, failed, stop) {
            Ok(asked) => asked,
            Err(why) => return (Err(why), None),
        };
        let (waited, opened) = self.wait(&helper, &file, share, stop);
        let out = match waited {
            Waited::Done(r) => {
                self.state.lock().unwrap().idle.push(helper);
                self.freed.notify_one();
                return (self.got(r), opened);
            }
            Waited::Left(why) => Err(why),
            Waited::Ended => Err(Unread::Crashed(helper.ended())),
        };
        self.lost(helper);
        (out, opened)
    }

    /// [`Pool::ask`] for a file on a share, read beside others by one helper.
    fn ask_sharing(
        &self,
        path: &Path,
        share: Share<'_>,
        failed: Option<Version>,
        stop: &dyn Fn() -> bool,
    ) -> (Outcome, Option<Opened>) {
        let bytes = match Kind::of(path) {
            Some(kind) if kind.is_office() => share.size.min(OFFICE_BYTES),
            // Refused as soon as it is open.
            _ if share.size > self.cfg.setup.limits.max_file => 0,
            _ => share.size,
        };
        let stopped = (Err(Unread::Stopped), None);
        let Some(_room) = self.room(bytes.min(SHARE_BYTES), stop) else {
            return stopped;
        };
        let Some(ticket) = share.flight.enter_unless(stop) else {
            return stopped;
        };
        if share.flight.is_down() {
            // Waiting for each of its files in turn could take hours.
            return (Err(Unread::TimedOut), None);
        }
        let (out, opened) = match bytes < SHARE_BYTES {
            true => self.ask_beside(path, share.flight, failed, stop),
            // It is read alone, and a helper with a lot to hold is better one that holds
            // nothing else.
            false => self.ask(path, Some(share.flight), failed, stop),
        };
        match (&out, opened) {
            (Err(Unread::TimedOut), None) => {
                share.flight.timed_out();
                ticket.end(true);
            }
            // Its server may be gone since, or not.
            (Err(Unread::TimedOut), Some(_)) => {
                ticket.end(true);
            }
            (_, Some(opened)) => {
                // One given up, whose helper ended or that could not be read to its end may have
                // been open for long.
                let done = match &out {
                    Ok(_) => true,
                    Err(Unread::Refused(why)) => !why.may_pass(),
                    Err(_) => false,
                };
                if done {
                    share.flight.answered();
                }
                ticket.answered_in(opened.took);
            }
            // Said at once, where the timeout takes long.
            (Err(Unread::Refused(Refusal::Away(_))), None) => {
                share.flight.dropped_ungated();
                ticket.end(true);
            }
            (_, None) => {}
        }
        (out, opened)
    }

    fn ask_beside(
        &self,
        path: &Path,
        flight: &Flight,
        failed: Option<Version>,
        stop: &dyn Fn() -> bool,
    ) -> (Outcome, Option<Opened>) {
        let helper = match self.sharing() {
            Ok(helper) => helper,
            Err(why) => return (Err(why), None),
        };
        if let Ok(file) = helper.ask(path, failed) {
            match self.wait(&helper, &file, Some(flight), stop) {
                (Waited::Done(r), opened) => return (self.got(r), opened),
                (Waited::Left(why), opened) => {
                    self.leave(&helper);
                    return (Err(why), opened);
                }
                (Waited::Ended, _) => {}
            }
        }
        // It ended, of this file or another, which may end the next one too.
        self.leave(&helper);
        self.ask(path, Some(flight), failed, stop)
    }

    /// The helper that files on shares go to, one with a thread for one more: a file that waits
    /// for others to be done, on a server that is gone perhaps, runs out of time itself.
    fn sharing(&self) -> Result<Arc<Helper>, Unread> {
        let _starting = self.starting.lock().unwrap();
        let mut s = self.state.lock().unwrap();
        let began = Instant::now();
        while let Some(helper) = &s.sharing {
            // The pool has it, and each file that it reads.
            if Arc::strong_count(helper) <= SHARE_AT_ONCE {
                return Ok(helper.clone());
            }
            // The files of a search just stopped are done soon, or leave it.
            let left = STOP_GRACE.saturating_sub(began.elapsed());
            if left.is_zero() {
                break;
            }
            s = self.done.wait_timeout(s, left).unwrap().0;
        }
        drop(s);
        let setup = Setup {
            at_once: SHARE_AT_ONCE,
            ..self.cfg.setup
        };
        let helper = Arc::new(self.spawn(setup)?);
        let mut s = self.state.lock().unwrap();
        s.started += 1;
        s.sharing = Some(helper.clone());
        Ok(helper)
    }

    /// Sends no more files on shares to `helper`: it is killed once the last who waits for it
    /// leaves.
    fn leave(&self, helper: &Arc<Helper>) {
        let mut s = self.state.lock().unwrap();
        s.sharing.take_if(|h| Arc::ptr_eq(h, helper));
    }

    /// Room for `bytes` more of files on shares, for as long as what is returned is held. Given
    /// in the order asked for: a big file would wait for as long as small ones came otherwise.
    fn room(&self, bytes: u64, stop: &dyn Fn() -> bool) -> Option<Room<'_>> {
        let mut s = self.state.lock().unwrap();
        let number = s.next;
        s.next += 1;
        s.line.push_back(number);
        let room = loop {
            if s.line[0] == number && s.share_bytes + bytes <= SHARE_BYTES {
                s.share_bytes += bytes;
                break Some(Room { pool: self, bytes });
            }
            if stop() {
                break None;
            }
            s = self.done.wait_timeout(s, ASK_STOP).unwrap().0;
        };
        s.line.retain(|n| *n != number);
        if !s.line.is_empty() {
            // There may be room for the next in line.
            self.done.notify_all();
        }
        room
    }

    /// Waits for a helper's answer until the file's time is up, or its server is known to be
    /// gone, or [`STOP_GRACE`] after `stop` says that nobody wants it any more.
    fn wait(
        &self,
        helper: &Helper,
        file: &Waiting,
        share: Option<&Flight>,
        stop: &dyn Fn() -> bool,
    ) -> (Waited, Option<Opened>) {
        // Behind everything else, a sound file gets little of a busy processor. Not on a share,
        // where the others and searches wait for its turn: there a timeout is not for good.
        let timeout = |open: bool| {
            let long = share.is_none() || (self.cfg.alone && open);
            let times = if long && self.cfg.setup.background {
                BEHIND
            } else {
                1
            };
            self.cfg.timeout * times
        };
        let mut end = Instant::now() + timeout(false);
        let mut stopped = None;
        let mut opened = None;
        // The clock may go on while the computer sleeps (Windows), and the helper sleeps too.
        let (mut looked, mut woke) = (Instant::now(), None);
        loop {
            if stopped.is_none() && stop() {
                stopped = Some(Instant::now() + STOP_GRACE);
            }
            let until = stopped.map_or(end, |s| end.min(s));
            let left = until.saturating_duration_since(Instant::now());
            match file.answer.recv_timeout(left.min(ASK_STOP)) {
                Ok(answer) => {
                    let waited = answer.response.map_or(Waited::Ended, Waited::Done);
                    return (waited, answer.opened);
                }
                Err(RecvTimeoutError::Disconnected) => return (Waited::Ended, opened),
                Err(RecvTimeoutError::Timeout) => {}
            }
            // `None` once it has an answer, which is there for the next look.
            let Some((now_open, heard)) = helper.so_far(file.number) else {
                continue;
            };
            opened = now_open;
            let now = Instant::now();
            let gap = now - std::mem::replace(&mut looked, now);
            if gap > ASLEEP {
                woke = Some(now);
            }
            end = woke.map_or(heard, |w| heard.max(w)) + timeout(opened.is_some());
            let gone = opened.is_none() && share.is_some_and(|flight| flight.is_down());
            if gone || now >= end {
                return (Waited::Left(Unread::TimedOut), opened);
            }
            if stopped.is_some_and(|s| now >= s) {
                return (Waited::Left(Unread::Stopped), opened);
            }
        }
    }

    /// Notes what a helper's answer says of the helper.
    fn got(&self, r: Response) -> Outcome {
        let mut s = self.state.lock().unwrap();
        s.peak_memory = s.peak_memory.max(r.peak_memory);
        s.used = Some(Instant::now());
        let end = !std::mem::replace(&mut s.ending, true);
        drop(s);
        if end {
            self.end_when_idle();
        }
        r.result.map_err(Unread::Refused)
    }

    /// A helper that has been asked for the file.
    fn asked(
        &self,
        path: &Path,
        failed: Option<Version>,
        stop: &dyn Fn() -> bool,
    ) -> Result<(Helper, Waiting), Unread> {
        let mut helper = self.take(stop)?;
        // One that died while idle shows here; one retry with a new one.
        if let Ok(file) = helper.ask(path, failed) {
            return Ok((helper, file));
        }
        self.lost(helper);
        helper = self.take(stop)?;
        match helper.ask(path, failed) {
            Ok(file) => Ok((helper, file)),
            Err(e) => {
                self.lost(helper);
                Err(gone(e))
            }
        }
    }

    /// An idle helper, a new one while fewer than [`Config::helpers`] are alive, or the first
    /// one to come free; an outcome when there is none to be had, or `stop` says so first.
    fn take(&self, stop: &dyn Fn() -> bool) -> Result<Helper, Unread> {
        let mut s = self.state.lock().unwrap();
        loop {
            if stop() {
                // The helper this one may have been woken for is another's.
                self.freed.notify_one();
                return Err(Unread::Stopped);
            }
            if let Some(h) = s.idle.pop() {
                return Ok(h);
            }
            if s.live < self.cfg.helpers {
                s.live += 1;
                s.started += 1;
                drop(s);
                return self.spawn(self.cfg.setup).inspect_err(|_| {
                    self.state.lock().unwrap().live -= 1;
                    self.freed.notify_one();
                });
            }
            s = self.freed.wait_timeout(s, ASK_STOP).unwrap().0;
        }
    }

    fn spawn(&self, setup: Setup) -> Result<Helper, Unread> {
        let start = || -> io::Result<Helper> {
            let mut cmd = Command::new(&self.cfg.program);
            cmd.args(&self.cfg.prefix)
                .args(setup.args())
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                // No console window for a helper started from the windowed app.
                const CREATE_NO_WINDOW: u32 = 0x0800_0000;
                cmd.creation_flags(CREATE_NO_WINDOW);
            }
            let mut child = cmd.spawn()?;
            #[cfg(windows)]
            let job = match crate::sys::Job::hold(&child, setup.memory) {
                Ok(j) => j,
                Err(e) => {
                    let _ = end(&mut child);
                    return Err(e);
                }
            };
            let stdin = Mutex::new(child.stdin.take().expect("piped"));
            let stdout = child.stdout.take().expect("piped");
            let heard = Arc::new(Heard {
                child: Mutex::new(child),
                asked: Mutex::default(),
            });
            let hears = heard.clone();
            let hearing = std::thread::Builder::new()
                .name("dizzy-helper-out".into())
                .spawn(move || hears.hear(stdout));
            if let Err(e) = hearing {
                let _ = end(&mut heard.child.lock().unwrap());
                return Err(e);
            }
            Ok(Helper {
                stdin,
                heard,
                #[cfg(windows)]
                _job: job,
            })
        };
        start().map_err(|e| Unread::Unavailable(format!("can't start a helper: {e}")))
    }

    /// End the helpers once none was used for [`Config::keep`], on a thread that lives only
    /// while there are some. The next file starts them again.
    fn end_when_idle(&self) {
        let (state, keep) = (Arc::downgrade(&self.state), self.cfg.keep);
        let thread = std::thread::Builder::new()
            .name("dizzy-helper-end".into())
            .spawn(move || {
                let mut wait = keep;
                loop {
                    std::thread::sleep(wait);
                    // The pool ended them itself.
                    let Some(state) = state.upgrade() else {
                        return;
                    };
                    let mut s = state.lock().unwrap();
                    let idle_for = s.used.map_or(keep, |t| t.elapsed());
                    if idle_for < keep {
                        wait = keep - idle_for;
                        continue;
                    }
                    let sharing = s.sharing.as_ref().map_or(0, Arc::strong_count);
                    if s.live > s.idle.len() || sharing > 1 {
                        // One is reading: it comes free later.
                        wait = keep;
                        continue;
                    }
                    s.idle.clear();
                    s.live = 0;
                    s.sharing = None;
                    s.ending = false;
                    return;
                }
            });
        if thread.is_err() {
            // They stay until a later file asks again, or the pool ends.
            self.state.lock().unwrap().ending = false;
        }
    }

    /// Lets go of a helper that is not to be used any more.
    fn lost(&self, helper: Helper) {
        drop(helper);
        self.state.lock().unwrap().live -= 1;
        self.freed.notify_one();
    }
}

/// Room taken for a file on a share ([`Pool::room`]).
struct Room<'a> {
    pool: &'a Pool,
    bytes: u64,
}

impl Drop for Room<'_> {
    fn drop(&mut self) {
        self.pool.state.lock().unwrap().share_bytes -= self.bytes;
        self.pool.done.notify_all();
    }
}

/// Kills a helper, if it has not ended by itself, and says how it ended.
fn end(child: &mut Child) -> io::Result<ExitStatus> {
    let _ = child.kill();
    child.wait()
}

fn gone(e: io::Error) -> Unread {
    Unread::Unavailable(format!("helper closed its input: {e}"))
}
