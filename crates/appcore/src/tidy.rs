//! What can likely go: the rules that suggest what to set aside in the disk space window, and
//! what they find in the index and in what was measured beside it. Nothing is deleted here, and
//! nothing is suggested that may not be set aside, that lies in a folder a cloud service keeps
//! the same elsewhere, or that is an indexed place itself.
//!
//! A search over the whole index takes a while, so `find` runs off the interface thread and
//! gives paths. Each page (`disk::load`) looks up what of them is still there.

use crate::aside::Stamp;
use crate::disk::Page;
use engine::{Engine, Row, Sort};
use oskit::path::{below, key};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

/// Why something is suggested.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Rule {
    Caches,
    Modules,
    Builds,
    Temp,
    Installers,
    Dumps,
    Copies,
}

impl Rule {
    /// What lies in two of them counts in the first.
    pub const ALL: [Rule; 7] = [
        Rule::Caches,
        Rule::Modules,
        Rule::Builds,
        Rule::Temp,
        Rule::Installers,
        Rule::Dumps,
        Rule::Copies,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Rule::Caches => "Package caches",
            Rule::Modules => "node_modules",
            Rule::Builds => "Build output",
            Rule::Temp => "Old temporary files",
            Rule::Installers => "Old installers",
            Rule::Dumps => "Crash dumps and logs",
            Rule::Copies => "Extra copies",
        }
    }

    pub fn why(self) -> &'static str {
        match self {
            Rule::Caches => {
                "What npm, pip, NuGet, Gradle, Cargo and Yarn downloaded. They fetch it again \
                 when they need it."
            }
            Rule::Modules => {
                "Packages next to a project\u{2019}s lock file. Installing them again brings \
                 them back."
            }
            Rule::Builds => {
                "What a build made next to its project file: target, build, bin, obj, dist. \
                 The next build makes it again."
            }
            Rule::Temp => "In the folder for temporary files, and not changed for a week.",
            Rule::Installers => {
                "Installers and disk images in Downloads, not changed for 90 days."
            }
            Rule::Dumps => "What programs left when they crashed, and logs over 50 MB.",
            Rule::Copies => {
                "Files over 100 MB whose contents were compared and are the same as another\u{2019}s. \
                 One of each stays. An extra one may be a backup, or a program may need its own."
            }
        }
    }

    /// Whether what it finds is not missed: it comes back by itself or with a command, or was
    /// only for a while. The rest is to be looked at first.
    pub fn is_safe(self) -> bool {
        matches!(
            self,
            Rule::Caches | Rule::Modules | Rule::Builds | Rule::Temp
        )
    }
}

/// Folders of this computer that the rules know, with their real paths.
#[derive(Debug, Clone, Default)]
pub struct Known {
    pub caches: Vec<PathBuf>,
    pub temp: Vec<PathBuf>,
    pub dumps: Vec<PathBuf>,
    pub downloads: Vec<PathBuf>,
}

impl Known {
    /// Asks the disk.
    pub fn here() -> Known {
        let home = oskit::dirs::home();
        let local = oskit::dirs::data().filter(|_| cfg!(windows));
        let of = |base: &Option<PathBuf>, names: &[&str]| -> Vec<PathBuf> {
            let all = names.iter().filter_map(|n| Some(base.as_ref()?.join(n)));
            let real = all.flat_map(|p| engine::real_roots(&[p]));
            real.filter(|p| p.is_dir()).collect()
        };
        let mut caches = of(
            &home,
            &[".cargo/registry", ".gradle/caches", ".nuget/packages"],
        );
        if cfg!(windows) {
            caches.extend(of(&local, &["npm-cache", "pip/Cache", "Yarn/Cache"]));
        } else {
            caches.extend(of(&home, &[".npm/_cacache", ".cache/pip", ".cache/yarn"]));
        }
        Known {
            caches,
            temp: of(&Some(std::env::temp_dir()), &[""])
                .into_iter()
                .filter(|t| is_temp(t, home.as_deref()))
                .collect(),
            dumps: of(&local, &["CrashDumps"]),
            downloads: of(&home, &["Downloads"]),
        }
    }
}

/// Whether `folder` is only for temporary files. The system names whatever its settings say,
/// which can be a drive or the home folder: this goes by its name too.
fn is_temp(folder: &Path, home: Option<&Path>) -> bool {
    let name = folder.file_name().unwrap_or_default().to_ascii_lowercase();
    // The last is what macOS calls it.
    let named = ["tmp", "temp", "t"].iter().any(|n| name == *n);
    named && !home.is_some_and(|h| below(h, folder))
}

/// The most entries of one folder that are looked at on the disk.
const LOOKED_AT: usize = 20_000;

/// Whether nothing in the folder `path` was changed at `since` (Unix seconds) or later, by the
/// disk itself: the index skips names such as `.git`. With too much in it, or with something
/// that cannot be read, that is not known.
fn is_still(path: &Path, since: i64, stopped: &dyn Fn() -> bool) -> bool {
    let since = UNIX_EPOCH + Duration::from_secs(since.max(0) as u64);
    let mut left = LOOKED_AT;
    let mut folders = vec![path.to_path_buf()];
    while let Some(f) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&f) else {
            return false;
        };
        for e in entries {
            // Not through a link.
            let Ok((e, m)) = e.and_then(|e| Ok((e.path(), e.metadata()?))) else {
                return false;
            };
            if left == 0 || stopped() || m.modified().is_ok_and(|at| at >= since) {
                return false;
            }
            left -= 1;
            if m.is_dir() {
                folders.push(e);
            }
        }
    }
    true
}

/// What `find` goes by.
pub struct By<'a> {
    pub known: &'a Known,
    /// Whether a path may be set aside.
    pub offers: &'a dyn Fn(&Path) -> bool,
    /// The folders of cloud services.
    pub synced: &'a [PathBuf],
    /// When an entry came where it is, in Unix seconds: a file that was moved, copied or
    /// unpacked can say that it was changed years ago. Asks the disk.
    pub came: &'a dyn Fn(&Path) -> Option<i64>,
    pub stopped: &'a dyn Fn() -> bool,
}

/// What was found, which may have changed since.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Found {
    pub by_rule: Vec<(Rule, Vec<PathBuf>)>,
    pub copies: Vec<Extra>,
}

/// A file with the contents of another one, which stays, and both as they were when they were
/// compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Extra {
    pub path: PathBuf,
    pub stamp: Stamp,
    pub other: PathBuf,
    pub other_stamp: Stamp,
}

/// Smaller things are not worth a line.
pub const LEAST: u64 = 1 << 20;
/// The most entries a search gives: with more, its rule says nothing rather than half of it.
const MOST: usize = 50_000;
const DAY: i64 = 24 * 60 * 60;

/// The entries that `query` finds; `None` where it cannot be answered, or finds too many.
fn rows(engine: &Engine, query: &str) -> Option<Vec<Row>> {
    let found = engine.search(query, Sort::default()).ok()?;
    let rows = found.try_rows(0, MOST).ok()?;
    (rows.len() < MOST).then_some(rows)
}

fn paths(engine: &Engine, query: &str) -> Vec<PathBuf> {
    let rows = rows(engine, query).unwrap_or_default();
    rows.into_iter().map(|r| r.path).collect()
}

/// The files with one of `names`.
fn named(engine: &Engine, names: &[&str]) -> Vec<PathBuf> {
    let any = names.join("|").replace('.', "\\.");
    paths(engine, &format!("file: regex:^({any})$"))
}

fn within(folder: &Path, more: &str) -> Option<String> {
    let folder = folder.to_str().filter(|f| !f.contains('"'))?;
    Some(format!("in:\"{folder}\" {more}"))
}

/// Look for what the rules but the last suggest, in the index and the measures of `page`.
/// `now` is in Unix seconds. `None` when it was stopped.
pub fn find(page: &Page, engine: &Engine, by: &By, now: i64) -> Option<Found> {
    let ok = |p: &Path| may_go(page, by, p) && page.size_of(p).is_some_and(|s| s >= LEAST);
    let mut found = Found::default();
    let mut put = |rule, mut paths: Vec<PathBuf>| {
        paths.retain(|p| ok(p));
        paths.sort();
        paths.dedup();
        found.by_rule.push((rule, paths));
        !(by.stopped)()
    };
    let known = by.known;
    let locked = locked_projects(page, engine, by);
    let go_on = put(Rule::Caches, known.caches.clone())
        && put(Rule::Modules, in_each(&locked, &["node_modules"]))
        && put(Rule::Builds, builds(page, engine, &locked))
        && put(Rule::Temp, old_temp(page, engine, by, now))
        && put(Rule::Installers, {
            let kinds = "file: ext:exe|msi|msix|iso|img|dmg|deb|rpm";
            let all = known.downloads.iter().filter_map(|d| within(d, kinds));
            let all = all.filter_map(|q| rows(engine, &q)).flatten();
            let old = all.filter(|r| r.modified < now - 90 * DAY);
            old.map(|r| r.path).collect()
        })
        && put(Rule::Dumps, {
            let mut v = paths(engine, "file: ext:dmp|mdmp|hdmp");
            v.extend(paths(engine, "file: ext:log size:>50mb"));
            v
        });
    go_on.then_some(found)
}

/// Whether `path` may be suggested, whatever it is.
fn may_go(page: &Page, by: &By, path: &Path) -> bool {
    let in_place = |p: &PathBuf| below(path, p) && !below(p, path);
    page.places().iter().any(in_place)
        && !by.synced.iter().any(|s| below(path, s) || below(s, path))
        && (by.offers)(path)
}

/// The folders of `files`, project files, without those in a hidden folder: programs keep what
/// they installed there, such as an editor its extensions, and run it from there.
fn projects(files: &[PathBuf]) -> Vec<PathBuf> {
    let hidden = |p: &Path| p.iter().any(|n| n.as_encoded_bytes().starts_with(b"."));
    let dirs = files.iter().filter_map(|p| p.parent());
    dirs.filter(|d| !hidden(d)).map(Path::to_path_buf).collect()
}

/// The entries `names` in each of `folders`.
fn in_each(folders: &[PathBuf], names: &[&str]) -> Vec<PathBuf> {
    let in_one = |f: &PathBuf| names.iter().map(|n| f.join(n)).collect::<Vec<_>>();
    folders.iter().flat_map(in_one).collect()
}

/// The folder of each `package.json` that a lock file covers: the program that made the lock
/// file fills folders there. An installed program can have a `package.json` too, and has
/// no lock file. One in a folder above counts only where that says that it is for the
/// projects below: a stray one in the home folder is for none of them.
fn locked_projects(page: &Page, engine: &Engine, by: &By) -> Vec<PathBuf> {
    let locks = [
        "package-lock.json",
        "yarn.lock",
        "pnpm-lock.yaml",
        "bun.lock",
        "bun.lockb",
    ];
    let locks = named(engine, &locks);
    let locked: HashSet<&Path> = locks.iter().filter_map(|p| p.parent()).collect();
    let shared = |d: &Path| {
        let says = |text: String| text.contains("\"workspaces\"");
        d.join("pnpm-workspace.yaml").is_file()
            || std::fs::read_to_string(d.join("package.json")).is_ok_and(says)
    };
    // Nothing is suggested in a cloud service's folder, whose files may have to be fetched, and
    // a share may not answer.
    let away = engine::remote(page.places());
    let near = |d: &Path| !away.iter().chain(by.synced).any(|s| below(d, s));
    let shared: HashSet<&Path> = locked
        .iter()
        .copied()
        .filter(|d| near(d) && shared(d))
        .collect();
    let mut dirs = projects(&named(engine, &["package.json"]));
    dirs.retain(|d| {
        let mut above = d.ancestors().skip(1);
        locked.contains(d.as_path()) || above.any(|a| shared.contains(a))
    });
    dirs
}

fn builds(page: &Page, engine: &Engine, locked: &[PathBuf]) -> Vec<PathBuf> {
    let mut v = in_each(locked, &["dist", ".next"]);
    let mut target = in_each(&projects(&named(engine, &["Cargo.toml"])), &["target"]);
    // Cargo's own mark: a crate can have a folder of that name.
    target.retain(|t| page.size_of(&t.join("CACHEDIR.TAG")).is_some());
    v.extend(target);
    let gradle = named(engine, &["build.gradle", "build.gradle.kts"]);
    v.extend(in_each(&projects(&gradle), &["build", ".gradle"]));
    let net = paths(engine, "file: ext:csproj|fsproj|vbproj");
    v.extend(in_each(&projects(&net), &["bin", "obj"]));
    v
}

/// What lies right in a folder for temporary files for a week, with nothing in it changed
/// since.
fn old_temp(page: &Page, engine: &Engine, by: &By, now: i64) -> Vec<PathBuf> {
    let mut v = Vec::new();
    for t in &by.known.temp {
        let Some(q) = within(t, "dm:7d") else {
            continue;
        };
        // Without an answer everything there would look old.
        let Some(new) = rows(engine, &q) else {
            continue;
        };
        let top = |p: &Path| {
            let up = p.ancestors().find(|a| a.parent() == Some(t));
            up.map(|a| key(a).into_owned())
        };
        let new: HashSet<PathBuf> = new.iter().filter_map(|r| top(&r.path)).collect();
        let all = page.paths_in(t).into_iter();
        let all = all.filter(|p| !new.contains(&*key(p)));
        // Only of these the disk is asked.
        let all = all.filter(|p| page.size_of(p).is_some_and(|s| s >= LEAST));
        let since = now - 7 * DAY;
        let here = |p: &PathBuf| (by.came)(p).is_some_and(|at| at < since);
        v.extend(all.filter(|p| here(p) && (!p.is_dir() || is_still(p, since, by.stopped))));
    }
    v
}

/// The files that may be the same as another: over 100 MB and as long as another one, in
/// groups. `remote` holds the places on a share, which are not read. Nor is what other rules
/// take whole folders of: the one that stays could be there, and go with that later.
pub fn same_size(page: &Page, engine: &Engine, by: &By, remote: &[PathBuf]) -> Vec<Vec<PathBuf>> {
    let mut all = rows(engine, "file: size:>100mb").unwrap_or_default();
    all.retain(|r| {
        let k = by.known;
        let mut not = remote
            .iter()
            .chain(&k.temp)
            .chain(&k.caches)
            .chain(&k.dumps);
        !not.any(|s| below(&r.path, s)) && may_go(page, by, &r.path)
    });
    all.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path.cmp(&b.path)));
    let groups = all.chunk_by(|a, b| a.size == b.size);
    let groups = groups.filter(|g| g.len() > 1);
    groups
        .map(|g| g.iter().map(|r| r.path.clone()).collect())
        .collect()
}

/// Which of `same`, files with the same contents and when each was changed, stays: not one in
/// `downloads` if there is another, then the oldest.
pub fn stays(same: &[(PathBuf, i128)], downloads: &[PathBuf]) -> usize {
    let order = |(path, at): &(PathBuf, i128)| {
        let fetched = downloads.iter().any(|d| below(path, d));
        (fetched, *at, path.as_os_str().len(), path.clone())
    };
    let i = (0..same.len()).min_by_key(|&i| order(&same[i]));
    i.expect("there are some")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::{Duration, SystemTime};

    const MB: usize = 1 << 20;

    fn write(dir: &Path, files: &[(&str, usize)]) {
        for (path, size) in files {
            let path = dir.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![0; *size]).unwrap();
        }
    }

    /// Changed `days` ago; a folder too.
    fn old(path: &Path, days: u64) {
        let at = SystemTime::now() - Duration::from_secs(days * DAY as u64);
        #[cfg(windows)]
        let f = {
            use std::os::windows::fs::OpenOptionsExt;
            let mut o = std::fs::OpenOptions::new();
            // To write its times, and a folder at all.
            o.access_mode(0x100).custom_flags(0x0200_0000).open(path)
        };
        #[cfg(not(windows))]
        let f = std::fs::File::open(path);
        f.unwrap().set_modified(at).unwrap();
    }

    #[test]
    fn the_rules_find_what_can_go_and_nothing_else() {
        let dir = testkit::TempDir::new();
        write(
            &dir,
            &[
                ("rust/Cargo.toml", 1),
                ("rust/target/CACHEDIR.TAG", 1),
                ("rust/target/debug/app", MB),
                // Its own folder, not a build's.
                ("rust/crates/a/Cargo.toml", 1),
                ("rust/crates/a/target/x", MB),
                ("web/package.json", 1),
                ("web/yarn.lock", 1),
                ("web/dist/a.js", MB),
                ("web/node_modules/a.js", 3 * MB),
                ("web/packages/p/package.json", 1),
                // An editor's extension, and a program below a stray lock file.
                (".vscode/extensions/x/package.json", 1),
                (".vscode/extensions/x/yarn.lock", 1),
                (".vscode/extensions/x/dist/x.js", MB),
                ("home/package-lock.json", 1),
                ("home/package.json", 1),
                ("home/app/package.json", 1),
                ("home/app/dist/x.js", MB),
                // What is new in it the index skips, and one moved there: when that was
                // changed says nothing.
                ("temp/work/.git/x", 10),
                ("temp/work/x", MB),
                ("temp/moved/x", MB),
                ("web/packages/p/dist/b.js", MB),
                // An installed program.
                ("app/package.json", 1),
                ("app/dist/main.js", MB),
                ("app/node_modules/x.js", 3 * MB),
                ("cloud/web/yarn.lock", 1),
                ("cloud/web/package.json", 1),
                ("cloud/web/dist/a.js", MB),
                ("cs/x.csproj", 1),
                ("cs/bin/x.dll", MB),
                ("cs/obj/tiny", 10),
                ("cache/npm/x", MB),
                ("temp/old/x", MB),
                ("temp/used/x", MB),
                ("temp/used/y", 1),
                ("temp/one.tmp", MB),
                ("temp/new.tmp", MB),
                ("Downloads/setup.exe", MB),
                ("Downloads/new.exe", MB),
                ("Downloads/film.mkv", MB),
                ("keep/setup.exe", MB),
                ("crash.dmp", MB),
                ("kept/crash.dmp", MB),
            ],
        );
        let shared = r#"{ "workspaces": ["packages/*"] }"#;
        std::fs::write(dir.join("web/package.json"), shared).unwrap();
        for p in [
            "temp/old/x",
            "temp/old",
            "temp/used/x",
            "temp/used",
            "temp/work/x",
            "temp/work/.git",
            "temp/work",
            "temp/moved/x",
            "temp/moved",
        ] {
            old(&dir.join(p), 9);
        }
        old(&dir.join("temp/one.tmp"), 8);
        for p in [
            "Downloads/setup.exe",
            "Downloads/film.mkv",
            "keep/setup.exe",
        ] {
            old(&dir.join(p), 100);
        }
        let engine = Engine::new(vec![dir.to_path_buf()]);
        engine.index_once();
        let indexed = engine.indexed(vec![dir.to_path_buf()]);
        let print = indexed.print(&dir);
        let how = crate::rest::options(indexed, false);
        let measure = engine::measure(&dir, &how).unwrap().unwrap();
        let beside = Arc::new(crate::rest::Beside {
            measured: vec![Arc::new(crate::rest::Measured {
                at: 0,
                drive: 1,
                print,
                outside: false,
                measure,
            })],
            drives: vec![(dir.to_path_buf(), 1)],
        });
        let ask = crate::disk::Ask {
            folder: dir.to_path_buf(),
            tab: crate::disk::Tab::Tidy,
            rows: 0..50,
            ..Default::default()
        };
        let load = |ask: &crate::disk::Ask| {
            crate::disk::load(
                &engine,
                &beside,
                ask.clone(),
                None,
                true,
                &Default::default(),
            )
            .unwrap()
        };
        let page = load(&ask);
        assert_eq!(page.rows(), 0);
        let known = Known {
            caches: vec![dir.join("cache/npm"), dir.join("cache/none")],
            temp: vec![dir.join("temp")],
            dumps: vec![],
            downloads: vec![dir.join("Downloads")],
        };
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
        let now = now.unwrap().as_secs() as i64;
        let kept = dir.join("kept");
        let mut by = By {
            known: &known,
            offers: &|p| !below(p, &kept),
            synced: &[dir.join("cloud")],
            came: &|p| Some(if p.ends_with("moved") { now } else { 0 }),
            stopped: &|| false,
        };
        let found = find(&page, &engine, &by, now).unwrap();
        let short = |rule: Rule| -> Vec<String> {
            let of = found.by_rule.iter().find(|r| r.0 == rule).unwrap();
            let short = |p: &PathBuf| p.strip_prefix(&dir).unwrap().to_str().unwrap().to_string();
            of.1.iter().map(|p| short(p).replace('\\', "/")).collect()
        };
        assert_eq!(short(Rule::Caches), ["cache/npm"]);
        assert_eq!(short(Rule::Modules), ["web/node_modules"]);
        assert_eq!(
            short(Rule::Builds),
            ["cs/bin", "rust/target", "web/dist", "web/packages/p/dist"]
        );
        assert_eq!(short(Rule::Temp), ["temp/old", "temp/one.tmp"]);
        assert_eq!(short(Rule::Installers), ["Downloads/setup.exe"]);
        assert_eq!(short(Rule::Dumps), ["crash.dmp"]);

        // On a page: by rule, the largest first, each opened to what it found.
        let mut found = found.clone();
        // It counts once, and a copy of something that is gone is none.
        let (setup, film) = (
            dir.join("Downloads/setup.exe"),
            dir.join("Downloads/film.mkv"),
        );
        found.copies = vec![
            extra(setup, film.clone()),
            extra(dir.join("keep/setup.exe"), film.clone()),
            extra(dir.join("Downloads/new.exe"), dir.join("gone.exe")),
            // What would stay is suggested itself: both could go.
            extra(dir.join("kept/crash.dmp"), dir.join("web/dist/a.js")),
        ];
        let mut ask = crate::disk::Ask {
            found: Arc::new(found.clone()),
            ..ask
        };
        let page = load(&ask);
        let rules: Vec<_> = page.tidy().iter().map(|s| (s.rule, s.bytes)).collect();
        let mb = |n: u64| n * MB as u64;
        assert_eq!(rules[0], (Rule::Builds, mb(4) + 1));
        assert_eq!(rules[1], (Rule::Modules, mb(3)));
        assert_eq!(rules.last(), Some(&(Rule::Copies, mb(1))));
        assert_eq!(page.rows(), 7);
        let copy = page.copy_of(&dir.join("keep/setup.exe"));
        assert_eq!(copy.map(|c| &c.other), Some(&film));
        ask.rules = [Rule::Modules].into();
        let page = load(&ask);
        assert_eq!(page.rows(), 8);
        assert_eq!(
            page.entry(2).unwrap().row.path,
            dir.join("web/node_modules")
        );
        assert_eq!(page.lines()[2].depth, 1);
        assert_eq!(page.lines()[1].files, Some(1));
        // Only what lies in the folder shown.
        ask.folder = dir.join("Downloads");
        let rules: Vec<_> = load(&ask).tidy().iter().map(|s| s.rule).collect();
        assert_eq!(rules, [Rule::Installers]);

        by.stopped = &|| true;
        assert_eq!(find(&page, &engine, &by, now), None);
    }

    fn extra(path: PathBuf, other: PathBuf) -> Extra {
        let stamp = Stamp {
            id: (1, 1),
            is_dir: false,
            link: false,
            size: 1,
            written: 1,
            names: 1,
            online: false,
        };
        Extra {
            path,
            stamp,
            other,
            other_stamp: stamp,
        }
    }

    #[test]
    fn a_folder_for_temporary_files_is_nothing_else() {
        let home = Some(Path::new("/tmp/u"));
        assert!(is_temp(Path::new("/tmp"), Some(Path::new("/home/u"))));
        assert!(is_temp(Path::new("/home/u/AppData/Local/Temp"), home));
        for p in ["/", "/home/u", "/tmp", "/tmp/u"] {
            assert!(!is_temp(Path::new(p), home), "{p}");
        }
    }

    #[test]
    fn the_copy_that_stays_is_not_the_download() {
        let at = |p: &str, t| (Path::new("/home/u").join(p), t);
        let downloads = [PathBuf::from("/home/u/Downloads")];
        let same = [
            at("Downloads/a.iso", 1),
            at("disks/b.iso", 9),
            at("c.iso", 5),
        ];
        assert_eq!(stays(&same, &downloads), 2);
        assert_eq!(stays(&same[..1], &downloads), 0);
        assert_eq!(stays(&same, &[]), 0);
    }
}
