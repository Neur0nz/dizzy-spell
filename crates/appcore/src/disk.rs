//! What the disk space window shows, without a toolkit: one folder of the index at a time, its
//! treemap, its contents by size with folders that open in place, its largest files and its
//! files by type, all of it or only what a search matches.
//!
//! The window says what it wants to show (`Ask`) and `load` makes it (`Page`), off the
//! interface thread. A page is made from the one before: what the ask did not change is kept,
//! so that a scroll or an opened folder costs a few rows, and a change on the disk one message
//! with everything new in it.

use crate::data::{self, Item};
use crate::rest::{Beside, FromTable, Measured, Node, Rest};
use crate::tidy::{Extra, Found, Rule};
use crate::treemap::{self, Area, Kid, Look, Map, Tree, What, KINDS};
use engine::{
    Engine, ExtTotal, Handle, Indexed, Lens, QueryWatch, Sort, Space, SpaceFolder, SpaceItem,
    SpaceKind, SpaceWhat, Sums,
};
use oskit::path::{below, key};
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

mod lists;
mod load;
mod page;
mod state;

use lists::{by_kind, contents, largest, suggestions, tidy_lines};
pub use load::load;
use page::entry;
pub use page::{Boxes, Entry, KindTotal, Line, Page, Picture, Pixels, Selected, Suggestion};
use state::{Child, Seen, State, Weighed};
pub use state::{FolderAt, OnDrive};

/// The largest files listed.
pub const LARGEST: usize = 1000;

/// After a page took this long to make, the next one for a change on the disk waits this many
/// times as long, so that following the disk takes at most a part of one core.
const REST: u32 = 5;

/// The least time between two pages for changes on the disk, and with a search weighed.
const GAP: Duration = Duration::from_secs(1);
const LENS_GAP: Duration = Duration::from_secs(2);

/// The lists under the treemap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    /// What the folder holds, the largest first; its folders open in place.
    #[default]
    Contents,
    Largest,
    Types,
    /// What can likely go, by why (`tidy::Rule`); each opens in place.
    Tidy,
}

impl Tab {
    pub const ALL: [Tab; 4] = [Tab::Contents, Tab::Largest, Tab::Types, Tab::Tidy];

    pub fn label(self) -> &'static str {
        match self {
            Tab::Contents => "Contents",
            Tab::Largest => "Largest files",
            Tab::Types => "By type",
            Tab::Tidy => "Clean up",
        }
    }
}

pub fn kind_name(kind: SpaceKind) -> &'static str {
    match kind {
        SpaceKind::Media => "Video & music",
        SpaceKind::Pictures => "Images",
        SpaceKind::Code => "Code & builds",
        SpaceKind::Documents => "Documents",
        SpaceKind::Archives => "Archives & installers",
        SpaceKind::Apps => "Apps & disk images",
        SpaceKind::Other => "Other",
    }
}

/// The place of `kind` among the colours (`Palette::kinds`).
pub fn kind_index(kind: SpaceKind) -> usize {
    let at = SpaceKind::ALL.iter().position(|&k| k == kind);
    at.unwrap_or(KINDS - 1)
}

/// What the window wants to show.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Ask {
    /// The folder looked at; empty for all that is indexed.
    pub folder: PathBuf,
    /// A search: only what it matches is weighed. Empty for everything.
    pub lens: String,
    pub tab: Tab,
    /// The folders open in place in the contents.
    pub open: HashSet<PathBuf>,
    /// The rules open in place among what can go, and what they found.
    pub rules: HashSet<Rule>,
    pub found: Arc<Found>,
    pub selected: Option<PathBuf>,
    /// The treemap's size, once known.
    pub area: Option<Area>,
    /// The treemap's colours.
    pub colours: treemap::Look,
    /// The rows of the list in view.
    pub rows: Range<usize>,
}

/// Stops a `load`, from another thread. Once that has made its page, stopping does nothing.
#[derive(Default)]
pub struct Stop {
    watch: QueryWatch,
    search: Mutex<Option<Arc<Handle>>>,
}

impl Stop {
    pub fn stop(&self) {
        self.watch.stop();
        let search = self.search.lock();
        if let Some(h) = &*search.unwrap_or_else(PoisonError::into_inner) {
            h.cancel();
        }
    }

    pub fn stopped(&self) -> bool {
        self.watch.stopped()
    }

    /// Thousandths done of a pass that takes a while.
    pub fn progress(&self) -> Option<u32> {
        self.watch.progress()
    }

    fn searching(&self, h: &Arc<Handle>) {
        *self.search.lock().unwrap_or_else(PoisonError::into_inner) = Some(h.clone());
        // Stopped just before.
        if self.stopped() {
            h.cancel();
        }
    }

    /// The page is made: its search is the page's from now on, and stopping no longer cancels
    /// it. `false` if it was stopped before that.
    fn finish(&self) -> bool {
        let mut search = self.search.lock().unwrap_or_else(PoisonError::into_inner);
        *search = None;
        !self.stopped()
    }
}

/// Why there is no page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum No {
    Stopped,
    /// The first index is not complete, so no folder has a size.
    NoIndex,
    /// The search cannot be weighed, and why.
    Lens(String),
}

/// How long a change on the disk still waits for a page, with `shown` on screen, where the last
/// look at the index as it was then ended at `at` and took `took`. With none on screen there is
/// no least time: the first page comes as soon as there is an index.
pub fn due(shown: Option<&Page>, took: Duration, at: Instant, now: Instant) -> Duration {
    let least = match shown {
        None => Duration::ZERO,
        Some(p) if p.ask.lens.is_empty() => GAP,
        Some(_) => LENS_GAP,
    };
    let rest = (took * REST).max(least);
    rest.saturating_sub(now.saturating_duration_since(at))
}

/// The folders from the top of the index down to `folder`, each with its name.
pub fn crumbs(folder: &Path) -> Vec<(String, PathBuf)> {
    let mut v: Vec<(String, PathBuf)> = folder
        .ancestors()
        .filter_map(|p| {
            // On Windows `C:\` has no name of its own, on Unix `/` is the top itself.
            let name = match p.file_name() {
                Some(n) => n.to_string_lossy().into_owned(),
                None if cfg!(windows) && !p.as_os_str().is_empty() => {
                    p.display().to_string().trim_end_matches('\\').to_string()
                }
                None => return None,
            };
            Some((data::shown(&name).into_owned(), p.to_path_buf()))
        })
        .collect();
    v.push((TOP.into(), PathBuf::new()));
    v.reverse();
    v
}

/// The name of the top of the index.
pub const TOP: &str = if cfg!(windows) {
    "This PC"
} else {
    "This computer"
};

/// The folder above `folder` in `crumbs`.
pub fn above(folder: &Path) -> Option<PathBuf> {
    let mut all = crumbs(folder);
    all.pop();
    all.pop().map(|(_, p)| p)
}

/// The folder a new window opens on: the indexed place, if there is one, or all of them.
pub fn start(engine: &Engine) -> PathBuf {
    match &engine.roots()[..] {
        [one] => one.clone(),
        _ => PathBuf::new(),
    }
}

/// `part` of `whole` in words: "35%", "0.4%", "<0.1%".
pub fn share(part: u64, whole: u64) -> String {
    if part == 0 || whole == 0 {
        return "0%".into();
    }
    let p = part as f64 / whole as f64 * 100.0;
    if p >= 9.95 {
        format!("{p:.0}%")
    } else if p >= 0.05 {
        format!("{p:.1}%")
    } else {
        "<0.1%".into()
    }
}

#[cfg(test)]
mod tests {
    use super::state::on_drives;
    use super::*;

    /// A small tree on the disk, indexed.
    struct Disk {
        engine: Engine,
        dir: testkit::TempDir,
        /// Nothing measured.
        none: Arc<Beside>,
    }

    fn disk(files: &[(&str, usize)]) -> Disk {
        let dir = testkit::TempDir::new();
        write(&dir, files);
        let engine = Engine::new(vec![dir.to_path_buf()]);
        engine.index_once();
        over(dir, engine)
    }

    fn over(dir: testkit::TempDir, engine: Engine) -> Disk {
        Disk {
            dir,
            engine,
            none: Arc::default(),
        }
    }

    fn write(dir: &Path, files: &[(&str, usize)]) {
        for (path, size) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![0; *size]).unwrap();
        }
    }

    const FILES: &[(&str, usize)] = &[
        ("films/long.mkv", 40_000),
        ("films/short.mkv", 9_000),
        ("films/old/first.mp4", 20_000),
        ("code/main.rs", 700),
        ("code/target/main.o", 30_000),
        ("notes.txt", 5_000),
        ("empty.txt", 0),
    ];

    impl Disk {
        fn ask(&self) -> Ask {
            Ask {
                folder: self.dir.to_path_buf(),
                area: Some(Area {
                    width: 400,
                    height: 300,
                    scale: 1.0,
                }),
                rows: 0..20,
                ..Ask::default()
            }
        }

        fn load(&self, ask: Ask, old: Option<&Page>) -> Page {
            load(&self.engine, &self.none, ask, old, true, &Stop::default()).unwrap()
        }

        fn with(&self, beside: &Arc<Beside>, ask: Ask, old: Option<&Page>) -> Page {
            load(&self.engine, beside, ask, old, false, &Stop::default()).unwrap()
        }

        /// What lies beside the index in `dirs`, drives of their own, measured.
        fn measured(&self, dirs: &[&Path], fold_under: u64, largest: usize) -> Arc<Beside> {
            self.beside(dirs, fold_under, largest, true)
        }

        fn beside(
            &self,
            dirs: &[&Path],
            fold_under: u64,
            largest: usize,
            outside: bool,
        ) -> Arc<Beside> {
            let mut beside = Beside::default();
            for dir in dirs {
                let places = engine::real_roots(&self.engine.roots());
                let indexed = self.engine.indexed(places);
                let print = indexed.print(dir);
                let how = engine::MeasureOptions {
                    fold_under,
                    largest,
                    ..crate::rest::options(indexed, outside)
                };
                let measure = engine::measure(dir, &how).unwrap().unwrap();
                beside.drives.push((dir.to_path_buf(), 1_000));
                beside.measured.push(Arc::new(Measured {
                    at: 0,
                    drive: 1_000,
                    print,
                    outside,
                    measure,
                }));
            }
            Arc::new(beside)
        }
    }

    fn seen(p: &Page) -> Vec<(u16, String, u64)> {
        let name = |i| p.entry(i).unwrap().name.clone();
        let lines = p.lines().iter().enumerate();
        lines.map(|(i, l)| (l.depth, name(i), l.size)).collect()
    }

    fn want(lines: &[(u16, &str, u64)]) -> Vec<(u16, String, u64)> {
        let lines = lines.iter();
        lines.map(|&(d, n, s)| (d, n.to_string(), s)).collect()
    }

    /// Blocks, which is what files take on every file system the tests run on.
    const K: usize = 64 << 10;

    #[test]
    fn what_was_measured_joins_the_index() {
        let dir = testkit::TempDir::new();
        let files = [
            ("home/u/film.mkv", 3 * K),
            ("home/other/big.zip", 10 * K),
            ("home/a.txt", K),
            ("sys/lib/one.so", 5 * K),
            ("sys/lib/two.so", 4 * K),
            ("sys/x/small", K),
        ];
        write(&dir, &files);
        let engine = Engine::new(vec![dir.join("home/u")]);
        engine.index_once();
        let d = over(dir, engine);
        let rest = d.measured(&[&d.dir], 2 * K as u64, 2);
        let k = |n: usize| (n * K) as u64;

        let mut ask = d.ask();
        ask.open = ["home", "home/other", "sys"].map(|p| d.dir.join(p)).into();
        let p = d.with(&rest, ask.clone(), None);
        assert_eq!((p.bytes, p.files), (k(24), 6));
        assert_eq!(
            seen(&p),
            want(&[
                (0, "home", k(14)),
                (1, "other", k(10)),
                (2, "big.zip", k(10)),
                (1, "u", k(3)),
                (1, "1 smaller file", k(1)),
                (0, "sys", k(10)),
                (1, "lib", k(9)),
                (1, "1 smaller file", k(1)),
            ])
        );
        let counts: Vec<_> = p.lines().iter().map(|l| l.files).collect();
        assert_eq!(counts[..4], [Some(3), Some(1), None, Some(1)]);
        // The entry of a folder in both says all it holds, as its line does.
        assert_eq!(p.entry(0).unwrap().row.size, k(14));
        let kinds: u64 = p.kinds.iter().map(|k| k.bytes).sum();
        assert_eq!(kinds, k(24));
        let map = &p.picture.as_ref().unwrap().map;
        let boxes = map.tiles.iter().filter(|t| t.up == 0 && t.item.is_some());
        assert_eq!(boxes.map(|t| t.size).sum::<u64>(), k(24));

        // What stands for many cannot be selected, nor is it a path that is there.
        let mut q = p.clone();
        assert!(!q.select_line(4) && q.selected.is_none());
        assert!(!p.entry(4).unwrap().row.path.exists());
        assert!(q.select_line(2));
        ask.selected = Some(d.dir.join("sys/lib"));
        let q = d.with(&rest, ask.clone(), Some(&p));
        assert_eq!(q.selected.as_ref().unwrap().line, Some(6));

        // The index and what was measured, one list; the many are not in it.
        ask.tab = Tab::Largest;
        let q = d.with(&rest, ask.clone(), Some(&q));
        let names: Vec<String> = seen(&q).into_iter().map(|l| l.1).collect();
        assert_eq!(names, ["big.zip", "one.so", "film.mkv"]);

        // Into a folder that is only measured, and up to the top of it all.
        ask.tab = Tab::Contents;
        ask.folder = d.dir.join("sys");
        let q = d.with(&rest, ask.clone(), Some(&q));
        assert_eq!((q.bytes, q.files), (k(10), 3));
        assert!(q.types.is_empty());
        ask.folder = PathBuf::new();
        assert_eq!(d.with(&rest, ask.clone(), None).bytes, k(24));

        // A search is weighed over the index alone, and an old page is not taken for one
        // with another measure.
        ask.folder = d.dir.to_path_buf();
        ask.lens = "film".into();
        let q = d.with(&rest, ask.clone(), Some(&p));
        assert_eq!((q.bytes, q.whole), (k(3), k(3)));
        ask.lens.clear();
        assert_eq!(d.with(&d.none, ask, Some(&p)).bytes, k(3));
        assert!(p.indexed(&d.dir.join("home/u/film.mkv")));
        assert!(!p.indexed(&d.dir.join("home")) && !p.indexed(&d.dir.join("sys")));
    }

    /// Measured from the drive's own table, a folder that is not the person's to list has a size,
    /// and what the index could not read is not missing any more.
    #[cfg(unix)]
    #[test]
    fn a_closed_folder_has_its_size_and_says_that_it_is_closed() {
        use std::os::unix::fs::PermissionsExt;
        let d = disk(&[("app/main.js", 100), ("app/theirs/x", 1)]);
        let theirs = d.dir.join("app/theirs");
        let shut = |mode| {
            std::fs::set_permissions(&theirs, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        shut(0);
        d.engine.index_once();
        let listed = std::fs::read_dir(&theirs).is_ok();
        let mut ask = d.ask();
        ask.open = ["app"].map(|p| d.dir.join(p)).into();
        let before = d.with(&d.none, ask.clone(), None);
        // The administrator lists it all the same.
        assert_eq!(before.at_least, !listed);

        let mut rest = d.beside(&[&d.dir], 0, 2, true);
        let all = Arc::get_mut(&mut rest).unwrap();
        let m = Arc::get_mut(&mut all.measured[0]).unwrap();
        m.measure.from_table = true;
        let sums = engine::Sums {
            bytes: 7 * K as u64,
            files: 3,
            ..Default::default()
        };
        let top = m.measure.folders[0].clone();
        let folder = |name: &Path, parent, closed| engine::MeasuredFolder {
            name: name.into(),
            parent,
            sums,
            closed,
            at_least: false,
            folded: 0,
        };
        m.measure.folders = vec![
            folder(&top.name, 0, false),
            folder(Path::new("app"), 0, false),
            folder(Path::new("theirs"), 1, true),
        ];
        let p = d.with(&rest, ask.clone(), None);
        assert!(!p.at_least && !p.closed);
        assert!(p.lines().iter().all(|l| !l.at_least));
        assert_eq!(p.lines()[1].size - 7 * K as u64, u64::from(listed));
        // Nor above the drive. A search is weighed over the index, which lacks it still.
        for (folder, lens, least) in [
            (PathBuf::new(), "", false),
            (d.dir.to_path_buf(), "main", !listed),
            (PathBuf::new(), "main", !listed),
        ] {
            let ask = Ask {
                folder,
                lens: lens.into(),
                ..ask.clone()
            };
            let p = d.with(&rest, ask, None);
            assert_eq!(p.at_least, least);
            assert_eq!(p.lines()[0].at_least, least);
        }
        ask.folder = theirs.clone();
        let p = d.with(&rest, ask, None);
        assert!(p.closed && !p.at_least);
        let names: Vec<String> = seen(&p).into_iter().map(|l| l.1).collect();
        assert!(
            names.contains(&"3 files only an administrator can see".into()),
            "{names:?}"
        );
        shut(0o755);
    }

    #[test]
    fn what_the_index_skips_shows_among_what_it_has() {
        let d = disk(&[
            ("app/main.js", 100),
            ("app/node_modules/x/x.js", 3 * K),
            ("app/.git/pack", K),
            ("app/lib/.git/pack", K),
            ("app/lib/a", 200),
        ]);
        let rest = d.beside(&[&d.dir], 2 * K as u64, 2, false);
        let k = |n: usize| (n * K) as u64;
        let mut ask = d.ask();
        ask.open = ["app", "app/lib", "app/node_modules"]
            .map(|p| d.dir.join(p))
            .into();
        let p = d.with(&rest, ask, None);
        assert_eq!((p.bytes, p.files), (k(5) + 300, 5));
        assert_eq!(
            seen(&p),
            want(&[
                (0, "app", k(5) + 300),
                (1, "node_modules", k(3)),
                (2, "x", k(3)),
                // With that of `lib`, which is too small to keep.
                (1, "2 files the index skips", k(2)),
                (1, "lib", 200),
                (2, "a", 200),
                (1, "main.js", 100),
            ])
        );
        assert!(p.indexed(&d.dir.join("app/node_modules")));
        assert_eq!(p.measured_of(&d.dir.join("app/node_modules")), (k(3), 1));
        assert_eq!(p.measured_of(&d.dir.join("app/main.js")), (0, 0));
    }

    #[test]
    fn what_was_measured_is_made_into_a_tree_once() {
        let d = disk(FILES);
        let away = disk(&[("big", 3 * K)]);
        let rest = d.measured(&[&away.dir], 0, 5);
        let p = d.with(&rest, d.ask(), None);
        // The drives said again how large they are: another `Beside`, and the same measures.
        let again = Arc::new(Beside {
            measured: rest.measured.clone(),
            drives: rest.drives.clone(),
        });
        let q = d.with(&again, d.ask(), Some(&p));
        assert!(!p.is_with(&again) && q.is_with(&again));
        assert!(Arc::ptr_eq(&p.state.rest, &q.state.rest));
        assert!(Arc::ptr_eq(&p.state.space, &q.state.space));
        assert!(Arc::ptr_eq(&p.types, &q.types));
        // The drive is gone.
        let gone = Arc::new(Beside {
            measured: rest.measured.clone(),
            drives: Vec::new(),
        });
        let mut ask = d.ask();
        ask.folder = PathBuf::new();
        assert!(d.with(&again, ask.clone(), Some(&q)).bytes > 104_700);
        assert_eq!(d.with(&gone, ask, Some(&q)).bytes, 104_700);
    }

    #[test]
    fn a_drive_has_what_the_index_has_on_it_and_not_on_those_in_it() {
        let d = disk(FILES);
        let top = d.dir.to_path_buf();
        let of = |tops: &[&str]| {
            let drives = tops.iter().map(|t| (top.join(t), 1_000)).collect();
            let measured = Vec::new();
            Arc::new(Beside { measured, drives })
        };
        let mut ask = d.ask();
        ask.folder = d.dir.join("films/old");
        let p = d.with(&of(&["", "films", "code"]), ask, None);
        let seen: Vec<_> = p.drives().iter().map(|d| (d.indexed, d.whole)).collect();
        assert_eq!(seen, [(5_000, true), (69_000, true), (30_700, true)]);
        assert_eq!(p.drive().unwrap().path, d.dir.join("films"));

        // Places on one, another drive between them.
        let places = ["films/old", "code"].map(|p| d.dir.join(p));
        let engine = Engine::new(places.into());
        engine.index_once();
        let d = over(d.dir, engine);
        let mut ask = d.ask();
        ask.folder = d.dir.join("code");
        let p = d.with(&of(&["", "films"]), ask, None);
        let seen: Vec<_> = p.drives().iter().map(|d| (d.indexed, d.whole)).collect();
        assert_eq!(seen, [(30_700, false), (20_000, false)]);
        assert_eq!(p.drive().unwrap().path, d.dir.join(""));
        // What is on a share mounted there is not on the drive.
        let s = &p.state;
        let share = [d.dir.join("code")];
        let less = on_drives(&s.space, &s.indexed.places, &share, &s.beside, &s.rest);
        assert_eq!((less[0].indexed, less[1].indexed), (0, 20_000));

        // The top of everything is on Unix the top of a drive, whatever drive the places are on.
        if cfg!(unix) {
            let mut all = of(&[""]).drives.clone();
            all.push(("/".into(), 1_000));
            let beside = Arc::new(Beside {
                measured: Vec::new(),
                drives: all,
            });
            let p = d.with(&beside, Ask::default(), None);
            assert_eq!(p.drive().unwrap().path, Path::new("/"));
            assert_eq!(p.drive().unwrap().indexed, 0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_that_leads_elsewhere_by_now_is_followed_there() {
        let d = disk(&[("first/a.txt", 1), ("there/b.txt", 5)]);
        let (way, there) = (d.dir.join("way"), d.dir.join("there"));
        std::os::unix::fs::symlink(d.dir.join("first"), &way).unwrap();
        let engine = Engine::new(vec![way.clone()]);
        engine.index_once();
        let d = over(d.dir, engine);
        let p = d.with(&Arc::default(), Ask::default(), None);
        assert!(!p.indexed(&there.join("b.txt")));
        std::fs::remove_file(&way).unwrap();
        std::os::unix::fs::symlink(&there, &way).unwrap();
        d.engine.index_once();
        let p = d.load(Ask::default(), Some(&p));
        assert!(p.indexed(&there.join("b.txt")));
    }

    #[cfg(unix)]
    #[test]
    fn a_place_chosen_by_a_link_is_known_by_its_real_path() {
        let d = disk(FILES);
        let way = d.dir.with_extension("way");
        let _ = std::fs::remove_file(&way);
        std::os::unix::fs::symlink(d.dir.join("films"), &way).unwrap();
        let engine = Engine::new(vec![way.clone()]);
        engine.index_once();
        let d = over(d.dir, engine);
        let mut ask = d.ask();
        ask.folder = way.clone();
        let p = d.with(&d.measured(&[&d.dir], 0, 5), ask, None);
        std::fs::remove_file(&way).unwrap();
        assert_eq!(p.places(), [d.dir.join("films")]);
        assert!(p.indexed(&p.entry(0).unwrap().row.path));
        let on = p.drive().unwrap();
        assert_eq!((on.indexed, on.whole), (69_000, false));
        let measured = on.measured.as_ref().unwrap();
        assert_eq!(measured.sums().files, 4);
    }

    #[test]
    fn a_folder_lists_what_it_holds_by_size_and_opens_in_place() {
        let d = disk(FILES);
        let p = d.load(d.ask(), None);
        assert_eq!((p.bytes, p.files, p.whole), (104_700, 7, 104_700));
        assert_eq!(
            seen(&p),
            want(&[
                (0, "films", 69_000),
                (0, "code", 30_700),
                (0, "notes.txt", 5_000),
                (0, "empty.txt", 0),
            ])
        );
        assert_eq!(p.lines()[0].files, Some(3));
        let mut ask = d.ask();
        ask.open.insert(d.dir.join("films"));
        ask.open.insert(d.dir.join("films/old"));
        // Not beneath an open folder: it opens once that is.
        ask.open.insert(d.dir.join("code/target"));
        ask.selected = Some(d.dir.join("films/short.mkv"));
        let q = d.load(ask, Some(&p));
        assert_eq!(
            seen(&q),
            want(&[
                (0, "films", 69_000),
                (1, "long.mkv", 40_000),
                (1, "old", 20_000),
                (2, "first.mp4", 20_000),
                (1, "short.mkv", 9_000),
                (0, "code", 30_700),
                (0, "notes.txt", 5_000),
                (0, "empty.txt", 0),
            ])
        );
        assert_eq!(q.lines()[1].of, 69_000);
        let s = q.selected.as_ref().unwrap();
        assert_eq!((s.line, s.item.name.as_str()), (Some(4), "short.mkv"));
        // Its box is the file's.
        let map = &q.picture.as_ref().unwrap().map;
        let tile = &map.tiles[s.tile.unwrap() as usize];
        assert_eq!((tile.size, tile.folder), (9_000, None));
        // The same map and types as before, not made again.
        assert!(Arc::ptr_eq(
            p.picture.as_ref().unwrap(),
            q.picture.as_ref().unwrap()
        ));
        assert!(Arc::ptr_eq(&p.types, &q.types));
    }

    #[test]
    fn the_largest_files_come_in_order_from_every_depth() {
        let d = disk(FILES);
        let ask = Ask {
            tab: Tab::Largest,
            ..d.ask()
        };
        let p = d.load(ask, None);
        assert_eq!(
            seen(&p),
            want(&[
                (0, "long.mkv", 40_000),
                (0, "main.o", 30_000),
                (0, "first.mp4", 20_000),
                (0, "short.mkv", 9_000),
                (0, "notes.txt", 5_000),
                (0, "main.rs", 700),
            ])
        );
        let tree = Weighed(&p.state);
        let at = p.state.folder(&d.dir).unwrap();
        let two = largest(&tree, at, 2, &Stop::default()).unwrap();
        assert_eq!(two, p.lines()[..2]);
    }

    /// What only a cloud service has is listed and counted as files, takes up nothing, and its
    /// size is given apart.
    #[test]
    fn what_is_online_only_takes_up_nothing() {
        let d = disk(FILES);
        let films = d.dir.join("films");
        let (long, first) = (films.join("long.mkv"), films.join("old/first.mp4"));
        d.engine.pretend_online(&[&long, &first]);
        let ask = Ask {
            folder: films.clone(),
            ..d.ask()
        };
        let p = d.load(ask.clone(), None);
        assert_eq!((p.bytes, p.files, p.online), (9_000, 3, 60_000));
        let lines = |p: &Page| -> Vec<(String, u64, u64)> {
            let name = |i| p.entry(i).unwrap().name.clone();
            let lines = p.lines().iter().enumerate();
            lines.map(|(i, l)| (name(i), l.size, l.online)).collect()
        };
        let want = [
            ("short.mkv", 9_000, 0),
            ("long.mkv", 0, 40_000),
            ("old", 0, 20_000),
        ];
        assert_eq!(
            lines(&p),
            want.map(|(n, size, online)| (n.to_string(), size, online))
        );
        // Neither in the map, nor among the largest, nor in what its type takes.
        let map = &p.picture.as_ref().unwrap().map;
        let sizes: Vec<u64> = map.tiles.iter().map(|t| t.size).collect();
        // The first box is the folder itself.
        assert_eq!(sizes, [0, 9_000]);
        assert_eq!(p.kinds[0].bytes, 9_000);
        let all = |tab| Ask {
            tab,
            folder: d.dir.to_path_buf(),
            ..d.ask()
        };
        let p = d.load(all(Tab::Largest), None);
        assert!(lines(&p).iter().all(|l| l.1 > 0 && l.2 == 0));
        assert_eq!(p.online, 60_000);
        // What is set aside is known by all it holds.
        assert_eq!(p.state.lookup(&long).unwrap().online, 40_000);
        assert_eq!(p.size_of(&long), Some(0));
        assert_eq!(p.size_of(&films), Some(9_000));
        // Of what a search finds, the same.
        let p = d.load(
            Ask {
                lens: "ext:mkv".into(),
                ..ask
            },
            None,
        );
        assert_eq!((p.bytes, p.files, p.whole), (9_000, 2, 9_000));
        assert_eq!(lines(&p)[1], ("long.mkv".to_string(), 0, 40_000));
        assert_eq!((lines(&p).len(), p.online), (2, 0));
    }

    #[test]
    fn files_add_up_by_type_and_by_kind() {
        let d = disk(FILES);
        let p = d.load(
            Ask {
                tab: Tab::Types,
                ..d.ask()
            },
            None,
        );
        assert_eq!(p.rows(), 5);
        assert_eq!((p.types[0].ext.as_str(), p.types[0].files), ("mkv", 2));
        let kinds: Vec<_> = p.kinds.iter().map(|k| (k.kind, k.files, k.bytes)).collect();
        assert_eq!(
            kinds,
            [
                (SpaceKind::Media, 3, 69_000),
                (SpaceKind::Code, 2, 30_700),
                (SpaceKind::Documents, 2, 5_000),
            ]
        );
    }

    #[test]
    fn a_search_weighs_only_what_it_matches() {
        let d = disk(FILES);
        let p = d.load(d.ask(), None);
        let mut ask = d.ask();
        ask.lens = " main ".into();
        ask.open.insert(d.dir.join("code"));
        let q = d.load(ask.clone(), Some(&p));
        assert_eq!((q.bytes, q.files, q.whole), (30_700, 2, 104_700));
        assert_eq!(
            seen(&q),
            want(&[
                (0, "code", 30_700),
                (1, "target", 30_000),
                (1, "main.rs", 700)
            ])
        );
        assert_eq!(q.lines()[0].files, None);
        assert_eq!(q.kinds.len(), 1);
        // A folder that matches counts with everything in it.
        ask.lens = "films".into();
        ask.selected = Some(d.dir.join("films"));
        let q = d.load(ask.clone(), Some(&q));
        assert_eq!((q.bytes, q.files), (69_000, 3));
        assert!(q.selected.is_some());
        // What shows nowhere is not selected.
        ask.lens = "main".into();
        let q = d.load(ask.clone(), Some(&q));
        assert!(q.selected.is_none() && q.ask.selected.is_none());
        ask.selected = None;
        // And back to everything.
        ask.lens = String::new();
        assert_eq!(d.load(ask.clone(), Some(&q)).bytes, 104_700);
        for (bad, why) in [
            ("size:banana", "size:banana"),
            ("content:x", "inside files"),
            ("dc:2020", "not indexed"),
        ] {
            ask.lens = bad.into();
            let no = load(
                &d.engine,
                &d.none,
                ask.clone(),
                Some(&q),
                true,
                &Stop::default(),
            );
            match no {
                Err(No::Lens(said)) => assert!(said.contains(why), "{said}"),
                other => panic!("{bad}: {other:?}"),
            }
        }
    }

    #[test]
    fn a_change_shows_and_what_has_gone_is_let_go() {
        let d = disk(FILES);
        let old = d.dir.join("films/old");
        let ask = Ask {
            folder: old.clone(),
            selected: Some(old.join("first.mp4")),
            ..d.ask()
        };
        let p = d.load(ask.clone(), None);
        assert!(p.selected.is_some());
        std::fs::remove_dir_all(&old).unwrap();
        write(&d.dir, &[("films/new.mkv", 1_000)]);
        d.engine.index_once();
        // Told to keep the state it has, it shows what was there.
        let held = load(
            &d.engine,
            &d.none,
            ask.clone(),
            Some(&p),
            false,
            &Stop::default(),
        );
        assert_eq!(held.unwrap().bytes, 20_000);
        let q = d.load(ask, Some(&p));
        assert_eq!(q.ask.folder, d.dir.join("films"));
        assert_eq!(q.bytes, 50_000);
        assert!(q.selected.is_none() && q.ask.selected.is_none());
    }

    #[test]
    fn a_page_stopped_once_it_is_made_can_still_be_made_from() {
        let d = disk(FILES);
        let mut ask = d.ask();
        ask.lens = "ext:mkv".into();
        let stop = Stop::default();
        let p = load(&d.engine, &d.none, ask.clone(), None, true, &stop).unwrap();
        stop.stop();
        assert!(stop.stopped());
        ask.folder = d.dir.join("films");
        let q = load(&d.engine, &d.none, ask, Some(&p), false, &Stop::default()).unwrap();
        assert!(Arc::ptr_eq(&p.state, &q.state));
        assert_eq!((q.bytes, q.files), (49_000, 2));
    }

    #[test]
    fn small_changes_add_up_to_a_new_picture() {
        let d = disk(FILES);
        let picture = |p: &Page| p.picture.clone().unwrap();
        let first = d.load(d.ask(), None);
        let mut p = first.clone();
        let mut kept = 0;
        for step in 1..=5 {
            // Under a hundredth more than the page before.
            write(&d.dir, &[("films/long.mkv", 40_000 + step * 150)]);
            d.engine.index_once();
            let q = d.load(d.ask(), Some(&p));
            assert_eq!(q.bytes, p.bytes + 150);
            if picture(&q).pixels.same(&picture(&first).pixels) {
                kept += 1;
            }
            p = q;
        }
        // 150 and 300 more are within a hundredth of the 40,000 painted, 450 are not.
        assert_eq!(kept, 2);
        assert!(!picture(&p).pixels.same(&picture(&first).pixels));
    }

    #[test]
    fn a_page_can_be_stopped_and_needs_an_index() {
        let d = disk(FILES);
        let stop = Stop::default();
        stop.stop();
        for lens in ["", "main"] {
            let ask = Ask {
                lens: lens.into(),
                ..d.ask()
            };
            let no = load(&d.engine, &d.none, ask, None, true, &stop).unwrap_err();
            assert_eq!(no, No::Stopped);
        }
        let none = Engine::new(vec![d.dir.to_path_buf()]);
        let no = load(&none, &d.none, d.ask(), None, true, &Stop::default()).unwrap_err();
        assert_eq!(no, No::NoIndex);
    }

    #[test]
    fn rows_are_read_around_those_in_view() {
        let many: Vec<(String, usize)> = (0..300).map(|i| (format!("f{i:03}"), 300 - i)).collect();
        let many: Vec<(&str, usize)> = many.iter().map(|(n, s)| (n.as_str(), *s)).collect();
        let d = disk(&many);
        let mut ask = d.ask();
        ask.rows = 100..120;
        let p = d.load(ask.clone(), None);
        assert!(p.covers(&(100..120)) && p.covers(&(60..160)) && !p.covers(&(50..70)));
        assert_eq!(p.entry(100).unwrap().name, "f100");
        assert!(p.entry(10).is_none());
        // Within what is read, nothing is read again.
        ask.rows = 110..130;
        let q = d.load(ask.clone(), Some(&p));
        assert!(Arc::ptr_eq(&p.entries.1, &q.entries.1));
        ask.rows = 290..330;
        let q = d.load(ask, Some(&p));
        assert!(q.covers(&(290..330)));
        assert_eq!(q.entry(299).unwrap().name, "f299");
    }

    #[test]
    fn the_crumbs_lead_from_the_top_to_the_folder() {
        let folder = if cfg!(windows) {
            r"C:\Users\dana"
        } else {
            "/C:/Users/dana"
        };
        let all = crumbs(Path::new(folder));
        let names: Vec<&str> = all.iter().map(|c| c.0.as_str()).collect();
        assert_eq!(names, [TOP, "C:", "Users", "dana"]);
        assert_eq!(all[3].1, Path::new(folder));
        assert_eq!(
            above(Path::new(folder)).as_deref(),
            Path::new(folder).parent()
        );
        assert_eq!(above(&all[1].1), Some(PathBuf::new()));
        assert_eq!(above(Path::new("")), None);
    }

    #[test]
    fn shares_read_as_a_person_would_say_them() {
        let said = [(0, 9), (1, 0), (1, 1), (3, 10), (99, 1000), (1, 1_000_000)];
        let said = said.map(|(a, b)| share(a, b));
        assert_eq!(said, ["0%", "0%", "100%", "30%", "9.9%", "<0.1%"]);
    }

    #[test]
    fn changes_are_followed_with_a_rest_between() {
        let d = disk(FILES);
        let mut ask = d.ask();
        let p = d.load(ask.clone(), None);
        let t = Instant::now();
        let ms = Duration::from_millis;
        let shown = Some(&p);
        assert_eq!(due(shown, ms(10), t, t), ms(1000));
        assert_eq!(due(shown, ms(10), t, t + ms(400)), ms(600));
        assert_eq!(due(shown, ms(1000), t, t), ms(5000));
        assert_eq!(due(shown, ms(10), t, t + ms(9000)), ms(0));
        // Nothing on screen yet: the first page comes as soon as there is one.
        assert_eq!(due(None, ms(0), t, t), ms(0));
        ask.lens = "main".into();
        assert_eq!(due(Some(&d.load(ask, None)), ms(10), t, t), ms(2000));
    }
}
