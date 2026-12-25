//! What a file holds, as lines beside the list: the text of text files, documents and PDFs, and
//! the names in a folder.

use appcore::data;
use content::pool::{Config, Pool, Unread};
use content::skip::SkipList;
use engine::{FileType, Row};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// Bytes of a file's text that are read, and shown: some thousand lines.
const TEXT: usize = 256 << 10;
/// Names of a folder that are listed.
const NAMES: usize = 500;
/// Names that are read to find the first of them: a folder of a million is not read to its end.
const LOOKED: usize = 10_000;

/// What the pane shows under a file's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Body {
    Lines {
        lines: Vec<String>,
        /// Code, whose lines are known by their numbers.
        numbered: bool,
    },
    /// Why there are none.
    Says(String),
}

/// What reads files for the pane, each on a thread of its own: the last one asked for alone, once
/// the selection rests on it, so that a held arrow key reads none of those it passes.
///
/// They are read one after another. But a share that is gone may never answer: a read that takes
/// longer than `overdue` is left alone when another is asked for.
pub struct Previewer {
    ask: Sender<(u64, Row)>,
    /// The number of the last one asked for.
    newest: Arc<AtomicU64>,
}

const REST: Duration = Duration::from_millis(40);

impl Previewer {
    /// `read` gets the entry and what says that nobody wants it any more. What it finds goes to
    /// `tell`, with the number it was asked for by.
    pub fn new(
        overdue: Duration,
        read: impl Fn(&Row, &dyn Fn() -> bool) -> Option<Body> + Send + Sync + 'static,
        tell: impl Fn(u64, Body) + Clone + Send + 'static,
    ) -> Previewer {
        let (ask, asked) = channel::<(u64, Row)>();
        let newest = Arc::new(AtomicU64::new(0));
        let (read, last) = (Arc::new(read), Arc::clone(&newest));
        oskit::spawn("preview", move || {
            while let Ok(mut next) = asked.recv() {
                while let Ok(newer) = asked.recv_timeout(REST) {
                    next = newer;
                }
                let (n, row) = next;
                let (read, tell, last) = (Arc::clone(&read), tell.clone(), Arc::clone(&last));
                oskit::done_within(overdue, "preview-read", move || {
                    if let Some(body) = read(&row, &|| last.load(Ordering::Relaxed) != n) {
                        tell(n, body);
                    }
                });
            }
        });
        Previewer { ask, newest }
    }

    pub fn ask(&self, n: u64, row: Row) {
        self.newest.store(n, Ordering::Relaxed);
        let _ = self.ask.send((n, row));
    }
}

/// What reads documents: a helper process, this program started again (`content::worker`), so
/// that a file that hangs or crashes a decoder, or takes all memory, costs the helper. It starts
/// with the first of them.
#[derive(Default)]
pub struct Documents(OnceLock<Result<Pool, String>>);

impl Documents {
    /// The start of a document's text, and whether there is more; none once `stop` says that
    /// nobody wants it.
    fn text(&self, path: &Path, stop: &dyn Fn() -> bool) -> Option<Result<(String, bool), String>> {
        let start = || {
            let program = std::env::current_exe().map_err(|e| e.to_string())?;
            let mut config = Config::new(program);
            config.helpers = 1;
            // Only as far as it shows.
            config.setup.limits = content::Limits {
                max_file: 64 << 20,
                max_inflate: 16 << 20,
                max_text: TEXT,
            };
            Ok(Pool::new(config))
        };
        let pool = match self.0.get_or_init(start) {
            Ok(pool) => pool,
            Err(why) => return Some(Err(why.clone())),
        };
        // None is skipped for what it did before: the person selected it again.
        let skips = Mutex::new(SkipList::in_memory());
        let why = match pool.read(path, None, &skips, stop).0 {
            Ok(all) => return Some(Ok((all.text, all.cut))),
            Err(why) => why,
        };
        Some(Err(match why {
            Unread::Stopped => return None,
            Unread::Refused(why) => sentence(&why.to_string()),
            Unread::Unavailable(why) => sentence(&why),
            Unread::TimedOut => "It takes too long to read. Enter opens it.".into(),
            Unread::Crashed(_) | Unread::Skipped(_) => "Could not read it. Enter opens it.".into(),
        }))
    }
}

/// Read what there is to show of `row`; none once `stop` says that nobody wants it. Blocks: the
/// disk may be far away.
pub fn read(row: &Row, documents: &Documents, stop: &dyn Fn() -> bool) -> Option<Body> {
    use content::Kind;
    let read = if engine::apps::is_launcher(&row.path) {
        Err("An app. Enter starts it.".into())
    } else if row.is_dir {
        names(&row.path)
    } else {
        let text = match Kind::of(&row.path) {
            Some(Kind::Text) | None => start(&row.path),
            Some(_) => documents.text(&row.path, stop)?,
        };
        text.map(|(text, cut)| lines(&text, cut))
    };
    let numbered = FileType::of(row.is_dir, row.ext.as_bytes()) == FileType::Code;
    Some(match read {
        Ok(lines) if lines.iter().all(|l| l.is_empty()) => Body::Says("Empty.".into()),
        Ok(lines) => Body::Lines { lines, numbered },
        Err(why) => Body::Says(why),
    })
}

fn names(dir: &Path) -> Result<Vec<String>, String> {
    let all = std::fs::read_dir(dir).map_err(|e| e.to_string())?.flatten();
    Ok(first_names(all.map(|f| {
        let name = f.file_name().to_string_lossy().into_owned();
        (f.file_type().is_ok_and(|t| t.is_dir()), name)
    })))
}

/// The names that are listed of a folder's, each with whether it is a folder itself.
fn first_names(all: impl Iterator<Item = (bool, String)>) -> Vec<String> {
    let mut all: Vec<_> = all.take(LOOKED + 1).collect();
    let over = if all.len() > LOOKED { "over " } else { "" };
    all.truncate(LOOKED);
    all.sort_by_cached_key(|(dir, name)| (!dir, name.to_lowercase()));
    let more = all.len().saturating_sub(NAMES);
    let names = all.into_iter().take(NAMES);
    let mut lines: Vec<String> = names
        .map(|(dir, name)| data::shown(&name).into_owned() + if dir { "/" } else { "" })
        .collect();
    if more > 0 {
        lines.push(format!("… and {over}{} more", appcore::group(more as u64)));
    }
    lines
}

fn lines(text: &str, cut: bool) -> Vec<String> {
    let mut lines: Vec<String> = text
        .lines()
        .map(|l| data::shown(&l.replace('\t', "    ")).into_owned())
        .collect();
    if cut {
        // The last line may be cut in the middle, but shows if there is no other.
        if lines.len() > 1 {
            lines.pop();
        }
        lines.push("…".into());
    }
    lines
}

/// The start of a text file, and whether there is more.
fn start(path: &Path) -> Result<(String, bool), String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    // A pipe or a device would wait forever, or never end.
    if !meta.is_file() {
        return Err("Not a file.".into());
    }
    let mut bytes = Vec::new();
    let file = File::open(path).map_err(|e| e.to_string())?;
    file.take(TEXT as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let cut = bytes.len() == TEXT;
    if cut {
        // Up to a line's end: half a character would be read as damage.
        let end = bytes.iter().rposition(|&b| b == b'\n');
        bytes.truncate(end.map_or(TEXT, |i| i + 1));
    }
    match filetext::decode(&bytes, filetext::legacy(), TEXT) {
        Ok(d) if cut => {
            // One line alone may still end in half a character.
            let text = d.text.trim_end_matches(char::REPLACEMENT_CHARACTER);
            Ok((text.into(), true))
        }
        Ok(d) => Ok((d.text.into_owned(), d.more)),
        Err(filetext::Binary) => Err("Not text. Enter opens it.".into()),
    }
}

fn sentence(s: &str) -> String {
    let mut c = s.chars();
    let first = c.next().map(|c| c.to_uppercase().to_string());
    first.unwrap_or_default() + c.as_str() + "."
}

#[cfg(test)]
mod tests {
    use super::*;
    use appcore::data::row_on_disk;

    fn body(path: &Path) -> Body {
        let row = row_on_disk(path).unwrap();
        read(&row, &Documents::default(), &|| false).unwrap()
    }

    fn lines(path: &Path) -> Vec<String> {
        match body(path) {
            Body::Lines { lines, .. } => lines,
            Body::Says(why) => vec![format!("says {why}")],
        }
    }

    #[test]
    fn a_file_shows_its_text_and_a_folder_its_names() {
        let dir = testkit::TempDir::new();
        let put = |name: &str, text: &[u8]| {
            std::fs::write(dir.join(name), text).unwrap();
            dir.join(name)
        };
        let code = put("b.rs", b"fn a() {\n\tb\x1b[31m\n}\n");
        let got = body(&code);
        let Body::Lines { lines: l, numbered } = got else {
            panic!("{got:?}");
        };
        assert!(numbered && l[1].starts_with("    b") && !l[1].contains('\x1b'));
        assert_eq!(
            lines(&put("a.bin", b"\x01\0\0\x02\0")),
            ["says Not text. Enter opens it."]
        );
        assert_eq!(lines(&put("none", b"")), ["says Empty."]);
        std::fs::create_dir(dir.join("z")).unwrap();
        assert_eq!(lines(&dir), ["z/", "a.bin", "b.rs", "none"]);
    }

    #[test]
    fn a_long_file_shows_its_start() {
        let dir = testkit::TempDir::new();
        let line = "שורה ארוכה של טקסט\n";
        std::fs::write(dir.join("long.txt"), line.repeat(20_000)).unwrap();
        let l = lines(&dir.join("long.txt"));
        assert_eq!(l.last().unwrap(), "…");
        assert!(l.len() > 1_000 && l[..l.len() - 1].iter().all(|x| x == line.trim_end()));
        // One line alone, whose last letter is cut in half.
        std::fs::write(dir.join("one.txt"), "x".to_string() + &"ש".repeat(TEXT)).unwrap();
        let l = lines(&dir.join("one.txt"));
        assert_eq!((l.len(), l[1].as_str()), (2, "…"));
        assert!(l[0].len() == TEXT - 1 && l[0].ends_with('ש'));
    }

    #[test]
    fn a_big_folder_says_how_many_names_it_leaves_out() {
        let last = |n: usize| first_names((0..n).map(|i| (false, i.to_string()))).pop();
        assert_eq!(last(NAMES).unwrap(), "99");
        assert_eq!(last(NAMES + 1).unwrap(), "… and 1 more");
        assert_eq!(last(LOOKED).unwrap(), "… and 9,500 more");
        assert_eq!(last(LOOKED + 1).unwrap(), "… and over 9,500 more");
    }

    #[test]
    fn a_read_that_never_answers_holds_up_the_next_for_a_moment() {
        let (tell, told) = channel();
        let (_never, wait) = channel::<()>();
        let wait = Mutex::new(wait);
        let read = move |row: &Row, stop: &dyn Fn() -> bool| {
            if row.name == "gone" {
                let _ = wait.lock().unwrap().recv();
            }
            // A document given up says nothing.
            while row.name == "long" && !stop() {
                std::thread::sleep(Duration::from_millis(1));
            }
            (!stop()).then(|| Body::Says(row.name.clone()))
        };
        let overdue = Duration::from_millis(200);
        let previewer = Previewer::new(overdue, read, move |n, body| {
            let _ = tell.send((n, body));
        });
        let ask = |n, name: &str| {
            let path = format!("/d/{name}");
            previewer.ask(n, crate::tui::testing::file(&path).row);
        };
        let next = || told.recv_timeout(overdue * 100).unwrap();
        let says = |s: &str| Body::Says(s.into());
        ask(1, "gone");
        std::thread::sleep(REST * 3);
        ask(2, "passed");
        ask(3, "long");
        std::thread::sleep(overdue + REST * 3);
        ask(4, "last");
        assert_eq!(next(), (4, says("last")));
    }
}
