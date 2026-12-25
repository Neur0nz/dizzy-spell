//! Searches inside files with an index of their words against the same searches without one:
//! the same rows in the same order, with the same lines, whatever part of the files the index
//! has, and after they change.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use content::index::Index;
use content::pool::{Config, Pool};
use content::session::Session;
use content::skip::SkipList;
use engine::{ContentGuard, Engine, Row, Shares, Sort, TextSource, Unread};
use reader::Reader;
use testkit::{Rng, TempDir};

mod reader;

/// Counts the files read.
struct Counted(Reader, AtomicUsize);

impl TextSource for Counted {
    fn extensions(&self) -> &[&[u8]] {
        self.0.extensions()
    }
    fn text(
        &self,
        path: &Path,
        size: u64,
        modified: i64,
        stop: &dyn Fn() -> bool,
        take: &mut dyn FnMut(&str) -> bool,
    ) -> Result<(), Unread> {
        self.1.fetch_add(1, Relaxed);
        self.0.text(path, size, modified, stop, take)
    }
    fn recall(
        &self,
        words: &[String],
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Option<Box<dyn engine::Recall>> {
        self.0.recall(words, stop)
    }
    fn recall_id(&self, path: &Path, size: u64, modified: i64) -> u64 {
        self.0.recall_id(path, size, modified)
    }
}

fn reader(dir: &TempDir, index: Option<Arc<Index>>) -> Arc<Counted> {
    let mut c = Config::new(env!("CARGO_BIN_EXE_dizzy-content").into());
    c.helpers = 2;
    let texts = dir.join(format!("texts-{}", index.is_some()));
    let session = Session::new(Pool::new(c), SkipList::in_memory(), Some(&texts));
    let reader = Reader {
        session,
        index,
        shares: Shares::now(),
        all_shared: false,
    };
    Arc::new(Counted(reader, AtomicUsize::new(0)))
}

const WORDS: [&str; 26] = [
    "budget",
    "Budgets",
    "budg",
    "2027",
    "report",
    "Report-7",
    "naïve",
    "NAIVE",
    "cafe\u{301}",
    "שלום",
    "ושלום",
    "日本語",
    "本",
    "x_1",
    "a",
    "the",
    "annual",
    "e.g.",
    "ไทย",
    "Straße",
    "жук",
    "C++",
    "0xDEAD",
    "end",
    "τω\u{342}\u{345}",
    "και",
];

fn text(r: &mut Rng) -> String {
    let mut t = String::new();
    for _ in 0..r.below(30) {
        t.push_str(r.pick(&WORDS));
        t.push_str(r.pick(&[" ", " ", " ", "  ", "\n", ", ", "", "\t"]));
    }
    t
}

/// One of the files the app reads, some of which give no text. Changed an hour ago or, with
/// `now`, just now.
fn write(root: &Path, i: usize, now: bool, r: &mut Rng) {
    let words = text(r);
    let ext = *r.pick(&["txt", "md", "html", "csv", "docx", "jpg", "fodt.txt"]);
    let bytes = match ext {
        "txt" if r.below(6) == 0 => vec![0, 1, 2, 0, 0, 7],
        "txt" if r.below(6) == 0 => {
            let units = std::iter::once(0xFEFF).chain(words.encode_utf16());
            units.flat_map(u16::to_le_bytes).collect()
        }
        "html" => format!("<p title='budget'>{words}</p><b>bud</b>get").into_bytes(),
        // Not a document.
        "docx" => b"budget".to_vec(),
        _ => words.into_bytes(),
    };
    let dir = root.join(format!("d{}", i % 5));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{i}.{ext}"));
    std::fs::write(&path, bytes).unwrap();
    if !now {
        let ago = SystemTime::now() - Duration::from_secs(3600 + r.below(1000));
        let file = std::fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(ago).unwrap();
    }
}

/// A search for one to three words or phrases, or parts of them.
fn query(r: &mut Rng) -> String {
    let mut q = String::from(*r.pick(&["", "", "1 ", "ext:txt ", "accents: "]));
    for _ in 0..=r.below(3) {
        let mut words = r.pick(&WORDS).to_string();
        for _ in 0..r.below(3) {
            words = format!("{words} {}", r.pick(&WORDS));
        }
        let c: Vec<char> = words.chars().collect();
        let from = r.below(c.len() as u64) as usize;
        let to = (from + 2 + r.below(12) as usize).min(c.len());
        let part: String = match r.below(2) {
            0 => words,
            _ => c[from..to].iter().collect(),
        };
        if !part.trim().is_empty() {
            q.push_str(&format!("content:\"{part}\" "));
        }
    }
    q
}

/// The rows of a search and their lines, and how many files could not be read.
fn found(e: &Engine, q: &str) -> (Vec<(String, String)>, u64) {
    let h = e.search(q, Sort::default()).expect(q);
    h.count();
    let rows = h.rows(0, usize::MAX >> 1);
    let lines = h.read_hit_lines(0, rows.len(), &|| false);
    assert_eq!(rows.len(), lines.len(), "{q}");
    let rows = rows.iter().zip(lines);
    let rows = rows.map(|(r, l)| (r.path.display().to_string(), l.expect("read now")));
    let unread = h.content_progress().map_or(0, |p| p.unread);
    (rows.collect(), unread)
}

fn files(e: &Engine) -> Vec<Row> {
    let h = e.search("file:", Sort::default()).unwrap();
    let rows = h.rows(0, usize::MAX >> 1);
    let read = |r: &Row| content::extensions().contains(&r.ext.as_bytes());
    rows.into_iter().filter(read).collect()
}

fn searches_agree(seed: u64) {
    let mut r = Rng(seed);
    let (dir, root) = (TempDir::new(), TempDir::new());
    (0..120).for_each(|i| write(&root, i, false, &mut r));
    let index = Arc::new(Index::open(&dir.join("index")).unwrap());
    let (plain, known) = (reader(&dir, None), reader(&dir, Some(index.clone())));
    let engines = [plain.clone(), known.clone()].map(|source| {
        let e = Engine::new(vec![root.to_path_buf()]);
        e.set_text_source(Some(source), ContentGuard::default());
        e
    });
    let [one, two] = &engines;
    for round in 0..4 {
        engines.iter().for_each(|e| e.index_now());
        let mut all = files(two);
        match round {
            // Nothing, part of the files, and then what is new or changed since.
            0 => {}
            1 => {
                let half = all.split_off(all.len() / 2);
                assert_eq!(known.0.learn(&half), half.len());
            }
            _ => {
                let has = index.files();
                let id = |r: &Row| content::index::Id::of(&r.path, r.size, r.modified);
                all.retain(|r| !has.has(id(r)));
                // Those that changed just now may change again within the second.
                assert!(known.0.learn(&all) < all.len() || round < 3);
            }
        }
        let mut some = 0;
        for _ in 0..testkit::scaled(60) {
            let q = query(&mut r);
            let want = found(one, &q);
            assert_eq!(found(two, &q), want, "{q:?}, round {round}, seed {seed}");
            some += usize::from(!want.0.is_empty());
        }
        assert!(some > 0, "every search found nothing");
        // Changed, gone and new.
        for _ in 0..20 {
            let i = r.below(140) as usize;
            for f in files(one)
                .iter()
                .filter(|f| f.name.starts_with(&format!("{i}.")))
            {
                std::fs::remove_file(&f.path).ok();
            }
            write(&root, i, round == 2 && i.is_multiple_of(2), &mut r);
        }
    }
    let (plain, known) = (plain.1.load(Relaxed), known.1.load(Relaxed));
    assert!(
        known < plain * 2 / 3,
        "{known} files read, {plain} without an index"
    );
}

#[test]
fn searches_agree_1() {
    searches_agree(1);
}

#[test]
fn searches_agree_2() {
    searches_agree(2);
}

#[test]
fn searches_agree_3() {
    searches_agree(3);
}
