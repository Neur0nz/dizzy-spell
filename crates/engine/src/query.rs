//! The query language: what a person types in the box, parsed into conditions.
//!
//! Words are ANDed, each matching anywhere in the name, ignoring case (Unicode simple case
//! folding) and, unless the setting or `accents:` says otherwise, accents. Double quotes keep
//! spaces inside one word. A leading `!` excludes names containing the word. Filters:
//!
//! | Filter | Meaning |
//! |---|---|
//! | `ext:rs`, `*.rs`, `*.tar.gz` | extension equals, without the dot; one with dots is the name's end |
//! | `file:`, `folder:` | only files, only folders |
//! | `accents:`, `noaccents:` (or `diacritics:`, `nodiacritics:`) | accents count, or not (the setting decides otherwise; by default they do not) |
//! | `size:>10mb`, `size:<1k`, `size:1mb..2mb`, `size:100` | size in bytes, units k m g t (1024) |
//! | `dm:today`, `dm:yesterday`, `dm:7d`, `dm:12h`, `dm:2w` | modified recently |
//! | `dm:2024`, `dm:2024-05`, `dm:2024-05-01`, `dm:>2024-01`, `dm:2023..2024` | modified in, after, before, between (UTC) |
//! | `dc:`, `da:` with the values of `dm:` | created, last accessed; an unknown time matches none |
//! | `owner:alice`, `owner:1000` | owned by this user, by name or user ID |
//! | `attrib:h`, `attrib:hr`, `attrib:-h`, `attrib:+s-r` | hidden, read-only, system; `-` or `!` for not |
//! | `in:/some/path`, `in:"C:\Some Path"` | beneath this folder |
//! | `in:docs`, `in:projects/app`, `in:projects\app` (Windows) | beneath any folder of this name, or these folders one inside the next |
//! | `type:folder`, `type:code`, `type:doc`, `type:image`, `type:other` | one of the interface's type tabs |
//! | `type:app` | apps: the system's (`Engine::apps`) and app-like files (`.exe`, shortcuts, `.desktop`) |
//! | `tp:` | short for `type:` (`tp:app`) |
//! | `docs/report`, `docs\report` (Windows) | `report` in the name, beneath a folder with `docs` in its name |
//! | `content:word`, `content:"annual report"` | the file's text holds it, not its name |
//! | `content:` alone | all the plain words are looked for inside files (`report 2027 content:`) |
//!
//! Patterns test the whole name, and may follow `!` (the name must not match):
//!
//! | Pattern | Meaning |
//! |---|---|
//! | `rep*.txt`, `a?c` | wildcards: `*` any run of characters, `?` one; the whole name must match |
//! | `regex:^\d{4}-` | a regular expression (Rust `regex` syntax), found anywhere in the name; it runs to the next space, so quote it to keep spaces |
//! | `case:Report` | case counts, for this word only |
//! | `ww:port` | a whole word: no letter, digit or `_` either side |
//! | `startwith:rep`, `endwith:.txt` | the name starts or ends with it |
//! | `path:docs/*.pdf`, `path:regex:/20\d\d/` | tested on the whole path (`/home/me/docs/a.pdf`, `C:\Users\me\a.pdf`) instead of the name |
//!
//! Modifiers stack and come before the text, `regex:` last: `!case:ww:Tmp`,
//! `startwith:regex:\d+`. Outside `case:`, names and patterns are folded as words are (case
//! ignored, accents as for words), so `regex:cafe` finds `Café` when accents do not count.
//! Wildcards may be the name part of a path word (`docs/rep*`), not its folder parts. A word
//! of `*` alone is no condition, and neither is a name part of `*` alone (`docs/*` is
//! `docs/`). A byte of a name that is not UTF-8 is one character, not a letter. The scan finds the names holding text each pattern requires
//! (its plain text, the longest run between wildcards, a literal its regular expression
//! needs) before the pattern is tested; one with none (`regex:^\d+$`) is tested on every
//! name: its first rows come at once, but counting them takes about 0.6 s for 50 million
//! entries.
//!
//! `path:` stacks with the others (`path:case:Docs/`, `!path:*/node_modules/*`) and may hold
//! separators; `*` crosses them, so `path:*/docs/*.pdf` is any PDF beneath a folder named
//! `docs`. On Windows `\` and `/` both separate names there, so `path:docs/x` and
//! `path:docs\x` are the same. Each folder's place in the pattern is worked out once, in one
//! pass over the folders (about 0.5 s for 50 million entries, before a search's first rows),
//! and each row carries on from its folder's over its name. Folders where no name could
//! finish a match are left out, and where every name would, their rows are not tested; the
//! end of a pattern that is the name's (`*.png` in `path:*/share/*.png`) is looked for by
//! the name scan. So for 50 million entries `path:*/share/*.png` counts in 0.2 s and pages
//! anywhere in its list in 0.2 s, and with a word of the name beside it (`report path:usr/`)
//! the rest takes milliseconds. A pattern that leaves the name open in many folders
//! (`path:*/usr/*config*`, `path:usr/`) still takes 0.1 to 3 s to count, and a page deep
//! in a list of millions some seconds more.
//! Such a pattern is compiled whole and must stay small, and cannot use `\b`; it cannot go
//! in `|` or `< >`, and the tiny profile refuses it, as it does folder words.
//!
//! `|` joins conditions of the name, any of which may hold, and `< >` groups them:
//! `*.pdf|*.docx`, `report <draft|final>|summary`, `!<tmp|bak>`. `|` binds closer than the
//! space between words, as in Everything, so `a b|c` is `a` and either `b` or `c`. Words,
//! words after `!` and patterns can be joined; an extension there (`ext:pdf`, `*.pdf`) is the
//! name ending with it, folders' names included. Filters and folder words cannot go in an
//! OR or a group with one. `<` opens a group only at the start of a word and `>` closes one
//! only at its end, a run of them one group each (`<a <b>>`); elsewhere they are letters
//! (`size:<1mb`, `x>>y`), and so are all three in quotes and in a `regex:` word. Groups nest
//! at most 64 deep. An OR has no one text for the scan to find: when every alternative has one,
//! the scan finds the names holding any of them (`*.pdf|*.docx` counts in under 2 ms for 50
//! million entries); otherwise, as for `!<a|b>`, every name is tested, about 1 s to count.
//!
//! A word with a path separator names folders. Its last part is a word of the name like any
//! other (or an extension, `docs/*.pdf`), and may be empty: `docs/` is everything beneath a
//! folder with `docs` in its name, that folder left out. The parts before it are words of
//! folder names, compared as names are (case ignored, accents as for names): each must be in
//! the name of a folder on the entry's path, in the order written, though not necessarily next
//! to each other, and all of them above the entry. So `src/test/x` finds `x` in
//! `/home/src/a/test/` but not in `/home/test/src/`. Empty parts (`a//b`, a leading `/`) are
//! left out. The separator is `/` everywhere and also `\` on Windows: no name holds those there,
//! while on Linux a name may hold `\`, which is a plain letter of a word. Quotes keep spaces,
//! not separators: `"program files/app"` is a path word. A path word cannot follow `!`.
//!
//! `in:` with a full path (`/home/me/docs`, `C:\Users\me`) is beneath that one folder. Any
//! other `in:` names folders by their whole names, compared as names are: `in:docs` is
//! everything beneath every folder named `docs` (not `my docs`), and `in:projects/app` beneath
//! every `app` whose parent is a `projects`, wherever that is. Empty parts are left out, so
//! `in:/docs` on Windows and `in:docs/` are `in:docs`. Path words may be given beside either
//! kind of `in:`, which reads its separators as its own.
//!
//! Similar results (`Engine::similar`, close matches) follow the exact ones, which they never
//! change: entries whose words match only loosely. A word of three letters or more may match
//! as its letters in order (`rprt` in `report.txt`), one of five letters or more with a typo
//! (two from nine: `confgi` finds `config.toml`), every other word as a substring; folder
//! words match folder names the same way, in order down the path, so `/fodlername1/halfnam/`
//! finds what is beneath `FolderName1/x/HalfNamed`. Every filter, the scope, `in:` and `!`
//! words apply to them as to the exact list. Matches without typos come first. An item picked
//! from them for a text before, or pinned for it, becomes a top hit for that text
//! (`Engine::top_hits`) when its name holds the words as letters in order.
//!
//! Created and accessed time, owner and the hidden, read-only and system flags are optional
//! attributes of an index. A query or an order on one the index does not keep parses, and the
//! engine refuses it (`Handle::refused`).
//!
//! Errors are values: every refusal says which word and why.

use index_core::{AttrSet, Attrs};
use std::fmt;
use std::ops::Range;
use std::path::PathBuf;

/// Which entries a query admits by type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum KindFilter {
    #[default]
    Any,
    Files,
    Folders,
}

/// The interface's type tabs, every entry in exactly one (`ALL`), and `Apps`: app-like files
/// (`.exe`, shortcuts, `.desktop`, AppImages), which `type:app` asks for along with the
/// system's apps (`Engine::apps`). Apps is a filter, not a tab: its files are in the tabs too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileType {
    Folders,
    Code,
    Documents,
    Images,
    Other,
    Apps,
}

impl FileType {
    pub const ALL: [FileType; 5] = [
        FileType::Folders,
        FileType::Code,
        FileType::Documents,
        FileType::Images,
        FileType::Other,
    ];

    /// The word after `type:` that selects this tab.
    pub fn word(self) -> &'static str {
        match self {
            FileType::Folders => "folder",
            FileType::Code => "code",
            FileType::Documents => "doc",
            FileType::Images => "image",
            FileType::Other => "other",
            FileType::Apps => "app",
        }
    }

    /// The tab an entry belongs to, from whether it is a folder and its lowercase extension.
    pub fn of(is_dir: bool, ext: &[u8]) -> FileType {
        if is_dir {
            FileType::Folders
        } else if CODE.contains(&ext) {
            FileType::Code
        } else if DOCUMENTS.contains(&ext) {
            FileType::Documents
        } else if IMAGES.contains(&ext) {
            FileType::Images
        } else {
            FileType::Other
        }
    }
}

impl FileType {
    /// The extensions of a file tab, as the core takes them; `None` for the folders tab.
    pub(crate) fn exts(self) -> Option<index_core::ExtSet<'static>> {
        static OTHER: std::sync::LazyLock<Vec<&'static [u8]>> =
            std::sync::LazyLock::new(|| [CODE, DOCUMENTS, IMAGES].concat());
        let (exts, outside): (&'static [&'static [u8]], bool) = match self {
            FileType::Folders => return None,
            FileType::Code => (CODE, false),
            FileType::Documents => (DOCUMENTS, false),
            FileType::Images => (IMAGES, false),
            FileType::Other => (OTHER.as_slice(), true),
            FileType::Apps => (crate::apps::APP_EXTS, false),
        };
        Some(index_core::ExtSet { exts, outside })
    }
}

// The type tabs' extensions live in the core, whose type-class tables count them.
use index_core::{CODE, DOCUMENTS, IMAGES};

/// A parsed query. Built by `parse`; every field present must hold.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Query {
    /// Words the name must contain, ASCII-lowercased.
    pub terms: Vec<Vec<u8>>,
    /// The folder words of each path word, ASCII-lowercased (`docs/report` gives `docs`, and
    /// `report` among `terms`): the entry lies beneath folders whose names contain them, in
    /// order down its path. Each list holds at least one word.
    pub chains: Vec<Vec<Vec<u8>>>,
    /// Words the name must not contain, ASCII-lowercased.
    pub excluded: Vec<Vec<u8>>,
    /// The extension, ASCII-lowercased, without the dot.
    pub ext: Option<Vec<u8>>,
    pub kind: KindFilter,
    /// Size range, both ends included.
    pub size: Option<(u64, u64)>,
    /// Modified time range in Unix seconds, both ends included.
    pub modified: Option<(i64, i64)>,
    /// Creation time range in Unix seconds, both ends included.
    pub created: Option<(i64, i64)>,
    /// Last access time range in Unix seconds, both ends included.
    pub accessed: Option<(i64, i64)>,
    /// Only entries of this owner.
    pub owner: Option<Owner>,
    /// Only entries with these hidden, read-only and system flags.
    pub flags: Option<Flags>,
    /// Only entries beneath this folder, as typed after `in:`: a full path, or else folder
    /// names (`scope_names`).
    pub scope: Option<PathBuf>,
    /// The folder names of an `in:` that is not a full path (`in:projects\app`), from the top
    /// down, ASCII-lowercased: the entry lies beneath folders of exactly these names, each
    /// the parent of the next. Holds at least one name when given; `scope` holds the text.
    pub scope_names: Option<Vec<Vec<u8>>>,
    /// Only entries of this type tab.
    pub file_type: Option<FileType>,
    /// Whether accents count, when the query says (`accents:` or `noaccents:`); otherwise the
    /// engine's setting decides. Case counts only in a pattern that says `case:`.
    pub accents: Option<bool>,
    /// Patterns the name must match, or must not: words with wildcards, `regex:`, and words
    /// with `case:`, `ww:`, `startwith:` or `endwith:`.
    pub patterns: Vec<NamePattern>,
    /// Conditions on the name joined with `|` or grouped with `< >`, each of which must hold
    /// (`<a b>|c !<d|e>`).
    pub any_of: Vec<NameExpr>,
    /// Words or phrases the file's text must contain, in any case: those after `content:`
    /// (`content:invoice`, `content:"annual report"`), and every plain word with `inside`. The
    /// name match ignores them: a handle reads the text of the files the rest of the query
    /// finds (`content::TextSource`).
    pub content: Vec<String>,
    /// `content:` stands alone among the words: they are looked for inside files, so `parse`
    /// has put them in `content` and left `terms` empty.
    pub inside: bool,
}

/// A condition on the name built with `|`, `< >` and `!` (`Query::any_of`). `parse` nests
/// them no deeper than its groups, at most 64 (`MAX_DEPTH`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NameExpr {
    /// The name contains this word, compared as words are: ASCII-lowercased here, and folded
    /// in full (Unicode case, and accents as the query says) when names are tested.
    Word(Vec<u8>),
    Pattern(NamePattern),
    Not(Box<NameExpr>),
    /// Every one holds; none at all always holds.
    All(Vec<NameExpr>),
    /// Some one holds.
    Any(Vec<NameExpr>),
}

/// A pattern of a query (`Query::patterns`), tested on the whole name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NamePattern {
    /// As typed, after its modifiers: the text, the wildcards or the regular expression.
    pub text: String,
    pub form: PatternForm,
    /// Case counts (`case:`). Otherwise the name and the pattern are folded as words are.
    pub case: bool,
    /// The match is a whole word of the name (`ww:`): no letter, digit or `_` beside it.
    pub whole_word: bool,
    /// The match starts the name (`startwith:`).
    pub start: bool,
    /// The match ends the name (`endwith:`).
    pub end: bool,
    /// The name must not match (`!`).
    pub not: bool,
    /// Tested on the whole path rather than the name (`path:`): `/home/me/docs/a.txt`, or
    /// `C:\Users\me\a.txt` on Windows.
    pub path: bool,
}

/// How a pattern's text reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PatternForm {
    /// Plain text, found anywhere in the name.
    Text,
    /// `*` for any run of characters, `?` for one, matching the whole name.
    Wildcards,
    /// A regular expression (Rust `regex` syntax), found anywhere in the name.
    Regex,
}

impl Query {
    /// Whether the query has no condition at all: every entry matches.
    pub fn is_empty(&self) -> bool {
        *self == Query::default()
    }

    /// Whether the query names folders by their names, with path words (`chains`) or an `in:`
    /// that is not a full path (`scope_names`): what a folder set answers.
    pub fn names_folders(&self) -> bool {
        !self.chains.is_empty() || self.scope_names.is_some()
    }

    /// This query with its words looked for inside files rather than in names (`inside`). `None`
    /// when that asks nothing new: it has no words of its own or looks inside files already, it
    /// finds no files, or it joins words with `|` or groups them, which only names are tested
    /// for.
    pub fn inside_files(&self) -> Option<Query> {
        let files = self.kind != KindFilter::Folders
            && !matches!(self.file_type, Some(FileType::Folders | FileType::Apps));
        if !files || self.terms.is_empty() || !self.any_of.is_empty() || !self.content.is_empty() {
            return None;
        }
        let mut q = self.clone();
        q.look_inside();
        Some(q)
    }

    /// Look for the words inside files.
    fn look_inside(&mut self) {
        self.inside = true;
        let words = self.terms.drain(..);
        self.content
            .extend(words.map(|w| String::from_utf8_lossy(&w).into_owned()));
    }

    /// The texts the query looks for in a name, lowercased as they are in `terms`: its words,
    /// those joined with `|` or grouped, and those a modifier such as `case:` applies to. Not
    /// what a name must not hold, what is looked for in the path, or wildcards and regular
    /// expressions, which have no one text.
    pub fn name_texts(&self) -> Vec<String> {
        fn pattern(p: &NamePattern, out: &mut Vec<String>) {
            if p.form == PatternForm::Text && !p.not && !p.path {
                out.push(p.text.to_ascii_lowercase());
            }
        }
        fn word(w: &[u8], out: &mut Vec<String>) {
            out.push(String::from_utf8_lossy(w).into_owned());
        }
        fn expr(e: &NameExpr, out: &mut Vec<String>) {
            match e {
                NameExpr::Word(w) => word(w, out),
                NameExpr::Pattern(p) => pattern(p, out),
                NameExpr::Not(_) => {}
                NameExpr::All(v) | NameExpr::Any(v) => v.iter().for_each(|e| expr(e, out)),
            }
        }
        let mut out = Vec::new();
        self.terms.iter().for_each(|w| word(w, &mut out));
        self.any_of.iter().for_each(|e| expr(e, &mut out));
        self.patterns.iter().for_each(|p| pattern(p, &mut out));
        out
    }

    /// The optional attributes an index must keep to answer this query.
    pub fn needs(&self) -> AttrSet {
        AttrSet::EMPTY
            .with(AttrSet::CREATED, self.created.is_some())
            .with(AttrSet::ACCESSED, self.accessed.is_some())
            .with(AttrSet::OWNER, self.owner.is_some())
            .with(AttrSet::FLAGS, self.flags.is_some())
    }
}

/// The user an `owner:` word names. A name is turned into a user ID when the query runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Owner {
    Id(u32),
    Name(String),
}

/// An `attrib:` word: the flags in `mask` are exactly those in `want`, the others are not
/// tested. Bits are `HIDDEN`, `READONLY` and `SYSTEM`, as in `Row::flags`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Flags {
    pub mask: u8,
    pub want: u8,
}

impl Flags {
    pub const HIDDEN: u8 = Attrs::HIDDEN;
    pub const READONLY: u8 = Attrs::READONLY;
    pub const SYSTEM: u8 = Attrs::SYSTEM;
}

/// Why a query was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    /// The word that was refused, as typed.
    pub word: String,
    pub reason: &'static str,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.word, self.reason)
    }
}

impl std::error::Error for ParseError {}

fn err(word: &str, reason: &'static str) -> ParseError {
    ParseError {
        word: word.to_string(),
        reason,
    }
}

/// The modifiers of a pattern, each written before a colon and before the text it applies to
/// (`case:Report`, `!ww:case:Tmp`); `regex:` comes last.
pub const PATTERN_NAMES: [&str; 8] = [
    "path",
    "case",
    "ww",
    "wholeword",
    "startwith",
    "endwith",
    "regex",
    "nocase",
];

/// The names `parse` reads as filters, each written before a colon (`ext:pdf`), patterns'
/// modifiers among them.
pub const FILTER_NAMES: [&str; 27] = [
    "path",
    "case",
    "ww",
    "wholeword",
    "startwith",
    "endwith",
    "regex",
    "nocase",
    "ext",
    "file",
    "files",
    "folder",
    "folders",
    "accents",
    "diacritics",
    "noaccents",
    "nodiacritics",
    "size",
    "dm",
    "dc",
    "da",
    "owner",
    "attrib",
    "type",
    "tp",
    "in",
    "content",
];

/// Parse a query typed by a person. `now` is the current time in Unix seconds, for `dm:`.
pub fn parse(input: &str, now: i64) -> Result<Query, ParseError> {
    let mut q = Query::default();
    for node in nodes(input)? {
        apply(&mut q, node, now)?;
    }
    if q.inside {
        if !q.any_of.is_empty() {
            return Err(err(
                "content:",
                "words joined with | or grouped are looked for in names only",
            ));
        }
        q.look_inside();
    }
    Ok(q)
}

/// A token of the query: a word, or `<`, `>`, `|` or a `!` before `<`.
#[derive(Debug, PartialEq)]
enum Tok {
    Word(String),
    Open,
    Close,
    Or,
    Not,
}

/// Split into tokens, each with its byte range in `input`: whitespace separates words, double
/// quotes group (and a quote may start mid-word, `in:"C:\My Files"`; an unclosed one runs to
/// the end), `|` is OR, `<` opens a group at the start of a word and a run of `>` that ends a
/// word closes one group each (`<a <b>>`). Elsewhere `<` and `>` are letters, as in
/// `size:<1mb`, `dm:>2024` and `x>>y`, and so is a `>` right after a colon; inside quotes, and
/// in a `regex:` word up to the next space, all three are.
fn tokens(input: &str) -> Vec<(Tok, Range<usize>)> {
    let chars: Vec<(usize, char)> = input.char_indices().collect();
    let at = |i: usize| chars.get(i).map_or(input.len(), |&(b, _)| b);
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    // Where the word began, if it has (an empty `""` is a word), and whether it was quoted.
    let mut start: Option<usize> = None;
    let mut had_quote = false;
    let flush = |out: &mut Vec<(Tok, Range<usize>)>,
                 cur: &mut String,
                 start: &mut Option<usize>,
                 had_quote: &mut bool,
                 end: usize| {
        if let Some(s) = start.take() {
            out.push((Tok::Word(std::mem::take(cur)), s..end));
        }
        *had_quote = false;
    };
    let mut i = 0;
    while let Some(&(b, c)) = chars.get(i) {
        let next = at(i + 1);
        if c == '"' {
            quoted = !quoted;
            start.get_or_insert(b);
            had_quote = true;
        } else if quoted {
            cur.push(c);
        } else if c.is_whitespace() {
            flush(&mut out, &mut cur, &mut start, &mut had_quote, b);
        } else if in_regex(&cur) {
            // A regular expression runs to the next space: its `|` and groups are its own.
            cur.push(c);
            start.get_or_insert(b);
        } else if c == '|' {
            flush(&mut out, &mut cur, &mut start, &mut had_quote, b);
            out.push((Tok::Or, b..next));
        } else if c == '<' && start.is_none() {
            out.push((Tok::Open, b..next));
        } else if c == '<' && cur == "!" && !had_quote {
            cur.clear();
            out.push((Tok::Not, start.take().unwrap_or(b)..b));
            out.push((Tok::Open, b..next));
        } else if c == '>' && !cur.ends_with(':') {
            // A run of `>` closes groups only when it ends the word; inside one it is letters.
            let run = chars[i..].iter().take_while(|&&(_, c)| c == '>').count();
            let ends = chars
                .get(i + run)
                .is_none_or(|&(_, n)| n.is_whitespace() || n == '|');
            if ends {
                flush(&mut out, &mut cur, &mut start, &mut had_quote, b);
                for k in i..i + run {
                    out.push((Tok::Close, at(k)..at(k + 1)));
                }
            } else {
                cur.extend(std::iter::repeat_n('>', run));
                start.get_or_insert(b);
            }
            i += run;
            continue;
        } else {
            cur.push(c);
            start.get_or_insert(b);
        }
        i += 1;
    }
    flush(&mut out, &mut cur, &mut start, &mut had_quote, input.len());
    out
}

/// The byte ranges of the words of `input` that stand alone: outside every group and not
/// joined by `|`, as `parse` reads them, quotes included. Only such a word can be taken out
/// of the query, as the window takes a filter into a token, without changing what the rest
/// means.
pub fn top_words(input: &str) -> Vec<Range<usize>> {
    let toks = tokens(input);
    let mut depth = 0usize;
    let mut out = Vec::new();
    for (k, (t, r)) in toks.iter().enumerate() {
        match t {
            Tok::Open => depth += 1,
            Tok::Close => depth = depth.saturating_sub(1),
            Tok::Word(_)
                if depth == 0
                    && (k == 0 || toks[k - 1].0 != Tok::Or)
                    && toks.get(k + 1).is_none_or(|n| n.0 != Tok::Or) =>
            {
                out.push(r.clone())
            }
            _ => {}
        }
    }
    out
}

/// A filter word of a query as written: its byte range in the input, quotes included, and
/// where its names end (`content:` in `content:"my text"`, `!case:regex:` in
/// `!case:regex:^a|b`), so the window can show which text belongs to which filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterWord {
    pub word: Range<usize>,
    /// Where the names and their colons end, inside `word`; a leading `!` is part of them.
    pub names_end: usize,
}

/// The words of `input` that `parse` reads as filters (`ext:pdf`, `content:"my text"`,
/// `!path:a/*`), wherever they stand: alone, in a group or joined by `|`. A word is one when it
/// begins with a filter's name and a colon, as `word` reads it: a leading `!` only before a
/// pattern's modifiers, which chain (`case:regex:`) and only into one another, and a name that
/// takes no value (`folder:`) only as the whole word. Two filters `parse` reads go unmarked: a
/// single quoted word (`"dm:7d"`, whose quotes `parse` drops; quotes are how a person writes
/// text, so the window does not draw it as a filter), and a pattern after folders
/// (`docs/case:x`), whose names do not begin the word. `*.pdf` has no name to mark.
pub fn filter_words(input: &str) -> Vec<FilterWord> {
    /// The filters that are only ever the whole word.
    const BARE: [&str; 8] = [
        "file",
        "files",
        "folder",
        "folders",
        "accents",
        "diacritics",
        "noaccents",
        "nodiacritics",
    ];
    tokens(input)
        .into_iter()
        .filter_map(|(t, r)| {
            if !matches!(t, Tok::Word(_)) {
                return None;
            }
            let raw = &input[r.clone()];
            let negated = raw.starts_with('!');
            let lead = usize::from(negated);
            let mut at = lead;
            while let Some(colon) = raw[at..].find(':') {
                let name = raw[at..at + colon].to_ascii_lowercase();
                let pattern = PATTERN_NAMES.contains(&name.as_str());
                let first = at == lead;
                if !pattern && (!first || negated || !FILTER_NAMES.contains(&name.as_str())) {
                    break;
                }
                at += colon + 1;
                if BARE.contains(&name.as_str()) && at < raw.len() {
                    at = lead;
                }
                if !pattern || name == "regex" {
                    break;
                }
            }
            (at > lead).then(|| FilterWord {
                names_end: r.start + at,
                word: r,
            })
        })
        .collect()
}

/// Whether the word begun as `cur` is a regular expression: its modifiers, perhaps after `!`,
/// end with `regex:`.
fn in_regex(cur: &str) -> bool {
    let mut rest = cur.strip_prefix('!').unwrap_or(cur);
    while let Some((name, value)) = rest.split_once(':') {
        let name = name.to_ascii_lowercase();
        if name == "regex" {
            return true;
        }
        if !PATTERN_NAMES.contains(&name.as_str()) {
            return false;
        }
        rest = value;
    }
    false
}

/// A query read into its structure: words joined by `|`, grouped, or after `!<`.
#[derive(Debug)]
enum Node {
    Word(String),
    Not(Box<Node>),
    /// `< >`: every one holds.
    Group(Vec<Node>),
    /// `|`: some one holds.
    Or(Vec<Node>),
}

/// How many groups (`<`, `!<`) may be open at once. Every recursion over a query's structure,
/// here and in what it builds (`NameExpr`), goes as deep as its groups, so this bounds them
/// all: a deeper query is refused rather than overflowing the stack.
const MAX_DEPTH: usize = 64;

/// The words and groups of a query, each of which must hold. `|` binds closer than the space
/// between words, as in Everything: `a b|c` is `a` and either `b` or `c`.
fn nodes(input: &str) -> Result<Vec<Node>, ParseError> {
    struct P {
        toks: std::iter::Peekable<std::vec::IntoIter<Tok>>,
        depth: usize,
    }
    impl P {
        fn and(&mut self) -> Result<Vec<Node>, ParseError> {
            let mut out = Vec::new();
            loop {
                match self.toks.peek() {
                    None => break,
                    Some(Tok::Close) if self.depth > 0 => break,
                    Some(Tok::Close) => return Err(err(">", "a > without its <")),
                    Some(Tok::Or) => return Err(err("|", "put a word on each side of |")),
                    _ => out.push(self.or()?),
                }
            }
            Ok(out)
        }

        fn or(&mut self) -> Result<Node, ParseError> {
            let mut alts = vec![self.unary()?];
            while self.toks.next_if_eq(&Tok::Or).is_some() {
                if matches!(self.toks.peek(), None | Some(Tok::Or | Tok::Close)) {
                    return Err(err("|", "put a word on each side of |"));
                }
                alts.push(self.unary()?);
            }
            Ok(if alts.len() == 1 {
                alts.pop().expect("one")
            } else {
                Node::Or(alts)
            })
        }

        fn unary(&mut self) -> Result<Node, ParseError> {
            if self.toks.next_if_eq(&Tok::Not).is_some() {
                return Ok(Node::Not(Box::new(self.primary()?)));
            }
            self.primary()
        }

        fn primary(&mut self) -> Result<Node, ParseError> {
            match self.toks.next() {
                Some(Tok::Word(w)) => Ok(Node::Word(w)),
                Some(Tok::Open) if self.depth == MAX_DEPTH => {
                    // `MAX_DEPTH`, which a reason cannot format.
                    Err(err("<", "groups nest at most 64 deep"))
                }
                Some(Tok::Open) => {
                    self.depth += 1;
                    let items = self.and()?;
                    self.depth -= 1;
                    // An unclosed group runs to the end, as an unclosed quote does.
                    self.toks.next_if_eq(&Tok::Close);
                    Ok(Node::Group(items))
                }
                Some(Tok::Not) => Ok(Node::Not(Box::new(self.primary()?))),
                Some(Tok::Close) => Err(err(">", "a > without its <")),
                Some(Tok::Or) | None => Err(err("|", "put a word on each side of |")),
            }
        }
    }
    P {
        toks: tokens(input)
            .into_iter()
            .map(|(t, _)| t)
            .collect::<Vec<_>>()
            .into_iter()
            .peekable(),
        depth: 0,
    }
    .and()
}

/// Add a word or group of the query to `q`: a group alone is its words; `|` and `!<` make a
/// condition of `Query::any_of`.
fn apply(q: &mut Query, node: Node, now: i64) -> Result<(), ParseError> {
    match node {
        Node::Word(w) => word(q, &w, now),
        Node::Group(items) => items.into_iter().try_for_each(|n| apply(q, n, now)),
        n => {
            q.any_of.push(expr(n, now)?);
            Ok(())
        }
    }
}

/// `node` as a condition on the name. Each word in it must be one: a word, a pattern, a word
/// after `!`, or an extension, which here is the name ending with it (`*.pdf`), folders' names
/// included.
fn expr(node: Node, now: i64) -> Result<NameExpr, ParseError> {
    Ok(match node {
        Node::Word(w) => {
            let mut q = Query::default();
            word(&mut q, &w, now)?;
            let ext = q.ext.take().map(|e| {
                NameExpr::Pattern(NamePattern {
                    text: format!("*.{}", String::from_utf8_lossy(&e)),
                    form: PatternForm::Wildcards,
                    case: false,
                    whole_word: false,
                    start: false,
                    end: false,
                    not: false,
                    path: false,
                })
            });
            let mut one: Vec<NameExpr> = ext.into_iter().collect();
            one.extend(q.terms.drain(..).map(NameExpr::Word));
            one.extend(
                q.excluded
                    .drain(..)
                    .map(|x| NameExpr::Not(Box::new(NameExpr::Word(x)))),
            );
            if q.patterns.iter().any(|p| p.path) {
                return Err(err(&w, "path: cannot go in | or < >"));
            }
            one.extend(q.patterns.drain(..).map(NameExpr::Pattern));
            one.append(&mut q.any_of);
            if q != Query::default() {
                return Err(err(
                    &w,
                    "only words and patterns of the name can go in | or < >",
                ));
            }
            match one.len() {
                1 => one.pop().expect("one"),
                _ => NameExpr::All(one),
            }
        }
        Node::Group(mut items) if items.len() == 1 => expr(items.pop().expect("one"), now)?,
        Node::Group(items) => NameExpr::All(
            items
                .into_iter()
                .map(|n| expr(n, now))
                .collect::<Result<_, _>>()?,
        ),
        Node::Or(alts) => NameExpr::Any(
            alts.into_iter()
                .map(|n| expr(n, now))
                .collect::<Result<_, _>>()?,
        ),
        Node::Not(n) => NameExpr::Not(Box::new(expr(*n, now)?)),
    })
}

/// Add one word of the query to `q`: a filter, a pattern or a word.
fn word(q: &mut Query, w: &str, now: i64) -> Result<(), ParseError> {
    let w = w.to_string();
    // `*` alone matches every name: no condition.
    if w.chars().all(|c| c == '*') {
        return Ok(());
    }
    let lower = w.to_ascii_lowercase();
    if let Some(v) = strip(&w, "ext:") {
        set_ext(q, &w, v)?;
    } else if lower == "file:" || lower == "files:" {
        set_kind(q, &w, KindFilter::Files)?;
    } else if lower == "folder:" || lower == "folders:" {
        set_kind(q, &w, KindFilter::Folders)?;
    } else if lower == "accents:" || lower == "diacritics:" {
        set_accents(q, &w, true)?;
    } else if lower == "noaccents:" || lower == "nodiacritics:" {
        set_accents(q, &w, false)?;
    } else if let Some(v) = strip(&w, "size:") {
        if q.size.is_some() {
            return Err(err(&w, "size is given twice"));
        }
        q.size = Some(parse_size(&w, v)?);
    } else if let Some(v) = strip(&w, "dm:") {
        if q.modified.is_some() {
            return Err(err(&w, "the modified date is given twice"));
        }
        q.modified = Some(parse_dm(&w, v, now)?);
    } else if let Some(v) = strip(&w, "dc:") {
        if q.created.is_some() {
            return Err(err(&w, "the created date is given twice"));
        }
        q.created = Some(parse_dm(&w, v, now)?);
    } else if let Some(v) = strip(&w, "da:") {
        if q.accessed.is_some() {
            return Err(err(&w, "the accessed date is given twice"));
        }
        q.accessed = Some(parse_dm(&w, v, now)?);
    } else if let Some(v) = strip(&w, "owner:") {
        if q.owner.is_some() {
            return Err(err(&w, "the owner is given twice"));
        }
        q.owner = Some(parse_owner(&w, v)?);
    } else if let Some(v) = strip(&w, "attrib:") {
        if q.flags.is_some() {
            return Err(err(&w, "attrib: is given twice"));
        }
        q.flags = Some(parse_flags(&w, v)?);
    } else if let Some(v) = strip(&w, "type:").or_else(|| strip(&w, "tp:")) {
        let l = v.to_ascii_lowercase();
        let t = FileType::ALL
            .into_iter()
            .chain([FileType::Apps])
            .find(|t| l == t.word() || l == format!("{}s", t.word()))
            .ok_or_else(|| err(&w, "a type is app, folder, code, doc, image or other"))?;
        if q.file_type.is_some_and(|x| x != t) {
            return Err(err(&w, "only one type is allowed"));
        }
        q.file_type = Some(t);
    } else if lower == "content:" {
        q.inside = true;
    } else if let Some(v) = strip(&w, "content:") {
        if v.trim().is_empty() {
            return Err(err(&w, "name words after content:"));
        }
        if v.contains('\0') {
            return Err(err(&w, "a word cannot contain a zero byte"));
        }
        q.content.push(v.to_string());
    } else if let Some(v) = strip(&w, "in:") {
        if q.scope.is_some() {
            return Err(err(&w, "the folder is given twice"));
        }
        if v.is_empty() {
            return Err(err(&w, "name a folder after in:"));
        }
        if !std::path::Path::new(v).is_absolute() {
            let names = v
                .split(is_separator)
                .filter(|p| !p.is_empty())
                .map(|p| term_bytes(&w, p))
                .collect::<Result<Vec<_>, _>>()?;
            if names.is_empty() {
                return Err(err(&w, "name a folder after in:"));
            }
            q.scope_names = Some(names);
        }
        q.scope = Some(PathBuf::from(v));
    } else if let Some(v) = w.strip_prefix("*.").filter(|v| !v.contains(['*', '?'])) {
        set_ext(q, &w, v)?;
    } else if let Some(p) = pattern_of(&w)? {
        q.patterns.push(p);
    } else if let Some(v) = w.strip_prefix('!') {
        if v.is_empty() {
            return Err(err(&w, "name a word after !"));
        }
        if v.contains(is_separator) {
            return Err(err(&w, "a word after ! cannot name folders"));
        }
        q.excluded.push(term_bytes(&w, v)?);
    } else if w.contains(is_separator) {
        let mut parts: Vec<&str> = w.split(is_separator).collect();
        let name = parts.pop().unwrap_or_default();
        let chain = parts
            .into_iter()
            .filter(|p| !p.is_empty())
            .map(|p| term_bytes(&w, p))
            .collect::<Result<Vec<_>, _>>()?;
        if !chain.is_empty() {
            q.chains.push(chain);
        }
        match name.strip_prefix("*.").filter(|v| !v.contains(['*', '?'])) {
            Some(v) => set_ext(q, &w, v)?,
            // `docs/*` is `docs/`: every name matches `*`.
            None if name.chars().all(|c| c == '*') => {}
            None => match pattern_of(name)? {
                Some(p) => q.patterns.push(p),
                None => q.terms.push(term_bytes(&w, name)?),
            },
        }
    } else {
        q.terms.push(term_bytes(&w, &w)?);
    }
    Ok(())
}

/// The pattern `w` is, if it is one: it has a modifier (`case:`, `regex:`, ...) or a
/// wildcard, perhaps after `!`.
fn pattern_of(w: &str) -> Result<Option<NamePattern>, ParseError> {
    let (not, mut rest) = match w.strip_prefix('!') {
        Some(r) => (true, r),
        None => (false, w),
    };
    let mut p = NamePattern {
        text: String::new(),
        form: PatternForm::Text,
        case: false,
        whole_word: false,
        start: false,
        end: false,
        not,
        path: false,
    };
    let mut modified = false;
    while let Some((name, value)) = rest.split_once(':') {
        let name = name.to_ascii_lowercase();
        match name.as_str() {
            "case" => p.case = true,
            "nocase" => p.case = false,
            "ww" | "wholeword" => p.whole_word = true,
            "startwith" => p.start = true,
            "endwith" => p.end = true,
            "path" => p.path = true,
            "regex" => {
                p.form = PatternForm::Regex;
                rest = value;
                modified = true;
                break;
            }
            _ => break,
        }
        rest = value;
        modified = true;
    }
    if !modified && (rest.contains(is_separator) || !rest.contains(['*', '?'])) {
        // A plain word, or a path word, whose name part may be a pattern.
        return Ok(None);
    }
    if p.form == PatternForm::Text && rest.contains(['*', '?']) {
        p.form = PatternForm::Wildcards;
    }
    if rest.is_empty() {
        return Err(err(w, "name a pattern after the colon"));
    }
    if rest.contains('\0') {
        return Err(err(w, "a word cannot contain a zero byte"));
    }
    if p.form != PatternForm::Regex && !p.path && rest.contains(is_separator) {
        return Err(err(
            w,
            "a pattern cannot name folders; path: tests the whole path",
        ));
    }
    if p.not && p.form == PatternForm::Wildcards && rest.chars().all(|c| c == '*') {
        return Err(err(w, "this leaves out every name"));
    }
    p.text = rest.to_string();
    if let Err(reason) = crate::pattern::check(&p) {
        return Err(ParseError {
            word: w.to_string(),
            reason,
        });
    }
    Ok(Some(p))
}

/// Whether `c` separates the folders of a path word: `/` everywhere, `\` too on Windows, where
/// no name can hold either. On Linux a name may hold `\`, so there it is a letter.
pub fn is_separator(c: char) -> bool {
    c == '/' || (cfg!(windows) && c == '\\')
}

fn strip<'a>(w: &'a str, prefix: &str) -> Option<&'a str> {
    let head = w.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &w[prefix.len()..])
}

fn term_bytes(w: &str, v: &str) -> Result<Vec<u8>, ParseError> {
    if v.contains('\0') {
        return Err(err(w, "a word cannot contain a zero byte"));
    }
    Ok(v.as_bytes().to_ascii_lowercase())
}

fn set_ext(q: &mut Query, w: &str, v: &str) -> Result<(), ParseError> {
    let v = v.strip_prefix('.').unwrap_or(v);
    let parts = || v.split('.');
    if parts().any(str::is_empty) || v.contains(['\0', '/', '\\']) {
        return Err(err(w, "name an extension, such as ext:rs or ext:tar.gz"));
    }
    if parts().count() > 1 {
        // The index knows a name's last extension: of one with dots, the name's end is tested.
        q.patterns.push(NamePattern {
            text: format!(".{v}"),
            form: PatternForm::Text,
            case: false,
            whole_word: false,
            start: false,
            end: true,
            not: false,
            path: false,
        });
        return Ok(());
    }
    if q.ext.is_some() {
        return Err(err(w, "only one extension is allowed for now"));
    }
    q.ext = Some(v.as_bytes().to_ascii_lowercase());
    Ok(())
}

fn set_accents(q: &mut Query, w: &str, on: bool) -> Result<(), ParseError> {
    if q.accents.is_some_and(|a| a != on) {
        return Err(err(w, "accents: and noaccents: cannot both hold"));
    }
    q.accents = Some(on);
    Ok(())
}

fn set_kind(q: &mut Query, w: &str, k: KindFilter) -> Result<(), ParseError> {
    if q.kind != KindFilter::Any && q.kind != k {
        return Err(err(w, "file: and folder: cannot both hold"));
    }
    q.kind = k;
    Ok(())
}

/// A user ID when the value is all digits and fits one, else a user name.
fn parse_owner(w: &str, v: &str) -> Result<Owner, ParseError> {
    if v.is_empty() {
        return Err(err(w, "name a user after owner:"));
    }
    if v.contains('\0') {
        return Err(err(w, "a word cannot contain a zero byte"));
    }
    if v.bytes().all(|b| b.is_ascii_digit()) {
        return v
            .parse()
            .map(Owner::Id)
            .map_err(|_| err(w, "a user ID is at most 4294967295"));
    }
    Ok(Owner::Name(v.to_string()))
}

/// Letters `h`, `r` and `s`, any case, each wanted on, or off after a `-` or `!`; a `+` may
/// stand before a letter wanted on.
fn parse_flags(w: &str, v: &str) -> Result<Flags, ParseError> {
    let bad = || {
        err(
            w,
            "attrib: takes h (hidden), r (read-only) and s (system), each with - for not",
        )
    };
    let mut f = Flags::default();
    let mut on: Option<bool> = None;
    for c in v.chars() {
        let bit = match c.to_ascii_lowercase() {
            '+' | '-' | '!' if on.is_none() => {
                on = Some(c == '+');
                continue;
            }
            'h' => Flags::HIDDEN,
            'r' => Flags::READONLY,
            's' => Flags::SYSTEM,
            _ => return Err(bad()),
        };
        let want = if on.take().unwrap_or(true) { bit } else { 0 };
        if f.mask & bit != 0 && f.want & bit != want {
            return Err(err(w, "a flag is asked for both on and off"));
        }
        f.mask |= bit;
        f.want |= want;
    }
    if f.mask == 0 || on.is_some() {
        return Err(bad());
    }
    Ok(f)
}

/// `>x`, `>=x`, `<x`, `<=x`, `=x`, `x`, `a..b` with `x` a size. Returns an inclusive range.
fn parse_size(w: &str, v: &str) -> Result<(u64, u64), ParseError> {
    let one = |s: &str| {
        parse_bytes(s).ok_or_else(|| {
            err(
                w,
                "a size is a number with an optional unit: 10, 4k, 2mb, 1g",
            )
        })
    };
    if let Some((a, b)) = v.split_once("..") {
        let lo = if a.is_empty() { 0 } else { one(a)? };
        let hi = if b.is_empty() { u64::MAX } else { one(b)? };
        return if lo <= hi {
            Ok((lo, hi))
        } else {
            Err(err(w, "the range is empty"))
        };
    }
    let r = if let Some(s) = v.strip_prefix(">=") {
        (one(s)?, u64::MAX)
    } else if let Some(s) = v.strip_prefix("<=") {
        (0, one(s)?)
    } else if let Some(s) = v.strip_prefix('>') {
        let x = one(s)?;
        (
            x.checked_add(1)
                .ok_or_else(|| err(w, "the range is empty"))?,
            u64::MAX,
        )
    } else if let Some(s) = v.strip_prefix('<') {
        let x = one(s)?;
        (
            0,
            x.checked_sub(1)
                .ok_or_else(|| err(w, "the range is empty"))?,
        )
    } else {
        let x = one(v.strip_prefix('=').unwrap_or(v))?;
        (x, x)
    };
    Ok(r)
}

fn parse_bytes(s: &str) -> Option<u64> {
    let s = s.trim().to_ascii_lowercase();
    let split = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let (num, unit) = s.split_at(split);
    if num.is_empty() {
        return None;
    }
    let mult: u64 = match unit {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1 << 10,
        "m" | "mb" | "mib" => 1 << 20,
        "g" | "gb" | "gib" => 1 << 30,
        "t" | "tb" | "tib" => 1 << 40,
        _ => return None,
    };
    if let Ok(n) = num.parse::<u64>() {
        return n.checked_mul(mult);
    }
    let f: f64 = num.parse().ok()?;
    let x = f * mult as f64;
    (x.is_finite() && x >= 0.0 && x < u64::MAX as f64).then_some(x as u64)
}

const DAY: i64 = 86_400;

/// A `dm:` value as an inclusive range of Unix seconds.
fn parse_dm(w: &str, v: &str, now: i64) -> Result<(i64, i64), ParseError> {
    let bad = || {
        err(
            w,
            "a date is today, yesterday, 7d, 12h, 2w, or 2024, 2024-05, 2024-05-01, with > < or ..",
        )
    };
    let lv = v.to_ascii_lowercase();
    let today = now.div_euclid(DAY) * DAY;
    match lv.as_str() {
        "today" => return Ok((today, i64::MAX)),
        "yesterday" => return Ok((today - DAY, today - 1)),
        _ => {}
    }
    // Recent: a number with h, d or w.
    if let Some(unit) = lv.chars().last().filter(|c| matches!(c, 'h' | 'd' | 'w')) {
        let n = &lv[..lv.len() - 1];
        if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) {
            let n: i64 = n.parse().map_err(|_| bad())?;
            let secs = match unit {
                'h' => 3600,
                'd' => DAY,
                _ => 7 * DAY,
            };
            let back = n.checked_mul(secs).ok_or_else(bad)?;
            return Ok((now.saturating_sub(back), i64::MAX));
        }
    }
    if let Some((a, b)) = lv.split_once("..") {
        let lo = if a.is_empty() {
            i64::MIN
        } else {
            date_span(a).ok_or_else(bad)?.0
        };
        let hi = if b.is_empty() {
            i64::MAX
        } else {
            date_span(b).ok_or_else(bad)?.1
        };
        return if lo <= hi {
            Ok((lo, hi))
        } else {
            Err(err(w, "the range is empty"))
        };
    }
    if let Some(s) = lv.strip_prefix(">=") {
        return Ok((date_span(s).ok_or_else(bad)?.0, i64::MAX));
    }
    if let Some(s) = lv.strip_prefix("<=") {
        return Ok((i64::MIN, date_span(s).ok_or_else(bad)?.1));
    }
    if let Some(s) = lv.strip_prefix('>') {
        return Ok((date_span(s).ok_or_else(bad)?.1.saturating_add(1), i64::MAX));
    }
    if let Some(s) = lv.strip_prefix('<') {
        return Ok((i64::MIN, date_span(s).ok_or_else(bad)?.0.saturating_sub(1)));
    }
    date_span(lv.strip_prefix('=').unwrap_or(&lv)).ok_or_else(bad)
}

/// `YYYY`, `YYYY-MM` or `YYYY-MM-DD` as the inclusive range of seconds it covers, in UTC.
fn date_span(s: &str) -> Option<(i64, i64)> {
    let parts: Vec<&str> = s.split('-').collect();
    let num = |p: &str, len: usize| -> Option<i64> {
        (p.len() == len && p.bytes().all(|b| b.is_ascii_digit())).then(|| p.parse().ok())?
    };
    let (start, end) = match parts.as_slice() {
        [y] => {
            let y = num(y, 4)?;
            (civil(y, 1, 1), civil(y + 1, 1, 1))
        }
        [y, m] => {
            let (y, m) = (num(y, 4)?, num(m, 2)?);
            if !(1..=12).contains(&m) {
                return None;
            }
            let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
            (civil(y, m, 1), civil(ny, nm, 1))
        }
        [y, m, d] => {
            let (y, m, d) = (num(y, 4)?, num(m, 2)?, num(d, 2)?);
            if !(1..=12).contains(&m) || d < 1 || d > days_in_month(y, m) {
                return None;
            }
            let s = civil(y, m, d);
            (s, s + 1)
        }
        _ => return None,
    };
    Some((start * DAY, end * DAY - 1))
}

fn days_in_month(y: i64, m: i64) -> i64 {
    match m {
        2 if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days from 1970-01-01 to the given date (Howard Hinnant's `days_from_civil`).
fn civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pattern_name_is_a_filter_name() {
        assert_eq!(FILTER_NAMES[..PATTERN_NAMES.len()], PATTERN_NAMES);
    }

    #[test]
    fn content_words_are_kept_as_typed() {
        let q = parse(
            "report content:Budget content:\"annual  Review\" ext:pdf",
            0,
        )
        .unwrap();
        assert_eq!(q.content, ["Budget", "annual  Review"]);
        assert_eq!(q.terms, [b"report".to_vec()]);
        assert_eq!(q.ext.as_deref(), Some(&b"pdf"[..]));
        assert!(!parse("content:x", 0).unwrap().is_empty());
        assert_eq!(parse("CONTENT:x", 0).unwrap().content, ["x"]);
        assert!(parse("content:\"  \"", 0).is_err());
        assert!(parse("a|content:x", 0).is_err());
        assert!(parse("<a content:x>|b", 0).is_err());
    }

    const NOW: i64 = 1_733_313_600; // 2024-12-04 12:00:00 UTC

    #[test]
    fn words_and_filters() {
        let q = parse(
            r#"Report "q 3" !draft ext:PDF file: size:>1mb in:"/a b""#,
            NOW,
        )
        .unwrap();
        assert_eq!(q.terms, vec![b"report".to_vec(), b"q 3".to_vec()]);
        assert_eq!(q.excluded, vec![b"draft".to_vec()]);
        assert_eq!(q.ext.as_deref(), Some(&b"pdf"[..]));
        assert_eq!(q.kind, KindFilter::Files);
        assert_eq!(q.size, Some(((1 << 20) + 1, u64::MAX)));
        assert_eq!(q.scope, Some(PathBuf::from("/a b")));
    }

    #[test]
    fn path_words_name_folders() {
        let q = parse("docs/report x", NOW).unwrap();
        assert_eq!(q.chains, vec![vec![b"docs".to_vec()]]);
        assert_eq!(q.terms, vec![b"report".to_vec(), b"x".to_vec()]);
        let q = parse(r#"A/"b c"/D a/e"#, NOW).unwrap();
        assert_eq!(
            q.chains,
            vec![vec![b"a".to_vec(), b"b c".to_vec()], vec![b"a".to_vec()]]
        );
        assert_eq!(q.terms, vec![b"d".to_vec(), b"e".to_vec()]);
        // An empty name: everything beneath.
        let q = parse("docs/", NOW).unwrap();
        assert_eq!((q.chains.len(), q.terms.len()), (1, 0));
        // Empty parts are left out; with none left the word is a plain word.
        let q = parse("/a//b/", NOW).unwrap();
        assert_eq!(q.chains, vec![vec![b"a".to_vec(), b"b".to_vec()]]);
        assert!(q.terms.is_empty());
        let q = parse("/report", NOW).unwrap();
        assert!(q.chains.is_empty());
        assert_eq!(q.terms, vec![b"report".to_vec()]);
        assert!(parse("/", NOW).unwrap().is_empty());
        // An extension as the name part.
        let q = parse("docs/*.PDF", NOW).unwrap();
        assert_eq!(q.ext.as_deref(), Some(&b"pdf"[..]));
        assert!(q.terms.is_empty());
        assert!(parse("docs/*.pdf ext:rs", NOW).is_err());
        // Not after `!`; `in:` keeps its whole path.
        assert!(parse("!docs/x", NOW).is_err());
        let full = if cfg!(windows) { "C:/a/b" } else { "/a/b" };
        let q = parse(&format!("in:{full} c/d"), NOW).unwrap();
        assert_eq!(q.scope, Some(PathBuf::from(full)));
        assert_eq!(q.scope_names, None, "a full path");
        assert_eq!(q.chains, vec![vec![b"c".to_vec()]]);
        assert_eq!(q.terms, vec![b"d".to_vec()]);
        assert!(parse("a\0/b", NOW).is_err());
        assert!(parse("a/b\0", NOW).is_err());
    }

    #[test]
    fn in_names_folders_unless_given_a_full_path() {
        let q = parse("in:Docs x", NOW).unwrap();
        assert_eq!(q.scope_names, Some(vec![b"docs".to_vec()]));
        assert_eq!(q.scope, Some(PathBuf::from("Docs")));
        assert_eq!(q.terms, vec![b"x".to_vec()]);
        let q = parse(r#"in:"my projects/App/" a/b"#, NOW).unwrap();
        assert_eq!(
            q.scope_names,
            Some(vec![b"my projects".to_vec(), b"app".to_vec()])
        );
        assert_eq!(q.chains, vec![vec![b"a".to_vec()]]);
        let q = parse(r"in:projects\app", NOW).unwrap();
        if cfg!(windows) {
            assert_eq!(
                q.scope_names,
                Some(vec![b"projects".to_vec(), b"app".to_vec()])
            );
        } else {
            assert_eq!(q.scope_names, Some(vec![br"projects\app".to_vec()]));
        }
        let full = if cfg!(windows) { r"in:C:\a" } else { "in:/a" };
        assert_eq!(parse(full, NOW).unwrap().scope_names, None);
        assert!(parse("in:docs in:x", NOW).is_err());
        assert!(parse("in:x\0", NOW).is_err(), "a zero byte");
    }

    #[test]
    fn backslash_separates_on_windows_only() {
        let q = parse(r"docs\report", NOW).unwrap();
        if cfg!(windows) {
            assert_eq!(q.chains, vec![vec![b"docs".to_vec()]]);
            assert_eq!(q.terms, vec![b"report".to_vec()]);
        } else {
            assert!(q.chains.is_empty());
            assert_eq!(q.terms, vec![br"docs\report".to_vec()]);
        }
    }

    #[test]
    fn types() {
        assert_eq!(
            parse("type:Code", NOW).unwrap().file_type,
            Some(FileType::Code)
        );
        assert_eq!(
            parse("type:images", NOW).unwrap().file_type,
            Some(FileType::Images)
        );
        // `tp:` is short for `type:`; apps are a type too, though not a tab.
        for w in ["type:app", "TP:Apps", "tp:app"] {
            assert_eq!(
                parse(w, NOW).unwrap().file_type,
                Some(FileType::Apps),
                "{w}"
            );
        }
        assert_eq!(
            parse("tp:doc", NOW).unwrap().file_type,
            Some(FileType::Documents)
        );
        assert!(parse("tp:app type:code", NOW).is_err());
        assert!(parse("type:music", NOW).is_err());
        assert!(parse("type:code type:doc", NOW).is_err());
        assert_eq!(FileType::of(false, b"rs"), FileType::Code);
        assert_eq!(FileType::of(true, b"rs"), FileType::Folders);
        assert_eq!(FileType::of(false, b""), FileType::Other);
    }

    #[test]
    fn star_dot_is_ext() {
        assert_eq!(parse("*.rs", NOW).unwrap().ext.as_deref(), Some(&b"rs"[..]));
        assert!(parse("*.rs ext:md", NOW).is_err());
    }

    #[test]
    fn sizes() {
        assert_eq!(parse("size:1k..2k", NOW).unwrap().size, Some((1024, 2048)));
        assert_eq!(parse("size:<=10", NOW).unwrap().size, Some((0, 10)));
        assert_eq!(parse("size:1.5k", NOW).unwrap().size, Some((1536, 1536)));
        assert!(parse("size:<0", NOW).is_err());
        assert!(parse("size:abc", NOW).is_err());
        assert!(parse("size:5..1", NOW).is_err());
    }

    #[test]
    fn dates() {
        assert_eq!(civil(1970, 1, 1), 0);
        assert_eq!(civil(2024, 12, 4) * DAY, NOW - 12 * 3600);
        let (lo, hi) = parse("dm:2024", NOW).unwrap().modified.unwrap();
        assert_eq!(lo, civil(2024, 1, 1) * DAY);
        assert_eq!(hi, civil(2025, 1, 1) * DAY - 1);
        assert_eq!(
            parse("dm:today", NOW).unwrap().modified,
            Some((NOW - 12 * 3600, i64::MAX))
        );
        assert_eq!(
            parse("dm:7d", NOW).unwrap().modified,
            Some((NOW - 7 * DAY, i64::MAX))
        );
        let (lo, _) = parse("dm:>2024-02", NOW).unwrap().modified.unwrap();
        assert_eq!(lo, civil(2024, 3, 1) * DAY);
        assert!(parse("dm:2023-02-29", NOW).is_err());
        assert!(parse("dm:2024-02-29", NOW).is_ok());
        assert!(parse("dm:soon", NOW).is_err());
    }

    #[test]
    fn created_and_accessed_take_the_dates_of_dm() {
        for (word, other) in [("dc:", "da:"), ("da:", "dc:")] {
            for v in [
                "2024",
                "today",
                "7d",
                ">2024-02",
                "2023..2024",
                "2024-02-29",
            ] {
                let q = parse(&format!("{word}{v} x"), NOW).unwrap();
                let want = parse(&format!("dm:{v}"), NOW).unwrap().modified;
                let (got, none) = if word == "dc:" {
                    (q.created, q.accessed)
                } else {
                    (q.accessed, q.created)
                };
                assert_eq!(got, want, "{word}{v}");
                assert_eq!((none, q.modified), (None, None), "{word}{v}");
            }
            assert!(parse(&format!("{word}soon"), NOW).is_err());
            assert!(parse(&format!("{word}2023-02-29"), NOW).is_err());
            assert!(parse(&format!("{word}2024 {word}2025"), NOW).is_err());
            assert!(parse(&format!("{word}2024 {other}2025 dm:2023"), NOW).is_ok());
        }
        assert_eq!(
            parse("DC:2024", NOW).unwrap().created,
            parse("dc:2024", NOW).unwrap().created
        );
    }

    #[test]
    fn owner_is_a_user_id_or_a_name() {
        assert_eq!(
            parse("owner:1000", NOW).unwrap().owner,
            Some(Owner::Id(1000))
        );
        assert_eq!(parse("owner:0", NOW).unwrap().owner, Some(Owner::Id(0)));
        assert_eq!(
            parse("owner:alice", NOW).unwrap().owner,
            Some(Owner::Name("alice".into()))
        );
        assert_eq!(
            parse("Owner:Alice", NOW).unwrap().owner,
            Some(Owner::Name("Alice".into())),
            "a name keeps its case"
        );
        assert_eq!(
            parse("owner:4294967295", NOW).unwrap().owner,
            Some(Owner::Id(u32::MAX))
        );
        assert!(parse("owner:4294967296", NOW).is_err());
        assert!(parse("owner:", NOW).is_err());
        assert!(parse("owner:a owner:b", NOW).is_err());
    }

    #[test]
    fn attrib_wants_each_flag_on_or_off() {
        let f = |v: &str| parse(&format!("attrib:{v}"), NOW).map(|q| q.flags.unwrap());
        let (h, r, s) = (Flags::HIDDEN, Flags::READONLY, Flags::SYSTEM);
        let flags = |mask, want| Flags { mask, want };
        assert_eq!(f("h"), Ok(flags(h, h)));
        assert_eq!(f("HR"), Ok(flags(h | r, h | r)));
        assert_eq!(f("-h"), Ok(flags(h, 0)));
        assert_eq!(f("!h"), Ok(flags(h, 0)));
        assert_eq!(f("+s-r"), Ok(flags(s | r, s)));
        assert_eq!(f("hrs"), Ok(flags(h | r | s, h | r | s)));
        assert_eq!(f("hh"), Ok(flags(h, h)));
        for bad in ["", "x", "-", "h-", "+-h", "--h", "h-h", "h!h", "ha"] {
            assert!(f(bad).is_err(), "attrib:{bad}");
        }
        assert!(parse("attrib:h attrib:r", NOW).is_err());
    }

    #[test]
    fn a_query_needs_the_attributes_its_words_test() {
        let needs = |s: &str| parse(s, NOW).unwrap().needs();
        assert_eq!(
            needs("a size:>1 dm:2024 ext:rs in:/x file:"),
            AttrSet::EMPTY
        );
        assert_eq!(needs("dc:2024"), AttrSet::CREATED);
        assert_eq!(needs("da:2024"), AttrSet::ACCESSED);
        assert_eq!(needs("owner:root"), AttrSet::OWNER);
        assert_eq!(needs("attrib:h"), AttrSet::FLAGS);
        assert_eq!(
            needs("dc:2024 attrib:-h"),
            AttrSet::CREATED.union(AttrSet::FLAGS)
        );
    }

    #[test]
    fn path_patterns_take_separators() {
        let s = std::path::MAIN_SEPARATOR;
        let q = parse(&format!("path:*{s}docs{s}*.pdf"), NOW).unwrap();
        assert!(q.patterns[0].path && q.patterns[0].form == PatternForm::Wildcards);
        assert!(q.chains.is_empty());
        let q = parse("!path:case:regex:a|b", NOW).unwrap();
        assert!(q.patterns[0].path && q.patterns[0].not && q.patterns[0].case);
        assert_eq!(q.patterns[0].text, "a|b");
        for bad in ["path:a|b", "<path:a>|b", "path:regex:\\bx", "path:"] {
            assert!(parse(bad, NOW).is_err(), "{bad}");
        }
    }

    #[test]
    fn or_binds_closer_than_the_space_and_groups_nest() {
        use NameExpr::*;
        let w = |s: &str| Word(s.as_bytes().to_vec());
        let q = parse("a b|C", NOW).unwrap();
        assert_eq!(q.terms, vec![b"a".to_vec()]);
        assert_eq!(q.any_of, vec![Any(vec![w("b"), w("c")])]);
        let q = parse("<a b>|c", NOW).unwrap();
        assert_eq!(q.any_of, vec![Any(vec![All(vec![w("a"), w("b")]), w("c")])]);
        let q = parse("!<a|b> x", NOW).unwrap();
        assert_eq!(q.any_of, vec![Not(Box::new(Any(vec![w("a"), w("b")])))]);
        assert_eq!(q.terms, vec![b"x".to_vec()]);
        // A group alone is its words.
        let q = parse("<a b> c", NOW).unwrap();
        assert_eq!(q.terms.len(), 3);
        assert!(q.any_of.is_empty());
        // Spaces around `|`, and an unclosed group runs to the end.
        assert_eq!(
            parse("a | b", NOW).unwrap().any_of,
            parse("a|b", NOW).unwrap().any_of
        );
        assert_eq!(
            parse("<a|b", NOW).unwrap().any_of,
            parse("a|b", NOW).unwrap().any_of
        );
        // Quoted, `|` `<` `>` are letters; inside a word, `<` and `>` are too.
        assert_eq!(parse("\"a|b\"", NOW).unwrap().terms, vec![b"a|b".to_vec()]);
        assert_eq!(parse("size:<100 dm:>2024", NOW).unwrap().any_of, vec![]);
        assert!(parse("size:<100", NOW).unwrap().size.is_some());
        assert_eq!(parse("a<b", NOW).unwrap().terms, vec![b"a<b".to_vec()]);
        // Extensions in an OR are the name's ending.
        let q = parse("*.pdf|ext:doc", NOW).unwrap();
        let Any(alts) = &q.any_of[0] else { panic!() };
        assert!(alts
            .iter()
            .all(|a| matches!(a, Pattern(p) if p.form == PatternForm::Wildcards)));
        // Only name conditions go in an OR.
        for bad in [
            "a|size:>1",
            "a|folder:",
            "a|b/c",
            "<a dm:today>|b",
            "a|",
            "|a",
            "a||b",
            "a>",
            "in:x|a",
        ] {
            assert!(parse(bad, NOW).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_run_of_closers_closes_groups_only_at_the_end_of_a_word() {
        for w in ["x>>y", ">>1", "a>b", "é>>size:>1"] {
            let q = parse(w, NOW).unwrap_or_else(|e| panic!("{w}: {e}"));
            assert_eq!(q.terms, vec![w.to_lowercase().into_bytes()], "{w}");
        }
        let q = parse("<a <b|c>>|d", NOW).unwrap();
        assert_eq!(q.any_of.len(), 1);
        let q = parse("<a <b>> c", NOW).unwrap();
        assert_eq!(q.terms.len(), 3);
        assert!(parse("size:>1mb dm:>2024", NOW).unwrap().size.is_some());
        assert!(parse("<a|b>>", NOW).is_err());
    }

    #[test]
    fn groups_nest_only_so_deep() {
        let deep = |n: usize| format!("{}a|b{}", "<".repeat(n), ">".repeat(n));
        assert!(parse(&deep(MAX_DEPTH), NOW).is_ok());
        assert!(parse(&deep(MAX_DEPTH + 1), NOW).is_err());
        let nots = format!(
            "{}a|b{}",
            "!<".repeat(MAX_DEPTH + 1),
            ">".repeat(MAX_DEPTH + 1)
        );
        assert!(parse(&nots, NOW).is_err());
        // Far past the limit, a refusal, not a stack overflow.
        assert!(parse(&"<".repeat(200_000), NOW).is_err());
        assert!(parse(&"!<".repeat(200_000), NOW).is_err());
        assert!(parse(&format!("{}a|b", "<a|".repeat(200_000)), NOW).is_err());
    }

    #[test]
    fn top_words_are_those_outside_groups_and_ors() {
        fn top(s: &str) -> Vec<&str> {
            top_words(s).into_iter().map(|r| &s[r]).collect()
        }
        assert_eq!(top("a dm:7d \"x y\""), ["a", "dm:7d", "\"x y\""]);
        assert_eq!(top("<dm:7d a> b"), ["b"]);
        assert_eq!(top("!<dm:7d> b c|d e | f size:>1"), ["b", "size:>1"]);
        assert_eq!(top("x>>y regex:a|b"), ["x>>y", "regex:a|b"]);
        assert_eq!(top("<a <b>> c"), ["c"]);
    }

    #[test]
    fn filter_words_mark_each_filter_and_its_names() {
        fn marks(s: &str) -> Vec<(&str, &str)> {
            filter_words(s)
                .into_iter()
                .map(|f| (&s[f.word.start..f.names_end], &s[f.word]))
                .collect()
        }
        assert_eq!(
            marks("content:\"my text\" the name"),
            [("content:", "content:\"my text\"")]
        );
        assert_eq!(
            marks("a EXT:pdf !path:x/* \"dm:7d\" b:c c: folder: file:x !ext:pdf !content:x"),
            [
                ("EXT:", "EXT:pdf"),
                ("!path:", "!path:x/*"),
                ("folder:", "folder:")
            ]
        );
        assert_eq!(
            marks("<dm:7d a>|size:>1 case:regex:^a|b ww:case:x"),
            [
                ("dm:", "dm:7d"),
                ("size:", "size:>1"),
                ("case:regex:", "case:regex:^a|b"),
                ("ww:case:", "ww:case:x"),
            ]
        );
        assert_eq!(
            marks("in:\"C:\\My Files\" x"),
            [("in:", "in:\"C:\\My Files\"")]
        );
        assert_eq!(marks("content:\"open"), [("content:", "content:\"open")]);
        assert_eq!(marks("regex:in:x"), [("regex:", "regex:in:x")]);
        // A modifier runs on only into another: after it, `ext:pdf` is the pattern's text.
        assert_eq!(marks("case:ext:pdf"), [("case:", "case:ext:pdf")]);
        for s in ["", "!", ":", "!:", "\"", "ext", "x:ext:pdf", "<>|"] {
            assert!(marks(s).is_empty(), "{s}");
        }
    }

    #[test]
    fn empty_and_odd_input_never_panics() {
        assert!(parse("", NOW).unwrap().is_empty());
        assert!(parse("   \"\"  ", NOW).unwrap().is_empty());
        for s in [
            "!",
            "ext:",
            "in:",
            "size:",
            "dm:",
            "dm:..",
            "size:..",
            "\"",
            "é:",
            "dm:99999999999999999999d",
            "dc:",
            "da:..",
            "owner:",
            "attrib:",
            "attrib:+",
            "owner:99999999999999999999",
            "<",
            ">",
            "|",
            "!<",
            "<<>>",
            "<>|a",
            "!<>",
            "<|>",
        ] {
            let _ = parse(s, NOW);
        }
    }
}
