//! Queries made at random, each written as a person would type it beside what it means: the
//! engine must find exactly the entries that the meaning, tested on each by itself, admits. The
//! meaning is stated here a second time, not taken from what `parse` made of the text, so the
//! parser is held to it too.

#[cfg(target_os = "linux")]
use super::support::wait_tiny;
use super::support::{engine_of, E};
use crate::*;
use index_core::NO_PARENT;
use std::collections::{BTreeSet, HashMap};
#[cfg(target_os = "linux")]
use std::os::unix::fs::MetadataExt;
use testkit::fold::fold;
use testkit::Rng;

/// An entry as a query sees it.
struct Seen {
    path: PathBuf,
    /// The names of the folders above it, from the top, and its own.
    above: Vec<String>,
    name: String,
    is_dir: bool,
    size: u64,
    modified: i64,
}

type Test = Box<dyn Fn(&Seen) -> bool>;

/// One condition: as it is typed, and which entries it admits.
struct Cond {
    text: String,
    test: Test,
}

/// What of a query text is folded by, once the whole query is known.
#[derive(Clone, Copy)]
struct Folding {
    bare: bool,
}

fn folded(s: &str, f: Folding) -> String {
    String::from_utf8(fold(s.as_bytes(), f.bare)).unwrap()
}

/// Pieces of names: letters of both cases and with accents, digits, and what stands between
/// words. No `<`, `>`, `|`, `"`, `*`, `?`, `:` or `!`, which the query language takes.
const PIECES: [&str; 16] = [
    "a", "A", "b", "B", "c", "e", "é", "É", "e\u{301}", "ß", " ", "-", "_", "1", ".", "(",
];
const EXTS: [&str; 9] = [
    ".rs", ".TXT", ".md", ".Png", ".exe", ".tar.gz", ".", ".a", "",
];

fn pieces(r: &mut Rng, most: u64) -> String {
    (0..1 + r.below(most)).map(|_| *r.pick(&PIECES)).collect()
}

/// A tree beneath `root`.
fn tree(r: &mut Rng, root: &Path, n: usize) -> Vec<E> {
    let mut es: Vec<E> = Vec::new();
    for c in components(root) {
        es.push(E {
            parent: es.len().checked_sub(1).map_or(NO_PARENT, |p| p as u32),
            name: c,
            is_dir: true,
            size: 0,
            modified: 0,
        });
    }
    let mut dirs = vec![es.len() as u32 - 1];
    let mut taken = BTreeSet::new();
    while es.len() < n {
        let parent = *r.pick(&dirs);
        let is_dir = r.below(4) == 0;
        let mut name = pieces(r, 5);
        if !is_dir {
            name.push_str(r.pick::<&str>(&EXTS));
        }
        // Names Windows would not keep, and those that are no names.
        if name.ends_with(['.', ' ']) && cfg!(windows)
            || name.chars().all(|c| c == '.')
            || !taken.insert((parent, name.clone()))
        {
            continue;
        }
        if is_dir {
            dirs.push(es.len() as u32);
        }
        es.push(E {
            parent,
            name: name.into_bytes(),
            is_dir,
            size: if is_dir { 0 } else { r.below(5000) },
            modified: r.below(20) as i64 * 86_400,
        });
    }
    es
}

fn seen(es: &[E]) -> Vec<Seen> {
    (0..es.len())
        .map(|i| {
            let mut above = Vec::new();
            let mut at = es[i].parent;
            while at != NO_PARENT {
                above.push(String::from_utf8(es[at as usize].name.clone()).unwrap());
                at = es[at as usize].parent;
            }
            above.reverse();
            Seen {
                path: super::support::path_in(es, i),
                above,
                name: String::from_utf8(es[i].name.clone()).unwrap(),
                is_dir: es[i].is_dir,
                size: es[i].size,
                modified: es[i].modified,
            }
        })
        .collect()
}

/// `text` as one word of a query.
fn quoted(r: &mut Rng, text: &str) -> String {
    match text.contains(' ') || r.below(8) == 0 {
        true => format!("\"{text}\""),
        false => text.to_string(),
    }
}

/// Whether `text` has `glob` as a whole.
fn glob(text: &[char], g: &[char]) -> bool {
    match g.split_first() {
        None => text.is_empty(),
        Some(('*', rest)) => (0..=text.len()).any(|i| glob(&text[i..], rest)),
        Some(('?', rest)) => !text.is_empty() && glob(&text[1..], rest),
        Some((c, rest)) => text.first() == Some(c) && glob(&text[1..], rest),
    }
}

/// How a pattern's text is to be found.
#[derive(Clone, Copy, Debug, Default)]
struct How {
    case: bool,
    ww: bool,
    start: bool,
    end: bool,
}

/// Whether `text` holds `word` as `how` says; both are folded already unless case counts.
fn holds(text: &str, word: &str, how: How) -> bool {
    let letter = |c: char| c.is_alphanumeric() || c == '_' || c == '\u{301}';
    if word.contains(['*', '?']) {
        let chars = |s: &str| s.chars().collect::<Vec<_>>();
        return glob(&chars(text), &chars(word));
    }
    (0..=text.len()).any(|i| {
        text.is_char_boundary(i)
            && text[i..].starts_with(word)
            && (!how.start || i == 0)
            && (!how.end || i + word.len() == text.len())
            && (!how.ww
                || !text[..i].ends_with(letter) && !text[i + word.len()..].starts_with(letter))
    })
}

/// A path as `path:` patterns see it.
fn full(s: &Seen) -> String {
    s.path.to_str().unwrap().replace('\\', "/")
}

/// A condition on the name, which may stand in an OR or a group too.
fn of_name(r: &mut Rng, f: Folding, depth: u32) -> Cond {
    match r.below(if depth < 2 { 12 } else { 8 }) {
        0..=2 => {
            let w = word(r);
            let want = folded(&w, f);
            Cond {
                text: quoted(r, &w),
                test: Box::new(move |s| folded(&s.name, f).contains(&want)),
            }
        }
        3 => {
            let w = word(r);
            let want = folded(&w, f);
            Cond {
                text: format!("!{}", quoted(r, &w)),
                test: Box::new(move |s| want.is_empty() || !folded(&s.name, f).contains(&want)),
            }
        }
        4..=5 => pattern(r, f, false),
        6 => {
            // Wildcards alone.
            let w = wild(r);
            let want = folded(&w, f);
            Cond {
                text: quoted(r, &w),
                test: Box::new(move |s| holds(&folded(&s.name, f), &want, How::default())),
            }
        }
        7 => {
            let (text, re) = *r.pick(&[
                ("^a+", "^a+"),
                ("a|b", "a|b"),
                ("(a|é)b", if f.bare { "(a|e)b" } else { "(a|é)b" }),
                ("[ab]{2}", "[ab]{2}"),
                (r"\d$", r"\d$"),
                (r"^[^.]*$", r"^[^.]*$"),
                ("É.c", if f.bare { "e.c" } else { "é.c" }),
            ]);
            let re = regex_automata::meta::Regex::new(re).unwrap();
            let not = r.below(4) == 0;
            Cond {
                text: format!("{}regex:{text}", if not { "!" } else { "" }),
                test: Box::new(move |s| re.is_match(folded(&s.name, f).as_str()) != not),
            }
        }
        8..=9 => {
            let alts: Vec<Cond> = (0..2 + r.below(2)).map(|_| in_or(r, f, depth)).collect();
            let or = *r.pick(&["|", " | ", "| ", " |"]);
            Cond {
                text: alts.iter().map(|c| &*c.text).collect::<Vec<_>>().join(or),
                test: Box::new(move |s| alts.iter().any(|c| (c.test)(s))),
            }
        }
        n => {
            let all: Vec<Cond> = (0..1 + r.below(3))
                .map(|_| of_name(r, f, depth + 1))
                .collect();
            let text = all.iter().map(|c| &*c.text).collect::<Vec<_>>().join(" ");
            // A `regex:` word runs to the next space, over a `>`.
            let text = format!("{}<{text} >", if n == 10 { "" } else { "!" });
            Cond {
                text,
                test: Box::new(move |s| all.iter().all(|c| (c.test)(s)) == (n == 10)),
            }
        }
    }
}

/// One side of an OR: no OR itself, which would join it, and no `regex:`, which runs over the
/// `|`; or an extension, which there is the end of any name.
fn in_or(r: &mut Rng, f: Folding, depth: u32) -> Cond {
    if r.below(5) == 0 {
        let e = *r.pick(&["rs", "txt", "a", "PNG", "tar.gz"]);
        let want = format!(".{}", e.to_lowercase());
        return Cond {
            text: format!("{}{e}", r.pick(&["ext:", "*."])),
            test: Box::new(move |s| folded(&s.name, f).ends_with(&want)),
        };
    }
    loop {
        let c = of_name(r, f, depth + 1);
        if !c.text.contains("regex:") && (!c.text.contains('|') || c.text.ends_with('>')) {
            // `a <b>|c`: only the group is a side of the OR.
            if !c.text.contains('|') || c.text.starts_with(['<', '!']) {
                return c;
            }
        }
    }
}

/// A word that says something even where accents do not count.
fn word(r: &mut Rng) -> String {
    let w = match r.below(12) {
        0 => ".tar.".to_string(),
        1 => ".t".to_string(),
        _ => pieces(r, 3),
    };
    match w.trim().is_empty() {
        true => word(r),
        false => w,
    }
}

/// A word with wildcards that is more than `*`, and no extension (`*.rs`).
fn wild(r: &mut Rng) -> String {
    let mut w = String::new();
    for _ in 0..1 + r.below(3) {
        w.push_str(match r.below(3) {
            0 => "?",
            _ => "*",
        });
        if r.below(4) > 0 {
            w.push_str(&word(r));
        }
    }
    if r.below(2) == 0 {
        w.remove(0);
    }
    let says = !w.chars().all(|c| c == '*') && w.contains(['*', '?']);
    match says && !w.starts_with("*.") {
        true => w,
        false => wild(r),
    }
}

/// A pattern with modifiers.
fn pattern(r: &mut Rng, f: Folding, path: bool) -> Cond {
    let mut how = How::default();
    let mut text = String::new();
    let not = r.below(4) == 0;
    if not {
        text.push('!');
    }
    if path {
        text.push_str("path:");
    }
    let mut any = path;
    while !any || r.below(3) == 0 {
        any = true;
        match r.below(4) {
            0 => (how.case, text) = (true, text + "case:"),
            1 => (how.ww, text) = (true, text + "ww:"),
            2 => (how.start, text) = (true, text + "startwith:"),
            _ => (how.end, text) = (true, text + "endwith:"),
        }
    }
    let mut w = match r.below(4) {
        0 if !how.ww && !how.start && !how.end => wild(r),
        _ => word(r),
    };
    if path {
        let at = r.below(w.chars().count() as u64 + 1) as usize;
        let mut c: Vec<char> = w.chars().collect();
        c.insert(at, '/');
        w = c.into_iter().collect();
        if w.contains(['*', '?']) && r.below(2) == 0 {
            w.insert(0, '*');
        }
    }
    let want = if how.case { w.clone() } else { folded(&w, f) };
    Cond {
        text: text + &quoted(r, &w),
        test: Box::new(move |s| {
            let of = if path { full(s) } else { s.name.clone() };
            let of = if how.case { of } else { folded(&of, f) };
            holds(&of, &want, how) != not
        }),
    }
}

/// The extension of a name, a folder's too: `ext:git` finds the folder `x.git`.
fn ext_of(s: &Seen) -> Option<String> {
    let (stem, ext) = s.name.rsplit_once('.')?;
    (!stem.is_empty() && !ext.is_empty()).then(|| ext.to_ascii_lowercase())
}

/// A filter, which may be given once a query: `kind` tells them apart.
fn filter(r: &mut Rng, kind: u64) -> Cond {
    match kind {
        0 => {
            let e = *r.pick(&["rs", "TXT", "md", "gz", "a", "é", "Tar.gz"]);
            let want = e.to_ascii_lowercase();
            if e.contains('.') {
                let want = format!(".{want}");
                return Cond {
                    text: format!("*.{e}"),
                    test: Box::new(move |s| s.name.to_ascii_lowercase().ends_with(&want)),
                };
            }
            Cond {
                text: format!("{}{e}", r.pick(&["ext:", "*.", "EXT:."])),
                test: Box::new(move |s| ext_of(s).as_ref() == Some(&want)),
            }
        }
        1 => {
            let dirs = r.below(2) == 0;
            let words = [["file:", "files:"], ["folder:", "Folders:"]];
            Cond {
                text: r.pick(&words[usize::from(dirs)]).to_string(),
                test: Box::new(move |s| s.is_dir == dirs),
            }
        }
        2 => {
            let (a, b) = (r.below(5000), r.below(5000));
            let (lo, hi) = (a.min(b), a.max(b));
            let (text, lo, hi) = match r.below(7) {
                0 => (format!(">{a}"), a + 1, u64::MAX),
                1 => (format!(">={a}b"), a, u64::MAX),
                2 => (format!("<{}", a + 1), 0, a),
                3 => (format!("<={a}"), 0, a),
                4 => (format!("{lo}..{hi}"), lo, hi),
                5 => ("1k..2.5kb".into(), 1024, 2560),
                _ => (format!("..{a}"), 0, a),
            };
            Cond {
                text: format!("size:{text}"),
                test: Box::new(move |s| (lo..=hi).contains(&s.size)),
            }
        }
        3 => {
            // The days are those of January 1970, from the 1st.
            let (a, b) = (r.below(20) as i64, r.below(20) as i64);
            let (lo, hi) = (a.min(b), a.max(b));
            let day = |d: i64| format!("1970-01-{:02}", d + 1);
            let (text, lo, hi) = match r.below(6) {
                0 => (day(a), a, a),
                1 => (format!(">{}", day(a)), a + 1, i64::MAX),
                2 => (format!("<{}", day(a)), i64::MIN, a - 1),
                3 => (format!("{}..{}", day(lo), day(hi)), lo, hi),
                4 => (format!(">={}", day(a)), a, i64::MAX),
                _ => (format!("..{}", day(a)), i64::MIN, a),
            };
            Cond {
                text: format!("dm:{text}"),
                test: Box::new(move |s| (lo..=hi).contains(&(s.modified / 86_400))),
            }
        }
        _ => {
            let t = *r.pick(&FileType::ALL);
            Cond {
                text: format!("{}{}", r.pick(&["type:", "tp:"]), t.word()),
                test: Box::new(move |s| {
                    let ext = ext_of(s).unwrap_or_default();
                    FileType::of(s.is_dir, ext.as_bytes()) == t
                }),
            }
        }
    }
}

/// A condition on the folders above.
fn of_folders(r: &mut Rng, f: Folding, all: &[Seen], in_given: &mut bool) -> Cond {
    let words: Vec<String> = (0..1 + r.below(2)).map(|_| word(r)).collect();
    let want: Vec<String> = words.iter().map(|w| folded(w, f)).collect();
    match r.below(4) {
        0 if !*in_given => {
            *in_given = true;
            let dirs: Vec<&Seen> = all.iter().filter(|s| s.is_dir).collect();
            let of = r.pick(&dirs);
            if r.below(2) == 0 {
                let path = of.path.clone();
                return Cond {
                    text: format!("in:\"{}\"", path.display()),
                    test: Box::new(move |s| s.path != path && s.path.starts_with(&path)),
                };
            }
            // Its name, and perhaps that of the folder above it.
            let mut names: Vec<String> = of.above.last().into_iter().cloned().collect();
            names.push(of.name.clone());
            if names.len() > 1 && r.below(2) == 0 {
                names.remove(0);
            }
            let want: Vec<String> = names.iter().map(|n| folded(n, f)).collect();
            Cond {
                text: format!("in:\"{}\"", names.join("/")),
                test: Box::new(move |s| {
                    let above: Vec<String> = s.above.iter().map(|n| folded(n, f)).collect();
                    above.windows(want.len()).any(|w| w == want)
                }),
            }
        }
        1 => pattern(r, f, true),
        _ => {
            let last = if r.below(2) == 0 {
                word(r)
            } else {
                String::new()
            };
            let name = folded(&last, f);
            Cond {
                text: format!("\"{}/{last}\"", words.join("/")),
                test: Box::new(move |s| {
                    // Each word in the first folder that has it after the last one's.
                    let mut want = want.iter().peekable();
                    for n in &s.above {
                        want.next_if(|w| folded(n, f).contains(w.as_str()));
                    }
                    want.peek().is_none() && folded(&s.name, f).contains(&name)
                }),
            }
        }
    }
}

/// A whole query. `folders`: with conditions that the tiny profile refuses.
fn query(r: &mut Rng, all: &[Seen], folders: bool) -> Cond {
    let f = Folding {
        bare: r.below(3) > 0,
    };
    let mut conds = Vec::new();
    for _ in 0..r.below(3) {
        conds.push(of_name(r, f, 0));
    }
    let mut kinds: Vec<u64> = (0..5).collect();
    for _ in 0..r.below(3) {
        let at = r.below(kinds.len() as u64) as usize;
        let kind = kinds.swap_remove(at);
        conds.push(filter(r, kind));
    }
    let mut in_given = false;
    for _ in 0..if folders { r.below(3) } else { 0 } {
        conds.push(of_folders(r, f, all, &mut in_given));
    }
    for i in (1..conds.len()).rev() {
        conds.swap(i, r.below(i as u64 + 1) as usize);
    }
    let accents = if f.bare { "noaccents:" } else { "accents:" };
    let words = std::iter::once(accents).chain(conds.iter().map(|c| &*c.text));
    Cond {
        text: words.collect::<Vec<_>>().join(" "),
        test: Box::new(move |s| conds.iter().all(|c| (c.test)(s))),
    }
}

/// What `engine` finds for `q` is what `q` means, in every order and window.
fn check(engine: &Engine, all: &[Seen], q: &Cond, r: &mut Rng) -> usize {
    let text = &q.text;
    let want: BTreeSet<&Path> = all
        .iter()
        .filter(|s| (q.test)(s))
        .map(|s| s.path.as_path())
        .collect();
    let sort = Sort {
        by: *r.pick(&[
            SortBy::Name,
            SortBy::Path,
            SortBy::Size,
            SortBy::Modified,
            SortBy::Type,
            SortBy::Extension,
        ]),
        descending: r.below(2) == 0,
    };
    let h = engine
        .search(text, sort)
        .unwrap_or_else(|e| panic!("{text:?}: {e}"));
    assert_eq!(h.refused(), None, "{text:?}");
    let rows = h.rows(0, 1 << 20);
    let got: BTreeSet<&Path> = rows.iter().map(|r| r.path.as_path()).collect();
    let more: Vec<_> = got.difference(&want).collect();
    let less: Vec<_> = want.difference(&got).collect();
    assert!(
        more.is_empty() && less.is_empty(),
        "{text:?} {sort:?}\nfinds {more:?}\nmisses {less:?}\n{:?}",
        h.query()
    );
    assert_eq!(rows.len(), want.len(), "each once: {text:?}");
    assert_eq!(h.count(), want.len() as u64, "count of {text:?}");
    let at = r.below(rows.len() as u64 + 2) as usize;
    let window = h.rows(at, 5);
    let end = rows.len().min(at + 5);
    assert_eq!(
        window,
        rows[at.min(end)..end],
        "at {at} of {text:?} {sort:?}"
    );
    let mut tabs: HashMap<FileType, u64> = Default::default();
    if h.query().file_type.is_none() {
        for r in &rows {
            *tabs
                .entry(FileType::of(r.is_dir, r.ext.as_bytes()))
                .or_default() += 1;
        }
        let counts = h.type_counts();
        for t in FileType::ALL {
            let n = tabs.get(&t).copied().unwrap_or(0);
            assert_eq!(counts.get(t), n, "{t:?} of {text:?}");
        }
    }
    want.len()
}

fn agrees(seed: u64) {
    let mut r = Rng(seed);
    let (mut found, mut asked) = (0, 0);
    for _ in 0..testkit::scaled(20) {
        let es = tree(&mut r, Path::new("/r"), 200);
        let all = seen(&es);
        let engine = engine_of(&es);
        for _ in 0..200 {
            let q = query(&mut r, &all, true);
            found += usize::from(check(&engine, &all, &q, &mut r) > 0);
            asked += 1;
        }
    }
    assert!(found > asked / 10, "{found} of {asked} found something");
}

#[test]
fn a_query_finds_what_it_means_1() {
    agrees(1);
}

#[test]
fn a_query_finds_what_it_means_2() {
    agrees(2);
}

/// The tiny profile's file, and an index walked from a disk, find the same: a tree of files with
/// these names, sizes and times. The tiny profile refuses what names folders. Other systems' disks
/// may take two names that differ in case or accents for one.
#[cfg(target_os = "linux")]
#[test]
fn a_query_finds_what_it_means_in_a_folder_walked_and_in_the_tiny_file() {
    let mut r = Rng(3);
    for _ in 0..testkit::scaled(4) {
        let base = testkit::TempDir::new();
        let root = std::fs::canonicalize(&base).unwrap().join("root");
        let es = tree(&mut r, &root, 300);
        let mut all = seen(&es);
        for s in &all {
            match s.is_dir {
                true => std::fs::create_dir_all(&s.path).unwrap(),
                false => std::fs::File::create(&s.path)
                    .and_then(|f| f.set_len(s.size))
                    .unwrap(),
            }
        }
        // Times last: making a file moves its folder's.
        for s in &mut all {
            match s.path.starts_with(&root) {
                true => std::fs::File::open(&s.path)
                    .and_then(|f| {
                        let day = Duration::from_secs(s.modified as u64);
                        f.set_modified(std::time::UNIX_EPOCH + day)
                    })
                    .unwrap(),
                false => s.modified = std::fs::metadata(&s.path).unwrap().mtime(),
            }
        }
        for profile in [Profile::Full, Profile::Tiny] {
            let e = Engine::saved(vec![root.clone()], base.join(format!("{profile:?}")));
            e.set_memory_settings(MemorySettings {
                limit: MemoryLimit::Auto,
                profile,
            })
            .unwrap();
            e.index_now();
            if profile == Profile::Tiny {
                wait_tiny(&e);
            }
            for _ in 0..150 {
                let q = query(&mut r, &all, profile != Profile::Tiny);
                check(&e, &all, &q, &mut r);
            }
            e.shutdown();
        }
    }
}
