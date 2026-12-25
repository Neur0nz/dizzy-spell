//! The query line: the words typed, the filter tokens, the folder searched in, and Tab
//! stepping through suggestions. What a window shows in its query field and searches for.

use std::path::PathBuf;

use engine::{ParseError, Query};

use crate::filters::{self, Filter};
use crate::suggest::{self, Offer, Source};

#[derive(Debug, Clone, Default)]
pub struct QueryLine {
    /// The words as typed (filter words already turned into tokens).
    pub text: String,
    /// The filter tokens in the query line, at most one of each kind. The Filter menu sets
    /// them, and a filter word typed in the query turns into one.
    pub filters: Vec<Filter>,
    /// The folder searched in, a token in the query line. Held as a path, never as query
    /// text, because a `"` in a folder name cannot be written inside `in:"…"`.
    pub scope: Option<PathBuf>,
    /// Past searches from the history, best first, read whenever the query empties.
    pub past: Vec<String>,
    /// Suggestions being stepped through with Tab, until something else is typed.
    pub cycle: Option<Cycle>,
    /// Whether the line may list the running programs (`procs::ask`): in the search window only.
    pub programs: bool,
}

/// Suggestions being stepped through with Tab: the choices, the one written in, and the
/// query line as it was before the first Tab, which Esc puts back.
#[derive(Debug, Clone)]
pub struct Cycle {
    pub offer: Offer,
    pub at: usize,
    before_text: String,
    before_filters: Vec<Filter>,
}

/// What a Tab press comes to.
#[derive(Debug, Clone, PartialEq)]
pub enum Tab {
    /// Write this text in as the query (the filters are already set): a suggestion.
    Write(String),
    /// Nothing to suggest: swap the readings.
    Swap,
    /// Nothing happens.
    Nothing,
}

impl QueryLine {
    /// The query line as text: the filter tokens, then the typed text. The tokens go first so
    /// that an unclosed quote in the typed text cannot swallow them.
    pub fn full(&self) -> String {
        let mut q: Vec<&str> = self.filters.iter().map(|f| f.word.as_str()).collect();
        let text = filters::without_pending(&self.text);
        q.push(&text);
        q.join(" ")
    }

    /// The query line as one query, without the folder: what a saved filter keeps beside the
    /// folder.
    pub fn to_save(&self) -> String {
        self.with_text(&self.text)
    }

    /// The query line as one query, as far as it is typed: without the filter still being typed
    /// at its end (`completes`), and without the folder.
    pub fn typed_so_far(&self) -> String {
        let text = match self.query() {
            Err(e) if self.completes(&e.word) => self.text.strip_suffix(&e.word),
            _ => None,
        };
        self.with_text(text.unwrap_or(&self.text))
    }

    /// The filter tokens and `text` as one query.
    fn with_text(&self, text: &str) -> String {
        let mut q: Vec<String> = self.filters.iter().map(|f| f.word.clone()).collect();
        q.push(filters::without_pending(text).trim().to_string());
        q.retain(|w| !w.is_empty());
        q.join(" ")
    }

    /// The query the engine runs: the query line parsed, plus the scope control's folder.
    pub fn query(&self) -> Result<Query, ParseError> {
        let mut q = engine::parse(&self.full(), oskit::now())?;
        if let Some(folder) = &self.scope {
            if q.scope.is_some() {
                let word = filters::words(&self.text)
                    .into_iter()
                    .find(|w| w.get(..3).is_some_and(|h| h.eq_ignore_ascii_case("in:")))
                    .unwrap_or("in:");
                return Err(ParseError {
                    word: word.to_string(),
                    reason: "the folder is given twice",
                });
            }
            q.scope = Some(folder.clone());
        }
        Ok(q)
    }

    /// What to suggest for the text typed, while Tab is not stepping through suggestions.
    pub fn offer(&self) -> Option<Offer> {
        if self.cycle.is_some() {
            return None;
        }
        suggest::offer(&self.text, &self.past, self.programs)
    }

    /// The grey text after the caret: what taking the first suggestion adds.
    pub fn ghost(&self) -> Option<String> {
        let o = self.offer()?;
        o.ghost(&self.text).map(str::to_string)
    }

    /// The suggestions the line above the query lists, and which one is written in (while
    /// Tab steps through them) or would be.
    pub fn suggestions(&self) -> Option<(Offer, usize, bool)> {
        match &self.cycle {
            Some(c) => Some((c.offer.clone(), c.at, true)),
            None => self.offer().map(|o| (o, 0, false)),
        }
    }

    /// Whether `word`, which cannot be read, is a filter still being typed at the query's end:
    /// it has no value yet (`owner:`), or a suggestion would complete it (`type:im`).
    pub fn completes(&self, word: &str) -> bool {
        let filter = |o: Offer| !matches!(o.source, Source::Past);
        let offered = || suggest::offer(&self.text, &self.past, self.programs).is_some_and(filter);
        self.text.ends_with(word) && (word.ends_with(':') || offered())
    }

    /// Tab (or Shift+Tab, `forward` false): write in the first suggestion, then step through
    /// the others in place. A lone suggestion once written in, Tab goes on to what follows it
    /// (a filter's values after its name). With nothing to suggest, Tab swaps the readings.
    pub fn tab(&mut self, forward: bool) -> Tab {
        if let Some(c) = &mut self.cycle {
            let n = c.offer.choices.len();
            if n > 1 {
                c.at = if forward {
                    (c.at + 1) % n
                } else {
                    (c.at + n - 1) % n
                };
                return self.cycle_choice();
            }
            if !forward {
                return Tab::Nothing;
            }
            self.cycle = None;
            return match suggest::offer(&self.text, &self.past, self.programs) {
                Some(o) => self.start_cycle(o),
                None => Tab::Nothing,
            };
        }
        if !forward {
            return Tab::Nothing;
        }
        match self.offer() {
            Some(o) => self.start_cycle(o),
            None => Tab::Swap,
        }
    }

    fn start_cycle(&mut self, offer: Offer) -> Tab {
        self.cycle = Some(Cycle {
            offer,
            at: 0,
            before_text: self.text.clone(),
            before_filters: self.filters.clone(),
        });
        self.cycle_choice()
    }

    /// The suggestion the cycle is at, over the query line as it was before Tab: a past
    /// search may hold filters, which become tokens, and the next one replaces them. Puts the
    /// filters back as they were; the text to write in is the answer.
    fn cycle_choice(&mut self) -> Tab {
        let Some(c) = &self.cycle else {
            return Tab::Nothing;
        };
        self.filters = c.before_filters.clone();
        Tab::Write(c.offer.choices[c.at].text.clone())
    }

    /// The first suggestion, taken whole (→ at the end of the query): the text to write in.
    pub fn take_ghost(&self) -> Option<String> {
        Some(self.offer()?.choices[0].text.clone())
    }

    /// Suggestion `i`, clicked: the text to write in, over the filters as they were before
    /// Tab. Done with stepping.
    pub fn take_choice(&mut self, i: usize) -> Option<String> {
        let choice = match &self.cycle {
            Some(c) => c.offer.choices.get(i).cloned(),
            None => self.offer().and_then(|o| o.choices.get(i).cloned()),
        }?;
        if let Some(c) = self.cycle.take() {
            self.filters = c.before_filters;
        }
        Some(choice.text)
    }

    /// Esc after Tab: the filters as they were before the first Tab, and the text to write
    /// back in; None when Tab was not stepping.
    pub fn undo_cycle(&mut self) -> Option<String> {
        let c = self.cycle.take()?;
        self.filters = c.before_filters;
        Some(c.before_text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(text: &str, past: &[&str]) -> QueryLine {
        QueryLine {
            text: text.into(),
            past: past.iter().map(|s| s.to_string()).collect(),
            ..QueryLine::default()
        }
    }

    #[test]
    fn tab_steps_through_past_searches_both_ways_and_undo_puts_the_line_back() {
        let mut q = line("inv", &["invoice 2025", "invoices scan", "report"]);
        assert_eq!(q.ghost().as_deref(), Some("oice 2025"));
        assert_eq!(q.tab(true), Tab::Write("invoice 2025".into()));
        assert_eq!(q.ghost(), None, "no grey text while stepping");
        assert_eq!(q.tab(true), Tab::Write("invoices scan".into()));
        assert_eq!(q.tab(false), Tab::Write("invoice 2025".into()));
        assert_eq!(q.undo_cycle().as_deref(), Some("inv"));
        assert!(q.cycle.is_none());
        assert_eq!(q.undo_cycle(), None);
    }

    #[test]
    fn a_filter_being_typed_is_told_from_a_wrong_one() {
        assert!(line("budget type:im", &[]).completes("type:im"));
        assert!(!line("dm:9x", &[]).completes("dm:9x"), "nothing starts so");
        // What is wrong is an earlier word.
        assert!(!line("dm:9x type:im", &[]).completes("dm:9x"));
        // A past search starts so: that says nothing of the filter.
        assert!(!line("dm:9x", &["dm:9x budget"]).completes("dm:9x"));
        // A name that Tab wrote in waits for its value.
        let mut q = line("budget :ty", &[]);
        assert_eq!(q.tab(true), Tab::Write("budget type:".into()));
        q.text = "budget type:".into();
        assert!(q.completes("type:"));
        // One whose values are not suggested, too.
        assert!(line("budget owner:", &[]).completes("owner:"));
        assert!(!line("owner: budget", &[]).completes("owner:"));
    }

    #[test]
    fn what_is_typed_so_far_leaves_out_the_filter_being_typed() {
        let far = |text: &str| {
            let mut q = line(text, &[]);
            q.filters = vec![Filter::parse("ext:pdf").unwrap()];
            q.typed_so_far()
        };
        assert_eq!(far("budget type:im"), "ext:pdf budget");
        assert_eq!(far("budget :ty"), "ext:pdf budget");
        assert_eq!(far("type:"), "ext:pdf");
        // A wrong one stays, to be told of, and so does one that reads as it is.
        assert_eq!(far("budget dm:9x"), "ext:pdf budget dm:9x");
        assert_eq!(far("budget size:>1"), "ext:pdf budget size:>1");
    }

    #[test]
    fn with_nothing_to_suggest_tab_swaps_and_shift_tab_does_nothing() {
        let mut q = line("zzqx", &[]);
        assert_eq!(q.tab(false), Tab::Nothing);
        assert_eq!(q.tab(true), Tab::Swap);
    }

    #[test]
    fn the_type_token_survives_an_unclosed_quote() {
        let mut q = line("\"half typed", &[]);
        q.filters = vec![Filter::parse("type:code").unwrap()];
        let parsed = engine::parse(&q.full(), 0).unwrap();
        assert_eq!(parsed.file_type, Some(engine::FileType::Code));
        assert_eq!(parsed.terms, vec![b"half typed".to_vec()]);
    }

    #[test]
    fn a_scope_goes_in_as_a_path_whatever_its_name() {
        let mut q = line("notes", &[]);
        let odd = PathBuf::from("/a \"quoted\" folder");
        q.scope = Some(odd.clone());
        let parsed = q.query().unwrap();
        assert_eq!(parsed.scope, Some(odd));
        assert_eq!(parsed.terms, vec![b"notes".to_vec()]);
        q.text = "notes IN:/elsewhere".into();
        assert_eq!(q.query().unwrap_err().word, "IN:/elsewhere");
    }
}
