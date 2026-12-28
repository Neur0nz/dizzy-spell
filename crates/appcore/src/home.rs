//! The window's first view, shown while the query is empty.

/// A line of the window's first view, shown while the query is empty or starts with `@`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Home {
    /// A saved filter, by its index in `App::saved`.
    Saved(usize),
    /// An entry used before, by its index in `FirstView::suggested`.
    Opened(usize),
}

use crate::store::{Opened, Saved};
use engine::{Engine, TopHit};

/// Suggested entries the first view lists at most, unless more are pinned to it.
const SUGGESTED: usize = 5;
/// Pinned entries it lists at most.
const PINNED: usize = 12;
/// Entries it lists at most for being opened last.
const LATEST: usize = 5;

/// The entries the first view lists: what the history suggests, then the last opened that are
/// not among those, each with whether it is one of the latter. Asks the disk.
pub fn used(engine: &Engine) -> Vec<(TopHit, bool)> {
    let mut suggested = engine.suggestions(PINNED);
    let pinned = suggested.iter().filter(|t| t.why.home).count();
    suggested.truncate(pinned.max(SUGGESTED));
    let latest = engine.last_opened(LATEST, &suggested);
    let suggested = suggested.into_iter().map(|t| (t, false));
    suggested
        .chain(latest.into_iter().map(|t| (t, true)))
        .collect()
}

/// What the first view lists, and which line is highlighted.
#[derive(Debug, Clone, Default)]
pub struct FirstView {
    pub saved: Vec<Saved>,
    /// The entries used before (`used`): what the history suggests, likeliest first, then the
    /// last opened.
    pub suggested: Vec<Opened>,
    /// The highlighted line.
    pub at: usize,
}

impl FirstView {
    /// The lines for the query `text`: saved filters (narrowed by what follows `@`), after the
    /// entries used before (not while picking with `@`). What the history suggests leads
    /// (2026-12-05): the likeliest next pick is the first line and the one Enter takes.
    pub fn entries(&self, text: &str) -> Vec<Home> {
        self.lines(text).collect()
    }

    /// Whether there is nothing to list for the query `text`.
    pub fn is_empty(&self, text: &str) -> bool {
        self.lines(text).next().is_none()
    }

    fn lines(&self, text: &str) -> impl Iterator<Item = Home> + '_ {
        let picking = text.strip_prefix('@').map(|w| w.trim().to_lowercase());
        let used = match picking {
            Some(_) => 0,
            None => self.suggested.len(),
        };
        let named = move |s: &Saved| {
            let picking = picking.as_ref();
            picking.is_none_or(|w| s.name.to_lowercase().contains(w.as_str()))
        };
        let saved = self.saved.iter().enumerate();
        let saved = saved.filter(move |(_, s)| named(s));
        (0..used)
            .map(Home::Opened)
            .chain(saved.map(|(i, _)| Home::Saved(i)))
    }

    /// The words over the lines of `line`'s kind.
    pub fn heading(&self, line: Home) -> &'static str {
        match line {
            Home::Saved(_) => "Saved filters",
            Home::Opened(i) if self.suggested.get(i).is_some_and(|o| o.latest) => "Recently opened",
            Home::Opened(_) => "Suggested",
        }
    }

    /// The highlighted line for the query `text`.
    pub fn line(&self, text: &str) -> Option<Home> {
        let v = self.entries(text);
        v.get(self.at.min(v.len().saturating_sub(1))).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn opened(p: &str) -> Opened {
        Opened {
            path: PathBuf::from(p),
            at: 0,
            is_dir: false,
            latest: false,
        }
    }

    fn saved(name: &str) -> Saved {
        Saved {
            name: name.into(),
            query: String::new(),
            folder: None,
        }
    }

    /// A file opened once, just now, shows below the habits, and no entry shows twice. Pins all
    /// show.
    #[test]
    fn the_last_opened_follow_what_is_suggested() {
        let dir = testkit::TempDir::new();
        let engine = Engine::new(vec![dir.to_path_buf()]);
        let put = |name: String| {
            let path = dir.join(name);
            std::fs::write(&path, "x").unwrap();
            // An old file: one just changed is suggested for that.
            let old = std::time::SystemTime::now() - std::time::Duration::from_secs(90 * 86_400);
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(old).unwrap();
            path
        };
        let habits: Vec<PathBuf> = (0..8).map(|i| put(format!("habit-{i}"))).collect();
        let once = put("once".into());
        engine.index_once();
        let now = oskit::now();
        for (i, path) in (0i64..).zip(&habits) {
            for day in 1..10 {
                engine.record_use_at(path, engine::Use::Open, "", now - day * 86_400 - i);
            }
        }
        engine.record_use_at(&once, engine::Use::Open, "", now - 60);
        let split = |engine: &Engine| {
            let (latest, suggested): (Vec<_>, Vec<_>) = used(engine).into_iter().partition(|u| u.1);
            let paths = |v: Vec<(TopHit, bool)>| -> Vec<PathBuf> {
                v.into_iter().map(|(t, _)| t.row.path).collect()
            };
            (paths(suggested), paths(latest))
        };
        let (suggested, latest) = split(&engine);
        assert_eq!((suggested.len(), latest.len()), (SUGGESTED, 4));
        assert_eq!(latest[0], once);
        assert!(latest.iter().all(|p| !suggested.contains(p)));

        for path in &habits[..7] {
            engine.pin_home(path, true);
        }
        let (suggested, latest) = split(&engine);
        assert_eq!(suggested, habits[..7]);
        assert_eq!(latest, [once, habits[7].clone()]);
    }

    #[test]
    fn each_kind_of_line_has_its_heading() {
        let latest = Opened {
            latest: true,
            ..opened("/b")
        };
        let f = FirstView {
            saved: vec![saved("Photos")],
            suggested: vec![opened("/a"), latest],
            ..FirstView::default()
        };
        let over: Vec<_> = f.entries("").into_iter().map(|h| f.heading(h)).collect();
        assert_eq!(over, ["Suggested", "Recently opened", "Saved filters"]);
    }

    #[test]
    fn suggestions_lead_and_at_narrows_to_saved_filters() {
        let mut f = FirstView {
            saved: vec![saved("Photos"), saved("Reports")],
            suggested: vec![opened("/a")],
            ..FirstView::default()
        };
        assert_eq!(
            f.entries(""),
            [Home::Opened(0), Home::Saved(0), Home::Saved(1)]
        );
        assert_eq!(f.entries("@rep"), [Home::Saved(1)]);
        f.at = 9;
        assert_eq!(
            f.line("@rep"),
            Some(Home::Saved(1)),
            "past the end: the last"
        );
        assert_eq!(f.line("@zzz"), None);
    }
}
