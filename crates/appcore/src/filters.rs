//! Filter tokens. Each filter in the query line is one word of the query language
//! (`dm:7d`, `size:>100mb`), shown as a token in words a person reads ("modified · last 7
//! days"). A filter typed as text turns into the same token once the word is complete, so the
//! simple path (the Filter menu) and the advanced one (typing) end in one place.

use std::ops::Range;
use std::path::PathBuf;

use engine::{FileType, KindFilter, Query};

/// The kinds of filter. Each is a token in the query line and a page of choices in the Filter
/// menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Type,
    Modified,
    Size,
    Ext,
    /// `file:` or `folder:`.
    Only,
    /// `content:` alone: the words are looked for inside files.
    Inside,
}

impl Kind {
    /// In the order the Filter menu lists them.
    pub const ALL: [Kind; 6] = [
        Kind::Type,
        Kind::Modified,
        Kind::Size,
        Kind::Only,
        Kind::Ext,
        Kind::Inside,
    ];

    /// The token's label.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Type => "type",
            Kind::Modified => "modified",
            Kind::Size => "size",
            Kind::Ext => "ext",
            Kind::Only => "only",
            Kind::Inside => "words",
        }
    }

    /// The name of its page in the Filter menu.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Type => "Type",
            Kind::Modified => "Modified",
            Kind::Size => "Size",
            Kind::Only => "Files or folders",
            Kind::Ext => "Extension",
            Kind::Inside => "Words in",
        }
    }

    /// How the query language writes it, shown so the menu teaches the typed form.
    pub fn syntax(self) -> &'static str {
        match self {
            Kind::Type => "type:",
            Kind::Modified => "dm:",
            Kind::Size => "size:",
            Kind::Only => "folder:",
            Kind::Ext => "ext:",
            Kind::Inside => "content:",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Filter {
    pub kind: Kind,
    /// The filter as the query language writes it.
    pub word: String,
}

impl Filter {
    /// The filter a word of the query language is, if it is one the line shows as a token
    /// and the engine accepts. A word is a filter of a kind only when the engine reads it as
    /// that kind (`*.p?` is a name word, not an extension), and never when it holds a quote
    /// or a space: quotes make a phrase of words, which the engine searches as text. Folder
    /// scopes (`in:`) are not tokens of this kind; the window keeps a folder as a path.
    pub fn parse(word: &str) -> Option<Filter> {
        if word.is_empty() || word.contains(|c: char| c == '"' || c.is_whitespace()) {
            return None;
        }
        let mut q = engine::parse(word, 0).ok()?;
        let kind = if q.file_type.take().is_some() {
            Kind::Type
        } else if q.modified.take().is_some() {
            Kind::Modified
        } else if q.size.take().is_some() {
            Kind::Size
        } else if q.ext.take().is_some() {
            Kind::Ext
        } else if std::mem::take(&mut q.kind) != KindFilter::Any {
            Kind::Only
        } else if std::mem::take(&mut q.inside) {
            Kind::Inside
        } else {
            return None;
        };
        // More than the filter: `docs/*.pdf` names a folder too.
        if q != Query::default() {
            return None;
        }
        Some(Filter {
            kind,
            word: word.to_string(),
        })
    }

    /// The filter that `text`, typed in the Filter menu, is: ".pdf" means the extension, and
    /// anything else has to be a filter word itself.
    pub fn typed(text: &str) -> Option<Filter> {
        match text.strip_prefix('.') {
            Some(ext) if !ext.is_empty() => Filter::parse(&format!("ext:{ext}")),
            _ => Filter::parse(text),
        }
    }

    /// The filter that has all the words looked for inside files.
    pub fn inside() -> Filter {
        Filter {
            kind: Kind::Inside,
            word: "content:".into(),
        }
    }

    /// The type this filter selects, for a type filter.
    pub fn as_type(&self) -> Option<FileType> {
        if self.kind != Kind::Type {
            return None;
        }
        engine::parse(&self.word, 0).ok()?.file_type
    }

    /// The value in words: "Code", "last 7 days", "over 100 MB", ".rs", "folders".
    pub fn value(&self) -> String {
        let (_, v) = self.word.split_once(':').unwrap_or(("", &self.word));
        match self.kind {
            Kind::Type => self
                .as_type()
                .map_or_else(|| v.to_string(), |t| crate::type_name(t).to_string()),
            Kind::Modified => when_words(v),
            Kind::Size => size_words(v),
            Kind::Ext => {
                let e = self.word.strip_prefix("*.").unwrap_or(v);
                format!(".{}", e.trim_start_matches('.'))
            }
            Kind::Only => match engine::parse(&self.word, 0).map(|q| q.kind) {
                Ok(KindFilter::Files) => "files".into(),
                _ => "folders".into(),
            },
            Kind::Inside => "inside files".into(),
        }
    }
}

fn when_words(v: &str) -> String {
    let v = v.to_ascii_lowercase();
    if v == "today" || v == "yesterday" {
        return v;
    }
    if let Some((a, b)) = v.split_once("..") {
        return format!("{a} to {b}");
    }
    if let Some(d) = v.strip_prefix('>') {
        return format!("after {d}");
    }
    if let Some(d) = v.strip_prefix('<') {
        return format!("before {d}");
    }
    let unit = v.chars().last().unwrap_or(' ');
    if let Ok(n) = v[..v.len().saturating_sub(1)].parse::<u64>() {
        let name = match unit {
            'h' => "hour",
            'd' => "day",
            'w' => "week",
            _ => return format!("in {v}"),
        };
        return if n == 1 {
            format!("last {name}")
        } else {
            format!("last {n} {name}s")
        };
    }
    format!("in {v}")
}

fn size_words(v: &str) -> String {
    let unit = |s: &str| {
        let s = s.trim().to_ascii_lowercase();
        let (n, u) = s.split_at(s.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(s.len()));
        let u = match u {
            "" | "b" => "B",
            "k" | "kb" => "KB",
            "m" | "mb" => "MB",
            "g" | "gb" => "GB",
            "t" | "tb" => "TB",
            other => return s.replace(other, &other.to_ascii_uppercase()),
        };
        format!("{n} {u}")
    };
    if let Some((a, b)) = v.split_once("..") {
        return format!("{} to {}", unit(a), unit(b));
    }
    if let Some(s) = v.strip_prefix('>') {
        return format!("over {}", unit(s.trim_start_matches('=')));
    }
    if let Some(s) = v.strip_prefix('<') {
        return format!("under {}", unit(s.trim_start_matches('=')));
    }
    unit(v)
}

/// Add `f`, replacing any filter of the same kind.
pub fn set(filters: &mut Vec<Filter>, f: Filter) {
    filters.retain(|o| o.kind != f.kind);
    filters.push(f);
}

/// The words of `text` between spaces, as the engine splits them there: whitespace
/// separates, double quotes group and may start mid-word (`in:"C:\My Files"`), and an
/// unclosed quote runs to the end. Each word is its byte range in `text`, quotes included.
/// The engine also splits at `|` and reads `<`, `!<` and `>` as groups; which of these words
/// it reads alone, outside those, `engine::query::top_words` says.
pub fn spans(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = None;
    let mut quoted = false;
    for (i, c) in text.char_indices() {
        if c.is_whitespace() && !quoted {
            if let Some(s) = start.take() {
                out.push(s..i);
            }
        } else {
            start.get_or_insert(i);
            if c == '"' {
                quoted = !quoted;
            }
        }
    }
    if let Some(s) = start {
        out.push(s..text.len());
    }
    out
}

/// The words of `text` between spaces, quotes included (see `spans`).
pub fn words(text: &str) -> Vec<&str> {
    spans(text).into_iter().map(|r| &text[r]).collect()
}

/// Take out of `text` each complete word (one something follows) that `take` accepts, and
/// return whether any was taken. The words left keep their own text, quotes and all. Only a
/// word the engine reads alone is offered (`engine::query::top_words`): one in a group
/// (`<dm:7d a>`) or joined with `|` stays, since taking it out would change what the rest
/// means.
fn take_words(text: &mut String, mut take: impl FnMut(&str) -> bool) -> bool {
    let spans = spans(text);
    let alone = engine::query::top_words(text);
    // Whitespace after the last word, outside any quote: the person moved on from it.
    let ends_with_space = spans.last().is_none_or(|r| r.end < text.len());
    let mut kept: Vec<&str> = Vec::new();
    let mut moved = false;
    for r in &spans {
        let complete = r.end < text.len();
        if complete && alone.contains(r) && take(&text[r.clone()]) {
            moved = true;
        } else {
            kept.push(&text[r.clone()]);
        }
    }
    if moved {
        let mut rest = kept.join(" ");
        if !rest.is_empty() && ends_with_space {
            rest.push(' ');
        }
        *text = rest;
    }
    moved
}

/// Move every complete filter word out of `text` into `filters` (a word is complete when
/// something follows it). Words in quotes are text, never filters. Returns whether anything
/// moved. Folder scopes (`in:`) stay text here, and the engine scopes them.
pub fn absorb(text: &mut String, filters: &mut Vec<Filter>) -> bool {
    take_words(text, |w| match Filter::parse(w) {
        Some(f) => {
            set(filters, f);
            true
        }
        None => false,
    })
}

/// Take the first complete folder scope (`in:/x`, `in:"/x y"`) out of `text`, as a path.
/// Saved filters written before the folder had a field of its own hold it this way. An `in:`
/// of folder names (`in:docs`) is not one folder and stays text.
pub fn take_folder(text: &mut String) -> Option<PathBuf> {
    let mut folder = None;
    take_words(text, |w| {
        if folder.is_some() {
            return false;
        }
        folder = engine::parse(w, 0)
            .ok()
            .filter(|q| q.scope_names.is_none())
            .and_then(|q| q.scope);
        folder.is_some()
    });
    folder
}

/// A filter being written with a leading colon (`:e`, `:ext`): no second colon yet. It asks
/// nothing of the search until its name is complete.
pub(crate) fn pending(word: &str) -> Option<&str> {
    word.strip_prefix(':')
        .filter(|rest| !rest.contains([':', '"']))
}

/// `text` without the filters still being written (see `pending`).
pub fn without_pending(text: &str) -> std::borrow::Cow<'_, str> {
    let spans = spans(text);
    if !spans.iter().any(|r| pending(&text[r.clone()]).is_some()) {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut out = text.to_string();
    for r in spans.into_iter().rev() {
        if pending(&text[r.clone()]).is_some() {
            out.replace_range(r, "");
        }
    }
    std::borrow::Cow::Owned(out)
}

/// The filter being written at the end of `text` and the names it may become, while the
/// person is still typing it (`:d` gives `dm`, `dc`, `da`).
pub fn pending_names(text: &str) -> Option<(String, Vec<&'static str>)> {
    let last = spans(text).pop().filter(|r| r.end == text.len())?;
    let rest = pending(&text[last])?;
    Some((rest.to_string(), engine::layout::filter_suggestions(rest)))
}

/// Rewrite each filter word typed on the other keyboard layout as typed on the Latin one
/// (`קסא:פגכ` is `ext:pdf`), and complete each word written with a leading colon once its
/// name is (`:ext:pdf` is `ext:pdf`); a leading-colon word still being written reads in Latin
/// letters from the first. Words in quotes are text and stay. Returns whether anything
/// changed.
pub fn latin_words(text: &mut String, pair: Option<&engine::layout::Pair>) -> bool {
    let spans = spans(text);
    let mut changed = false;
    for r in spans.into_iter().rev() {
        let w = &text[r.clone()];
        if w.contains('"') || !w.contains(':') {
            continue;
        }
        let fixed = match pair {
            Some(p) => p.filter_word(w),
            None => engine::layout::latin_filter_word(w, str::to_string).filter(|f| f != w),
        };
        if let Some(f) = fixed {
            text.replace_range(r, &f);
            changed = true;
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value(word: &str) -> String {
        Filter::parse(word).expect(word).value()
    }

    #[test]
    fn filters_read_as_words() {
        assert_eq!(value("type:code"), "Code");
        assert_eq!(value("dm:7d"), "last 7 days");
        assert_eq!(value("dm:1w"), "last week");
        assert_eq!(value("dm:today"), "today");
        assert_eq!(value("dm:2024"), "in 2024");
        assert_eq!(value("dm:>2024-01"), "after 2024-01");
        assert_eq!(value("size:>100mb"), "over 100 MB");
        assert_eq!(value("size:<10k"), "under 10 KB");
        assert_eq!(value("size:1mb..2mb"), "1 MB to 2 MB");
        assert_eq!(value("ext:rs"), ".rs");
        assert_eq!(value("*.pdf"), ".pdf");
        assert_eq!(value("folder:"), "folders");
        assert_eq!(value("files:"), "files");
        assert_eq!(value("content:"), "inside files");
        assert_eq!(Filter::parse("content:"), Some(Filter::inside()));
        assert_eq!(
            Filter::parse("content:x"),
            None,
            "a word, not a filter of all"
        );
        assert_eq!(Filter::parse("dm:soon"), None, "the engine refuses it");
        assert_eq!(Filter::typed(".pdf"), Filter::parse("ext:pdf"));
        assert_eq!(Filter::typed("dm:7d"), Filter::parse("dm:7d"));
        assert_eq!([".", ".a b", "pdf"].map(Filter::typed), [None, None, None]);
        assert_eq!(Filter::parse("in:/tmp"), None);
        assert_eq!(Filter::parse("notes"), None);
    }

    #[test]
    fn a_word_is_a_filter_only_as_the_engine_reads_it() {
        // The engine reads these as wildcard patterns, not extensions.
        for w in ["*.p?", "*.*", "*.t*t"] {
            let q = engine::parse(w, 0).unwrap();
            assert_eq!((q.ext, q.patterns.len()), (None, 1), "{w}");
            assert_eq!(Filter::parse(w), None, "{w}");
        }
        assert_eq!(Filter::parse("*.pdf").map(|f| f.kind), Some(Kind::Ext));
        // More than a filter: a token would show and drop the rest with it.
        for w in ["docs/*.pdf", "docs/ext:pdf", "file:a", "in:docs"] {
            assert_eq!(Filter::parse(w), None, "{w}");
        }
        // A quote or a space makes a phrase, never a filter.
        for w in ["dm:7d\"", "\"dm:7d\"", "dm:7d x", "type:code\t"] {
            assert_eq!(Filter::parse(w), None, "{w:?}");
        }
    }

    #[test]
    fn words_split_as_the_engine_splits_them() {
        for s in [
            "a b",
            "  a   b  ",
            "\"two words\" x",
            "\"x y z\" report",
            "mid\"dle quo\"te",
            "\"\" a",
            "open \"quote runs on",
            "tab\tsep\u{a0}nbsp",
        ] {
            let ours: Vec<Vec<u8>> = words(s)
                .into_iter()
                .map(|w| w.replace('"', "").to_ascii_lowercase().into_bytes())
                .filter(|w| !w.is_empty())
                .collect();
            assert_eq!(ours, engine::parse(s, 0).unwrap().terms, "{s:?}");
        }
        assert_eq!(words("in:\"/x/y z\" r"), ["in:\"/x/y z\"", "r"]);
    }

    #[test]
    fn complete_filter_words_become_tokens() {
        let mut filters = Vec::new();
        let mut text = "report dm:7d size:>1m".to_string();
        assert!(absorb(&mut text, &mut filters));
        // The last word may still be typed on: it stays text until a space follows.
        assert_eq!(text, "report size:>1m");
        assert_eq!(filters, [Filter::parse("dm:7d").unwrap()]);

        let mut text = "report size:>1m ".to_string();
        assert!(absorb(&mut text, &mut filters));
        assert_eq!(text, "report ");
        assert_eq!(filters.len(), 2);

        // A filter of a kind already there replaces it.
        let mut text = "dm:today ".to_string();
        absorb(&mut text, &mut filters);
        assert_eq!(text, "");
        let words: Vec<&str> = filters.iter().map(|f| f.word.as_str()).collect();
        assert_eq!(words, ["size:>1m", "dm:today"]);

        // Inside an open quote nothing moves.
        let mut text = "\"two dm:7d ".to_string();
        assert!(!absorb(&mut text, &mut filters));
    }

    /// Taking tokens out of a line never changes what is searched for.
    #[test]
    fn tokens_and_the_words_left_ask_for_what_was_typed() {
        const WORDS: &[&str] = &[
            "a",
            "b.pdf",
            "docs/",
            "docs/a",
            "docs/*.pdf",
            "*.pdf",
            "*.tar.gz",
            "*.p?",
            "ext:rs",
            "ext:tar.gz",
            "ext:.rs",
            "EXT:RS",
            "file:",
            "folder:",
            "file:a",
            "files:",
            "type:code",
            "type:folder",
            "type:app",
            "tp:doc",
            "size:>1k",
            "size:1k..2k",
            "dm:7d",
            "dm:2024",
            "dc:7d",
            "attrib:h",
            "owner:me",
            "content:",
            "content:a",
            "ww:a",
            "case:A",
            "regex:a|b",
            "path:docs/a",
            "accents:",
            "in:docs",
            "in:/docs",
            "!a",
            "!*.pdf",
            "!ext:rs",
            "!size:>1k",
            "<",
            ">",
            "|",
            "<a",
            "b>",
            "a|b",
            "*.pdf|*.rs",
            "\"a b\"",
            "\"",
            "*",
            "size:",
            "dm:soon",
            "startwith:ext:rs",
            "!",
            "!dm:7d",
            "a\"*.pdf\"",
            "\"*.pdf\"",
        ];
        let mut rng = testkit::Rng(7);
        let mut moved = 0;
        for _ in 0..testkit::scaled(5_000) {
            let n = 1 + rng.below(4);
            let mut typed = String::new();
            for _ in 0..n {
                typed += rng.pick(WORDS);
                typed.push(' ');
            }
            let (mut text, mut filters) = (typed.clone(), Vec::new());
            let taken = words(&typed).into_iter().filter_map(Filter::parse).count();
            if !absorb(&mut text, &mut filters) || filters.len() < taken {
                // Of two of a kind the later one stays, by design.
                continue;
            }
            moved += 1;
            let line = crate::query::QueryLine {
                text: text.clone(),
                filters,
                ..Default::default()
            };
            // What the engine refuses asks for nothing.
            if let Ok(asked) = engine::parse(&typed, 0) {
                assert_eq!(
                    engine::parse(&line.full(), 0).ok(),
                    Some(asked),
                    "{typed:?}"
                );
            }
        }
        assert!(moved > 0);
    }

    #[test]
    fn filter_words_inside_quotes_stay_text() {
        for typed in [
            "\"report dm:7d\" ",
            "\"notes dm:7d report\" ",
            "x\"dm:7d y\" ",
        ] {
            let mut filters = Vec::new();
            let mut text = typed.to_string();
            assert!(!absorb(&mut text, &mut filters), "{typed}");
            assert_eq!(text, typed);
            assert!(filters.is_empty());
        }
        // Outside the quotes they still move, and the phrase keeps its own spacing.
        let mut filters = Vec::new();
        let mut text = "dm:7d \"a  b\" size:>1m ".to_string();
        assert!(absorb(&mut text, &mut filters));
        assert_eq!(text, "\"a  b\" ");
        assert_eq!(filters.len(), 2);
    }

    #[test]
    fn filter_words_in_groups_and_ors_stay_text() {
        for typed in [
            "<dm:7d a> b ",
            "<a dm:7d> b ",
            "!<dm:7d a> b ",
            "<a <b dm:7d>> c ",
            "dm:7d|a b ",
            "a | dm:7d b ",
            "<in:/x a> b ",
        ] {
            let mut filters = Vec::new();
            let mut text = typed.to_string();
            assert!(!absorb(&mut text, &mut filters), "{typed}");
            assert_eq!(text, typed);
            assert_eq!(take_folder(&mut text), None, "{typed}");
            assert_eq!(text, typed);
        }
        // Beside a group, at the top, they still move.
        let mut filters = Vec::new();
        let mut text = "<a|b> dm:7d c ".to_string();
        assert!(absorb(&mut text, &mut filters));
        assert_eq!(text, "<a|b> c ");
    }

    #[test]
    fn a_folder_scope_comes_out_as_a_path() {
        // A full path: on Windows one names its drive.
        let drive = if cfg!(windows) { "C:" } else { "" };
        let mut text = format!("invoice in:\"{drive}/home/a/My Work\" ");
        assert_eq!(
            take_folder(&mut text),
            Some(PathBuf::from(format!("{drive}/home/a/My Work")))
        );
        assert_eq!(text, "invoice ");
        let mut text = format!("in:{drive}/x ");
        assert_eq!(
            take_folder(&mut text),
            Some(PathBuf::from(format!("{drive}/x")))
        );
        assert_eq!(text, "");
        let mut text = "notes ".to_string();
        assert_eq!(take_folder(&mut text), None);
        assert_eq!(text, "notes ");
        // Folder names, not a folder: left for the engine.
        let mut text = "in:docs notes ".to_string();
        assert_eq!(take_folder(&mut text), None);
        assert_eq!(text, "in:docs notes ");
    }

    #[test]
    fn a_filter_written_with_a_leading_colon_waits_for_its_name() {
        assert_eq!(without_pending("report :ex"), "report ");
        assert_eq!(without_pending(":ext:pdf report"), ":ext:pdf report");
        assert_eq!(without_pending("report"), "report");
        assert_eq!(
            pending_names("report :d"),
            Some(("d".to_string(), vec!["dm", "dc", "da"]))
        );
        assert_eq!(pending_names("report :d "), None);
        assert_eq!(pending_names("report"), None);
    }

    #[test]
    fn filter_words_read_on_the_latin_layout() {
        use engine::layout::{tables, Pair};
        let pair = Pair::new(tables::us(), tables::hebrew());
        let mut t = "חשבונית קסא:פגכ".to_string();
        assert!(latin_words(&mut t, Some(&pair)));
        assert_eq!(t, "חשבונית ext:pdf");
        let mut t = ":קסא".to_string();
        latin_words(&mut t, Some(&pair));
        assert_eq!(t, ":ext");
        // In quotes it is text.
        let mut t = "\"קסא:פגכ\"".to_string();
        assert!(!latin_words(&mut t, Some(&pair)));
        // Without a second layout, the leading colon still completes.
        let mut t = "report :dm:7d".to_string();
        assert!(latin_words(&mut t, None));
        assert_eq!(t, "report dm:7d");
        let mut t = "report :dm".to_string();
        assert!(!latin_words(&mut t, None));
    }
}
