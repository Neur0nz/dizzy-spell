//! The pages of the system's settings ("Bluetooth", "Display"), found by name like its apps
//! (`crate::apps`), which they are read and ranked with.
//!
//! - Windows opens a page by a link (`ms-settings:bluetooth`), but nothing it documents lists the
//!   pages' names. `pages.txt` does, with their names in Hebrew and other words for them. A page
//!   for hardware that the computer has not, or that an older Windows lacks, opens the first page
//!   of Settings.
//! - Linux: GNOME and KDE have a `.desktop` file for each page, hidden from the menu, with its
//!   name in the person's language. GNOME's pages get the Hebrew names and the other words of the
//!   Windows page that `pages.txt` pairs them with.
//!
//! With other results (`Engine::pages_named`) a page comes only when the words typed begin one of
//! its names. `settings:` lists every page that has them (`Engine::pages`).

use crate::apps::{by_score, contains, word_starts, App, AppHit, DesktopEntry, Used};
use crate::usage::typed_key;
use crate::{Engine, Query};
use index_core::{fold_name, Fold};
use std::path::{Path, PathBuf};

/// How the link to a page of Windows' Settings begins.
pub const SETTINGS_LINK: &str = "ms-settings:";

/// Pages shown with other results at most.
pub const PAGES_SHOWN: usize = 2;

/// Whether this system's pages can be listed.
pub const fn offered() -> bool {
    cfg!(any(windows, target_os = "linux"))
}

/// Whether `path` is the link to a page rather than a file.
pub fn is_link(path: &Path) -> bool {
    path.to_string_lossy().starts_with(SETTINGS_LINK)
}

/// One page of the system's settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Page {
    /// Its name, what opens it, and where in Settings it is (`detail`). The `keywords` are the
    /// desktop's own: many, and loosely about it ("Photos" for privacy).
    app: App,
    /// Its name in Hebrew, where `app` has it in another language.
    hebrew: Option<String>,
    /// What else people call it.
    also: Vec<String>,
    /// Its name is a word that files are searched for: it is not shown among them.
    quiet: bool,
}

/// A line of `pages.txt`.
struct Entry {
    link: &'static str,
    name: &'static str,
    hebrew: &'static str,
    place: &'static str,
    also: Vec<String>,
    /// The page of GNOME's settings that is about the same.
    gnome: Option<&'static str>,
    quiet: bool,
}

fn entries() -> impl Iterator<Item = Entry> {
    let lines = include_str!("pages.txt").lines().map(str::trim);
    let lines = lines.filter(|l| !l.is_empty() && !l.starts_with('#'));
    lines.map(|line| {
        let (quiet, line) = match line.strip_prefix('-') {
            Some(rest) => (true, rest),
            None => (false, line),
        };
        let mut parts = line.split('|').map(str::trim);
        let mut next = || parts.next().unwrap_or_default();
        Entry {
            link: next(),
            name: next(),
            hebrew: next(),
            place: next(),
            also: (next().split(',').map(str::trim))
                .filter(|w| !w.is_empty())
                .map(String::from)
                .collect(),
            gnome: Some(next()).filter(|p| !p.is_empty()),
            quiet,
        }
    })
}

/// The pages of Windows' Settings, in its order.
pub(crate) fn windows() -> Vec<Page> {
    let page = |e: Entry| Page {
        app: App::new(
            e.name.into(),
            PathBuf::from(format!("{SETTINGS_LINK}{}", e.link)),
            e.place.into(),
            Vec::new(),
        ),
        hebrew: (e.hebrew != e.name).then(|| e.hebrew.into()),
        also: e.also,
        quiet: e.quiet,
    };
    entries().map(page).collect()
}

/// The page that the `.desktop` file `e` at `path` opens, if it is one of GNOME's or KDE's
/// settings. `desktops` are the names of the desktop that runs, in small letters.
pub(crate) fn of_desktop(e: &DesktopEntry, path: &Path, desktops: &[String]) -> Option<Page> {
    let mut exec = e.get("Exec")?.split_whitespace();
    let program = exec.next()?.rsplit('/').next()?;
    // The last is the page's own: "system datetime".
    let panel = exec.last()?;
    let gnome = match program {
        "gnome-control-center" => true,
        // Unlike GNOME's, these do not say that they are for one desktop only.
        "systemsettings" | "kcmshell5" | "kcmshell6" if desktops.iter().any(|d| d == "kde") => {
            false
        }
        _ => return None,
    };
    if e.get("NoDisplay") != Some("true") {
        return None;
    }
    let app = e.app(path)?;
    let known = entries().find(|k| gnome && k.gnome == Some(panel));
    let (hebrew, also) = known.map_or((None, Vec::new()), |k| (Some(k.hebrew.into()), k.also));
    Some(Page {
        app,
        hebrew,
        also,
        quiet: false,
    })
}

/// How a page's name, or another word for it, has the words typed.
enum Has {
    /// Each starts one of its words.
    Inside,
    /// It begins with the first of them, too.
    Start,
    /// They are all of it.
    Whole,
}

fn has(phrase: &str, words: &[Vec<u8>], fold: Fold) -> Option<Has> {
    let phrase = fold_name(phrase.as_bytes(), fold);
    if phrase == words.join(&b' ') {
        return Some(Has::Whole);
    }
    let starts = word_starts(&phrase);
    let one = |w: &Vec<u8>| starts.iter().any(|&s| phrase[s..].starts_with(w));
    if !words.iter().all(one) {
        return None;
    }
    let first = words.first().is_some_and(|w| phrase.starts_with(w));
    Some(if first { Has::Start } else { Has::Inside })
}

/// From here on a page shows with other results.
const CLEAR: f64 = 0.75;

/// How well `page` matches `words`, and whether it is its Hebrew name that does. 0 for not at all.
fn score(page: &Page, words: &[Vec<u8>], fold: Fold) -> (f64, bool) {
    let letters = words
        .iter()
        .map(|w| String::from_utf8_lossy(w).chars().count());
    let letters: usize = letters.sum();
    // Fewer begin too many names. Hebrew writes no vowels, so its words are shorter.
    let latin = words.iter().all(|w| w.is_ascii());
    let enough = letters > if latin { 3 } else { 2 };
    let named = |name: &str| -> f64 {
        match has(name, words, fold) {
            Some(Has::Whole) => 1.0,
            Some(Has::Start) if enough => 0.9,
            Some(_) => 0.7,
            None => 0.0,
        }
    };
    let name = named(&page.app.name);
    let hebrew = page.hebrew.as_deref().map_or(0.0, named);
    // Half of it, as "file" and "free" begin some that are about something else.
    let half = |p: &str| 2 * letters >= p.chars().count();
    let also = page.also.iter().map(|p| match has(p, words, fold) {
        Some(Has::Whole) => 0.85,
        Some(Has::Start) if enough && half(p) => CLEAR,
        Some(_) => 0.5,
        None => 0.0,
    });
    let best = also.fold(name.max(hebrew), f64::max);
    if best > 0.0 {
        return (best, hebrew == best && name < best);
    }
    // A word of its name and one of where it is, say.
    let all = [&page.app.name, &page.app.detail].into_iter();
    let all = all.chain(&page.hebrew).chain(&page.also);
    let mut text = Vec::new();
    for part in all.chain(&page.app.keywords) {
        text.extend(fold_name(part.as_bytes(), fold));
        text.push(b' ');
    }
    let starts = word_starts(&text);
    let one = |w: &Vec<u8>| starts.iter().any(|&s| text[s..].starts_with(w));
    (if words.iter().all(one) { 0.3 } else { 0.0 }, false)
}

/// The words without the one that says that settings are meant ("sound settings"), if one does
/// and others are left.
fn without_settings(words: &[Vec<u8>]) -> Option<Vec<Vec<u8>>> {
    let says = |w: &Vec<u8>| {
        ["settings", "setting", "הגדרות", "הגדרת"]
            .map(str::as_bytes)
            .contains(&&w[..])
    };
    let left: Vec<Vec<u8>> = words.iter().filter(|w| !says(w)).cloned().collect();
    (!left.is_empty() && left.len() < words.len()).then_some(left)
}

/// Whether a query may mean a page of the settings: words, with no filter.
fn may_mean_page(q: &Query) -> bool {
    let only_words = Query {
        terms: q.terms.clone(),
        excluded: q.excluded.clone(),
        accents: q.accents,
        ..Query::default()
    };
    *q == only_words && !q.terms.is_empty()
}

impl Engine {
    /// The pages of the system's settings that the words of `q` name, best first: those that a
    /// name of begins with them, and those picked for them before. `PAGES_SHOWN` at most; none for
    /// a query that filters files. Reads the catalog on first use: call it off the interface
    /// thread.
    pub fn pages_named(&self, q: &Query) -> Vec<AppHit> {
        if !may_mean_page(q) {
            return Vec::new();
        }
        let fold = match q.accents.unwrap_or_else(|| self.match_accents()) {
            true => Fold::Case,
            false => Fold::Bare,
        };
        let folded =
            |all: &[Vec<u8>]| -> Vec<Vec<u8>> { all.iter().map(|t| fold_name(t, fold)).collect() };
        let (words, not) = (folded(&q.terms), folded(&q.excluded));
        let left = without_settings(&words);
        let least = if left.is_some() { 0.5 } else { CLEAR };
        let asked = left.as_ref().unwrap_or(&words);
        let mut hits = self.scored_pages(&typed_key(&q.terms), |page, used| {
            let picked = used?.picked > 0.0;
            let name = fold_name(page.app.name.as_bytes(), fold);
            if not.iter().any(|w| contains(&name, w)) {
                return None;
            }
            let (base, hebrew) = score(page, asked, fold);
            let shows = base >= least && (left.is_some() || !page.quiet);
            (base > 0.0 && (shows || picked)).then_some((base, hebrew))
        });
        hits.truncate(PAGES_SHOWN);
        hits
    }

    /// Every page of the system's settings that has the words of one of the `readings`, best
    /// first; with no words all of them, those used first, and those too that are never to be
    /// suggested. As `pages_named`, off the interface thread.
    pub fn pages(&self, readings: &[Vec<String>]) -> Vec<AppHit> {
        let folded = |r: &Vec<String>| -> Vec<Vec<u8>> {
            let words = r.iter().map(|w| fold_name(w.as_bytes(), Fold::Bare));
            words.filter(|w| !w.is_empty()).collect()
        };
        let readings: Vec<_> = readings.iter().map(folded).collect();
        self.scored_pages("", |page, _| {
            let scores = readings.iter().map(|words| match words.is_empty() {
                true => (0.5, false),
                false => score(page, words, Fold::Bare),
            });
            let best = scores.max_by(|a, b| a.0.total_cmp(&b.0))?;
            (best.0 > 0.0).then_some(best)
        })
    }

    /// The pages that `of` gives a score, with their use, best first. `of` is told what use the page
    /// had, `key` being typed (none if it is never to be suggested), and also says whether the page
    /// shows by its Hebrew name.
    fn scored_pages(
        &self,
        key: &str,
        of: impl Fn(&Page, Option<&Used>) -> Option<(f64, bool)>,
    ) -> Vec<AppHit> {
        let pages = self.shared.apps.pages();
        let used = self.app_use(key, pages.iter().map(|p| &p.app));
        let hits = pages.iter().zip(used).filter_map(|(page, used)| {
            let (base, hebrew) = of(page, used.as_ref())?;
            let mut app = page.app.clone();
            if let Some(name) = page.hebrew.as_ref().filter(|_| hebrew) {
                app.name.clone_from(name);
            }
            Some(used.unwrap_or_default().hit(app, base))
        });
        let mut hits: Vec<AppHit> = hits.collect();
        for hit in &mut hits {
            // What shows is the page, not the file that opens it.
            hit.row.ext.clear();
            hit.row.folder = PathBuf::new();
        }
        // Equal ones keep the order they have in Settings.
        hits.sort_by(by_score);
        hits
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{parse, Use};

    fn words(q: &str) -> Vec<Vec<u8>> {
        let words = q.split(' ').filter(|w| !w.is_empty());
        words.map(|w| fold_name(w.as_bytes(), Fold::Bare)).collect()
    }

    /// The pages of Windows that show with other results for `q`, best first.
    fn clear(q: &str) -> Vec<String> {
        let mut found: Vec<(f64, String)> = Vec::new();
        for page in windows().iter().filter(|p| !p.quiet) {
            let (score, hebrew) = score(page, &words(q), Fold::Bare);
            let name = page.hebrew.clone().filter(|_| hebrew);
            if score >= CLEAR {
                found.push((score, name.unwrap_or(page.app.name.clone())));
            }
        }
        found.sort_by(|a, b| b.0.total_cmp(&a.0));
        found.into_iter().map(|(_, name)| name).collect()
    }

    #[test]
    fn every_line_of_the_list_is_whole() {
        let mut links = std::collections::HashSet::new();
        let mut names = std::collections::HashSet::new();
        let mut panels = std::collections::HashSet::new();
        for e in entries() {
            let link = |c: char| c.is_ascii_lowercase() || c == '-';
            assert!(!e.link.is_empty() && e.link.chars().all(link), "{}", e.link);
            assert!(links.insert(e.link), "{} twice", e.link);
            assert!(names.insert(e.name), "{} twice", e.name);
            for part in [e.name, e.hebrew, e.place] {
                assert!(!part.is_empty(), "{}", e.link);
            }
            assert!(e.gnome.is_none_or(|p| panels.insert(p)), "{:?}", e.gnome);
        }
        let lines = include_str!("pages.txt").lines();
        let lines = lines.filter(|l| !l.is_empty() && !l.starts_with('#'));
        for line in lines {
            assert!((3..=5).contains(&line.matches('|').count()), "{line}");
        }
    }

    #[test]
    fn a_page_is_found_by_its_name_and_by_what_people_call_it() {
        for (typed, page) in [
            ("bluetooth", "Bluetooth"),
            ("blue", "Bluetooth"),
            ("display", "Display"),
            ("screen", "Display"),
            ("wifi", "Wi-Fi"),
            ("wi-fi", "Wi-Fi"),
            ("network", "Network & internet"),
            ("internet", "Network & internet"),
            ("volume", "Volume mixer"),
            ("wallpaper", "Background"),
            ("dark mode", "Colors"),
            ("uninstall", "Installed apps"),
            ("updates", "Windows Update"),
            ("date time", "Date & time"),
            ("vpn", "VPN"),
            ("תצוגה", "תצוגה"),
            ("מסך", "Display"),
            ("מדפס", "מדפסות וסורקים"),
            ("עדכונים", "Windows Update"),
            ("רשת", "רשת ואינטרנט"),
        ] {
            let found = clear(typed);
            let shown = &found[..found.len().min(PAGES_SHOWN)];
            assert!(shown.iter().any(|n| n == page), "{typed}: {found:?}");
        }
    }

    #[test]
    fn words_that_files_are_searched_for_bring_no_page() {
        for typed in [
            "bl",
            "in",
            "report",
            "documents",
            "pictures",
            "downloads",
            "email",
            "project",
            "size",
            "note",
            "scr",
            "pro",
            "location",
            "family",
            "mode",
            "access",
            "invoice",
            "photo",
            "file",
            "free",
            "large",
            "mail",
        ] {
            assert_eq!(clear(typed), Vec::<String>::new(), "{typed}");
        }
    }

    const PANEL: &str = "[Desktop Entry]\nType=Application\nNoDisplay=true\n";

    fn engine(files: &[(&str, &str)]) -> (Engine, testkit::TempDir) {
        let dir = testkit::TempDir::new();
        for (name, rest) in files {
            std::fs::write(dir.join(name), format!("{PANEL}{rest}\n")).unwrap();
        }
        let engine = Engine::new(Vec::new());
        engine.use_app_folders(vec![dir.to_path_buf()]);
        (engine, dir)
    }

    fn gnome() -> (Engine, testkit::TempDir) {
        engine(&[
            (
                "gnome-bluetooth-panel.desktop",
                "Name=Bluetooth\nExec=gnome-control-center bluetooth\nKeywords=share;obex;",
            ),
            (
                "gnome-datetime-panel.desktop",
                "Name=Date & Time\nExec=gnome-control-center system datetime",
            ),
            (
                "gnome-display-panel.desktop",
                "Name=Displays\nExec=/usr/bin/gnome-control-center display\nKeywords=Night;",
            ),
            (
                "gnome-sound-panel.desktop",
                "Name=Sound\nExec=gnome-control-center sound",
            ),
            (
                "viewer.desktop",
                "Name=Bluetooth viewer\nExec=viewer bluetooth",
            ),
        ])
    }

    fn names(hits: Vec<AppHit>) -> Vec<String> {
        hits.into_iter().map(|h| h.row.name).collect()
    }

    fn named(engine: &Engine, q: &str) -> Vec<String> {
        names(engine.pages_named(&parse(q, 0).unwrap()))
    }

    fn listed(engine: &Engine, words: &str) -> Vec<String> {
        let words = words.split_whitespace().map(String::from).collect();
        names(engine.pages(&[words]))
    }

    #[test]
    fn the_desktop_s_own_pages_are_found_with_other_names_too() {
        let (engine, _dir) = gnome();
        for (typed, page) in [
            ("bluetooth", "Bluetooth"),
            ("date", "Date & Time"),
            ("screen", "Displays"),
            ("תצוגה", "תצוגה"),
            ("sound settings", "Sound"),
            ("הגדרות צליל", "צליל"),
        ] {
            assert_eq!(named(&engine, typed), [page], "{typed}");
        }
        // Nor by the desktop's own keywords, with a filter, or by a word that is left out.
        for typed in [
            "obex",
            "night",
            "settings",
            "sound ext:wav",
            "sound !sound",
            "type:app",
        ] {
            assert_eq!(named(&engine, typed), Vec::<String>::new(), "{typed}");
        }
        let apps = engine.apps(&parse("type:app", 0).unwrap(), 10);
        assert!(apps.is_empty(), "a page is no app");
    }

    #[test]
    fn all_pages_are_listed_and_those_that_have_the_words() {
        let (engine, _dir) = gnome();
        assert_eq!(listed(&engine, "").len(), 4);
        assert_eq!(listed(&engine, "s"), ["Sound", "Displays", "Bluetooth"]);
        assert_eq!(listed(&engine, "night"), ["Displays"]);
        assert_eq!(listed(&engine, "xyz"), Vec::<String>::new());
        // Read as typed and on the other keyboard layout.
        let both = [vec!["דםומג".to_string()], vec!["sound".to_string()]];
        assert_eq!(names(engine.pages(&both)), ["Sound"]);
    }

    #[test]
    fn kde_s_pages_are_for_kde() {
        let e = DesktopEntry::parse(&format!(
            "{PANEL}Name=Mouse\nExec=systemsettings kcm_mouse\n"
        ));
        let path = Path::new("/a/kcm_mouse.desktop");
        assert!(of_desktop(&e, path, &["gnome".into()]).is_none());
        assert!(of_desktop(&e, path, &["kde".into()]).is_some());
    }

    #[test]
    fn a_page_picked_for_a_word_comes_with_it() {
        let (engine, dir) = gnome();
        assert!(named(&engine, "ti").is_empty());
        let clock = dir.join("gnome-datetime-panel.desktop");
        engine.record_use(&clock, Use::Open, "ti");
        assert_eq!(named(&engine, "ti"), ["Date & Time"]);
        assert_eq!(listed(&engine, "")[0], "Date & Time", "used first");
    }

    #[test]
    fn a_page_never_to_be_suggested_is_listed_still() {
        let (engine, dir) = gnome();
        engine.lower(&dir.join("gnome-sound-panel.desktop"), true);
        assert!(named(&engine, "sound").is_empty());
        assert_eq!(listed(&engine, "sound"), ["Sound"]);
    }

    #[test]
    fn a_link_is_kept_in_the_history_as_it_is() {
        let link = Path::new("ms-settings:display");
        assert_eq!(crate::usage::rank::canonical(link), b"ms-settings:display");
    }

    /// GNOME shows these names for its own pages.
    #[test]
    fn no_name_of_a_gnome_page_is_about_windows() {
        for e in entries().filter(|e| e.gnome.is_some()) {
            assert!(!e.hebrew.contains("Windows"), "{}", e.hebrew);
        }
    }

    #[test]
    fn a_link_is_opened_as_a_launcher_is() {
        let page = &windows()[0].app.path;
        assert_eq!(page, Path::new("ms-settings:display"));
        assert!(is_link(page) && crate::apps::is_launcher(page));
        assert!(!is_link(Path::new("/home/ada/ms-settings:display")));
    }
}
