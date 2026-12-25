//! What an index of files' words tells of a search while it is typed: the files that hold the
//! words (`KnownFiles::look`), of which none is read but for the lines shown of a few.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::Duration;

use oskit::lock;

use super::{read_each, Recalled, TextSource, Words, SCANNED};
use crate::handle::{Hits, Pinned, Scope};
use crate::{fold_name, path_of, Engine, Fold, Handle, Query, Row, Sort, SortBy};

/// Files looked at between two looks whether to stop.
const PAGE: usize = if cfg!(test) { 16 } else { 4096 };

/// How often one who waits for the files to be listed looks whether to stop.
const ASK_STOP: Duration = Duration::from_millis(10);

/// The files that hold a search's words, as an index of files' words has it.
pub struct KnownInside {
    files: Arc<KnownFiles>,
    /// Those of `files` that hold every word.
    found: Vec<u32>,
    /// Those of `found` whose scanned pages hold them (`Recalled::Scanned`).
    scanned: Vec<u32>,
    known: u64,
    words: Words,
}

/// Every file in the folders an index is of that the rest of a search finds: the same for each
/// letter typed of its words (`Engine::known_files`). Listed once, by the first who asks.
pub struct KnownFiles {
    engine: Engine,
    /// The search without its words, and what it reads the index by.
    all: Handle,
    folders: Vec<PathBuf>,
    source: Arc<dyn TextSource>,
    listed: OnceLock<Listed>,
    /// Whether someone lists them now, and who waits for that.
    listing: Mutex<bool>,
    ended: Condvar,
    /// Whether nobody wants them any more, which ends the listing.
    over: Box<dyn Fn() -> bool + Send + Sync>,
}

struct Listed {
    parts: Vec<(Handle, Hits)>,
    /// Each file's part and its place there, in the search's order; and what the index knows it
    /// by.
    files: Vec<(u32, u32)>,
    ids: Vec<u64>,
}

impl Engine {
    /// The files among which to look for the words of `q`, a `content:` search, going by the
    /// text source's index alone (`TextSource::recall`): those in the folders that is of
    /// (`TextSource::recalls`) that the rest of `q` finds. `None` where there is no such index,
    /// or it cannot tell.
    ///
    /// Cheap: they are listed when they are first looked in, which takes about 1 ms for each
    /// 2,000. Keep them for the next letter (`KnownFiles::serves`). `over` says, from any
    /// thread, that nobody wants them any more.
    pub fn known_files(
        &self,
        q: &Query,
        sort: Sort,
        over: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Option<Arc<KnownFiles>> {
        let source = self.text_source()?;
        let folders = source.recalls();
        if folders.is_empty() || q.content.is_empty() {
            return None;
        }
        let mut names = q.clone();
        names.content.clear();
        let all = self.search_query(names, sort);
        // The index ignores accents: where they count, a file is to be read to tell.
        (all.fold == Fold::Bare).then(|| {
            Arc::new(KnownFiles {
                engine: self.clone(),
                all,
                folders,
                source,
                listed: OnceLock::new(),
                listing: Mutex::new(false),
                ended: Condvar::new(),
                over: Box::new(over),
            })
        })
    }
}

impl KnownFiles {
    /// Whether these do for `new` too: the same search but for its words, in the same order and
    /// folders. What changed on disk between the two is not asked (`is_current`).
    pub fn serves(&self, new: &KnownFiles) -> bool {
        let of = |f: &KnownFiles| (f.all.sort, f.all.fold);
        of(self) == of(new) && self.all.q == new.all.q && self.folders == new.folders
    }

    /// Whether they are of the index as it is now (`Engine::is_current`).
    pub fn is_current(&self) -> bool {
        self.engine.is_current(&self.all)
    }

    /// List them, for a look that will come. Off the interface thread, as `look`.
    pub fn begin(&self) {
        self.list(&|| false);
    }

    /// Those that hold the words of `q`, the `content:` search they are of or one that differs
    /// only in its words. A file the index tells nothing certain of is left out. `None` once
    /// `stop` says so; the listing goes on then, as the next letter's look waits for it.
    pub fn look(
        self: &Arc<Self>,
        q: &Query,
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Option<KnownInside> {
        let words = Words::new(&q.content, self.all.fold);
        let listed = self.list(stop)?;
        let recall = self.source.recall(&words.texts(), stop)?;
        let (mut found, mut scanned) = (Vec::new(), Vec::new());
        let mut known = 0;
        for (i, &id) in listed.ids.iter().enumerate() {
            if i.is_multiple_of(PAGE) && stop() {
                return None;
            }
            let told = recall.of(id);
            known += u64::from(told != Recalled::Unknown);
            if matches!(told, Recalled::Holds | Recalled::Scanned) {
                found.push(i as u32);
            }
            if told == Recalled::Scanned {
                scanned.push(i as u32);
            }
        }
        Some(KnownInside {
            files: self.clone(),
            found,
            scanned,
            known,
            words,
        })
    }

    /// The files, listed now by the first who asks, whatever `stop` says; the others wait for
    /// it, until `stop`.
    fn list(&self, stop: &dyn Fn() -> bool) -> Option<&Listed> {
        /// Ends the wait of the others, also when the listing panics.
        struct Listing<'a>(&'a KnownFiles);
        impl Drop for Listing<'_> {
            fn drop(&mut self) {
                *lock(&self.0.listing) = false;
                self.0.ended.notify_all();
            }
        }
        let mut listing = lock(&self.listing);
        loop {
            if let Some(l) = self.listed.get() {
                return Some(l);
            }
            if (self.over)() {
                return None;
            }
            if !*listing {
                break;
            }
            if stop() {
                return None;
            }
            let waited = self.ended.wait_timeout(listing, ASK_STOP);
            listing = waited.unwrap_or_else(|e| e.into_inner()).0;
        }
        *listing = true;
        drop(listing);
        let _listing = Listing(self);
        let listed = self.every_file()?;
        Some(self.listed.get_or_init(|| listed))
    }

    /// The files that `all` finds in `folders`; `None` once they are `over`.
    fn every_file(&self) -> Option<Listed> {
        let (all, sort) = (&self.all, self.all.sort);
        let mut scopes = all.beneath(&self.folders)?;
        if sort.descending {
            scopes.reverse();
        }
        let several = scopes.len() > 1;
        // Making every file's row takes twice as long as the rest.
        let of_rows = several && !Key::is_of_file(sort.by);
        let (mut parts, mut keys) = (Vec::new(), Vec::new());
        let (mut files, mut ids) = (Vec::new(), Vec::new());
        for scope in scopes {
            let mut q = all.q.clone();
            if scope.is_some() {
                q.scope = scope;
            }
            let h = self.engine.search_query(q, sort);
            let Some(hits) = h.every_file_with(self.source.extensions()) else {
                continue;
            };
            for at in (0..hits.len()).step_by(PAGE) {
                if (self.over)() {
                    return None;
                }
                let page = at..hits.len().min(at + PAGE);
                let part = parts.len() as u32;
                if of_rows {
                    for (i, r) in page.clone().zip(h.rows_at(&hits, page)) {
                        files.push((part, i as u32));
                        ids.push(self.source.recall_id(&r.path, r.size, r.modified));
                        keys.push(Key::of(&r, sort.by));
                    }
                    continue;
                }
                h.files_at(&hits, page, &mut |i, path, size, modified| {
                    files.push((part, i as u32));
                    ids.push(self.source.recall_id(path, size, modified));
                    if several {
                        keys.push(Key::of_file(path, size, modified, sort.by));
                    }
                    true
                });
            }
            parts.push((h, hits));
        }
        if several {
            // Each part is in order already, which equal keys keep.
            let mut order: Vec<u32> = (0..files.len() as u32).collect();
            order.sort_by(|&a, &b| {
                let (a, b) = (&keys[a as usize], &keys[b as usize]);
                match sort.descending {
                    true => b.cmp(a),
                    false => a.cmp(b),
                }
            });
            files = order.iter().map(|&i| files[i as usize]).collect();
            ids = order.iter().map(|&i| ids[i as usize]).collect();
        }
        files.shrink_to_fit();
        ids.shrink_to_fit();
        Some(Listed { parts, files, ids })
    }
}

/// What the rows of several folders are ordered by. Folders come in the order of their paths, so
/// by `Path` there is nothing to tell apart; owners are not either, as a row has only their names.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Key {
    Number(Option<i128>),
    Text(Vec<u8>),
}

impl Key {
    /// Whether a file's path, size and time are enough for its key (`of_file`).
    fn is_of_file(by: SortBy) -> bool {
        use SortBy::*;
        matches!(by, Name | Size | Modified | Path | Owner)
    }

    fn of_file(path: &Path, size: u64, modified: i64, by: SortBy) -> Key {
        match by {
            SortBy::Name => {
                let name = path.file_name().unwrap_or_default();
                Key::Text(fold_name(name.as_encoded_bytes(), Fold::Case))
            }
            SortBy::Size => Key::Number(Some(size.into())),
            SortBy::Modified => Key::Number(Some(modified.into())),
            _ => Key::Number(None),
        }
    }

    fn of(r: &Row, by: SortBy) -> Key {
        match by {
            SortBy::Created => Key::Number(r.created.map(Into::into)),
            SortBy::Accessed => Key::Number(r.accessed.map(Into::into)),
            SortBy::Type => Key::Text(r.type_label().to_ascii_lowercase().into_bytes()),
            SortBy::Extension => Key::Text(r.ext.clone().into_bytes()),
            SortBy::Marks => Key::Number(r.flags.map(Into::into)),
            _ => Key::of_file(&r.path, r.size, r.modified, by),
        }
    }
}

impl std::fmt::Debug for KnownInside {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (count, known) = (self.count(), self.known);
        write!(f, "KnownInside {{ {count} of {known} }}")
    }
}

impl KnownInside {
    fn listed(&self) -> &Listed {
        self.files.listed.get().expect("listed to be looked in")
    }

    /// The files it was found among, for the next look.
    pub fn files(&self) -> &Arc<KnownFiles> {
        &self.files
    }

    /// How many files hold the words.
    pub fn count(&self) -> u64 {
        self.found.len() as u64
    }

    /// How many files the index tells of, whether they hold the words or not: a `content:`
    /// search need not read them.
    pub fn known(&self) -> u64 {
        self.known
    }

    pub fn rows(&self, offset: usize, limit: usize) -> Vec<Row> {
        let end = offset.saturating_add(limit).min(self.found.len());
        (offset.min(end)..end).filter_map(|i| self.row(i)).collect()
    }

    fn row(&self, i: usize) -> Option<Row> {
        let listed = self.listed();
        let (part, at) = listed.files[self.found[i] as usize];
        let (h, hits) = &listed.parts[part as usize];
        h.rows_at(hits, std::iter::once(at as usize)).pop()
    }

    /// The lines that show the words in `rows(offset, limit)`'s files, each given to `put` with
    /// its place among those as soon as it is read: which takes long for some. Empty for a file
    /// that does not hold them any more, or cannot be read now. Until all are, or `stop`.
    pub fn read_lines(
        &self,
        offset: usize,
        limit: usize,
        stop: &(dyn Fn() -> bool + Sync),
        put: &(dyn Fn(usize, String) + Sync),
    ) {
        let rows = self.rows(offset, limit);
        let scanned = |i: &usize| self.scanned.binary_search(&self.found[offset + i]).is_ok();
        let (scanned, read): (Vec<usize>, Vec<usize>) = (0..rows.len()).partition(scanned);
        scanned.into_iter().for_each(|i| put(i, SCANNED.into()));
        let source = &*self.files.source;
        let shared = read.iter().any(|&i| source.on_share(&rows[i].path));
        read_each(
            source,
            &self.words,
            (read.len(), shared),
            &|i| Some(rows[read[i]].clone()),
            stop,
            &|i, line| put(read[i], line.into()),
        );
    }
}

impl Handle {
    /// Where to look for what is beneath one of `folders` too, which are written as the index
    /// has them: a folder to search in place of the query's own, or `None` for the query as it
    /// is; in the order of their paths. A folder that the index does not have is left out. `None`
    /// when the query's own folder is not there.
    fn beneath(&self, folders: &[PathBuf]) -> Option<Vec<Option<PathBuf>>> {
        let snap = self.snap.as_ref()?;
        if self.q.scope_names.is_some() {
            return Some(vec![None]);
        }
        let own = match (self.scope(), snap) {
            (Scope::All, _) => Vec::new(),
            (Scope::Folder(id), Pinned::Snap(s)) => s.folder_names(*id),
            (Scope::Path(names), _) => names.to_vec(),
            _ => return None,
        };
        let mut out: Vec<Vec<Vec<u8>>> = Vec::new();
        for f in folders {
            let names = ingest::plain_components(f);
            let names = match (names.starts_with(&own), own.starts_with(&names)) {
                (true, _) => names,
                (_, true) => own.clone(),
                _ => continue,
            };
            let refs: Vec<&[u8]> = names.iter().map(Vec::as_slice).collect();
            // Looked for on the disk otherwise, which may be asleep or gone.
            let there = match snap {
                Pinned::Snap(s) => s.folder_by_path(&refs).is_some(),
                Pinned::Tiny(t) => t.has_folder(&refs),
            };
            if there && !out.iter().any(|o| names.starts_with(o)) {
                out.retain(|o| !o.starts_with(&names));
                out.push(names);
            }
        }
        out.sort_by_cached_key(|names| -> Vec<_> {
            names.iter().map(|n| fold_name(n, Fold::Case)).collect()
        });
        let path = |names: Vec<Vec<u8>>| {
            let refs: Vec<&[u8]> = names.iter().map(Vec::as_slice).collect();
            Some(path_of(&refs))
        };
        Some(out.into_iter().map(path).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{engine_with, readable, Fake};
    use super::*;
    use crate::Query;

    fn parse(text: &str) -> Query {
        crate::parse(text, 0).unwrap()
    }

    fn look(e: &Engine, q: &Query, sort: Sort) -> Option<KnownInside> {
        e.known_files(q, sort, || false)?.look(q, &|| false)
    }

    /// Folders of the test tree that have files `f` reads in them.
    fn folders(e: &Engine) -> Vec<PathBuf> {
        let rows = e.search("", Sort::default()).unwrap().rows(0, 1 << 20);
        let mut out: Vec<PathBuf> = rows.iter().map(|r| r.folder.clone()).collect();
        out.sort();
        out.dedup();
        out.retain(|f| f != Path::new("/r"));
        assert!(out.len() > 10, "{}", out.len());
        out
    }

    /// It is what the search itself finds in the folders, less what the index does not tell of,
    /// in every order, in all of them or in the folder searched; and no file is read for it.
    #[test]
    fn what_is_known_is_what_the_search_finds_there() {
        let e = engine_with(Fake::new().into(), Default::default());
        let all = folders(&e);
        let chosen = vec![
            all[1].clone(),
            all[all.len() / 2].clone(),
            all[1].join("not there"),
            all[all.len() - 1].clone(),
        ];
        let f = Arc::new(Fake::recalling(chosen.clone(), 4));
        e.set_text_source(Some(f.clone()), Default::default());
        let sorts = [
            SortBy::Name,
            SortBy::Path,
            SortBy::Size,
            SortBy::Modified,
            SortBy::Type,
            SortBy::Extension,
        ];
        let inner = all[1].display();
        let mut some = 0;
        for names in ["", "a", "ext:md", &format!("in:\"{inner}\""), "in:\"/r\" b"] {
            for (by, descending) in sorts.iter().flat_map(|s| [(*s, false), (*s, true)]) {
                let sort = Sort { by, descending };
                let q = parse(&format!("{names} content:needle"));
                let k = look(&e, &q, sort).unwrap();
                let rows = e.search(names, sort).unwrap().rows(0, 1 << 20);
                let there =
                    |r: &&Row| readable(&*f, r) && chosen.iter().any(|c| r.path.starts_with(c));
                let there: Vec<&Row> = rows.iter().filter(there).collect();
                let told = |r: &Row| f.told(&r.path);
                let known = there.iter().filter(|r| told(r) != Recalled::Unknown);
                assert_eq!(k.known(), known.count() as u64);
                let mut want: Vec<&Row> = there.clone();
                want.retain(|r| told(r) == Recalled::Holds);
                let got = k.rows(0, usize::MAX);
                assert_eq!(k.count(), got.len() as u64);
                some += got.len();
                // Files that are equal by the order may come in any, as they do in the search.
                let keys = |rows: &mut dyn Iterator<Item = &Row>| -> Vec<_> {
                    rows.map(|r| Key::of(r, by)).collect()
                };
                assert!(
                    keys(&mut got.iter()) == keys(&mut want.iter().copied()),
                    "{names:?} {sort:?}"
                );
                let paths = |rows: &mut dyn Iterator<Item = &Row>| -> Vec<PathBuf> {
                    let mut out: Vec<_> = rows.map(|r| r.path.clone()).collect();
                    out.sort();
                    out
                };
                assert_eq!(paths(&mut got.iter()), paths(&mut want.iter().copied()));
                assert_eq!(k.rows(1, 2), got[1.min(got.len())..3.min(got.len())]);
            }
        }
        assert!(some > 100, "{some}");
        assert_eq!(f.read(), 0);
    }

    #[test]
    fn a_line_on_a_scanned_page_is_not_looked_for() {
        let f = Arc::new(Fake::recalling(vec!["/r".into()], u64::MAX).scanning(2));
        let e = engine_with(f.clone(), Default::default());
        let k = look(&e, &parse("content:needle"), Sort::default()).unwrap();
        let rows = k.rows(1, 12);
        let lines = Mutex::new(vec![String::new(); rows.len()]);
        k.read_lines(1, 12, &|| false, &|i, line| lock(&lines)[i] = line);
        let scanned = |r: &Row| f.told(&r.path) == Recalled::Scanned;
        let want: Vec<&str> = rows
            .iter()
            .map(|r| {
                if scanned(r) {
                    SCANNED
                } else {
                    "Hello NEEDLE world"
                }
            })
            .collect();
        assert_eq!(lock(&lines)[..], want[..]);
        let read = rows.iter().filter(|r| !scanned(r)).count();
        assert!(read > 0 && read < rows.len());
        assert_eq!(f.read(), read);
    }

    /// The lines are read when they are asked for, as many as that.
    #[test]
    fn lines_are_read_for_the_rows_asked_for() {
        let f = Arc::new(Fake::recalling(vec!["/r".into()], u64::MAX));
        let e = engine_with(f.clone(), Default::default());
        let q = parse("content:needle");
        let k = look(&e, &q, Sort::default()).unwrap();
        assert!(k.count() > 20);
        let lines = |offset, stop: bool| {
            let lines = Mutex::new(Vec::new());
            let put = |i, line| lock(&lines).push((i, line));
            k.read_lines(offset, 5, &|| stop, &put);
            let mut lines = lines.into_inner().unwrap();
            lines.sort();
            lines
        };
        assert_eq!(lines(0, true), []);
        let before = f.read();
        let line = "Hello NEEDLE world".to_string();
        assert_eq!(lines(2, false), [0, 1, 2, 3, 4].map(|i| (i, line.clone())));
        assert_eq!(f.read() - before, 5);
        assert_eq!(lines(usize::MAX, false), []);
    }

    /// A slow file holds back its own line alone.
    #[test]
    fn a_line_comes_as_soon_as_it_is_read() {
        let of = |f| engine_with(f, Default::default());
        let folders = || vec![PathBuf::from("/r")];
        let q = parse("content:needle");
        let e = of(Arc::new(Fake::recalling(folders(), u64::MAX)));
        let slow = look(&e, &q, Sort::default()).unwrap().rows(0, 1);
        let f = Arc::new(Fake::recalling(folders(), u64::MAX).slow(slow[0].path.clone()));
        let k = look(&of(f.clone()), &q, Sort::default()).unwrap();
        let came = Mutex::new(Vec::new());
        k.read_lines(0, 5, &|| false, &|i, _| {
            let mut came = lock(&came);
            came.push(i);
            if came.len() == 4 {
                f.release();
            }
        });
        let came = came.into_inner().unwrap();
        assert_eq!((came.len(), came.last()), (5, Some(&0)), "{came:?}");
    }

    /// There is nothing to show without folders, without a word, when stopped, where the folder
    /// searched is not there, and where accents count, which the index does not keep.
    #[test]
    fn it_tells_nothing_where_it_cannot() {
        let source = |recalls: &[&str]| {
            let folders = recalls.iter().map(PathBuf::from).collect();
            Arc::new(Fake::recalling(folders, u64::MAX))
        };
        let e = engine_with(source(&["/r"]), Default::default());
        let known = |text: &str| look(&e, &parse(text), Sort::default()).map(|k| k.count());
        assert!(known("content:needle").unwrap() > 20);
        assert_eq!(known("needle"), None);
        assert_eq!(known("content:needle in:\"/r/not there\""), None);
        let q = parse("content:needle");
        let files = |over: bool| e.known_files(&q, Sort::default(), move || over).unwrap();
        assert!(files(true).look(&q, &|| false).is_none());
        assert!(files(false).look(&q, &|| true).is_none());
        e.set_match_accents(true);
        assert_eq!(known("content:needle"), None);
        e.set_match_accents(false);
        e.set_text_source(Some(source(&["/elsewhere"])), Default::default());
        assert_eq!(known("content:needle"), Some(0));
        e.set_text_source(Some(source(&[])), Default::default());
        assert_eq!(known("content:needle"), None);
    }

    /// The files listed for one search serve the next while only its words differ, and say
    /// when something was published since.
    #[test]
    fn files_listed_once_serve_other_words() {
        let folders = vec![PathBuf::from("/r")];
        let e = engine_with(Arc::new(Fake::recalling(folders, 4)), Default::default());
        let sort = Sort::default();
        let q = parse("content:needle");
        let files = |text: &str, sort| e.known_files(&parse(text), sort, || false).unwrap();
        let first = files("content:needle", sort);
        let found = first.look(&q, &|| false).unwrap();
        assert!(first.serves(&files("content:other", sort)));
        let again = first.look(&q, &|| false).unwrap();
        assert_eq!(again.rows(0, usize::MAX), found.rows(0, usize::MAX));
        assert!(!first.serves(&files("a content:needle", sort)));
        let by_size = Sort {
            by: SortBy::Size,
            ..sort
        };
        assert!(!first.serves(&files("content:needle", by_size)));
        assert!(first.is_current());
        drop(e.install(crate::tests::base_of(&crate::tests::tree(12, 100))));
        assert!(!first.is_current() && first.serves(&files("content:needle", sort)));
        assert!(look(&e, &q, sort).unwrap().known() < found.known());
    }

    /// Each letter typed past while they are listed leaves the listing to go on, for the last
    /// one: they are listed once, and by one alone.
    #[test]
    fn a_listing_goes_on_for_the_next_letter() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
        let folders = vec![PathBuf::from("/r")];
        let e = engine_with(Arc::new(Fake::recalling(folders, 4)), Default::default());
        let q = parse("content:needle");
        // Asked before each page: how many pages were listed, and the first held until all look.
        let (asked, go) = (
            Arc::new(AtomicUsize::new(0)),
            Arc::new(AtomicBool::new(false)),
        );
        let over = {
            let (asked, go) = (asked.clone(), go.clone());
            move || {
                asked.fetch_add(1, SeqCst);
                while !go.load(SeqCst) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                false
            }
        };
        let alone = look(&e, &q, Sort::default()).unwrap();
        let files = e.known_files(&q, Sort::default(), over).unwrap();
        std::thread::scope(|s| {
            // Typed past as soon as it began.
            let first = s.spawn(|| files.look(&q, &|| true).is_none());
            while asked.load(SeqCst) == 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
            go.store(true, SeqCst);
            let last = s.spawn(|| files.look(&q, &|| false).map(|k| k.count()));
            assert!(first.join().unwrap());
            assert_eq!(last.join().unwrap(), Some(alone.count()));
        });
        let pages = asked.load(SeqCst);
        assert_eq!(files.look(&q, &|| false).unwrap().count(), alone.count());
        assert_eq!(asked.load(SeqCst), pages, "listed for good");
    }

    /// One that panics lets go of those who wait for it.
    #[test]
    fn a_listing_that_fails_is_tried_by_the_next() {
        use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
        let folders = vec![PathBuf::from("/r")];
        let e = engine_with(Arc::new(Fake::recalling(folders, 4)), Default::default());
        let q = parse("content:needle");
        let asked = AtomicUsize::new(0);
        let over = move || {
            // Asked before it begins, and then for its first page.
            assert!(asked.fetch_add(1, SeqCst) != 1, "a panic to survive");
            false
        };
        let files = e.known_files(&q, Sort::default(), over).unwrap();
        let begin = || std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| files.begin()));
        assert!(begin().is_err());
        assert!(files.look(&q, &|| false).unwrap().count() > 0);
    }

    /// Nothing is listed for a folder that the index does not have yet, until it has.
    #[test]
    fn a_folder_that_comes_to_the_index_is_looked_through() {
        let folders = vec![PathBuf::from("/r/new")];
        let f = Fake::recalling(folders, u64::MAX);
        let e = engine_with(Arc::new(f), Default::default());
        let q = parse("content:needle");
        let ask = || e.known_files(&q, Sort::default(), || false).unwrap();
        let none = ask();
        assert_eq!(none.look(&q, &|| false).unwrap().known(), 0);
        let mut es = crate::tests::tree(12, 100);
        let root = es.iter().position(|e| e.name == b"r").unwrap();
        let dir = es.len();
        for (parent, name) in [(root, "new"), (dir, "a.txt"), (dir, "b.txt")] {
            es.push(crate::tests::E {
                parent: parent as u32,
                name: name.into(),
                is_dir: name == "new",
                size: 1,
                modified: 1,
            });
        }
        drop(e.install(crate::tests::base_of(&es)));
        assert!(!none.is_current());
        assert_eq!(ask().look(&q, &|| false).unwrap().known(), 2);
    }
}
