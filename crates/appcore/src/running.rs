//! Asking the running copy: a command such as `dizzy z` takes its answer from the window's
//! process while there is one. That one's index is in memory and follows the disk, while the
//! command by itself reads the saved index, which takes longer and may be some moments behind.
//!
//! A question goes to the socket or pipe on which the one running copy listens for later ones
//! (`Place`), which only the same user can open. It is a line, a word and the length of what
//! follows, and then the parts, each ended by a zero byte, which no path and no argument holds:
//!
//! ```text
//! -> jump <length>    the folder of the saved index, the current folder, the keywords
//! <- heard            at once, so that a copy that hangs is not waited for
//! <- found <length>   score and path of each folder, best first; an empty score for none
//! <- pass             it cannot tell, such as before its first index is whole
//! ```
//!
//! The one who asks does the work itself after anything else than `found`. A version that does
//! not know the question closes the line, so a changed question needs another word.

mod place;

pub use place::*;

use crate::jump::{self, Found};
use engine::{path_from_bytes, Engine, Status, WeakEngine};
use oskit::lock;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Mutex};
use std::time::Duration;

/// How long to wait for the running copy to say that it heard, and then for its answer. The
/// first is a thread's work of no time; the second may read a drive that has to wake.
const HEARD_WAIT: Duration = Duration::from_secs(1);
const ANSWER_WAIT: Duration = Duration::from_secs(10);

/// What a question or an answer may hold at most: more than a command line takes.
const MOST: u64 = 4 << 20;

/// The first line of a message, and then its parts.
fn message<'a>(word: &str, parts: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut body = Vec::new();
    for p in parts {
        body.extend_from_slice(p);
        body.push(0);
    }
    let mut out = format!("{word} {}\n", body.len()).into_bytes();
    out.append(&mut body);
    out
}

/// The parts of the message that begins with `line`, read from `rest`, if it is a whole `word`.
fn parts(line: &str, word: &str, rest: &mut impl Read) -> Option<Vec<Vec<u8>>> {
    let len = line.trim_end().strip_prefix(word)?.strip_prefix(' ')?;
    let len = len.parse::<u64>().ok().filter(|&n| n <= MOST)?;
    let mut body = Vec::new();
    rest.take(len).read_to_end(&mut body).ok()?;
    if body.len() as u64 != len {
        return None;
    }
    let mut parts: Vec<_> = body.split(|&b| b == 0).map(<[u8]>::to_vec).collect();
    // After the last zero comes nothing.
    parts.pop()?.is_empty().then_some(parts)
}

// ---------- asking ----------

/// The folders to jump to for `words` from `cwd`, best first, as the running copy finds them.
/// None when there is no copy with the usual index, or it cannot tell or does not answer in time.
pub fn jump(words: &[String], cwd: &Path) -> Option<Vec<Found>> {
    let index = engine::default_index_dir()?;
    jump_at(Place::find().ok()?, &index, words, cwd)
}

/// `jump` of the copy at `place`, about the index saved in `index`.
pub fn jump_at(place: Place, index: &Path, words: &[String], cwd: &Path) -> Option<Vec<Found>> {
    let bytes = |p: &'_ Path| p.as_os_str().as_encoded_bytes().to_vec();
    let mut asked = vec![bytes(index), bytes(cwd)];
    asked.extend(words.iter().map(|w| w.clone().into_bytes()));
    let question = message("jump", asked.iter().map(Vec::as_slice));
    let (tell, told) = mpsc::channel();
    // Left behind when it waits too long: it ends with this program.
    oskit::spawn("ask", move || {
        let _ = ask(&place, &question, &tell);
    });
    let Heard = told.recv_timeout(HEARD_WAIT).ok()? else {
        return None;
    };
    match told.recv_timeout(ANSWER_WAIT).ok()? {
        Told::Found(found) => Some(found),
        Heard => None,
    }
}

/// What the running copy said so far.
enum Told {
    Heard,
    Found(Vec<Found>),
}
use Told::Heard;

fn ask(place: &Place, question: &[u8], tell: &mpsc::Sender<Told>) -> io::Result<()> {
    let mut conn = place.connect()?;
    conn.write_all(question)?;
    conn.flush()?;
    let mut conn = BufReader::new(conn);
    let mut line = String::new();
    conn.by_ref().take(64).read_line(&mut line)?;
    if line != "heard\n" {
        return Ok(());
    }
    let _ = tell.send(Heard);
    line.clear();
    conn.by_ref().take(64).read_line(&mut line)?;
    if let Some(found) = parts(&line, "found", &mut conn).and_then(|p| read_found(&p)) {
        let _ = tell.send(Told::Found(found));
    }
    Ok(())
}

fn read_found(parts: &[Vec<u8>]) -> Option<Vec<Found>> {
    let (pairs, []) = parts.as_chunks::<2>() else {
        return None;
    };
    let one = |[score, path]: &[Vec<u8>; 2]| {
        let score = match std::str::from_utf8(score).ok()? {
            "" => None,
            s => Some(s.parse().ok()?),
        };
        Some((score, path_from_bytes(path)))
    };
    pairs.iter().map(one).collect()
}

// ---------- answering ----------

/// What answers: the window's engine, and the folder its index is saved in.
type Source = (WeakEngine, PathBuf);

static SOURCE: Mutex<Option<Source>> = Mutex::new(None);

/// Answer from `engine` from now on. `index` is the usual folder for the saved index, for the
/// places in the settings: who asks names the folder it would read itself, and gets no answer
/// about another.
pub fn answer_from(engine: &Engine, index: &Path) {
    *lock(&SOURCE) = Some((engine.downgrade(), index.to_path_buf()));
}

/// Answer the message that begins with `line` on `conn`, if it is a question; `stopping` when
/// this copy is. Takes as long as the search does.
pub fn answer<C: Read + Write>(line: &str, conn: &mut BufReader<C>, stopping: bool) {
    let source = lock(&SOURCE).clone().filter(|_| !stopping);
    // Who asked may be gone.
    let _ = answer_with(source, line, conn);
}

fn answer_with<C: Read + Write>(
    source: Option<Source>,
    line: &str,
    conn: &mut BufReader<C>,
) -> io::Result<()> {
    let Some(asked) = parts(line, "jump", conn) else {
        return Ok(());
    };
    let conn = conn.get_mut();
    conn.write_all(b"heard\n")?;
    conn.flush()?;
    let said = match source.and_then(|s| find(&s, &asked)) {
        None => b"pass\n".to_vec(),
        Some(found) => {
            let said = found.iter().flat_map(|(score, path)| {
                let score = score.map_or_else(String::new, |s| s.to_string());
                let path = path.as_os_str().as_encoded_bytes().to_vec();
                [score.into_bytes(), path]
            });
            let said: Vec<_> = said.collect();
            message("found", said.iter().map(Vec::as_slice))
        }
    };
    conn.write_all(&said)?;
    conn.flush()
}

/// What `asked` asks for, unless this copy cannot tell.
fn find((engine, index): &Source, asked: &[Vec<u8>]) -> Option<Vec<Found>> {
    let [of, cwd, words @ ..] = asked else {
        return None;
    };
    if of != index.as_os_str().as_encoded_bytes() {
        return None;
    }
    let words = words.iter().map(|w| String::from_utf8(w.clone()).ok());
    let words: Vec<String> = words.collect::<Option<_>>()?;
    let cwd = path_from_bytes(cwd);
    let e = engine.upgrade()?;
    // Not before the history is read, nor when it cannot be: then the command says why.
    e.history_path()?;
    let found = jump::from_history(&e, &words, &cwd);
    if e.history_error().is_some() {
        return None;
    }
    if !found.is_empty() {
        return Some(found);
    }
    // Asked before the search, which may end after the last folder came in.
    let status = e.status();
    let found = || jump::from_index(&e, &words, &cwd).ok();
    match status {
        Status::Ready { .. } => found(),
        // What is missing may be in a place that was just added and is still being walked.
        Status::CatchingUp { .. } => found().filter(|f| !f.is_empty()),
        // Nothing whole yet, or another process's index as it was when this copy started: the
        // save is newer.
        Status::Idle | Status::Indexing { .. } | Status::Failed(_) | Status::ReadOnly(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_is_read_whole_or_not_at_all() {
        let said = message("jump", [&b"/a\nb"[..], b"", b"c"]);
        let read = |said: &[u8]| {
            let mut from = said;
            let mut line = String::new();
            from.read_line(&mut line).unwrap();
            parts(&line, "jump", &mut from)
        };
        let whole = vec![b"/a\nb".to_vec(), Vec::new(), b"c".to_vec()];
        assert_eq!(read(&said), Some(whole));
        assert_eq!(read(&message("jump", [])), Some(Vec::new()));
        assert_eq!(read(&said[..said.len() - 1]), None);
        for not in ["found 0\n", "jump\n", "jump -1\n", "jump 1\nx", "jumps 0\n"] {
            assert_eq!(read(not.as_bytes()), None, "{not:?}");
        }
        let huge = format!("jump {}\n", MOST + 1);
        assert_eq!(read(huge.as_bytes()), None);
    }

    #[test]
    fn what_was_found_reads_back_as_it_was_said() {
        let pair = |score: &str, path: &str| [score.as_bytes().to_vec(), path.into()];
        let said = [pair("0.1", "/a"), pair("", "/b\n")].concat();
        let found = vec![(Some(0.1), "/a".into()), (None, "/b\n".into())];
        assert_eq!(read_found(&said), Some(found));
        assert_eq!(read_found(&said[..3]), None);
        assert_eq!(read_found(&pair("high", "/a")), None);
    }
}

/// Over a real socket.
#[cfg(all(test, unix))]
mod socket_tests {
    use super::*;
    use std::os::unix::net::UnixListener;
    use std::time::Instant;

    /// A folder with an index and a history, and a place where they are asked for.
    struct Copy {
        dir: testkit::TempDir,
        engine: Engine,
    }

    impl Copy {
        fn new() -> Copy {
            let dir = testkit::TempDir::new();
            for d in ["files/plum", "files/pear", "run"] {
                std::fs::create_dir_all(dir.join(d)).unwrap();
            }
            let engine = Engine::new(vec![dir.join("files")]);
            engine.attach_history(dir.join("usage.tsv"));
            Copy { dir, engine }
        }

        fn at(&self, p: &str) -> PathBuf {
            self.dir.join(p)
        }

        /// `turns` callers are answered as `reply` does.
        fn listen(&self, turns: usize, reply: impl Fn(Conn) + Send + 'static) {
            let listener = UnixListener::bind(self.place().socket()).unwrap();
            std::thread::spawn(move || {
                for conn in listener.incoming().flatten().take(turns) {
                    reply(conn);
                }
            });
        }

        fn place(&self) -> Place {
            let dir = self.at("run");
            Place { dir }
        }

        fn ask(&self, index: &str, word: &str) -> Option<Vec<Found>> {
            jump_at(self.place(), &self.at(index), &[word.into()], &self.at(""))
        }
    }

    #[test]
    fn the_running_copy_tells_what_it_knows_and_only_that() {
        let copy = Copy::new();
        let source = (copy.engine.downgrade(), copy.at("index"));
        copy.listen(7, move |conn| {
            let mut conn = BufReader::new(conn);
            let mut line = String::new();
            conn.read_line(&mut line).unwrap();
            answer_with(Some(source.clone()), &line, &mut conn).unwrap();
        });
        // Nothing is indexed yet.
        assert_eq!(copy.ask("index", "plum"), None);
        copy.engine.index_now();
        let since = Instant::now();
        while !matches!(copy.engine.status(), Status::Ready { .. }) {
            assert!(since.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(5));
        }
        let plum = copy.at("files/plum");
        assert_eq!(copy.ask("index", "plum"), Some(vec![(None, plum.clone())]));
        assert_eq!(copy.ask("index", "fig"), Some(Vec::new()));
        // Another index than this copy's.
        assert_eq!(copy.ask("other", "plum"), None);
        // The history, also what another process writes to it.
        let other = Engine::new(Vec::new());
        other.attach_history(copy.at("usage.tsv"));
        other.record_use(&plum, engine::Use::Jump, "");
        let found = copy.ask("index", "plum").unwrap();
        assert!(matches!(&found[..], [(Some(s), p)] if *s > 0.0 && *p == plum));
        // A history that cannot be read is for the command to tell of.
        std::fs::remove_file(copy.at("usage.tsv")).unwrap();
        std::fs::create_dir(copy.at("usage.tsv")).unwrap();
        copy.engine.record_use(&plum, engine::Use::Open, "");
        assert!(copy.engine.history_error().is_some());
        assert_eq!(copy.ask("index", "pear"), None);
    }

    #[test]
    fn a_copy_that_does_not_answer_is_not_waited_for() {
        // Nothing listens.
        assert_eq!(Copy::new().ask("index", "plum"), None);
        // An earlier version: it reads the line and hangs up.
        let earlier = Copy::new();
        earlier.listen(1, |conn| {
            let _ = BufReader::new(conn).read_line(&mut String::new());
        });
        let since = Instant::now();
        assert_eq!(earlier.ask("index", "plum"), None);
        assert!(since.elapsed() < HEARD_WAIT);
        // One that hangs.
        let hung = Copy::new();
        let (held, holds) = mpsc::channel();
        hung.listen(1, move |conn| held.send(conn).unwrap());
        assert_eq!(hung.ask("index", "plum"), None);
        assert!(since.elapsed() < HEARD_WAIT * 5);
        drop(holds);
    }
}
