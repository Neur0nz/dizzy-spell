//! The usage history file: one event a line, appended and never edited in place.
//!
//! ```text
//! # dizzy-spell usage 1 <generation>
//! <unix seconds>\t<kind>\t<path>\t<text>
//! ```
//!
//! The kinds are `open`, `reveal`, `copy`, `jump` (a shell `cd`), `seed <weight>` (imported
//! history), `pin` (always first for the text), `unpin`, `home` (pinned to the first view),
//! `unhome`, `lower` (never suggested) and `unlower`. The path is the entry's path as the index
//! gives it out; the text is what was typed when it was picked, or the text of a pin, and may be
//! empty. Both are escaped: `\\`, `\t`, `\n` and `\r`, and every byte that is not part of valid
//! UTF-8 as `\xHH`, so any path round-trips.
//!
//! Several processes may append at once (the window, and the command line from a shell hook):
//! each event is one write of a whole line to a file opened for appending. Readers take only
//! whole lines and pick up the rest later. Forgetting and compacting rewrite the file (to a
//! temporary file, then a rename), under a new generation in its first line, so every other
//! reader sees that it must read the file again from the start rather than carry on from where
//! it was. The lock file beside it (`usage.tsv.lock`) keeps appends out of a rewrite: an append
//! holds it shared, a rewrite alone, from before it reads the file to the rename, so nothing
//! appended meanwhile goes to the file being replaced.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

const MAGIC: &str = "# dizzy-spell usage 1";

/// What happened.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Kind {
    Open,
    Reveal,
    Copy,
    Jump,
    /// Imported from elsewhere, with its own weight.
    Seed(f32),
    Pin,
    Unpin,
    Home,
    Unhome,
    Lower,
    Unlower,
}

impl Kind {
    fn word(self) -> String {
        match self {
            Kind::Open => "open".into(),
            Kind::Reveal => "reveal".into(),
            Kind::Copy => "copy".into(),
            Kind::Jump => "jump".into(),
            Kind::Seed(w) => format!("seed {w}"),
            Kind::Pin => "pin".into(),
            Kind::Unpin => "unpin".into(),
            Kind::Home => "home".into(),
            Kind::Unhome => "unhome".into(),
            Kind::Lower => "lower".into(),
            Kind::Unlower => "unlower".into(),
        }
    }

    fn parse(word: &str) -> Option<Kind> {
        Some(match word {
            "open" => Kind::Open,
            "reveal" => Kind::Reveal,
            "copy" => Kind::Copy,
            "jump" => Kind::Jump,
            "pin" => Kind::Pin,
            "unpin" => Kind::Unpin,
            "home" => Kind::Home,
            "unhome" => Kind::Unhome,
            "lower" => Kind::Lower,
            "unlower" => Kind::Unlower,
            w => {
                let w: f32 = w.strip_prefix("seed ")?.parse().ok()?;
                if !(w.is_finite() && w > 0.0) {
                    return None;
                }
                Kind::Seed(w)
            }
        })
    }
}

/// One line of the file.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Event {
    /// Unix seconds.
    pub at: i64,
    pub kind: Kind,
    /// The path's bytes (`OsStr::as_encoded_bytes`).
    pub path: Vec<u8>,
    pub text: String,
}

/// Append `bytes` escaped to `out`.
fn escape(bytes: &[u8], out: &mut String) {
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            match c {
                '\\' => out.push_str("\\\\"),
                '\t' => out.push_str("\\t"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                c => out.push(c),
            }
        }
        for b in chunk.invalid() {
            out.push_str(&format!("\\x{b:02x}"));
        }
    }
}

/// The bytes `escape` wrote, or `None` for a malformed field.
fn unescape(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' {
            out.push(b[i]);
            i += 1;
            continue;
        }
        match b.get(i + 1)? {
            b'\\' => out.push(b'\\'),
            b't' => out.push(b'\t'),
            b'n' => out.push(b'\n'),
            b'r' => out.push(b'\r'),
            b'x' => {
                let hex = s.get(i + 2..i + 4)?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 2;
            }
            _ => return None,
        }
        i += 2;
    }
    Some(out)
}

pub(crate) fn line(e: &Event) -> String {
    let mut s = format!("{}\t{}\t", e.at, e.kind.word());
    escape(&e.path, &mut s);
    s.push('\t');
    escape(e.text.as_bytes(), &mut s);
    s.push('\n');
    s
}

/// The event a line holds, or `None` for a comment or a line this version cannot read (one a
/// later version wrote, say): those are skipped, never an error.
pub(crate) fn parse_line(l: &str) -> Option<Event> {
    if l.starts_with('#') {
        return None;
    }
    let mut f = l.split('\t');
    let at = f.next()?.parse().ok()?;
    let kind = Kind::parse(f.next()?)?;
    let path = unescape(f.next()?)?;
    let text = String::from_utf8(unescape(f.next().unwrap_or(""))?).ok()?;
    if path.is_empty() {
        return None;
    }
    Some(Event {
        at,
        kind,
        path,
        text,
    })
}

/// The generation a first line names, if it is a header.
fn generation(first: &str) -> Option<u64> {
    first.strip_prefix(MAGIC)?.trim().parse().ok()
}

fn new_generation() -> u64 {
    // Distinct per rewrite in practice: nanoseconds since the epoch, mixed with the process.
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    t ^ (std::process::id() as u64).rotate_left(40)
}

/// What reading the file again found.
pub(crate) enum Fresh {
    /// Nothing new.
    Same,
    /// These events were appended since the last read.
    More(Vec<Event>),
    /// The file was rewritten or removed: these are all its events now.
    Replaced(Vec<Event>),
}

/// The history file and how far this process has read it.
pub(crate) struct Log {
    path: PathBuf,
    /// The generation of the file as last read; `None` before the file exists.
    gen: Option<u64>,
    /// Bytes read so far: always the end of a whole line.
    read_to: u64,
}

impl Log {
    /// The log at `path`, with every event in it. A missing file is an empty history.
    #[cfg(test)]
    pub(crate) fn open(path: PathBuf) -> io::Result<(Log, Vec<Event>)> {
        let mut log = Log::at(path);
        let events = log.read_all()?;
        Ok((log, events))
    }

    /// The log at `path`, nothing read yet: the first `refresh` reads it all.
    pub(crate) fn at(path: PathBuf) -> Log {
        Log {
            path,
            gen: None,
            read_to: 0,
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// Every event in the file, read from the start.
    pub(crate) fn read_all(&mut self) -> io::Result<Vec<Event>> {
        self.gen = None;
        self.read_to = 0;
        let mut f = match File::open(&self.path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        Ok(self.take(&buf, true))
    }

    /// The events of the whole lines in `buf`, which starts at `read_to`; moves `read_to`
    /// past them.
    fn take(&mut self, buf: &[u8], from_start: bool) -> Vec<Event> {
        let whole = buf.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        let text = String::from_utf8_lossy(&buf[..whole]);
        let mut lines = text.lines();
        let mut events = Vec::new();
        if from_start {
            if let Some(first) = lines.next() {
                self.gen = Some(generation(first).unwrap_or(0));
                events.extend(parse_line(first));
            }
        }
        events.extend(lines.filter_map(parse_line));
        self.read_to += whole as u64;
        events
    }

    /// Read what other processes appended, or the whole file again if it was rewritten.
    pub(crate) fn refresh(&mut self) -> io::Result<Fresh> {
        let mut f = match File::open(&self.path) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if self.gen.is_none() && self.read_to == 0 {
                    return Ok(Fresh::Same);
                }
                self.gen = None;
                self.read_to = 0;
                return Ok(Fresh::Replaced(Vec::new()));
            }
            Err(e) => return Err(e),
        };
        let len = f.metadata()?.len();
        if len == self.read_to && self.gen.is_some() {
            // Same length: the same file unless it was rewritten to exactly this length,
            // which the first line tells.
            if self.first_gen(&mut f)? == self.gen {
                return Ok(Fresh::Same);
            }
        }
        if len < self.read_to || self.first_gen(&mut f)? != self.gen {
            let mut buf = Vec::new();
            f.seek(SeekFrom::Start(0))?;
            f.read_to_end(&mut buf)?;
            self.gen = None;
            self.read_to = 0;
            return Ok(Fresh::Replaced(self.take(&buf, true)));
        }
        f.seek(SeekFrom::Start(self.read_to))?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf)?;
        let events = self.take(&buf, false);
        Ok(if events.is_empty() {
            Fresh::Same
        } else {
            Fresh::More(events)
        })
    }

    fn first_gen(&self, f: &mut File) -> io::Result<Option<u64>> {
        f.seek(SeekFrom::Start(0))?;
        let mut head = [0u8; 64];
        let n = f.read(&mut head)?;
        let head = String::from_utf8_lossy(&head[..n]);
        Ok(head
            .lines()
            .next()
            .and_then(generation)
            .or(if n == 0 { None } else { Some(0) }))
    }

    /// The lock that keeps appends out of a rewrite.
    fn lock_file(&self) -> io::Result<File> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut name = self.path.as_os_str().to_owned();
        name.push(".lock");
        // Read as well as write: where flock is emulated with byte-range locks (NFS), a
        // shared lock needs a file open for reading.
        OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(name)
    }

    /// Hold the lock alone until the returned file is dropped: appends wait, from this and
    /// every other process. A rewrite takes it before it reads the events it will write.
    pub(crate) fn lock_alone(&self) -> io::Result<File> {
        let f = self.lock_file()?;
        retry(|| f.lock())?;
        Ok(f)
    }

    /// Append events. They are not taken as read: `refresh` returns them with whatever other
    /// processes appended, in the file's order.
    pub(crate) fn append(&self, events: &[Event]) -> io::Result<()> {
        // Shared, so appends never wait for each other. Where no lock file can be made, no
        // rewrite's temporary file can be either, so there is no rewrite to wait for.
        // A file system that cannot lock at all is treated the same way: the append goes
        // ahead unlocked rather than being lost.
        let lock = self.lock_file();
        if let Ok(l) = &lock {
            if let Err(e) = retry(|| l.lock_shared()) {
                if e.kind() != io::ErrorKind::Unsupported {
                    return Err(e);
                }
            }
        }
        let mut f = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        let mut text = String::new();
        let fresh = f.metadata()?.len() == 0;
        if fresh {
            let gen = new_generation();
            text.push_str(&format!("{MAGIC} {gen}\n"));
        }
        for e in events {
            text.push_str(&line(e));
        }
        // One write, so that another process's line never lands inside one of ours.
        f.write_all(text.as_bytes())
    }

    /// Replace the file with exactly `events`, under a new generation. The caller holds
    /// `lock_alone` from before it read the events these are made from.
    pub(crate) fn rewrite(&mut self, events: &[Event]) -> io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let gen = new_generation();
        let mut text = format!("{MAGIC} {gen}\n");
        for e in events {
            text.push_str(&line(e));
        }
        oskit::file::replace(&self.path, text.as_bytes())?;
        self.gen = Some(gen);
        self.read_to = text.len() as u64;
        Ok(())
    }
}

/// Run a blocking lock call again when a signal interrupted it.
fn retry(mut f: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    loop {
        match f() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            r => return r,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(at: i64, kind: Kind, path: &[u8], text: &str) -> Event {
        Event {
            at,
            kind,
            path: path.to_vec(),
            text: text.into(),
        }
    }

    #[test]
    fn any_path_round_trips() {
        let odd = [
            b"/plain/path.txt".to_vec(),
            b"/tab\there/new\nline\\back\rslash".to_vec(),
            b"/bad\xff\xfe utf8/\xc3".to_vec(),
            "/ünïcødé/日本".as_bytes().to_vec(),
            b"/looks\\xff/escaped".to_vec(),
        ];
        for p in odd {
            for kind in [Kind::Open, Kind::Seed(0.25), Kind::Unlower] {
                let e = ev(1_700_000_000, kind, &p, "typed\twith tab");
                let l = line(&e);
                assert_eq!(l.matches('\n').count(), 1, "{l:?}");
                assert_eq!(parse_line(l.trim_end_matches('\n')), Some(e));
            }
        }
    }

    #[test]
    fn unreadable_lines_are_skipped() {
        for l in [
            "",
            "# comment",
            "x\topen\t/a\t",
            "1\tfly\t/a\t",
            "1\topen\t\\q\t",
            "1\topen\t\t",
            "1\tseed -1\t/a\t",
        ] {
            assert_eq!(parse_line(l), None, "{l:?}");
        }
        // A missing text field reads as empty.
        assert_eq!(
            parse_line("5\topen\t/a"),
            Some(ev(5, Kind::Open, b"/a", ""))
        );
    }

    #[test]
    fn appends_from_another_process_are_read_and_a_rewrite_is_noticed() {
        let dir = testkit::TempDir::new();
        let p = dir.join("usage.tsv");
        let (mut mine, none) = Log::open(p.clone()).unwrap();
        assert!(none.is_empty());
        assert!(matches!(mine.refresh().unwrap(), Fresh::Same));
        mine.append(&[ev(1, Kind::Open, b"/a", "")]).unwrap();
        // Our own lines are read back like any other: the file was new, so all of it.
        match mine.refresh().unwrap() {
            Fresh::Replaced(v) => assert_eq!(v, vec![ev(1, Kind::Open, b"/a", "")]),
            _ => panic!("expected our own event"),
        }
        assert!(matches!(mine.refresh().unwrap(), Fresh::Same));

        let (mut theirs, all) = Log::open(p.clone()).unwrap();
        assert_eq!(all, vec![ev(1, Kind::Open, b"/a", "")]);
        theirs.append(&[ev(2, Kind::Reveal, b"/b", "b")]).unwrap();
        match mine.refresh().unwrap() {
            Fresh::More(v) => assert_eq!(v, vec![ev(2, Kind::Reveal, b"/b", "b")]),
            _ => panic!("expected the other process's event"),
        }

        // A half-written line waits until it is whole.
        let mut f = OpenOptions::new().append(true).open(&p).unwrap();
        f.write_all(b"3\topen\t/c").unwrap();
        assert!(matches!(mine.refresh().unwrap(), Fresh::Same));
        f.write_all(b"\t\n").unwrap();
        match mine.refresh().unwrap() {
            Fresh::More(v) => assert_eq!(v, vec![ev(3, Kind::Open, b"/c", "")]),
            _ => panic!("expected the finished line"),
        }

        // A rewrite, even to a longer file, is read again from the start.
        theirs
            .rewrite(&[
                ev(1, Kind::Open, b"/a", ""),
                ev(
                    9,
                    Kind::Open,
                    b"/zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz",
                    "",
                ),
            ])
            .unwrap();
        match mine.refresh().unwrap() {
            Fresh::Replaced(v) => assert_eq!(v.len(), 2),
            _ => panic!("expected the whole file again"),
        }
        std::fs::remove_file(&p).unwrap();
        assert!(matches!(mine.refresh().unwrap(), Fresh::Replaced(v) if v.is_empty()));
    }

    #[test]
    fn an_append_waits_for_a_rewrite_and_lands_in_the_new_file() {
        let dir = testkit::TempDir::new();
        let p = dir.join("usage.tsv");
        let (mut mine, _) = Log::open(p.clone()).unwrap();
        mine.append(&[ev(1, Kind::Open, b"/a", "")]).unwrap();
        let alone = mine.lock_alone().unwrap();
        let theirs = Log::at(p.clone());
        let append = std::thread::spawn(move || theirs.append(&[ev(2, Kind::Open, b"/b", "")]));
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!append.is_finished(), "the append waits");
        mine.rewrite(&[ev(1, Kind::Open, b"/a", "")]).unwrap();
        drop(alone);
        append.join().unwrap().unwrap();
        let (_, all) = Log::open(p.clone()).unwrap();
        assert_eq!(
            all,
            vec![ev(1, Kind::Open, b"/a", ""), ev(2, Kind::Open, b"/b", "")]
        );
    }
}
