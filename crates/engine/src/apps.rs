//! Apps: the programs a person starts from the system's menu, found by their shown names.
//!
//! The file index finds files by their file names, which for programs are often not the names
//! a person knows them by (`org.gnome.Nautilus.desktop` is "Files") and which may not be in
//! the index at all (Windows Store apps have no file). So apps come from a small catalog of
//! their own, read from where the system lists them, and are searched apart from the index:
//!
//! - Linux: the `.desktop` files of `applications/` under `$XDG_DATA_HOME` and
//!   `$XDG_DATA_DIRS` (and Flatpak's exports), as menus read them: the first file of an id
//!   wins, `NoDisplay`, `Hidden`, a missing `TryExec` and `OnlyShowIn`/`NotShowIn` hide it,
//!   and the name is `Name` in the person's language. `GenericName` and `Keywords` match too.
//! - Windows: the shortcuts (`.lnk`, `.url`, `.appref-ms`) of both Start menu folders, named
//!   by their file names as the Start menu names them, and the Start menu's apps without a
//!   file (Store apps such as Calculator), listed once in the background by `Get-StartApps`.
//!
//! The pages of the system's settings are read along with them (`crate::pages`).
//!
//! The catalog is read on first use, off the interface thread, and read again in the
//! background when it is older than `FRESH` as searches use it (a few hundred small files:
//! milliseconds). Matching ranks a name the words start, as a launcher does, over one that
//! only holds them; uses of an app (`Engine::record_use` on its path) and what it was picked
//! for count as they do for files. Uninstallers, help and web links rank lower.

use crate::pages::{self, Page};
use crate::usage::{rank::canonical, typed_key};
use crate::{Engine, FileType, Query, Row};
use index_core::{fold_name, Fold};
use oskit::lock;
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How long a catalog is used before it is read again (in the background).
const FRESH: Duration = Duration::from_secs(30);

/// Apps shown above the results at most, when the query is not `type:app`.
pub const APPS_SHOWN: usize = 3;

/// Extensions of app-like files: what `type:app` keeps of the index.
pub(crate) const APP_EXTS: &[&[u8]] = &[b"exe", b"lnk", b"appref-ms", b"desktop", b"appimage"];

/// The scheme of a Windows app with no file, as its path: `shell:AppsFolder\<AppID>`, which
/// the shell opens.
pub const SHELL_APPS: &str = "shell:AppsFolder\\";

/// One app of the catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    /// The name the system's menu shows.
    pub name: String,
    /// What starts it: a `.desktop`, `.lnk`, `.url` or `.appref-ms` file, or
    /// `shell:AppsFolder\<AppID>` for a Windows app with no file. Its identity, and the
    /// path its uses are kept under.
    pub path: PathBuf,
    /// What it is, in a few words: `GenericName` or `Comment`, or the Start menu folder.
    pub detail: String,
    /// More words it is found by (`Keywords`, `GenericName`), as written.
    pub keywords: Vec<String>,
    /// `path` as the usage history keeps it, found once as the catalog is read, since finding
    /// it asks the disk.
    used_as: Vec<u8>,
}

impl App {
    pub(crate) fn new(name: String, path: PathBuf, detail: String, keywords: Vec<String>) -> App {
        App {
            used_as: canonical(&path),
            name,
            path,
            detail,
            keywords,
        }
    }
}

/// An app a query found, as a row to show, and why.
#[derive(Clone, Debug, PartialEq)]
pub struct AppHit {
    pub app: App,
    /// The app as a result row: its name, its launcher's path and extension.
    pub row: Row,
    /// Higher first. For tests and tuning.
    pub score: f64,
    /// Times started from here (or its launcher opened).
    pub uses: u32,
    /// Unix seconds of the last use.
    pub last_used: Option<i64>,
}

/// Where apps are read from.
#[derive(Clone, Debug)]
enum Sources {
    /// The system's own places, and on Windows the Start menu's apps without a file.
    System,
    /// These folders only (tests).
    Folders(Vec<PathBuf>),
}

#[derive(Default)]
struct State {
    apps: Arc<Vec<App>>,
    pages: Arc<Vec<Page>>,
    read_at: Option<Instant>,
    reading: bool,
    /// Windows apps without a file, from `Get-StartApps`, once listed.
    store: Option<Arc<Vec<App>>>,
    store_asked: bool,
}

/// What the usage history has of an app or a page of the settings.
#[derive(Default)]
pub(crate) struct Used {
    /// What its uses add to its score.
    adds: f64,
    uses: u32,
    last: Option<i64>,
    /// What it gains from being picked for what is typed.
    pub(crate) picked: f64,
}

impl Used {
    /// `app` as found with the score `base` for its name.
    pub(crate) fn hit(self, app: App, base: f64) -> AppHit {
        AppHit {
            row: app_row(&app),
            app,
            score: base + self.adds + self.picked,
            uses: self.uses,
            last_used: self.last,
        }
    }
}

/// The best first.
pub(crate) fn by_score(a: &AppHit, b: &AppHit) -> std::cmp::Ordering {
    b.score.total_cmp(&a.score)
}

/// The catalog an engine keeps.
pub(crate) struct Catalog {
    sources: Mutex<Sources>,
    state: Arc<Mutex<State>>,
}

impl Default for Catalog {
    fn default() -> Catalog {
        Catalog {
            sources: Mutex::new(Sources::System),
            state: Arc::default(),
        }
    }
}

impl Catalog {
    /// The apps now: read here the first time, then read again in the background once older
    /// than `FRESH`.
    fn apps(&self) -> Arc<Vec<App>> {
        self.fresh().apps.clone()
    }

    /// The pages of the system's settings, read with the apps.
    pub(crate) fn pages(&self) -> Arc<Vec<Page>> {
        self.fresh().pages.clone()
    }

    fn fresh(&self) -> MutexGuard<'_, State> {
        let sources = lock(&self.sources).clone();
        let mut st = lock(&self.state);
        if st.read_at.is_none() {
            let (apps, pages) = read(&sources, None);
            (st.apps, st.pages) = (Arc::new(apps), Arc::new(pages));
            st.read_at = Some(Instant::now());
            if matches!(sources, Sources::System) && cfg!(windows) && !st.store_asked {
                st.store_asked = true;
                let state = self.state.clone();
                std::thread::Builder::new()
                    .name("dizzy-start-apps".into())
                    .spawn(move || {
                        let store = Arc::new(start_apps());
                        let mut st = lock(&state);
                        st.apps = Arc::new(merged(&st.apps, &store));
                        st.store = Some(store);
                    })
                    .ok();
            }
        } else if st.read_at.is_some_and(|t| t.elapsed() > FRESH) && !st.reading {
            st.reading = true;
            let state = self.state.clone();
            std::thread::Builder::new()
                .name("dizzy-apps".into())
                .spawn(move || {
                    let store = lock(&state).store.clone();
                    let (apps, pages) = read(&sources, store.as_deref().map(Vec::as_slice));
                    let mut st = lock(&state);
                    (st.apps, st.pages) = (Arc::new(apps), Arc::new(pages));
                    st.read_at = Some(Instant::now());
                    st.reading = false;
                })
                .ok();
        }
        st
    }

    /// Read apps from `folders` only, from now on, and read them now.
    fn use_folders(&self, folders: Vec<PathBuf>) {
        *lock(&self.sources) = Sources::Folders(folders);
        *lock(&self.state) = State::default();
    }
}

/// The catalog from `sources`, with the Start menu's apps without a file added where known, and
/// the pages of the system's settings.
fn read(sources: &Sources, store: Option<&[App]>) -> (Vec<App>, Vec<Page>) {
    let folders = match sources {
        Sources::System => system_folders(),
        Sources::Folders(f) => f.clone(),
    };
    let mut found = Found::default();
    for f in &folders {
        read_folder(f, f, &mut found);
    }
    if cfg!(windows) && matches!(sources, Sources::System) {
        found.pages = pages::windows();
    }
    let apps = dedupe(found.apps);
    let apps = match store {
        Some(s) => merged(&apps, s),
        None => apps,
    };
    (apps, found.pages)
}

/// Apps of `a`, then those of `b` whose names `a` does not have.
fn merged(a: &[App], b: &[App]) -> Vec<App> {
    let names: HashSet<String> = a.iter().map(|x| x.name.to_lowercase()).collect();
    let mut out = a.to_vec();
    out.extend(
        b.iter()
            .filter(|x| !names.contains(&x.name.to_lowercase()))
            .cloned(),
    );
    out
}

/// One app per shown name: the first. Two shortcuts of one name (the person's and every
/// user's Start menu) are one app on the menu too.
fn dedupe(apps: Vec<App>) -> Vec<App> {
    let mut seen = HashSet::new();
    apps.into_iter()
        .filter(|a| seen.insert((a.name.to_lowercase(), a.detail.to_lowercase())))
        .collect()
}

/// The folders the system lists apps in, the person's own first.
fn system_folders() -> Vec<PathBuf> {
    let mut out = Vec::new();
    if cfg!(windows) {
        let everyone = std::env::var_os("ProgramData").map(PathBuf::from);
        for base in [oskit::dirs::config(), everyone].into_iter().flatten() {
            out.push(base.join(r"Microsoft\Windows\Start Menu\Programs"));
        }
        return out;
    }
    let mut bases = oskit::dirs::all_data();
    // Flatpak's exports, where the session did not add them.
    if let Some(h) = oskit::dirs::home() {
        bases.push(h.join(".local/share/flatpak/exports/share"));
    }
    bases.push(PathBuf::from("/var/lib/flatpak/exports/share"));
    bases.push(PathBuf::from("/var/lib/snapd/desktop"));
    for b in bases {
        let f = b.join("applications");
        if !out.contains(&f) {
            out.push(f);
        }
    }
    out
}

/// What the folders hold.
#[derive(Default)]
struct Found {
    apps: Vec<App>,
    pages: Vec<Page>,
    /// The `.desktop` ids seen: the first wins.
    ids: HashSet<String>,
}

/// Add the apps of `dir` and the folders beneath it (`root` is the folder the id of a
/// `.desktop` file is relative to).
fn read_folder(root: &Path, dir: &Path, out: &mut Found) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let path = e.path();
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_dir() {
            read_folder(root, &path, out);
            continue;
        }
        let name = e.file_name().to_string_lossy().into_owned();
        let lower = name.to_ascii_lowercase();
        if lower.ends_with(".desktop") {
            // The id: the path below the folder, `/` as `-`.
            let id = path
                .strip_prefix(root)
                .map(|p| p.to_string_lossy().replace(['/', '\\'], "-"))
                .unwrap_or(name.clone());
            if !out.ids.insert(id) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let e = DesktopEntry::parse(&text);
            let desktops = desktops();
            if !e.shows(&desktops) {
                continue;
            }
            match e.get("NoDisplay") {
                Some("true") => out.pages.extend(pages::of_desktop(&e, &path, &desktops)),
                _ => out.apps.extend(e.app(&path)),
            }
        } else if let Some(n) = [".lnk", ".url", ".appref-ms"]
            .iter()
            .find_map(|x| lower.strip_suffix(x).map(|s| &name[..s.len()]))
        {
            if n.is_empty() {
                continue;
            }
            // The Start menu folder it is in, as the menu shows it.
            let detail = dir
                .strip_prefix(root)
                .ok()
                .filter(|p| !p.as_os_str().is_empty())
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            out.apps
                .push(App::new(n.to_string(), path, detail, Vec::new()));
        }
    }
}

/// The names of the desktop that runs, in small letters: "ubuntu", "gnome".
fn desktops() -> Vec<String> {
    let all = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let all = all.split(':').filter(|d| !d.is_empty());
    all.map(str::to_ascii_lowercase).collect()
}

/// The `[Desktop Entry]` group of a `.desktop` file, its values unescaped.
pub(crate) struct DesktopEntry {
    pairs: Vec<(String, String)>,
}

impl DesktopEntry {
    pub(crate) fn parse(text: &str) -> DesktopEntry {
        let mut pairs = Vec::new();
        let mut inside = false;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') {
                inside = line == "[Desktop Entry]";
                continue;
            }
            if !inside {
                continue;
            }
            if let Some((k, v)) = line.split_once('=') {
                pairs.push((k.trim().to_string(), unescape(v.trim())));
            }
        }
        DesktopEntry { pairs }
    }

    pub(crate) fn get(&self, key: &str) -> Option<&str> {
        self.pairs
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// Whether it is for something to start on one of these `desktops`: on the menu, unless it
    /// says `NoDisplay`.
    fn shows(&self, desktops: &[String]) -> bool {
        let listed = |key: &str| {
            self.get(key).map(|v| {
                v.split(';')
                    .any(|d| !d.is_empty() && desktops.contains(&d.to_ascii_lowercase()))
            })
        };
        self.get("Type") == Some("Application")
            && self.get("Hidden") != Some("true")
            && listed("OnlyShowIn") != Some(false)
            && listed("NotShowIn") != Some(true)
            && self
                .get("TryExec")
                .is_none_or(|t| oskit::program(t).is_some())
    }

    /// What it starts, as an app, if it has a name.
    pub(crate) fn app(&self, path: &Path) -> Option<App> {
        let name = self.localized("Name")?.trim().to_string();
        if name.is_empty() {
            return None;
        }
        let generic = self.localized("GenericName").unwrap_or_default();
        let detail = if generic.is_empty() {
            self.localized("Comment").unwrap_or_default()
        } else {
            generic.clone()
        };
        let mut keywords: Vec<String> = self
            .localized("Keywords")
            .unwrap_or_default()
            .split(';')
            .map(str::trim)
            .filter(|k| !k.is_empty())
            .map(String::from)
            .collect();
        if !generic.is_empty() {
            keywords.push(generic);
        }
        Some(App::new(name, path.to_path_buf(), detail, keywords))
    }

    /// `key` in the person's language (`LC_MESSAGES`, `LC_ALL` or `LANG`): `key[ll_CC]`,
    /// then `key[ll]`, then `key`.
    fn localized(&self, key: &str) -> Option<String> {
        let lang = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .filter_map(|v| std::env::var(v).ok())
            .find(|v| !v.is_empty())
            .unwrap_or_default();
        let lang = lang.split(['.', '@']).next().unwrap_or("");
        let short = lang.split('_').next().unwrap_or("");
        for l in [lang, short] {
            if l.is_empty() || l == "C" || l == "POSIX" {
                continue;
            }
            if let Some(v) = self.get(&format!("{key}[{l}]")) {
                return Some(v.to_string());
            }
        }
        self.get(key).map(String::from)
    }
}

/// A value with the escapes of the desktop entry format undone: `\s \n \t \r \\`.
fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut it = v.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some(o) => out.push(o),
            None => out.push('\\'),
        }
    }
    out
}

/// The Start menu's apps, from `Get-StartApps`: those with a file are kept for their
/// shortcuts, so this adds the rest (Store apps). Empty where it cannot run.
fn start_apps() -> Vec<App> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let script = "[Console]::OutputEncoding=[Text.Encoding]::UTF8; \
                      Get-StartApps | ForEach-Object { $_.Name + \"`t\" + $_.AppID }";
        let out = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output();
        if let Ok(out) = out {
            return parse_start_apps(&String::from_utf8_lossy(&out.stdout));
        }
    }
    Vec::new()
}

/// `Get-StartApps` lines (`name<TAB>AppID`) as apps. Apps with a file (an AppID that is a
/// path, or a URL) are left to their shortcuts.
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_start_apps(text: &str) -> Vec<App> {
    text.lines()
        .filter_map(|l| {
            let (name, id) = l.trim_end_matches('\r').split_once('\t')?;
            let (name, id) = (name.trim(), id.trim());
            let file = id.contains('\\') || id.contains("://");
            (!name.is_empty() && !id.is_empty() && !file).then(|| {
                let path = PathBuf::from(format!("{SHELL_APPS}{id}"));
                App::new(name.to_string(), path, String::new(), Vec::new())
            })
        })
        .collect()
}

/// Whether opening `path` starts an app this module knows how to start (`launch`), rather
/// than opening the file: a Windows app with no file, a page of its Settings, or a `.desktop` file (which a file
/// opener would show as text).
pub fn is_launcher(path: &Path) -> bool {
    let s = path.to_string_lossy();
    s.starts_with(SHELL_APPS)
        || pages::is_link(path)
        || (!cfg!(windows)
            && path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("desktop")))
}

/// The program that the `.desktop` file at `path` runs, as its `Exec` line names it; none where
/// that is one that runs others (`flatpak run org.app.Name`, `python3 app.py`), whose name says
/// nothing of the app. Reads the file.
pub fn program_of(path: &Path) -> Option<PathBuf> {
    const RUNNERS: [&str; 11] = [
        "env",
        "flatpak",
        "snap",
        "sh",
        "bash",
        "gtk-launch",
        "python",
        "perl",
        "java",
        "node",
        "gjs",
    ];
    let text = std::fs::read_to_string(path).ok()?;
    let args = exec_args(DesktopEntry::parse(&text).get("Exec")?, "", None, path);
    let program = PathBuf::from(args.into_iter().next()?);
    let name = program.file_name()?.to_string_lossy();
    // "python3.12" is "python".
    let name = name.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    (!RUNNERS.contains(&name)).then_some(program)
}

/// Start the app `path` names (see `is_launcher`). Blocks until it has been started.
pub fn launch(path: &Path) -> io::Result<()> {
    let s = path.to_string_lossy();
    if s.starts_with(SHELL_APPS) || pages::is_link(path) {
        return spawn(std::process::Command::new("explorer.exe").arg(path));
    }
    let text = std::fs::read_to_string(path)?;
    let e = DesktopEntry::parse(&text);
    if e.get("Type") != Some("Application") {
        return Err(io::Error::other("this .desktop file starts no app"));
    }
    // `gio launch` follows the whole specification (D-Bus activation, terminals, startup
    // notification); where it is missing, the Exec line is run as the specification says.
    if let Ok(st) = std::process::Command::new("gio")
        .arg("launch")
        .arg(path)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        if st.success() {
            return Ok(());
        }
    }
    let exec = e
        .get("Exec")
        .ok_or_else(|| io::Error::other("this .desktop file has no Exec line"))?;
    let name = e.localized("Name").unwrap_or_default();
    let mut args = exec_args(exec, &name, e.get("Icon"), path);
    if args.is_empty() {
        return Err(io::Error::other(
            "this .desktop file has an empty Exec line",
        ));
    }
    if e.get("Terminal") == Some("true") {
        let mut t = vec!["x-terminal-emulator".to_string(), "-e".to_string()];
        t.append(&mut args);
        args = t;
    }
    let mut cmd = std::process::Command::new(&args[0]);
    cmd.args(&args[1..]);
    if let Some(dir) = e.get("Path").filter(|d| !d.is_empty()) {
        cmd.current_dir(dir);
    }
    spawn(&mut cmd)
}

/// Start a program and leave it running; a thread waits for it so it leaves no zombie.
fn spawn(cmd: &mut std::process::Command) -> io::Result<()> {
    let mut child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()?;
    oskit::spawn("wait", move || {
        let _ = child.wait();
    });
    Ok(())
}

/// The arguments of an `Exec` line, with no file to open: quoting undone, field codes
/// replaced (`%c` the name, `%k` the file, `%i` the icon) or dropped, `%%` a `%`.
pub(crate) fn exec_args(exec: &str, name: &str, icon: Option<&str>, file: &Path) -> Vec<String> {
    // Split into words: double quotes group, and inside them `\` escapes `"`, `` ` ``, `$`
    // and `\`.
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut any = false;
    let mut quoted = false;
    let mut it = exec.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            '\\' if quoted => {
                if let Some(n) = it.next() {
                    cur.push(n);
                }
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    words.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            c => {
                cur.push(c);
                any = true;
            }
        }
    }
    if any {
        words.push(cur);
    }
    let mut out = Vec::new();
    for w in words {
        match w.as_str() {
            "%f" | "%F" | "%u" | "%U" | "%d" | "%D" | "%n" | "%N" | "%v" | "%m" => continue,
            "%i" => {
                if let Some(i) = icon.filter(|i| !i.is_empty()) {
                    out.push("--icon".into());
                    out.push(i.into());
                }
                continue;
            }
            _ => {}
        }
        let mut s = String::new();
        let mut cs = w.chars();
        while let Some(c) = cs.next() {
            if c != '%' {
                s.push(c);
                continue;
            }
            match cs.next() {
                Some('%') => s.push('%'),
                Some('c') => s.push_str(name),
                Some('k') => s.push_str(&file.to_string_lossy()),
                _ => {}
            }
        }
        out.push(s);
    }
    out
}

/// How well a name and its words match the query's words, from 0 (not at all) up: the whole
/// name typed, every word starting a word of the name (more when the name starts with the
/// first), the initials (`vsc` for Visual Studio Code), every word inside the name, or the
/// words found among the app's keywords and description.
pub(crate) fn match_score(app: &App, words: &[Vec<u8>], fold: Fold) -> f64 {
    let name = fold_name(app.name.as_bytes(), fold);
    let joined: Vec<u8> = words.join(&b' ');
    if name == joined {
        return 1.0;
    }
    let starts = word_starts(&name);
    let at_start = |w: &[u8]| starts.iter().any(|&s| name[s..].starts_with(w));
    if words.iter().all(|w| at_start(w)) {
        return if name.starts_with(&words[0]) {
            0.9
        } else {
            0.8
        };
    }
    if let [w] = words {
        let initials: Vec<u8> = starts.iter().map(|&s| name[s]).collect();
        if w.len() >= 2 && initials.starts_with(w) {
            return 0.7;
        }
    }
    if words.iter().all(|w| contains(&name, w)) {
        return 0.4;
    }
    let mut more = name.clone();
    for k in app.keywords.iter().chain(std::iter::once(&app.detail)) {
        more.push(b' ');
        more.extend(fold_name(k.as_bytes(), fold));
    }
    let starts = word_starts(&more);
    if words
        .iter()
        .all(|w| starts.iter().any(|&s| more[s..].starts_with(w)))
    {
        return 0.3;
    }
    0.0
}

/// Where the words of a folded name start: after anything that is not a letter or digit.
pub(crate) fn word_starts(name: &[u8]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut prev_word = false;
    for (i, &b) in name.iter().enumerate() {
        // Bytes of a multi-byte character count as letters.
        let word = b.is_ascii_alphanumeric() || b >= 0x80;
        if word && !prev_word {
            out.push(i);
        }
        prev_word = word;
    }
    out
}

pub(crate) fn contains(hay: &[u8], needle: &[u8]) -> bool {
    needle.is_empty() || hay.windows(needle.len()).any(|w| w == needle)
}

/// Names of entries a person seldom means when they type an app's name: uninstallers, help,
/// web links. They rank at half, and are shown above the results only when that word is
/// typed. The word the name holds.
fn minor(name: &str) -> Option<&'static str> {
    let n = name.to_lowercase();
    [
        "uninstall",
        "readme",
        "read me",
        "help",
        "documentation",
        "manual",
        "website",
        "web site",
        "release notes",
        "license",
        "changelog",
        "what's new",
    ]
    .into_iter()
    .find(|w| n.contains(w))
}

/// Whether a query asks for apps at all: words with no filter but `type:app`, or
/// `type:app` alone. A filter on files (size, dates, extension, folders) is a search for
/// files, which no app is.
pub fn wants_apps(q: &Query) -> bool {
    let only_words = Query {
        terms: q.terms.clone(),
        excluded: q.excluded.clone(),
        accents: q.accents,
        file_type: q.file_type.filter(|t| *t == FileType::Apps),
        ..Query::default()
    };
    *q == only_words && (!q.terms.is_empty() || q.file_type == Some(FileType::Apps))
}

impl Engine {
    /// The apps `q` finds, best first, at most `limit`. With words and no `type:app`, only
    /// apps whose names the words start (or spell the initials of), or that were picked for
    /// these words before: the few a person typing a name means. With `type:app`, every app
    /// the words are found in, and with no words every app, most used first, then by name.
    /// Empty for a query that filters files (`wants_apps`). Reads the catalog on first use:
    /// call it off the interface thread.
    pub fn apps(&self, q: &Query, limit: usize) -> Vec<AppHit> {
        if limit == 0 || !wants_apps(q) {
            return Vec::new();
        }
        let all = q.file_type == Some(FileType::Apps);
        let fold = if q.accents.unwrap_or_else(|| self.match_accents()) {
            Fold::Case
        } else {
            Fold::Bare
        };
        let words: Vec<Vec<u8>> = q.terms.iter().map(|t| fold_name(t, fold)).collect();
        let not: Vec<Vec<u8>> = q.excluded.iter().map(|t| fold_name(t, fold)).collect();
        let key = typed_key(&q.terms);
        let catalog = self.shared.apps.apps();
        let used = self.app_use(&key, catalog.iter());
        let mut hits = Vec::new();
        for (app, used) in catalog.iter().zip(used) {
            let Some(used) = used else {
                continue;
            };
            let name = fold_name(app.name.as_bytes(), fold);
            if not.iter().any(|w| contains(&name, w)) {
                continue;
            }
            let base = if words.is_empty() {
                0.5
            } else {
                match_score(app, &words, fold)
            };
            if base == 0.0 {
                continue;
            }
            // Shown with words only when the name starts with them or they were picked for
            // it: a word found inside a name is not what a person typing a name means.
            if !all && base < 0.7 && used.picked == 0.0 {
                continue;
            }
            let least = minor(&app.name);
            // Above the results only when asked for by that word ("unin").
            let asked = |m: &str| words.iter().any(|w| m.as_bytes().starts_with(w));
            if !all && used.picked == 0.0 && least.is_some_and(|m| !asked(m)) {
                continue;
            }
            let mut hit = used.hit(app.clone(), base);
            if least.is_some() {
                hit.score *= 0.5;
            }
            hits.push(hit);
        }
        hits.sort_by(|a, b| {
            by_score(a, b)
                .then_with(|| a.app.name.to_lowercase().cmp(&b.app.name.to_lowercase()))
                .then_with(|| a.app.path.cmp(&b.app.path))
        });
        hits.truncate(limit);
        hits
    }

    /// What the usage history has of each of `apps`, those never used too; none for one that the
    /// person does not want to see. `key` is what is typed (`typed_key`).
    pub(crate) fn app_use<'a>(
        &self,
        key: &str,
        apps: impl Iterator<Item = &'a App>,
    ) -> Vec<Option<Used>> {
        let now = crate::now() as f64;
        let mut guard = self.usage();
        guard.history.refresh();
        let m = &guard.history.model;
        let boosts = m.typed_boost(key);
        let of = |app: &App| {
            let Some(id) = m.id_of(&app.used_as) else {
                return Some(Used::default());
            };
            let it = &m.items[id as usize];
            (!it.lowered).then(|| Used {
                adds: 0.3 * m.short(it, now).ln_1p() + 0.1 * m.long(it, now).ln_1p(),
                uses: it.uses,
                last: (it.uses > 0).then_some(it.last),
                picked: boosts.get(&id).map_or(0.0, |b| b.0),
            })
        };
        apps.map(of).collect()
    }

    /// Read apps from these folders only, from now on, instead of the system's (for tests
    /// and tools). `.desktop` files and Windows shortcuts are read from them alike.
    #[doc(hidden)]
    pub fn use_app_folders(&self, folders: Vec<PathBuf>) {
        self.shared.apps.use_folders(folders);
    }
}

/// An app as a result row: its folder and extension are the launcher's (none for a Windows
/// app with no file).
fn app_row(app: &App) -> Row {
    let launcher = app.path.to_string_lossy().starts_with(SHELL_APPS);
    Row {
        name: app.name.clone(),
        folder: if launcher {
            PathBuf::new()
        } else {
            app.path.parent().map(Path::to_path_buf).unwrap_or_default()
        },
        path: app.path.clone(),
        is_dir: false,
        size: 0,
        folder_total: false,
        modified: 0,
        ext: if launcher {
            String::new()
        } else {
            app.path
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .unwrap_or_default()
        },
        created: None,
        accessed: None,
        owner: None,
        flags: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{parse, Sort, Use};

    fn app(name: &str) -> App {
        let path = PathBuf::from(format!("/a/{name}.desktop"));
        App::new(name.into(), path, String::new(), Vec::new())
    }

    /// The app a `.desktop` file shows on the menu, if it shows one.
    fn desktop_app(text: &str, path: &Path) -> Option<App> {
        let e = DesktopEntry::parse(text);
        let menu = e.shows(&[]) && e.get("NoDisplay") != Some("true");
        e.app(path).filter(|_| menu)
    }

    fn score(name: &str, q: &str) -> f64 {
        let words: Vec<Vec<u8>> = q
            .split(' ')
            .map(|w| fold_name(w.as_bytes(), Fold::Bare))
            .collect();
        match_score(&app(name), &words, Fold::Bare)
    }

    #[test]
    fn names_the_words_start_rank_over_names_that_hold_them() {
        assert_eq!(score("Firefox", "firefox"), 1.0);
        assert_eq!(score("Firefox Web Browser", "fire"), 0.9);
        assert_eq!(score("Mozilla Firefox", "fire"), 0.8);
        assert_eq!(score("Visual Studio Code", "vsc"), 0.7);
        assert_eq!(score("Visual Studio Code", "code vis"), 0.8);
        assert_eq!(score("LibreOffice Calc", "office"), 0.4);
        assert_eq!(score("Calculator", "xyz"), 0.0);
        // Accents and case are ignored as in file names.
        assert_eq!(score("Éditeur de texte", "edit"), 0.9);
    }

    #[test]
    fn keywords_and_the_description_match_last() {
        let mut a = app("Files");
        a.keywords = vec!["folder".into(), "manager".into(), "explore".into()];
        a.detail = "File Manager".into();
        let w = |s: &str| vec![s.as_bytes().to_vec()];
        assert_eq!(match_score(&a, &w("explo"), Fold::Bare), 0.3);
        assert_eq!(match_score(&a, &w("anager"), Fold::Bare), 0.0);
    }

    #[test]
    fn desktop_files_show_what_the_menu_shows() {
        let p = Path::new("/x/org.gnome.Nautilus.desktop");
        let text = "# c\n[Desktop Entry]\nType=Application\nName=Files\nName[xx]=Fichiers\n\
                    GenericName=File Manager\nKeywords=folder;manager;\nExec=nautilus --new-window %U\n\
                    [Desktop Action new]\nName=New Window\n";
        let a = desktop_app(text, p).unwrap();
        assert_eq!(a.name, "Files");
        assert_eq!(a.detail, "File Manager");
        assert_eq!(a.keywords, ["folder", "manager", "File Manager"]);
        for hidden in ["NoDisplay=true", "Hidden=true", "TryExec=/no/such/prog"] {
            let t = format!("[Desktop Entry]\nType=Application\nName=A\n{hidden}\n");
            assert_eq!(desktop_app(&t, p), None, "{hidden}");
        }
        for hidden in ["Type=Link", "Type=Application\nNoDisplay=false"] {
            let t = format!("[Desktop Entry]\n{hidden}\n");
            assert_eq!(desktop_app(&t, p), None, "{hidden}");
        }
        let t = "[Desktop Entry]\nType=Application\nName=A\\sB\n";
        assert_eq!(desktop_app(t, p).unwrap().name, "A B");
    }

    #[test]
    fn exec_lines_lose_their_field_codes_and_quotes() {
        let f = Path::new("/x/a.desktop");
        assert_eq!(exec_args("firefox %u", "Firefox", None, f), ["firefox"]);
        assert_eq!(
            exec_args(
                r#""/opt/my app/run" --name=%c %i 100%% %k %F"#,
                "My App",
                Some("ic"),
                f
            ),
            [
                "/opt/my app/run",
                "--name=My App",
                "--icon",
                "ic",
                "100%",
                "/x/a.desktop"
            ]
        );
        assert_eq!(
            exec_args(r#"sh -c "echo \"hi\" \\$HOME""#, "", None, f),
            ["sh", "-c", r#"echo "hi" \$HOME"#]
        );
    }

    #[test]
    fn start_apps_add_only_apps_without_a_file() {
        let text = "Calculator\tMicrosoft.WindowsCalculator_8wekyb3d8bbwe!App\r\n\
                    Notepad++\tC:\\Program Files\\Notepad++\\notepad++.exe\r\n\
                    Docs\thttps://example.com/\r\n\
                    Settings\twindows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel\r\n";
        let apps = parse_start_apps(text);
        let names: Vec<&str> = apps.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["Calculator", "Settings"]);
        assert_eq!(
            apps[0].path,
            PathBuf::from("shell:AppsFolder\\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App")
        );
        assert!(is_launcher(&apps[0].path));
    }

    #[test]
    fn only_word_queries_and_type_app_ask_for_apps() {
        let q = |s: &str| crate::parse(s, 0).unwrap();
        assert!(wants_apps(&q("fire")));
        assert!(wants_apps(&q("fire !beta noaccents:")));
        assert!(wants_apps(&q("type:app")));
        assert!(wants_apps(&q("tp:apps fire")));
        assert!(!wants_apps(&q("")));
        assert!(!wants_apps(&q("fire ext:pdf")));
        assert!(!wants_apps(&q("fire type:doc")));
        assert!(!wants_apps(&q("fire dm:7d")));
        assert!(!wants_apps(&q("docs/fire")));
    }

    #[test]
    fn apps_are_found_by_their_shown_names_and_learn_from_use() {
        let dir = testkit::TempDir::new();
        std::fs::create_dir_all(dir.join("Accessories")).unwrap();
        let desktop = |file: &str, body: &str| {
            let text = format!("[Desktop Entry]\nType=Application\nExec=true\n{body}\n");
            std::fs::write(dir.join(file), text).unwrap();
        };
        desktop(
            "firefox.desktop",
            "Name=Firefox Web Browser\nKeywords=Internet;WWW;",
        );
        desktop(
            "org.gnome.Nautilus.desktop",
            "Name=Files\nGenericName=File Manager",
        );
        desktop("hidden.desktop", "Name=Fire Secret\nNoDisplay=true");
        for lnk in [
            "Accessories/Visual Studio Code.lnk",
            "Campfire Alarm.lnk",
            "Uninstall Firefox.lnk",
        ] {
            std::fs::write(dir.join(lnk), b"").unwrap();
        }
        let engine = Engine::new(Vec::new());
        engine.use_app_folders(vec![dir.to_path_buf()]);
        let names = |text: &str| -> Vec<String> {
            let q = parse(text, 0).unwrap();
            engine
                .apps(&q, 10)
                .into_iter()
                .map(|h| h.app.name)
                .collect()
        };
        assert_eq!(names("fire"), ["Firefox Web Browser"]);
        assert_eq!(names("vsc"), ["Visual Studio Code"]);
        assert_eq!(names("unin fire"), ["Uninstall Firefox"]);
        // Inside a name, or among its keywords, only with type:app.
        assert!(names("manager").is_empty());
        assert_eq!(names("tp:app manager"), ["Files"]);
        assert_eq!(names("type:app wW"), ["Firefox Web Browser"]);
        // Filters on files are no search for apps.
        assert!(names("fire ext:exe").is_empty());
        assert_eq!(
            names("type:apps"),
            [
                "Campfire Alarm",
                "Files",
                "Firefox Web Browser",
                "Visual Studio Code",
                "Uninstall Firefox"
            ]
        );
        let hit = &engine.apps(&parse("vsc", 0).unwrap(), 1)[0];
        assert_eq!(
            hit.row.path,
            dir.join("Accessories").join("Visual Studio Code.lnk")
        );
        assert_eq!(hit.app.detail, "Accessories");
        assert_eq!(hit.row.ext, "lnk");

        // Picked for "fire": first for it from now on.
        let alarm = dir.join("Campfire Alarm.lnk");
        engine.record_use(&alarm, Use::Open, "fire");
        assert_eq!(names("fire"), ["Campfire Alarm", "Firefox Web Browser"]);
        let hit = &engine.apps(&parse("fire", 0).unwrap(), 1)[0];
        assert_eq!(hit.uses, 1);
        engine.lower(&alarm, true);
        assert_eq!(names("fire"), ["Firefox Web Browser"]);
    }

    #[test]
    fn type_app_keeps_app_like_files() {
        let dir = testkit::TempDir::new();
        for f in [
            "tool.EXE",
            "Tool.lnk",
            "tool.desktop",
            "Tool.AppImage",
            "tool.txt",
            "tool.bat",
        ] {
            std::fs::write(dir.join(f), b"").unwrap();
        }
        let engine = Engine::new(vec![dir.to_path_buf()]);
        engine.index_now();
        let h = engine.search("tp:app tool", Sort::default()).unwrap();
        let mut got: Vec<String> = h.rows(0, 10).into_iter().map(|r| r.name).collect();
        got.sort();
        assert_eq!(
            got,
            ["Tool.AppImage", "Tool.lnk", "tool.EXE", "tool.desktop"]
        );
        assert_eq!(h.type_counts().get(FileType::Apps), 4);
        assert_eq!(
            h.type_counts().get(FileType::Other),
            4,
            "not a tab: in the others too"
        );
    }
}
