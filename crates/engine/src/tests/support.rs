//! What the tests share: generated trees with a reference search, folders to index, and waiting
//! for an engine to get somewhere.

use crate::apps::contains;
use crate::*;
use index_core::{Attrs, Base, BuildOptions, EntryInput, NO_PARENT};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};

pub(crate) struct Gen(pub(crate) u64);
impl Gen {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    pub(crate) fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

pub(crate) struct E {
    pub(crate) parent: u32,
    pub(crate) name: Vec<u8>,
    pub(crate) is_dir: bool,
    pub(crate) size: u64,
    pub(crate) modified: i64,
}

/// The stored names of `/r` (`C:`, `r` on Windows, where `/r` is on the current drive)
/// followed by `below`: a folder of `tree`'s, for `Writer::resolve`.
pub(crate) fn under_r(below: &[&[u8]]) -> Vec<Vec<u8>> {
    let mut c = components(Path::new("/r"));
    c.extend(below.iter().map(|b| b.to_vec()));
    c
}

/// A tree under `/r` (`C:\r` on Windows, or whichever drive the tests run on): random names
/// over a tiny alphabet so words collide often.
pub(crate) fn tree(seed: u64, n: usize) -> Vec<E> {
    let mut g = Gen(seed | 1);
    let mut es: Vec<E> = Vec::new();
    for c in components(Path::new("/r")) {
        es.push(E {
            parent: es.len().checked_sub(1).map_or(NO_PARENT, |p| p as u32),
            name: c,
            is_dir: true,
            size: 0,
            modified: 0,
        });
    }
    let mut dirs = vec![es.len() as u32 - 1];
    let mut taken: BTreeSet<(u32, Vec<u8>)> = BTreeSet::new();
    let exts = ["", ".rs", ".TXT", ".md", ".Png", ".Exe"];
    while es.len() < n {
        let parent = dirs[g.below(dirs.len() as u64) as usize];
        let len = 1 + g.below(6) as usize;
        let mut name: Vec<u8> = (0..len).map(|_| b"abAB c"[g.below(6) as usize]).collect();
        let is_dir = g.below(4) == 0;
        if !is_dir {
            name.extend_from_slice(exts[g.below(6) as usize].as_bytes());
        }
        if name.iter().all(|&b| b == b' ') || !taken.insert((parent, name.clone())) {
            continue;
        }
        if is_dir {
            dirs.push(es.len() as u32);
        }
        es.push(E {
            parent,
            name,
            is_dir,
            size: if is_dir { 0 } else { g.below(5000) },
            modified: g.below(1000) as i64,
        });
    }
    es
}

pub(crate) fn engine_of(es: &[E]) -> Engine {
    let engine = Engine::new(vec![PathBuf::from("/r")]);
    drop(engine.install(base_of(es)));
    engine
}

/// The index of `es`, in small segments and blocks.
pub(crate) fn base_of(es: &[E]) -> Base {
    base_with(es, &vec![Attrs::default(); es.len()], AttrSet::EMPTY)
}

/// `base_of`, keeping `attrs` of `extra`, one for each of `es`.
pub(crate) fn base_with(es: &[E], extra: &[Attrs], attrs: AttrSet) -> Base {
    let inputs: Vec<EntryInput<'_>> = es
        .iter()
        .map(|e| EntryInput {
            parent: e.parent,
            name: &e.name,
            is_dir: e.is_dir,
            size: e.size,
            modified: e.modified,
        })
        .collect();
    let mut opt = BuildOptions::default();
    opt.segment_rows = 16;
    opt.block_rows = 4;
    opt.attrs = attrs;
    Base::build_attrs(&inputs, extra, &opt).unwrap()
}

/// What an index keeps with no attribute turned on in the settings.
pub(crate) fn always() -> AttrSet {
    ingest::Attributes::NONE.set()
}

/// What an index keeps with the default settings.
pub(crate) fn by_default() -> AttrSet {
    ingest::Attributes::default().set()
}

/// Turn every attribute off in the settings of `e`, which has not indexed yet.
pub(crate) fn turn_attributes_off(e: &Engine) {
    let mut s = e.settings();
    s.attributes = ingest::Attributes::NONE;
    e.set_settings(s).unwrap();
}

/// Every optional attribute.
pub(crate) fn all_attrs() -> AttrSet {
    AttrSet::CREATED
        .union(AttrSet::ACCESSED)
        .union(AttrSet::OWNER)
        .union(AttrSet::FLAGS)
}

/// The optional values `engine_kept` gives entry `i`: every few an unknown time.
pub(crate) fn extra_of(i: usize) -> Attrs {
    let i = i as i64;
    let mut flags = 0;
    if i % 3 == 0 {
        flags |= Attrs::HIDDEN;
    }
    if i % 4 == 0 {
        flags |= Attrs::READONLY;
    }
    Attrs {
        created: if i % 7 == 0 {
            Attrs::UNKNOWN_TIME
        } else {
            1_000 + i
        },
        accessed: 2_000 + i,
        owner: (i % 2) as u32,
        flags,
    }
}

/// As `engine_of`, with an index keeping `attrs`, each entry's values from `extra_of`.
pub(crate) fn engine_kept(es: &[E], attrs: AttrSet) -> Engine {
    let inputs: Vec<EntryInput<'_>> = es
        .iter()
        .map(|e| EntryInput {
            parent: e.parent,
            name: &e.name,
            is_dir: e.is_dir,
            size: e.size,
            modified: e.modified,
        })
        .collect();
    let extra: Vec<Attrs> = (0..es.len()).map(extra_of).collect();
    let mut opt = BuildOptions::default();
    opt.segment_rows = 16;
    opt.block_rows = 4;
    opt.attrs = attrs;
    let engine = Engine::new(vec![PathBuf::from("/r")]);
    drop(engine.install(Base::build_attrs(&inputs, &extra, &opt).unwrap()));
    engine
}

pub(crate) fn path_in(es: &[E], i: usize) -> PathBuf {
    let mut comps = Vec::new();
    let mut at = i as u32;
    while at != NO_PARENT {
        comps.push(es[at as usize].name.as_slice());
        at = es[at as usize].parent;
    }
    comps.reverse();
    path_of(&comps)
}

/// The reference: test every entry against the query, one by one.
pub(crate) fn naive(es: &[E], q: &Query) -> BTreeSet<PathBuf> {
    // The folder as the engine resolves it: `/r` is `C:\\r` on Windows.
    let scope = q.scope.as_ref().map(|s| {
        let c = components(s);
        path_of(&c.iter().map(|v| v.as_slice()).collect::<Vec<_>>())
    });
    let scope = scope.as_ref();
    (0..es.len())
        .filter(|&i| {
            let e = &es[i];
            let name = e.name.to_ascii_lowercase();
            let path = || path_in(es, i);
            q.terms.iter().all(|t| contains(&name, t))
                && !q.excluded.iter().any(|t| contains(&name, t))
                && q.ext.as_ref().is_none_or(|x| {
                    !e.is_dir
                        && index_core::extension_of(&e.name).map(|y| y.to_ascii_lowercase())
                            == Some(x.clone())
                })
                && match q.kind {
                    KindFilter::Any => true,
                    KindFilter::Files => !e.is_dir,
                    KindFilter::Folders => e.is_dir,
                }
                && q.size.is_none_or(|(lo, hi)| (lo..=hi).contains(&e.size))
                && q.modified
                    .is_none_or(|(lo, hi)| (lo..=hi).contains(&e.modified))
                && match &q.scope_names {
                    Some(names) => beneath_names(es, i, names),
                    None => scope.is_none_or(|s| {
                        let path = path();
                        path.starts_with(s) && path != *s
                    }),
                }
                && q.file_type.is_none_or(|t| match t {
                    FileType::Apps => {
                        !e.is_dir
                            && index_core::extension_of(&e.name).is_some_and(|x| {
                                apps::APP_EXTS.contains(&x.to_ascii_lowercase().as_slice())
                            })
                    }
                    t => type_of(e.is_dir, &e.name) == t,
                })
                && q.chains.iter().all(|c| beneath_chain(es, i, c))
                && q.patterns.iter().all(|p| {
                    if !p.path {
                        return naive_pattern(p, &e.name);
                    }
                    // On Windows `\` and `/` both separate, in the path and the pattern.
                    let path = path();
                    let full = path.as_os_str().as_encoded_bytes();
                    if !cfg!(windows) {
                        return naive_pattern(p, full);
                    }
                    let full: Vec<u8> = full
                        .iter()
                        .map(|&b| if b == b'\\' { b'/' } else { b })
                        .collect();
                    let mut p = p.clone();
                    p.text = if p.form == crate::PatternForm::Regex {
                        p.text.replace("\\\\", "/").replace("[/]", "/")
                    } else {
                        p.text.replace('\\', "/")
                    };
                    naive_pattern(&p, &full)
                })
                && q.any_of.iter().all(|x| naive_expr(x, &e.name))
        })
        .map(|i| path_in(es, i))
        .collect()
}

/// Whether `name` passes the condition `x`, ASCII alone.
fn naive_expr(x: &crate::NameExpr, name: &[u8]) -> bool {
    use crate::NameExpr;
    match x {
        NameExpr::Word(w) => contains(&name.to_ascii_lowercase(), w),
        NameExpr::Pattern(p) => naive_pattern(p, name),
        NameExpr::Not(x) => !naive_expr(x, name),
        NameExpr::All(xs) => xs.iter().all(|x| naive_expr(x, name)),
        NameExpr::Any(xs) => xs.iter().any(|x| naive_expr(x, name)),
    }
}

/// Whether `name` passes the pattern `p`, ASCII alone: the reference names are ASCII.
fn naive_pattern(p: &crate::NamePattern, name: &[u8]) -> bool {
    use crate::PatternForm;
    let low = |s: &[u8]| s.to_ascii_lowercase();
    let (name, text) = if p.case {
        (name.to_vec(), p.text.as_bytes().to_vec())
    } else {
        (low(name), low(p.text.as_bytes()))
    };
    fn glob(n: &[u8], g: &[u8]) -> bool {
        match g.split_first() {
            None => n.is_empty(),
            Some((b'*', rest)) => (0..=n.len()).any(|i| glob(&n[i..], rest)),
            Some((b'?', rest)) => !n.is_empty() && glob(&n[1..], rest),
            Some((c, rest)) => n.first() == Some(c) && glob(&n[1..], rest),
        }
    }
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let found = match p.form {
        PatternForm::Wildcards => glob(&name, &text),
        PatternForm::Text => (0..=name.len().saturating_sub(text.len())).any(|i| {
            let j = i + text.len();
            name.len() >= j
                && name[i..j] == text[..]
                && (!p.start || i == 0)
                && (!p.end || j == name.len())
                && (!p.whole_word
                    || ((i == 0 || !word(name[i - 1])) && (j == name.len() || !word(name[j]))))
        }),
        PatternForm::Regex => {
            assert!(!(p.whole_word || p.start || p.end), "not in the reference");
            // Compiled once a pattern, not once an entry.
            thread_local! {
                static COMPILED: RefCell<HashMap<String, regex_automata::meta::Regex>> =
                    RefCell::default();
            }
            COMPILED.with_borrow_mut(|c| {
                c.entry(p.text.clone())
                    .or_insert_with(|| regex_automata::meta::Regex::new(&p.text).unwrap())
                    .is_match(name.as_slice())
            })
        }
    };
    found != p.not
}

/// Whether entry `i` lies beneath folders whose names contain the words of `chain`, in order
/// down its path, placed in every way the path allows.
fn beneath_chain(es: &[E], i: usize, chain: &[Vec<u8>]) -> bool {
    let mut above = Vec::new();
    let mut at = es[i].parent;
    while at != NO_PARENT {
        above.push(es[at as usize].name.to_ascii_lowercase());
        at = es[at as usize].parent;
    }
    above.reverse();
    fn placed(above: &[Vec<u8>], words: &[Vec<u8>]) -> bool {
        match words.split_first() {
            None => true,
            Some((w, rest)) => {
                (0..above.len()).any(|i| contains(&above[i], w) && placed(&above[i + 1..], rest))
            }
        }
    }
    placed(&above, chain)
}

/// Whether entry `i` lies beneath folders named `names` exactly (case ignored), each the
/// parent of the next.
fn beneath_names(es: &[E], i: usize, names: &[Vec<u8>]) -> bool {
    let mut above = Vec::new();
    let mut at = es[i].parent;
    while at != NO_PARENT {
        above.push(es[at as usize].name.to_ascii_lowercase());
        at = es[at as usize].parent;
    }
    above.reverse();
    !names.is_empty() && above.windows(names.len()).any(|w| w == names)
}

/// Run `f` on its own thread; `None` if it has not returned after `secs`. A call that hangs
/// fails the test instead of hanging it.
pub(crate) fn within<T: Send + 'static>(
    secs: u64,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(Duration::from_secs(secs)).ok()
}

/// A tree of `folders` folders with `files` files each under `root`.
pub(crate) fn fill(root: &Path, folders: usize, files: usize, tag: &str) {
    for d in 0..folders {
        let dir = root.join(format!("d{d}"));
        std::fs::create_dir_all(&dir).unwrap();
        for f in 0..files {
            std::fs::write(dir.join(format!("{tag}-{d}-{f}.txt")), b"x").unwrap();
        }
    }
}

/// A base holding only the folder `r`.
pub(crate) fn bare_base() -> Base {
    let inputs = [EntryInput {
        parent: NO_PARENT,
        name: b"r",
        is_dir: true,
        size: 0,
        modified: 0,
    }];
    Base::build(&inputs, &BuildOptions::default()).unwrap()
}

/// Wait until `cond` holds, which `what` says in words. Looks again on each change of the engine
/// and every 5 ms, as not all a test waits for is told as a change.
pub(crate) fn wait_until(e: &Engine, what: &str, mut cond: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(30);
    loop {
        let seen = e.generation();
        if cond() {
            return;
        }
        let (status, tiny) = (e.status(), e.tiny_problem());
        assert!(Instant::now() < end, "not yet: {what}. {status:?} {tiny:?}");
        e.wait_change(seen, Duration::from_millis(5));
    }
}

/// Wait until the engine searches the tiny profile's file.
pub(crate) fn wait_tiny(e: &Engine) {
    wait_until(e, "the tiny file is searched", || e.uses_tiny());
}

/// Wait until `e`'s status is one `done` accepts, and return it.
pub(crate) fn wait_status(e: &Engine, done: impl Fn(&Status) -> bool) -> Status {
    let mut s = e.status();
    wait_until(e, "the status waited for", || {
        s = e.status();
        done(&s)
    });
    s
}

/// What `settings_problem` says, in the engine's words.
pub(crate) fn settings_error(e: &Engine) -> Option<String> {
    e.settings_problem().map(|p| p.to_string())
}

/// Wait until `q` finds `want` rows in `e`, whatever the status.
pub(crate) fn finds(e: &Engine, q: &str, want: u64) {
    wait_until(e, &format!("{q} finds {want}"), || {
        e.search(q, Sort::default()).unwrap().count() == want
    });
}

/// Wait until `e` is ready and `q` finds `want` rows.
pub(crate) fn ready_with(e: &Engine, q: &str, want: u64) {
    wait_until(e, &format!("ready, and {q} finds {want}"), || {
        e.search(q, Sort::default()).unwrap().count() == want
            && matches!(e.status(), Status::Ready { .. })
    });
}

/// An engine over `root` saved in `store` under `profile`, whose drive has `free` bytes free.
pub(crate) fn on_a_drive_with(free: u64, root: &Path, store: &Path, profile: Profile) -> Engine {
    let e = Engine::saved(vec![root.to_path_buf()], store.to_path_buf());
    e.set_memory_settings(MemorySettings {
        limit: MemoryLimit::Auto,
        profile,
    })
    .unwrap();
    e.pretend_free_space(Some(Arc::new(move |_: &Path| Some(free))));
    e
}

pub(crate) fn unsaved_of(e: &Engine) -> Option<String> {
    match e.status() {
        Status::Ready { unsaved, .. } => unsaved,
        s => panic!("{s:?}"),
    }
}

/// What is left in `store` of an index or of writing one.
pub(crate) fn index_files(store: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(store)
        .into_iter()
        .flatten()
        .map(|f| f.unwrap().file_name().into_string().unwrap())
        .filter(|f| f != "lock" && !f.ends_with(".conf"))
        .collect();
    v.sort();
    v
}

/// The groups a merging search should give, from a search that does not merge: each folder
/// alone, each file with the earlier files of its name, case aside, and size.
pub(crate) fn copies_by_hand(rows: &[Row]) -> Vec<Vec<PathBuf>> {
    let mut groups: Vec<Vec<PathBuf>> = Vec::new();
    let mut first: std::collections::HashMap<(String, u64), usize> = Default::default();
    for r in rows {
        let g = if r.is_dir {
            groups.len()
        } else {
            *first
                .entry((r.name.to_ascii_lowercase(), r.size))
                .or_insert(groups.len())
        };
        if g == groups.len() {
            groups.push(Vec::new());
        }
        groups[g].push(r.path.clone());
    }
    groups
}

/// A tree where files of one name often have one size too.
pub(crate) fn tree_with_copies(seed: u64) -> Vec<E> {
    let mut es = tree(seed, 600);
    for e in &mut es {
        if !e.is_dir {
            e.size %= 3;
        }
    }
    es
}

fn type_of(is_dir: bool, name: &[u8]) -> FileType {
    let ext = if is_dir {
        Vec::new()
    } else {
        index_core::extension_of(name)
            .map(|x| x.to_ascii_lowercase())
            .unwrap_or_default()
    };
    FileType::of(is_dir, &ext)
}
