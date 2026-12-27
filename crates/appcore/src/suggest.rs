//! Suggestions while typing: past searches, and the names and values of filters. What the
//! query line would become is shown in grey after the caret, the other choices in the small
//! line above the query. Tab writes the first in, and Tab again swaps in the next in place
//! (`App::tab`); the arrows and Enter stay on the results.

use crate::{filters, pages, procs};
use engine::FileType;

/// Where the choices come from, which names the line above the query.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// What was typed before when something was opened, revealed or copied.
    Past,
    /// The names a filter written with a leading colon may become (`:d`).
    Names,
    /// The values of a filter whose name and colon are written (`ext:`).
    Values(&'static str),
}

/// One choice: the words shown for it, and the query text it makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub label: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub source: Source,
    /// Best first; never empty.
    pub choices: Vec<Choice>,
}

/// Past searches the line above the query lists at most.
pub const MOST: usize = 4;
/// Filter values it lists at most.
const MOST_VALUES: usize = 8;

/// Extensions worth offering after `ext:` when the past searches name none, commonest first.
const COMMON_EXT: [&str; 12] = [
    "pdf", "docx", "xlsx", "txt", "md", "jpg", "png", "zip", "mp4", "csv", "pptx", "exe",
];
const WHEN: [&str; 5] = ["today", "yesterday", "7d", "30d", "365d"];
const SIZES: [&str; 4] = [">1mb", ">10mb", ">100mb", ">1gb"];

impl Offer {
    /// The rest of the first choice after `typed`, shown in grey after the caret: only when the
    /// choice starts with what is typed (case aside), so taking it adds to the end.
    pub fn ghost(&self, typed: &str) -> Option<&str> {
        rest_after(typed, self.choices[0].text.trim_end()).filter(|r| !r.is_empty())
    }
}

/// What `text` adds after `typed`, when it starts with it, letter case aside; never empty.
pub fn rest_after<'a>(typed: &str, text: &'a str) -> Option<&'a str> {
    let mut rest = text.char_indices();
    for t in typed.chars() {
        let (_, c) = rest.next()?;
        if !c.to_lowercase().eq(t.to_lowercase()) {
            return None;
        }
    }
    let at = rest.next()?.0;
    Some(&text[at..])
}

/// What a query line may list in place of files: in the search window only.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Lists {
    /// The running programs (`procs::ask`).
    pub programs: bool,
    /// The pages of the system's settings (`pages::ask`).
    pub pages: bool,
}

impl Lists {
    /// Whether `text` asks for one of them.
    fn ask(self, text: &str) -> bool {
        (self.programs && procs::ask(text).is_some()) || (self.pages && pages::ask(text).is_some())
    }

    /// The names to suggest for one that starts as `start`.
    fn names(self, start: &str) -> impl Iterator<Item = &'static str> + '_ {
        let pages = pages::NAME.starts_with(&start.to_ascii_lowercase());
        let programs = procs::suggestions(start).filter(move |_| self.programs);
        programs.chain((self.pages && pages).then_some(pages::NAME))
    }
}

/// What to suggest for the query text `text`: the names of a filter being named, the values of
/// one whose colon is written, or else past searches (best first) that hold each typed word at
/// the start of one of theirs. `lists`: what the line may list in place of files. None when
/// there is nothing to offer.
pub fn offer(text: &str, past: &[String], lists: Lists) -> Option<Offer> {
    if text.trim().is_empty() || text.starts_with('@') || lists.ask(text) {
        return None;
    }
    let last = filters::spans(text).pop().filter(|r| r.end == text.len());
    if let Some(r) = last {
        let word = &text[r.clone()];
        let before = &text[..r.start];
        if let Some(rest) = filters::pending(word) {
            // Only a line that begins with one lists something else.
            let names = lists.names(rest).filter(|_| before.trim().is_empty());
            let choices: Vec<Choice> = engine::layout::filter_suggestions(rest)
                .into_iter()
                .chain(names)
                .map(|n| Choice {
                    label: format!("{n}:"),
                    text: format!("{before}{n}:"),
                })
                .collect();
            return (!choices.is_empty()).then_some(Offer {
                source: Source::Names,
                choices,
            });
        }
        if let Some(o) = values(before, word, past) {
            return Some(o);
        }
    }
    past_offer(text, past)
}

/// The values of the filter `word` names, when it is one with values and its colon is written.
fn values(before: &str, word: &str, past: &[String]) -> Option<Offer> {
    if word.contains('"') {
        return None;
    }
    let (name, typed) = word.trim_start_matches(':').split_once(':')?;
    if typed.contains(':') {
        return None;
    }
    let lname = name.to_ascii_lowercase();
    let (source, all): (&'static str, Vec<String>) = match lname.as_str() {
        "ext" => ("ext", exts(past)),
        "type" | "tp" => (
            "type",
            FileType::ALL
                .iter()
                .chain([&FileType::Apps])
                .map(|t| t.word().to_string())
                .collect(),
        ),
        "dm" => ("dm", WHEN.map(String::from).to_vec()),
        "dc" => ("dc", WHEN.map(String::from).to_vec()),
        "da" => ("da", WHEN.map(String::from).to_vec()),
        "size" => ("size", SIZES.map(String::from).to_vec()),
        _ => return None,
    };
    let lt = typed.to_lowercase();
    let choices: Vec<Choice> = all
        .into_iter()
        .filter(|v| v.to_lowercase().starts_with(&lt) && v.to_lowercase() != lt)
        .take(MOST_VALUES)
        .map(|v| Choice {
            text: format!("{before}{name}:{v}"),
            label: v,
        })
        .collect();
    (!choices.is_empty()).then_some(Offer {
        source: Source::Values(source),
        choices,
    })
}

/// The extensions past searches filtered on, best first, then the common ones.
fn exts(past: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let used = past
        .iter()
        .flat_map(|p| p.split_whitespace())
        .filter_map(|w| {
            let (n, v) = w.split_once(':')?;
            n.eq_ignore_ascii_case("ext").then_some(v)
        });
    for v in used.chain(COMMON_EXT) {
        let v = v.trim_start_matches('.').to_lowercase();
        if !v.is_empty() && !v.contains([',', ';', ':', '"']) && !out.contains(&v) {
            out.push(v);
        }
    }
    out
}

fn past_offer(text: &str, past: &[String]) -> Option<Offer> {
    let typed: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
    let whole = typed.join(" ");
    let mut ahead = Vec::new();
    let mut rest = Vec::new();
    for p in past {
        let lp = p.to_lowercase();
        if lp == whole {
            continue;
        }
        let words: Vec<&str> = lp.split_whitespace().collect();
        if !typed
            .iter()
            .all(|t| words.iter().any(|w| w.starts_with(t.as_str())))
        {
            continue;
        }
        if rest_after(text, p).is_some() {
            ahead.push(p);
        } else {
            rest.push(p);
        }
    }
    // Those that add to the end of what is typed first: the first is shown in grey.
    ahead.extend(rest);
    ahead.truncate(MOST);
    let choice = |p: &String| {
        // A filter at the end becomes a token at once, as one followed by a space does.
        let ends_in_filter = p
            .split_whitespace()
            .last()
            .is_some_and(|w| filters::Filter::parse(w).is_some());
        Choice {
            label: p.clone(),
            text: if ends_in_filter {
                format!("{p} ")
            } else {
                p.clone()
            },
        }
    };
    (!ahead.is_empty()).then(|| Offer {
        source: Source::Past,
        choices: ahead.into_iter().map(choice).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn past() -> Vec<String> {
        [
            "invoice 2025",
            "inventory ext:xlsx",
            "Invoices scan",
            "report",
        ]
        .map(String::from)
        .to_vec()
    }

    fn texts(o: Option<Offer>) -> Vec<String> {
        o.map(|o| o.choices.into_iter().map(|c| c.text).collect())
            .unwrap_or_default()
    }

    #[test]
    fn past_searches_that_go_on_from_the_words_come_first() {
        let o = offer("inv", &past(), Lists::default()).unwrap();
        assert_eq!(o.source, Source::Past);
        assert_eq!(o.ghost("inv"), Some("oice 2025"));
        assert_eq!(
            texts(Some(o)),
            ["invoice 2025", "inventory ext:xlsx ", "Invoices scan"]
        );
        // Words in another order still find it, but it cannot be grey text.
        let o = offer("2025 inv", &past(), Lists::default()).unwrap();
        assert_eq!(texts(Some(o.clone())), ["invoice 2025"]);
        assert_eq!(o.ghost("2025 inv"), None);
        // Case aside, the grey text keeps the past search's own letters.
        assert_eq!(
            offer("INVOICES", &past(), Lists::default())
                .unwrap()
                .ghost("INVOICES"),
            Some(" scan")
        );
    }

    #[test]
    fn nothing_is_offered_for_what_is_typed_already_or_for_nothing() {
        assert_eq!(offer("report", &past(), Lists::default()), None);
        assert_eq!(offer("  ", &past(), Lists::default()), None);
        assert_eq!(offer("@inv", &past(), Lists::default()), None);
        assert_eq!(offer("zebra", &past(), Lists::default()), None);
    }

    #[test]
    fn a_leading_colon_offers_filter_names() {
        let o = offer("report :d", &past(), Lists::default()).unwrap();
        assert_eq!(o.source, Source::Names);
        assert_eq!(
            texts(Some(o.clone())),
            ["report dm:", "report dc:", "report da:"]
        );
        assert_eq!(
            o.ghost("report :d"),
            None,
            "the colon moves, so no grey text"
        );
        assert_eq!(offer("report :zz", &past(), Lists::default()), None);
    }

    #[test]
    fn a_filter_with_its_colon_offers_its_values_used_ones_first() {
        let o = offer("report ext:", &past(), Lists::default()).unwrap();
        assert_eq!(o.source, Source::Values("ext"));
        assert_eq!(o.choices[0].text, "report ext:xlsx");
        assert_eq!(o.choices[1].text, "report ext:pdf");
        assert_eq!(o.ghost("report ext:"), Some("xlsx"));
        assert_eq!(
            texts(offer("ext:p", &past(), Lists::default())),
            ["ext:pdf", "ext:png", "ext:pptx"]
        );
        assert_eq!(
            offer("type:", &past(), Lists::default())
                .unwrap()
                .choices
                .len(),
            6
        );
        assert_eq!(texts(offer("tp:a", &past(), Lists::default())), ["tp:app"]);
        assert_eq!(
            texts(offer("size:>1", &past(), Lists::default())),
            ["size:>1mb", "size:>10mb", "size:>100mb", "size:>1gb"]
        );
        // A value typed in full is not offered again; a name with no values offers nothing.
        assert_eq!(
            texts(offer("dm:7d", &past(), Lists::default())),
            Vec::<String>::new()
        );
        assert_eq!(offer("owner:", &past(), Lists::default()), None);
    }

    #[test]
    fn every_value_offered_is_a_filter_the_window_reads() {
        for name in ["ext", "type", "tp", "dm", "dc", "da", "size"] {
            for c in offer(&format!("{name}:"), &past(), Lists::default())
                .unwrap()
                .choices
            {
                assert!(engine::parse(&c.text, 0).is_ok(), "{}", c.text);
                if name != "dc" && name != "da" {
                    assert!(filters::Filter::parse(&c.text).is_some(), "{}", c.text);
                }
            }
        }
    }

    #[test]
    fn only_a_line_that_may_list_something_else_is_offered_its_names() {
        let listed = |text: &str, label: &str, programs, pages| {
            let o = offer(text, &past(), Lists { programs, pages });
            o.is_some_and(|o| o.choices.iter().any(|c| c.label == label))
        };
        for (label, start, programs, pages) in [
            ("ps:", ":p", true, false),
            ("settings:", ":set", false, true),
        ] {
            assert!(listed(":", label, programs, pages), "{label}");
            assert!(listed(start, label, programs, pages), "{label}");
            assert!(!listed(":", label, !programs, !pages), "{label}");
            assert!(!listed("report :", label, true, true), "{label}");
        }
        let both = Lists {
            programs: true,
            pages: true,
        };
        assert_eq!(offer("settings:wi", &["settings:wifi".into()], both), None);
    }
}
