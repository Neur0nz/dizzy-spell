//! Experiment: the app's own search engine in a web page, over a made-up home folder.
//!
//! Built for `wasm32-wasip1`, whose clock and random numbers a page provides in some lines of
//! JavaScript (`demo/engine.js`). A page has one thread, so changes are applied by hand
//! (`Engine::install_by_hand`). Text goes in through `room`, and answers come out as JSON.

mod made_up;

use engine::layout::{tables, Pair};
use engine::{ContentGuard, Engine, Recall, Recalled, Row, Sort, SortBy, TextSource, Unread};
use index_core::{BuildOptions, FirstIndex, Publisher, Snapshot, Writer, WriterOptions};
use made_up::{Home, BY_HAND};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const HOME: &str = "/home/you";

struct Page {
    engine: Engine,
    writer: Writer,
    publisher: Publisher<Snapshot>,
    keyboards: Pair,
}

thread_local! {
    static PAGE: RefCell<Option<Page>> = const { RefCell::new(None) };
    static ROOM: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

/// The texts of the files written by hand.
struct Texts;

fn by_hand(path: &Path) -> Option<usize> {
    let below = path.to_str()?.strip_prefix(HOME)?.strip_prefix('/')?;
    BY_HAND.iter().position(|f| f.0 == below)
}

/// Says of every other file that it holds nothing, so that only these are read.
impl Recall for Texts {
    fn of(&self, id: u64) -> Recalled {
        match id {
            0 => Recalled::Lacks,
            _ => Recalled::Unknown,
        }
    }
}

impl TextSource for Texts {
    fn extensions(&self) -> &[&[u8]] {
        &[b"docx", b"pdf", b"md", b"xlsx"]
    }

    fn text(
        &self,
        path: &Path,
        _: u64,
        _: i64,
        _: &dyn Fn() -> bool,
        take: &mut dyn FnMut(&str) -> bool,
    ) -> Result<(), Unread> {
        if let Some(i) = by_hand(path) {
            take(BY_HAND[i].3);
        }
        Ok(())
    }

    fn recall(&self, _: &[String], _: &(dyn Fn() -> bool + Sync)) -> Option<Box<dyn Recall>> {
        Some(Box::new(Texts))
    }

    fn recall_id(&self, path: &Path, _: u64, _: i64) -> u64 {
        by_hand(path).map_or(0, |i| i as u64 + 1)
    }
}

fn now() -> i64 {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    t.map_or(0, |d| d.as_secs() as i64)
}

fn install(mut index: FirstIndex) -> usize {
    let mut opt = BuildOptions::default();
    opt.packed = true;
    let snapshot = index.snapshot(&opt).expect("the names in a folder differ");
    drop(index);
    let engine = Engine::new(vec![PathBuf::from(HOME)]);
    let guard = ContentGuard {
        files: u64::MAX,
        bytes: u64::MAX,
        ..ContentGuard::default()
    };
    engine.set_text_source(Some(Arc::new(Texts)), guard);
    let entries = snapshot.stats().living_rows as usize;
    let (writer, publisher) = engine.install_by_hand(snapshot, WriterOptions::default());
    let keyboards = Pair::new(tables::us(), tables::hebrew());
    PAGE.set(Some(Page {
        engine,
        writer,
        publisher,
        keyboards,
    }));
    entries
}

fn shown(r: &Row, words: &[String]) -> Value {
    json!({
        "name": r.name, "folder": r.folder.to_string_lossy(), "dir": r.is_dir, "size": r.size,
        "modified": r.modified, "ext": r.ext, "type": r.type_label(),
        "marks": appcore::data::hits(&r.name, words),
    })
}

/// What the page shows for `text`.
fn answer(page: &Page, text: &str, sort: Sort, offset: usize, limit: usize) -> Value {
    let sum = match text.trim().strip_prefix('=') {
        Some(rest) => Some(appcore::sums::forced(rest)),
        None => appcore::sums::clear(text).map(Ok),
    };
    let sum = sum.map(|s| match s {
        Ok(a) => json!({ "shown": a.shown, "note": a.note }),
        Err(e) => json!({ "error": e }),
    });
    let q = match engine::parse(text, now()) {
        Ok(q) => q,
        Err(e) => return json!({ "error": e.to_string(), "sum": sum }),
    };
    let (mut words, other) = (q.name_texts(), page.keyboards.other_reading(&q));
    let mut h = page.engine.search_query(q, sort);
    let (mut rows, mut read) = (h.rows(offset, limit), None);
    if let (true, Some(o)) = (rows.is_empty(), other) {
        let there = page.engine.search_query(o.query, sort);
        let found = there.rows(offset, limit);
        if !found.is_empty() {
            (h, rows, words) = (there, found, o.words);
            read = Some(words.join(" "));
        }
    }
    let similar = match rows.len() < 5 && offset == 0 {
        true => page.engine.similar(&h, 5),
        false => Vec::new(),
    };
    json!({
        "count": h.count(), "sum": sum, "read": read,
        "rows": rows.iter().map(|r| shown(r, &words)).collect::<Vec<_>>(),
        "lines": h.hit_lines(offset, limit),
        "similar": similar.iter().map(|s| shown(&s.row, &[])).collect::<Vec<_>>(),
        "refused": h.refused().map(|r| format!("{r:?}")),
    })
}

/// Room for `len` bytes from the page. The answer of a call is read from here too.
#[no_mangle]
pub extern "C" fn room(len: usize) -> *mut u8 {
    ROOM.with_borrow_mut(|r| {
        r.clear();
        r.resize(len, 0);
        r.as_mut_ptr()
    })
}

fn told(answer: Value) -> usize {
    ROOM.with_borrow_mut(|r| {
        *r = answer.to_string().into_bytes();
        r.len()
    })
}

/// Where the last answer is.
#[no_mangle]
pub extern "C" fn at() -> *const u8 {
    ROOM.with_borrow(|r| r.as_ptr())
}

/// Make a home folder of `n` entries and index it; how many there are.
#[no_mangle]
pub extern "C" fn make(n: usize, seed: u32) -> usize {
    let mut home = Home::new(HOME, now());
    home.fill(HOME, n, seed.into());
    install(home.index)
}

/// Index the list in the room (`Home::from_list`); 0 when it cannot be read.
#[no_mangle]
pub extern "C" fn load() -> usize {
    let list = ROOM.with_borrow_mut(std::mem::take);
    let Some(home) = std::str::from_utf8(&list)
        .ok()
        .and_then(|l| Home::from_list(l, now()))
    else {
        return 0;
    };
    drop(list);
    install(home.index)
}

/// Search for the text in the room; the length of the answer.
#[no_mangle]
pub extern "C" fn search(by: u32, descending: u32, offset: usize, limit: usize) -> usize {
    let text = ROOM.with_borrow(|r| String::from_utf8_lossy(r).into_owned());
    let by = [
        SortBy::Name,
        SortBy::Path,
        SortBy::Size,
        SortBy::Modified,
        SortBy::Type,
    ][by.min(4) as usize];
    let sort = Sort {
        by,
        descending: descending != 0,
    };
    PAGE.with_borrow(|p| match p {
        Some(page) => told(answer(page, &text, sort, offset, limit)),
        None => 0,
    })
}

/// Put, or remove when `size` is negative, the file whose path is in the room, as a change on the
/// disk would; whether anything changed.
#[no_mangle]
pub extern "C" fn change(size: f64) -> u32 {
    let path = ROOM.with_borrow(|r| String::from_utf8_lossy(r).into_owned());
    PAGE.with_borrow_mut(|p| {
        let Some(p) = p else { return 0 };
        let (folder, name) = path.rsplit_once('/').unwrap_or(("", &path));
        let parts: Vec<&[u8]> = folder
            .split('/')
            .filter(|s| !s.is_empty())
            .map(str::as_bytes)
            .collect();
        let Some(folder) = p.writer.resolve(&parts) else {
            return 0;
        };
        if size < 0.0 {
            p.writer.remove(folder, name.as_bytes());
        } else if p
            .writer
            .put_file(folder, name.as_bytes(), size as u64, now())
            .is_err()
        {
            return 0;
        }
        let Some(next) = p.writer.publish() else {
            return 0;
        };
        let version = next.version();
        p.publisher.publish(next, version);
        1
    })
}
