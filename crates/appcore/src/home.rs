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

/// Suggested entries the first view lists at most.
pub const HOME_OPENED: usize = 12;

/// What the first view lists, and which line is highlighted.
#[derive(Debug, Clone, Default)]
pub struct FirstView {
    pub saved: Vec<Saved>,
    /// What the usage history suggests, likeliest first.
    pub suggested: Vec<Opened>,
    /// The highlighted line.
    pub at: usize,
}

impl FirstView {
    /// The lines for the query `text`: saved filters (narrowed by what follows `@`), after the
    /// suggested entries (not while picking with `@`). What the history suggests leads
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
        let recent = match picking {
            Some(_) => 0,
            None => self.suggested.len().min(HOME_OPENED),
        };
        let named = move |s: &Saved| {
            let picking = picking.as_ref();
            picking.is_none_or(|w| s.name.to_lowercase().contains(w.as_str()))
        };
        let saved = self.saved.iter().enumerate();
        let saved = saved.filter(move |(_, s)| named(s));
        (0..recent)
            .map(Home::Opened)
            .chain(saved.map(|(i, _)| Home::Saved(i)))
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
        }
    }

    fn saved(name: &str) -> Saved {
        Saved {
            name: name.into(),
            query: String::new(),
            folder: None,
        }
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
