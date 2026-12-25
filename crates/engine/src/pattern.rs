//! A query's patterns (`Query::patterns`) as one test of names (`index_core::NameMatch`),
//! and the words a scan can find their names by.
//!
//! Each pattern becomes one regular expression, tested on the name as stored when case
//! counts and on the name folded as words are (`fold_into`) otherwise:
//!
//! - Plain text is escaped; wildcards become `.*` and `.`, anchored at both ends.
//! - A `regex:` is parsed as written and its letters folded where they stand
//!   (`folded_regex`): each literal character becomes its fold, and a bracketed class gains
//!   the folds of its members, so `[à-ö]` without accents holds `a`, `e` and `o` but not `b`.
//!   Case is ignored by `(?i)` too.
//! - `ww:` puts a start or a non-word character before the match and an end or a non-word
//!   character after it; `startwith:` and `endwith:` anchor it.
//!
//! A name is not always valid UTF-8 (on Linux it is any bytes). Each byte that is not is
//! tested as U+FFFD (`subject_into`), the character shown in its place: one character per
//! byte, which `*`, `?` and `.` match and which is not a letter beside a `ww:` word. A word
//! joined with `|` or grouped (`NameExpr::Word`) is not a pattern: it reads the name as the
//! scan does, so U+FFFD in it is only that character.
//!
//! The names a pattern can match all hold some text every match holds (`literal`): its plain
//! text, the longest run between wildcards, or a literal a regular expression requires. Those
//! are given to the core as words, so its scan finds the few names to test; a pattern without
//! one (`regex:^\d+$`) is tested on every name the other conditions leave.

use crate::query::{NameExpr, NamePattern, PatternForm};
use index_core::{fold_char, fold_into, Fold, NameMatch};
use regex_automata::dfa::{dense, Automaton, StartKind};
use regex_automata::meta::Regex;
use regex_automata::util::{primitives::StateID, start};
use regex_automata::Anchored;
use regex_syntax::ast::{self, Ast, ClassSet, ClassSetItem};
use regex_syntax::hir::{Hir, HirKind};
use std::cell::RefCell;
use std::sync::OnceLock;

/// Whether `p` can be built, for either fold: `Err` with why not. On the window's thread at
/// every key, so not whether a `path:` pattern's DFA, which can take half a second, grows
/// too large: `Handle::too_large` says that once a search has built it.
pub(crate) fn check(p: &NamePattern) -> Result<(), &'static str> {
    build(p, Fold::Case)?;
    build(p, Fold::Bare)?;
    if p.path {
        for fold in [Fold::Case, Fold::Bare] {
            let hir = regex_syntax::parse(&source(p, fold)?)
                .map_err(|_| "not a valid regular expression")?;
            if hir.properties().look_set().contains_word_unicode() {
                return Err("a path: pattern cannot use \\b");
            }
        }
    }
    Ok(())
}

/// A `path:` pattern built for one fold: a DFA, compiled whole, whose state is carried down
/// the folder tree (`path_set`). Each folder's state after its path and a separator is
/// worked out once; a row's continues from its folder's over its name.
pub(crate) struct PathPattern {
    dfa: std::sync::Arc<Dfa>,
    /// The state after the start of every path: `/` on Linux, nothing on Windows.
    top: StateId,
    case: bool,
    not: bool,
    fold: Fold,
}

type Dfa = dense::DFA<Vec<u32>>;

/// The DFA of a `path:` pattern's source. Building one can take half a second, and the same
/// search runs again as files change, so the last few built (or refused) are kept.
fn dfa_of(src: String, case: bool) -> Result<std::sync::Arc<Dfa>, &'static str> {
    use std::sync::{Arc, Mutex};
    type Built = (String, bool, Result<Arc<Dfa>, &'static str>);
    const KEEP: usize = 8;
    const LIMIT: usize = 16 << 20;
    static BUILT: Mutex<Vec<Built>> = Mutex::new(Vec::new());
    if let Some((.., d)) = BUILT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(s, c, _)| *s == src && *c == case)
    {
        return d.clone();
    }
    let dfa = dense::Builder::new()
        .syntax(
            regex_automata::util::syntax::Config::new()
                .case_insensitive(!case)
                .dot_matches_new_line(true),
        )
        .configure(
            dense::DFA::config()
                .start_kind(StartKind::Unanchored)
                .dfa_size_limit(Some(LIMIT))
                .determinize_size_limit(Some(2 * LIMIT)),
        )
        .build(&src)
        .map(Arc::new)
        .map_err(|_| "this path: pattern is too large");
    let mut built = BUILT.lock().unwrap_or_else(|e| e.into_inner());
    if built.len() == KEEP {
        drop(built.remove(0));
    }
    built.push((src, case, dfa.clone()));
    dfa
}

/// Which names finish a match from a folder's state (`PathPattern::names_from`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Finish {
    None,
    Some,
    All,
}

/// A folder's state for one `path:` pattern: a DFA state, or one of these.
type StateId = u32;
/// Every path below has a match: the DFA saw one.
const MATCHED: StateId = u32::MAX;
/// No path below can match.
const DEAD: StateId = u32::MAX - 1;
/// Not worked out yet.
const UNKNOWN: StateId = u32::MAX - 2;

/// The separator in the path a pattern is tested on: `/`, on Windows too, where `\` in a
/// name (only a share's, `\\server\share`) and in a pattern become `/` (`subject`,
/// `seps_alike`), so that either may be written.
const SEP: u8 = b'/';

impl PathPattern {
    /// The DFA is compiled whole, so a pattern that would make it large is refused, as is
    /// `\b`, which a DFA cannot test on letters outside ASCII.
    pub(crate) fn new(p: &NamePattern, fold: Fold) -> Result<PathPattern, &'static str> {
        let src = source(p, fold)?;
        let dfa = dfa_of(src, p.case)?;
        let start = dfa
            .start_state(&start::Config::new().anchored(Anchored::No))
            .map_err(|_| "this path: pattern cannot start a search")?;
        let mut me = PathPattern {
            dfa,
            top: 0,
            case: p.case,
            not: p.not,
            fold,
        };
        me.top = me.feed(me.encode(start), if cfg!(windows) { b"" } else { b"/" });
        Ok(me)
    }

    fn encode(&self, s: StateID) -> StateId {
        if self.dfa.is_match_state(s) {
            MATCHED
        } else if self.dfa.is_dead_state(s) || self.dfa.is_quit_state(s) {
            DEAD
        } else {
            s.as_u32()
        }
    }

    /// The state after `bytes` from `s`.
    fn feed(&self, s: StateId, bytes: &[u8]) -> StateId {
        let mut at = match s {
            MATCHED | DEAD => return s,
            s => StateID::new(s as usize).expect("a state of this DFA"),
        };
        for &b in bytes {
            at = self.dfa.next_state(at, b);
            match self.encode(at) {
                MATCHED => return MATCHED,
                DEAD => return DEAD,
                _ => {}
            }
        }
        at.as_u32()
    }

    /// Whether a path whose state was `s` before `rest` (its last bytes) matches.
    fn ends(&self, s: StateId, rest: &[u8]) -> bool {
        match self.feed(s, rest) {
            MATCHED => true,
            DEAD => false,
            s => {
                let at = StateID::new(s as usize).expect("a state of this DFA");
                self.dfa.is_match_state(self.dfa.next_eoi_state(at))
            }
        }
    }

    /// What names can do from a folder's state `s`: whether some name (bytes other than the
    /// separator) would finish a match from it, and whether every one would. Worked out on
    /// the DFA alone, over every byte string rather than the names there are, so `Some` is
    /// the answer whenever it is not certain; past `LIMIT` states reached (a million steps at
    /// most, once per distinct state) it gives up.
    fn names_from(&self, s: StateId) -> Finish {
        const LIMIT: usize = 4096;
        let Some(start) = StateID::new(s as usize).ok().filter(|_| s < UNKNOWN) else {
            return Finish::Some;
        };
        // A name may fold to nothing (combining marks alone, under `Fold::Bare`): its test is
        // the start's own end of input.
        let empty = self.dfa.is_match_state(self.dfa.next_eoi_state(start));
        let (mut accepts, mut rejects) = (empty, !empty);
        let mut seen = std::collections::HashSet::from([start]);
        let mut todo = vec![start];
        while let Some(at) = todo.pop() {
            for b in 0..=255u8 {
                if b == SEP {
                    continue;
                }
                let t = self.dfa.next_state(at, b);
                match self.encode(t) {
                    MATCHED => accepts = true,
                    DEAD => rejects = true,
                    _ => {
                        if self.dfa.is_match_state(self.dfa.next_eoi_state(t)) {
                            accepts = true;
                        } else {
                            rejects = true;
                        }
                        if seen.insert(t) {
                            if seen.len() > LIMIT {
                                return Finish::Some;
                            }
                            todo.push(t);
                        }
                    }
                }
                if accepts && rejects {
                    return Finish::Some;
                }
            }
        }
        match (accepts, rejects) {
            (false, _) => Finish::None,
            (true, false) => Finish::All,
            (true, true) => Finish::Some,
        }
    }

    /// A name as this pattern reads it, into `out`: folded unless case counts.
    fn subject(&self, name: &[u8], out: &mut Vec<u8>) {
        out.clear();
        subject_into(name, (!self.case).then_some(self.fold), out);
        if cfg!(windows) {
            out.iter_mut()
                .filter(|b| **b == b'\\')
                .for_each(|b| *b = SEP);
        }
    }
}

/// What a `path:` pattern asks of the name alone, as a pattern of the name: the end of a
/// pattern that ends where the path does (wildcards, or `endwith:`), after its last
/// separator, `*` or `?` (`*/docs/*.pdf` gives names ending `.pdf`). That end holds no
/// separator, so it lies within the name; the scan looks for it, and the name test is cheap.
fn name_part(p: &NamePattern) -> Option<NamePattern> {
    let ends = match p.form {
        PatternForm::Wildcards => true,
        PatternForm::Text => p.end,
        PatternForm::Regex => false,
    };
    if !p.path || p.not || p.whole_word || p.start || !ends {
        return None;
    }
    let text = if cfg!(windows) {
        p.text.replace('\\', "/")
    } else {
        p.text.clone()
    };
    let tail = text.rsplit(['*', '?', '/']).next()?;
    (!tail.is_empty()).then(|| NamePattern {
        text: tail.to_string(),
        form: PatternForm::Text,
        case: p.case,
        whole_word: false,
        start: false,
        end: true,
        not: false,
        path: false,
    })
}

/// The folder set of a query's `path:` patterns (all of which must hold) for one snapshot:
/// the folders some row of which can pass, and the test of each row by its folder and name.
/// One pass over the folders, parents first, carries each pattern's DFA state down the tree.
pub(crate) fn path_set(
    snap: &index_core::Snapshot,
    ps: std::sync::Arc<Vec<PathPattern>>,
) -> index_core::FolderSet {
    let (parent, name) = snap.folder_parents_and_names();
    let n = parent.len();
    let none = u32::MAX;
    let root = index_core::ROOT as usize;
    let k = ps.len();
    // Each folder's states, pattern by pattern: `k` a folder.
    let mut state = vec![UNKNOWN; n * k];
    if root < n {
        for (j, p) in ps.iter().enumerate() {
            state[root * k + j] = p.top;
        }
    }
    let mut stack: Vec<usize> = Vec::new();
    let mut buf = Vec::new();
    for id in 0..n {
        if state[id * k] != UNKNOWN || parent[id] == none {
            continue;
        }
        // Up to the first folder already worked out, then down again, parents first.
        let mut at = id;
        loop {
            stack.push(at);
            let p = parent[at] as usize;
            if parent[at] == none || p >= n || state[p * k] != UNKNOWN {
                break;
            }
            at = p;
        }
        while let Some(f) = stack.pop() {
            let p = parent[f] as usize;
            let bytes = snap.name_of(name[f]);
            for (j, pat) in ps.iter().enumerate() {
                let from = if parent[f] == none || p >= n {
                    DEAD
                } else {
                    state[p * k + j]
                };
                pat.subject(&bytes, &mut buf);
                buf.push(SEP);
                state[f * k + j] = pat.feed(from, &buf);
            }
        }
    }
    // A state from which no name can finish a match is as good as `DEAD` for the rows of its
    // folders, and one from which every name does as `MATCHED`, so that the folder set leaves
    // out the first and its row test skips the second. Children's states were worked out
    // from the true ones above. On Windows the drives' row (the root's) ends in a separator,
    // which the names here do not hold, so the root keeps its own.
    for (j, p) in ps.iter().enumerate() {
        let mut finish: std::collections::HashMap<StateId, Finish> = Default::default();
        for f in 0..n {
            let s = state[f * k + j];
            if s >= UNKNOWN || (cfg!(windows) && f == root) {
                continue;
            }
            match *finish.entry(s).or_insert_with(|| p.names_from(s)) {
                Finish::None => state[f * k + j] = DEAD,
                Finish::All => state[f * k + j] = MATCHED,
                Finish::Some => {}
            }
        }
    }
    // A folder is in the set when some row in it can pass every pattern. When in each such
    // folder every row passes (its states all settled), the set needs no row test, and the
    // core may treat it as folders alone.
    let mut open_folders = index_core::IdSet::with_ids(n);
    let mut tests_rows = false;
    for f in 0..n {
        if f != root && parent[f] == none {
            continue;
        }
        let open = ps.iter().enumerate().all(|(j, p)| {
            let s = state[f * k + j];
            if p.not {
                s != MATCHED
            } else {
                s != DEAD
            }
        });
        if open {
            open_folders.insert(f as u32);
            tests_rows = tests_rows
                || (cfg!(windows) && f == root)
                || (0..k).any(|j| !matches!(state[f * k + j], MATCHED | DEAD));
        }
    }
    let set = index_core::FolderSet::of_folders(open_folders.0, &parent);
    if !tests_rows {
        return set;
    }
    let state = std::sync::Arc::new(state);
    set.with_rows(index_core::RowMatch::new(move |f, name| {
        thread_local! {
            static BUF: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
        }
        let f = f as usize;
        BUF.with_borrow_mut(|buf| {
            ps.iter().enumerate().all(|(j, p)| {
                let s = match state.get(f * k + j) {
                    None => return false,
                    Some(&MATCHED) => return !p.not,
                    Some(&DEAD) => return p.not,
                    Some(&s) => s,
                };
                p.subject(name, buf);
                // A top entry on Windows is a drive: `C:/`, as `SEP` spells it.
                if cfg!(windows) && f == root {
                    buf.push(SEP);
                }
                p.ends(s, buf) != p.not
            })
        })
    }))
}

struct Built {
    re: Regex,
    case: bool,
    not: bool,
}

fn build(p: &NamePattern, fold: Fold) -> Result<Built, &'static str> {
    let source = source(p, fold)?;
    let re = Regex::builder()
        .syntax(
            regex_automata::util::syntax::Config::new()
                .case_insensitive(!p.case)
                .dot_matches_new_line(true),
        )
        .build(&source)
        .map_err(|e| {
            if e.size_limit().is_some() {
                "the pattern is too large"
            } else {
                "not a valid regular expression"
            }
        })?;
    Ok(Built {
        re,
        case: p.case,
        not: p.not,
    })
}

/// `p` as one regular expression, without its flags.
fn source(p: &NamePattern, fold: Fold) -> Result<String, &'static str> {
    let lit = |s: &str| -> String {
        if p.case {
            s.to_string()
        } else {
            folded(s, fold)
        }
    };
    let text = if p.path && cfg!(windows) {
        seps_alike(&p.text, p.form)?
    } else {
        p.text.clone()
    };
    let body = match p.form {
        PatternForm::Text => regex_syntax::escape(&lit(&text)),
        PatternForm::Wildcards => {
            let mut out = String::from("^");
            let mut run = String::new();
            for c in text.chars() {
                if c == '*' || c == '?' {
                    out.push_str(&regex_syntax::escape(&lit(&run)));
                    run.clear();
                    out.push_str(if c == '*' { ".*" } else { "." });
                } else {
                    run.push(c);
                }
            }
            out.push_str(&regex_syntax::escape(&lit(&run)));
            out.push('$');
            out
        }
        PatternForm::Regex if p.case => text,
        PatternForm::Regex => folded_regex(&text, fold)?,
    };
    // At the start or the end of the name, nothing is beside it for `ww:` to look at.
    let before = match (p.start, p.whole_word) {
        (true, _) => "^",
        (_, true) => r"(?:^|\W)",
        _ => "",
    };
    let after = match (p.end, p.whole_word) {
        (true, _) => "$",
        (_, true) => r"(?:\W|$)",
        _ => "",
    };
    Ok(format!("{before}(?:{body}){after}"))
}

/// A `path:` pattern's text with each `\\` it means as a character made `/`, the separator
/// of the path it is tested on (`SEP`): for Windows, where both separate names. In a regular
/// expression that is an escaped `\\`, as a character or a member of a bracketed class.
fn seps_alike(text: &str, form: PatternForm) -> Result<String, &'static str> {
    if form != PatternForm::Regex {
        return Ok(text.replace('\\', "/"));
    }
    fn class(set: &mut ClassSet) {
        match set {
            ClassSet::Item(item) => item_(item),
            ClassSet::BinaryOp(op) => {
                class(&mut op.lhs);
                class(&mut op.rhs);
            }
        }
    }
    fn item_(item: &mut ClassSetItem) {
        match item {
            ClassSetItem::Literal(l) if l.c == '\\' => {
                l.c = '/';
                l.kind = ast::LiteralKind::Verbatim;
            }
            ClassSetItem::Bracketed(b) => class(&mut b.kind),
            ClassSetItem::Union(u) => u.items.iter_mut().for_each(item_),
            _ => {}
        }
    }
    fn walk(ast: &mut Ast) {
        match ast {
            Ast::Literal(l) if l.c == '\\' => {
                l.c = '/';
                l.kind = ast::LiteralKind::Verbatim;
            }
            Ast::ClassBracketed(c) => class(&mut c.kind),
            Ast::Repetition(r) => walk(&mut r.ast),
            Ast::Group(g) => walk(&mut g.ast),
            Ast::Alternation(a) => a.asts.iter_mut().for_each(walk),
            Ast::Concat(c) => c.asts.iter_mut().for_each(walk),
            _ => {}
        }
    }
    let mut ast = regex_syntax::ast::parse::Parser::new()
        .parse(text)
        .map_err(|_| "not a valid regular expression")?;
    walk(&mut ast);
    Ok(ast.to_string())
}

/// A regular expression folded as names are, read as written: each literal character
/// becomes its fold (a combining mark `Fold::Bare` drops, an empty match), and each member of
/// a bracketed class that folds to another character adds that character to the class. A
/// negated class then leaves out the folds of its members too: under `Fold::Bare`, `[^à]`
/// leaves out `a`, and `[à-ö]` holds `a`, `e` and `o` but not `b`.
fn folded_regex(text: &str, fold: Fold) -> Result<String, &'static str> {
    let mut ast = regex_syntax::ast::parse::Parser::new()
        .parse(text)
        .map_err(|_| "not a valid regular expression")?;
    fold_ast(&mut ast, fold);
    Ok(ast.to_string())
}

fn fold_ast(ast: &mut Ast, fold: Fold) {
    match ast {
        Ast::Literal(l) => {
            let span = l.span;
            match fold_char(l.c, fold) {
                Some(f) if f != l.c => **l = hex_literal(span, f),
                Some(_) => {}
                None => {
                    *ast = Ast::group(ast::Group {
                        span,
                        kind: ast::GroupKind::NonCapturing(ast::Flags {
                            span,
                            items: Vec::new(),
                        }),
                        ast: Box::new(Ast::empty(span)),
                    })
                }
            }
        }
        Ast::ClassBracketed(c) => fold_class_set(&mut c.kind, fold),
        Ast::Repetition(r) => fold_ast(&mut r.ast, fold),
        Ast::Group(g) => fold_ast(&mut g.ast, fold),
        Ast::Alternation(a) => a.asts.iter_mut().for_each(|x| fold_ast(x, fold)),
        Ast::Concat(c) => c.asts.iter_mut().for_each(|x| fold_ast(x, fold)),
        // Named classes (`\w`, `\p{L}`) and the rest are left as they are.
        _ => {}
    }
}

fn fold_class_set(set: &mut ClassSet, fold: Fold) {
    match set {
        ClassSet::Item(item) => fold_class_item(item, fold),
        ClassSet::BinaryOp(op) => {
            fold_class_set(&mut op.lhs, fold);
            fold_class_set(&mut op.rhs, fold);
        }
    }
}

/// `item` with the folds of its members added, kept as it is: the folded name never holds a
/// character whose fold is another, so keeping one changes nothing a class matches.
fn fold_class_item(item: &mut ClassSetItem, fold: Fold) {
    let (span, lo, hi) = match item {
        ClassSetItem::Literal(l) => (l.span, l.c, l.c),
        ClassSetItem::Range(r) => (r.span, r.start.c, r.end.c),
        ClassSetItem::Bracketed(b) => return fold_class_set(&mut b.kind, fold),
        ClassSetItem::Union(u) => return u.items.iter_mut().for_each(|x| fold_class_item(x, fold)),
        _ => return,
    };
    let mut images: Vec<char> = if (hi as u32) - (lo as u32) < 256 {
        (lo..=hi)
            .filter_map(|c| fold_char(c, fold).filter(|&f| f != c))
            .collect()
    } else {
        folding_chars(fold, lo, hi)
            .iter()
            .filter_map(|&c| fold_char(c, fold))
            .collect()
    };
    if images.is_empty() {
        return;
    }
    images.sort_unstable();
    images.dedup();
    let mut items = vec![std::mem::replace(item, ClassSetItem::Empty(span))];
    let mut i = 0;
    while i < images.len() {
        // A run of consecutive characters as one range.
        let mut j = i;
        while j + 1 < images.len() && images[j + 1] as u32 == images[j] as u32 + 1 {
            j += 1;
        }
        items.push(if i == j {
            ClassSetItem::Literal(hex_literal(span, images[i]))
        } else {
            ClassSetItem::Range(ast::ClassSetRange {
                span,
                start: hex_literal(span, images[i]),
                end: hex_literal(span, images[j]),
            })
        });
        i = j + 1;
    }
    *item = ClassSetItem::Union(ast::ClassSetUnion { span, items });
}

/// `c` written so that it reads as itself anywhere, in a class or out of one.
fn hex_literal(span: ast::Span, c: char) -> ast::Literal {
    ast::Literal {
        span,
        kind: ast::LiteralKind::HexBrace(ast::HexLiteralKind::UnicodeLong),
        c,
    }
}

/// The characters from `lo` to `hi` that `fold` changes or drops, from a list of all of them
/// made once per process and fold (about 20 ms), so a class `[\x{80}-\x{10FFFF}]` costs
/// little more than `[à-ö]`.
fn folding_chars(fold: Fold, lo: char, hi: char) -> &'static [char] {
    static LISTS: [OnceLock<Vec<char>>; 2] = [OnceLock::new(), OnceLock::new()];
    let list = LISTS[usize::from(fold == Fold::Bare)].get_or_init(|| {
        (char::MIN..=char::MAX)
            .filter(|&c| fold_char(c, fold) != Some(c))
            .collect()
    });
    let from = list.partition_point(|&c| c < lo);
    let to = list.partition_point(|&c| c <= hi);
    &list[from..to.max(from)]
}

/// What a byte of a name that is not valid UTF-8 is to a pattern: one character, not a letter
/// or digit, matched by `*`, `?` and `.`, a non-word character beside `ww:`.
const REPLACEMENT: char = '\u{FFFD}';

/// Append `name` as patterns test it: folded when `fold` is given, and each byte that is not
/// valid UTF-8 as `REPLACEMENT`, so every pattern reads valid UTF-8.
fn subject_into(name: &[u8], fold: Option<Fold>, out: &mut Vec<u8>) {
    if name.is_ascii() {
        match fold {
            Some(f) => fold_into(name, f, out),
            None => out.extend_from_slice(name),
        }
        return;
    }
    let mut buf = [0u8; 4];
    let replacement = REPLACEMENT.encode_utf8(&mut buf).as_bytes();
    for chunk in name.utf8_chunks() {
        let valid = chunk.valid().as_bytes();
        match fold {
            Some(f) => fold_into(valid, f, out),
            None => out.extend_from_slice(valid),
        }
        for _ in chunk.invalid() {
            out.extend_from_slice(replacement);
        }
    }
}

fn folded(s: &str, fold: Fold) -> String {
    let mut out = Vec::new();
    fold_into(s.as_bytes(), fold, &mut out);
    String::from_utf8(out).expect("folding valid UTF-8 keeps it valid")
}

/// Text every name `p` matches holds, compared as words are, for the scan to find; `None`
/// for a pattern a name must not match, or one with no such text. Never holds a separator
/// or a zero byte, which no name holds.
fn literal(p: &NamePattern, fold: Fold) -> Option<Vec<u8>> {
    if p.not {
        return None;
    }
    let text: Vec<u8> = match p.form {
        PatternForm::Text => p.text.as_bytes().to_vec(),
        PatternForm::Wildcards => p
            .text
            .split(['*', '?'])
            .max_by_key(|s| s.len())?
            .as_bytes()
            .to_vec(),
        PatternForm::Regex => {
            let src = source(
                &NamePattern {
                    case: true,
                    ..p.clone()
                },
                fold,
            )
            .ok()?;
            let hir = regex_syntax::ParserBuilder::new()
                .dot_matches_new_line(true)
                .build()
                .parse(&src)
                .ok()?;
            required(&hir)?
        }
    };
    let text = String::from_utf8(index_core::fold_name(&text, fold)).ok()?;
    // U+FFFD in a pattern matches a byte that is not UTF-8 (`subject_into`), which a word
    // would not find.
    let text = text.split(REPLACEMENT).max_by_key(|s| s.len())?.as_bytes();
    let usable = !text.is_empty()
        && !text.contains(&0)
        && !text.contains(&b'/')
        && !(cfg!(windows) && text.contains(&b'\\'));
    usable.then(|| text.to_vec())
}

/// The longest text every match of `h` holds, found in its literals and the concatenations
/// and repetitions (at least once) of them; `None` when there is none to see.
fn required(h: &Hir) -> Option<Vec<u8>> {
    match h.kind() {
        HirKind::Literal(l) => Some(l.0.to_vec()),
        HirKind::Capture(c) => required(&c.sub),
        HirKind::Repetition(r) if r.min >= 1 => required(&r.sub),
        HirKind::Concat(xs) => {
            let mut best: Option<Vec<u8>> = None;
            let mut keep = |v: Vec<u8>| {
                if best.as_ref().is_none_or(|b| v.len() > b.len()) {
                    best = Some(v);
                }
            };
            let mut run = Vec::new();
            for x in xs {
                if let HirKind::Literal(l) = x.kind() {
                    run.extend_from_slice(&l.0);
                    continue;
                }
                keep(std::mem::take(&mut run));
                if let Some(v) = required(x) {
                    keep(v);
                }
            }
            keep(run);
            best.filter(|b| !b.is_empty())
        }
        _ => None,
    }
}

/// A query's patterns built for one way of folding.
pub(crate) struct Patterns {
    /// The test of names, `None` without patterns.
    pub matches: Option<NameMatch>,
    /// Words every name the patterns admit holds, as typed words are given.
    pub words: Vec<Vec<u8>>,
    /// For each condition of `Query::any_of` with no one such word whose every alternative
    /// has one: those words, folded. A name the condition admits holds one of them, so the
    /// names holding any (`Snapshot::names_holding`) are the only ones to test.
    pub any_words: Vec<Vec<Vec<u8>>>,
}

impl Patterns {
    /// `Err` when one cannot be built, which `parse` has ruled out with `Fold::Case`.
    pub(crate) fn new(
        ps: &[NamePattern],
        exprs: &[NameExpr],
        fold: Fold,
    ) -> Result<Patterns, &'static str> {
        // `path:` patterns test rows by their folders as well (`path_set`), not names alone,
        // but the end of one may be the name's (`name_part`), which the scan can look for.
        let parts: Vec<NamePattern> = ps.iter().filter_map(name_part).collect();
        let ps: Vec<&NamePattern> = ps.iter().filter(|p| !p.path).chain(&parts).collect();
        if ps.is_empty() && exprs.is_empty() {
            return Ok(Patterns {
                matches: None,
                words: Vec::new(),
                any_words: Vec::new(),
            });
        }
        let tests: Vec<Test> = ps
            .iter()
            .map(|p| build(p, fold).map(Test::Re))
            .chain(exprs.iter().map(|e| Test::of(e, fold)))
            .collect::<Result<_, _>>()?;
        let words = ps
            .iter()
            .filter_map(|p| literal(p, fold))
            .chain(exprs.iter().filter_map(|e| expr_literal(e, fold)))
            .collect();
        let any_words = exprs
            .iter()
            .filter(|e| expr_literal(e, fold).is_none())
            .filter_map(|e| alternatives(e, fold))
            .collect();
        let raw = tests.iter().any(Test::reads_raw);
        let reads_words = tests.iter().any(Test::reads_words);
        thread_local! {
            static BUF: RefCell<[Vec<u8>; 3]> =
                const { RefCell::new([Vec::new(), Vec::new(), Vec::new()]) };
        }
        let matches = NameMatch::new(move |name: &[u8]| {
            BUF.with_borrow_mut(|[folded, fixed, plain]| {
                folded.clear();
                subject_into(name, Some(fold), folded);
                let valid = name.is_ascii() || std::str::from_utf8(name).is_ok();
                let mut s = Subject {
                    folded,
                    as_is: name,
                    words: folded,
                };
                if raw && !valid {
                    fixed.clear();
                    subject_into(name, None, fixed);
                    s.as_is = fixed;
                }
                if reads_words && !valid {
                    plain.clear();
                    fold_into(name, fold, plain);
                    s.words = plain;
                }
                tests.iter().all(|t| t.holds(&s))
            })
        });
        Ok(Patterns {
            matches: Some(matches),
            words,
            any_words,
        })
    }
}

/// A name as `Test::holds` reads it.
struct Subject<'a> {
    /// Folded, with `REPLACEMENT` for each byte that is not UTF-8 (`subject_into`).
    folded: &'a [u8],
    /// As stored, with `REPLACEMENT` likewise, for `case:` patterns.
    as_is: &'a [u8],
    /// Folded as the scan folds it for a word (`fold_into`), bytes that are not UTF-8 kept
    /// as they are: a word finds what it finds outside an OR, and U+FFFD in a word is only
    /// the character itself, never such a byte. The same as `folded` for a UTF-8 name.
    words: &'a [u8],
}

/// A condition of `NameExpr` built for one way of folding.
enum Test {
    /// A folded word, found in the name folded as words are (`Subject::words`).
    Word(Vec<u8>),
    Re(Built),
    Not(Box<Test>),
    All(Vec<Test>),
    Any(Vec<Test>),
}

impl Test {
    fn of(e: &NameExpr, fold: Fold) -> Result<Test, &'static str> {
        let all = |xs: &[NameExpr]| -> Result<Vec<Test>, &'static str> {
            xs.iter().map(|x| Test::of(x, fold)).collect()
        };
        Ok(match e {
            // A word of accents alone, once they are dropped, is no condition, as among the
            // query's own words.
            NameExpr::Word(w) => Test::Word(index_core::fold_name(w, fold)),
            NameExpr::Pattern(p) => Test::Re(build(p, fold)?),
            NameExpr::Not(x) => Test::Not(Box::new(Test::of(x, fold)?)),
            NameExpr::All(xs) => Test::All(all(xs)?),
            NameExpr::Any(xs) => Test::Any(all(xs)?),
        })
    }

    /// Whether it tests the name as stored (a `case:` pattern).
    fn reads_raw(&self) -> bool {
        match self {
            Test::Word(_) => false,
            Test::Re(b) => b.case,
            Test::Not(x) => x.reads_raw(),
            Test::All(xs) | Test::Any(xs) => xs.iter().any(Test::reads_raw),
        }
    }

    /// Whether it holds a word, which reads `Subject::words`.
    fn reads_words(&self) -> bool {
        match self {
            Test::Word(_) => true,
            Test::Re(_) => false,
            Test::Not(x) => x.reads_words(),
            Test::All(xs) | Test::Any(xs) => xs.iter().any(Test::reads_words),
        }
    }

    /// Whether the name passes.
    fn holds(&self, s: &Subject<'_>) -> bool {
        match self {
            Test::Word(w) => w.is_empty() || s.words.windows(w.len()).any(|x| x == w.as_slice()),
            Test::Re(b) => b.re.is_match(if b.case { s.as_is } else { s.folded }) != b.not,
            Test::Not(x) => !x.holds(s),
            Test::All(xs) => xs.iter().all(|x| x.holds(s)),
            Test::Any(xs) => xs.iter().any(|x| x.holds(s)),
        }
    }
}

/// Words one of which every name `e` admits holds: its own (`expr_literal`), or one of each
/// alternative's when it is an OR; `None` when some alternative has none.
fn alternatives(e: &NameExpr, fold: Fold) -> Option<Vec<Vec<u8>>> {
    if let Some(w) = expr_literal(e, fold) {
        return Some(vec![w]);
    }
    match e {
        NameExpr::Any(xs) => {
            let mut out = Vec::new();
            for x in xs {
                out.extend(alternatives(x, fold)?);
            }
            Some(out)
        }
        NameExpr::All(xs) => xs.iter().find_map(|x| alternatives(x, fold)),
        _ => None,
    }
}

/// Text every name `e` admits holds, as `literal`: the longest of its parts' for every part
/// holding, none for some part or none.
fn expr_literal(e: &NameExpr, fold: Fold) -> Option<Vec<u8>> {
    match e {
        // Unlike a pattern's text (`literal`), the whole word: U+FFFD in it is that character
        // alone, as the scan finds it (`Subject::words`).
        NameExpr::Word(w) => {
            let f = index_core::fold_name(w, fold);
            (!f.is_empty()).then_some(f)
        }
        NameExpr::Pattern(p) => literal(p, fold),
        NameExpr::All(xs) => xs
            .iter()
            .filter_map(|x| expr_literal(x, fold))
            .max_by_key(Vec::len),
        NameExpr::Not(_) | NameExpr::Any(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::query::parse;

    fn holds(query: &str, fold: Fold, name: &str) -> bool {
        holds_bytes(query, fold, name.as_bytes())
    }

    fn holds_bytes(query: &str, fold: Fold, name: &[u8]) -> bool {
        let q = parse(query, 0).unwrap();
        let p = Patterns::new(&q.patterns, &q.any_of, fold).unwrap();
        let m = p.matches.unwrap_or_else(|| panic!("{query}: no pattern"));
        let r = m.holds(name);
        if r {
            // Every name it admits holds its words, as the scan needs.
            let f = index_core::fold_name(name, fold);
            for w in &p.words {
                let w = index_core::fold_name(w, fold);
                assert!(f.windows(w.len()).any(|x| x == w), "{query} {name:?} {w:?}");
            }
            // And a word of each OR without one, as the names set needs.
            for ws in &p.any_words {
                assert!(
                    ws.iter()
                        .any(|w| f.windows(w.len()).any(|x| x == w.as_slice())),
                    "{query} {name:?} {ws:?}"
                );
            }
        }
        r
    }

    #[test]
    fn a_word_in_an_or_is_not_a_byte_that_is_not_utf8() {
        for f in [Fold::Bare, Fold::Case] {
            // U+FFFD in a word is the character; in a pattern, any byte that is not UTF-8.
            assert!(!holds_bytes("\u{FFFD}|zz", f, b"a\xFFb"));
            assert!(holds_bytes("\u{FFFD}|zz", f, "a\u{FFFD}b".as_bytes()));
            assert!(holds_bytes("*\u{FFFD}*|zz", f, b"a\xFFb"));
            assert!(holds_bytes("<a\u{FFFD} b>|zz", f, "a\u{FFFD}b".as_bytes()));
            assert!(holds_bytes("!<\u{FFFD}|zz>", f, b"a\xFFb"));
            // The rest of a name that is not UTF-8 is folded as words are.
            assert!(holds_bytes("\u{c9}|zz", Fold::Case, b"\xFF\xc3\xa9"));
            assert!(holds_bytes("e|zz", Fold::Bare, b"\xFF\xc3\xa9"));
        }
    }

    #[test]
    fn wildcards_match_the_whole_name() {
        let f = Fold::Bare;
        assert!(holds("rep*.txt", f, "Report 2024.TXT"));
        assert!(!holds("rep*.txt", f, "my report.txt"));
        assert!(holds("*rep*", f, "my report.txt"));
        assert!(holds("a?c", f, "abc"));
        assert!(!holds("a?c", f, "abbc"));
        assert!(holds("a?c", f, "aéc"), "? is one character");
        assert!(holds("*.tx?", f, "a.txt"));
        assert!(!holds("!*.tmp", f, "x.tmp"));
        assert!(holds("!*.tmp", f, "x.txt"));
        assert!(holds("r[1]*", f, "r[1] x"), "brackets are letters");
    }

    #[test]
    fn case_counts_only_when_asked() {
        let f = Fold::Bare;
        assert!(holds("case:Report", f, "My Report"));
        assert!(!holds("case:Report", f, "my report"));
        assert!(holds("case:R*", f, "Report"));
        assert!(!holds("case:R*", f, "report"));
        assert!(!holds("nocase:case:x", f, "X"));
        assert!(holds("case:nocase:x", f, "X"));
        assert!(holds("regex:REP", f, "report"));
        assert!(!holds("case:regex:REP", f, "report"));
    }

    #[test]
    fn whole_words_and_ends() {
        let f = Fold::Bare;
        assert!(holds("ww:port", f, "the port.txt"));
        assert!(!holds("ww:port", f, "report.txt"));
        assert!(holds("ww:port", f, "port"));
        assert!(!holds("ww:port", f, "port_1"));
        assert!(holds("startwith:rep", f, "Report.txt"));
        assert!(!holds("startwith:rep", f, "a report"));
        assert!(holds("endwith:.TXT", f, "a.txt"));
        assert!(!holds("endwith:.txt", f, "a.txt.bak"));
        assert!(holds("startwith:endwith:ab", f, "AB"));
        assert!(!holds("startwith:endwith:ab", f, "abab"));
        assert!(holds("!ww:tmp", f, "tmpfile"));
        assert!(!holds("!ww:tmp", f, "a tmp file"));
    }

    #[test]
    fn regexes_find_anywhere_and_fold_their_letters() {
        assert!(holds(r"regex:\d{4}-\d\d", Fold::Bare, "report 2024-05.pdf"));
        assert!(!holds(r"regex:^\d", Fold::Bare, "report 2024"));
        assert!(holds("regex:^(foo|bar)$", Fold::Bare, "BAR"));
        // Accents dropped, as words drop them, in the name and in the pattern.
        assert!(holds("regex:Café", Fold::Bare, "cafe.txt"));
        assert!(holds("regex:cafe", Fold::Bare, "CAFÉ.txt"));
        assert!(!holds("regex:cafe", Fold::Case, "CAFÉ.txt"));
        assert!(holds("regex:CAFÉ", Fold::Case, "café.txt"));
        // Hebrew, with and without niqqud the fold keeps.
        assert!(holds("regex:^שלום", Fold::Bare, "שלום עולם.txt"));
        assert!(holds("*עולם*", Fold::Bare, "שלום עולם.txt"));
        assert!(holds("ww:עולם", Fold::Bare, "שלום עולם.txt"));
        assert!(!holds("ww:עול", Fold::Bare, "שלום עולם.txt"));
    }

    #[test]
    fn names_that_are_not_utf8() {
        // Each byte that is not valid UTF-8 is one character, and not a letter.
        for f in [Fold::Bare, Fold::Case] {
            assert!(holds_bytes("rep*", f, b"rep\xff.txt"));
            assert!(holds_bytes("case:rep*", f, b"rep\xff.txt"));
            assert!(holds_bytes("?(.txt", f, b"\xc3(.txt"));
            assert!(holds_bytes("a?c", f, b"a\xffc"));
            assert!(!holds_bytes("a??c", f, b"a\xffc"));
            assert!(holds_bytes("a??c", f, b"a\xff\xfec"));
            // A sequence cut short is a byte per character.
            assert!(holds_bytes("a??c", f, b"a\xe2\x82c"));
            assert!(!holds_bytes("a?c", f, b"a\xe2\x82c"));
            // A character of two bytes stays one.
            assert!(!holds_bytes("a??c", f, "aéc".as_bytes()));
            assert!(holds_bytes("ww:foo", f, b"foo\xff"));
            assert!(holds_bytes("ww:foo", f, b"\xfffoo.txt"));
            assert!(holds_bytes(
                "ww:עולם",
                f,
                b"\xff\xd7\xa2\xd7\x95\xd7\x9c\xd7\x9d"
            ));
            assert!(!holds_bytes(
                "ww:עול",
                f,
                b"\xff\xd7\xa2\xd7\x95\xd7\x9c\xd7\x9d"
            ));
            assert!(holds_bytes(r"regex:^rep.\.txt$", f, b"rep\xff.txt"));
            assert!(holds_bytes("regex:x*", f, b"\xff"));
            assert!(!holds_bytes(r"regex:\w", f, b"\xff\xfe"));
            assert!(!holds_bytes("!*.txt", f, b"\xff.txt"));
            // U+FFFD, as the name is shown, matches such a byte; the scan's word leaves it out.
            assert!(holds_bytes("rep\u{fffd}*", f, b"rep\xff.txt"));
        }
        // `docs/*` is `docs/`: no pattern to test.
        assert_eq!(parse("docs/*", 0).unwrap(), parse("docs/", 0).unwrap());
        assert_eq!(parse("docs/**", 0).unwrap(), parse("docs/", 0).unwrap());
    }

    #[test]
    fn regex_classes_fold_by_member() {
        let (b, c) = (Fold::Bare, Fold::Case);
        assert!(!holds("regex:^[à-ö]", b, "bob"));
        assert!(holds("regex:^[à-ö]", b, "élan"));
        assert!(holds("regex:^[à-ö]", b, "Ölig"));
        assert!(holds("regex:^[à-ö]", c, "élan"));
        assert!(!holds("regex:^[à-ö]", c, "elan"));
        assert!(!holds("regex:^[à-ö]", c, "bob"));
        // A range whose folded ends would be the wrong way round.
        assert!(holds("regex:^[ß-à]$", b, "ß"));
        assert!(holds("regex:^[ß-à]$", b, "a"));
        assert!(!holds("regex:^[ß-à]$", b, "b"));
        // Negated classes leave out what folds as their members fold.
        assert!(!holds("regex:^[^à]$", b, "a"));
        assert!(holds("regex:^[^à]$", b, "b"));
        assert!(holds("regex:^[^à]$", c, "a"));
        assert!(!holds("regex:^[^É]$", c, "é"));
        // A combining mark the fold drops is an empty match, its quantifier kept with it.
        assert!(holds("regex:^e\u{301}+$", b, "e\u{301}"));
        assert!(holds("regex:^e\u{301}+$", b, "é"));
        assert!(!holds("regex:^e\u{301}+$", b, "ee"));
        assert!(holds("regex:^e\u{301}+$", c, "e\u{301}"));
        assert!(!holds("regex:^e\u{301}+$", c, "e"));
        assert!(holds("regex:^[\u{301}x]$", b, "x"));
        // Escapes fold like the characters they name, whatever their width.
        assert!(holds(r"regex:^\xB5$", c, "μ"));
        assert!(holds(r"regex:^\xC9t\x{E9}$", b, "ete"));
        // Huge ranges keep their members and gain the folded ones.
        assert!(holds(r"regex:^[\x{80}-\x{10FFFF}]+$", b, "Éte\u{301}"));
        assert!(!holds(r"regex:[^\x00-\x7F]", b, "Éte\u{301}"));
        assert!(holds(r"regex:(?-i)^Rep", b, "report"));
        // What parses builds for each fold.
        for q in [
            "regex:[ß-à]",
            "regex:e\u{301}{2}",
            "regex:\u{301}*",
            "regex:(?x) é \u{301} [ À - Ö ]",
            r"regex:[\p{L}&&[à-ö]]",
            r"regex:[à-ö--[é]]",
            r"regex:[[:alpha:]À]",
        ] {
            let p = parse(q, 0).unwrap().patterns;
            for f in [b, c] {
                assert!(Patterns::new(&p, &[], f).is_ok(), "{q} {f:?}");
            }
        }
    }

    #[test]
    fn backslashes_become_slashes_for_windows() {
        let regex = |t| seps_alike(t, PatternForm::Regex).unwrap();
        assert_eq!(
            seps_alike(r"*\docs\*", PatternForm::Wildcards).unwrap(),
            "*/docs/*"
        );
        assert_eq!(seps_alike(r"a\b", PatternForm::Text).unwrap(), "a/b");
        assert_eq!(regex(r"^C:\\Users\\.*\.pdf$"), r"^C:/Users/.*\.pdf$");
        assert_eq!(regex(r"[^\\]+\\x"), "[^/]+/x");
        assert_eq!(regex(r"a/\d"), r"a/\d");
        assert!(seps_alike("(", PatternForm::Regex).is_err());
    }

    #[test]
    fn the_name_part_of_path_patterns() {
        let part = |q: &str| {
            let q = parse(q, 0).unwrap();
            name_part(&q.patterns[0]).map(|p| (p.text, p.end, p.case))
        };
        assert_eq!(
            part("path:*/docs/*.pdf"),
            Some((".pdf".into(), true, false))
        );
        assert_eq!(part("path:case:*/x/Read?e"), Some(("e".into(), true, true)));
        assert_eq!(
            part("path:endwith:docs/a.txt"),
            Some(("a.txt".into(), true, false))
        );
        assert_eq!(part("path:*/usr/*config*"), None);
        assert_eq!(part("path:docs/a.txt"), None);
        assert_eq!(part("path:*/docs/"), None);
        assert_eq!(part("!path:*.pdf"), None);
        assert_eq!(part("path:regex:\\.pdf$"), None);
    }

    #[test]
    fn bad_patterns_are_refused_at_parse() {
        for q in [
            "regex:(",
            "regex:a{99999999}",
            "case:",
            "regex:",
            "!*",
            "ww:a/b",
        ] {
            assert!(parse(q, 0).is_err(), "{q}");
        }
        assert!(
            parse("regex:a/b", 0).is_ok(),
            "matches nothing, as no name holds /"
        );
    }

    #[test]
    fn required_text_of_regexes() {
        let lit = |re: &str| {
            let q = parse(&format!(r#"regex:"{re}""#), 0).unwrap();
            literal(&q.patterns[0], Fold::Bare).map(|v| String::from_utf8(v).unwrap())
        };
        assert_eq!(lit(r"report \d+"), Some("report ".into()));
        assert_eq!(lit(r"^\d+$"), None);
        assert_eq!(lit(r"a|b"), None);
        assert_eq!(lit(r"x(abc)+y"), Some("abc".into()));
        assert!(matches!(lit(r"ab?c").as_deref(), Some("a" | "c")));
        assert_eq!(lit(r"Café"), Some("cafe".into()));
        assert_eq!(lit(r"a/b"), None);
    }
}
