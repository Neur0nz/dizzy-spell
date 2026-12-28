//! Usage history and the ranking it feeds: what the person opened, revealed, copied or
//! jumped to, what they typed when they picked it, and their own pins. The design and the
//! measurements behind its numbers are in `docs/design/usage-ranking.md`.
//!
//! Everything is computed from the events in the history file (`log`), so a change to the
//! formula never loses history. The file is read once when it is attached and then only what
//! was appended since, by this process or another; the tables here are rebuilt from the events
//! when the file is rewritten.
//!
//! Scores decay without any periodic job: each item keeps `v = t + ln(score) / λ`, the time at
//! which its score would be 1 (Firefox's form). The score at `now` is `exp(λ (v − now))`, and a
//! use of weight `w` at `t` sets `v ← t + ln(exp(λ (v − t)) + w) / λ`.

pub(crate) mod jump;
pub(crate) mod log;
pub(crate) mod rank;
pub(crate) mod replay;

use self::log::{Event, Fresh, Kind, Log};
use index_core::{contains_folded, fold_name, Fold};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};

/// Days for the short-term score to halve. Replay on personas fitted to real usage favoured a
/// short memory: 1 day 3.9 keystrokes an open, 3 days 4.1, 14 days 4.9 (design doc).
pub const SHORT_HALF_LIFE_DAYS: f64 = 1.0;
/// Days for the long-term score to halve: it keeps the monthly and yearly files findable.
pub const LONG_HALF_LIFE_DAYS: f64 = 180.0;

const DAY: f64 = 86_400.0;
const HOUR: f64 = 3_600.0;

/// How a use was made, and so how much it counts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Use {
    /// Opened with its app.
    Open,
    /// Shown in its folder.
    Reveal,
    /// Its path copied.
    Copy,
    /// Changed into from a shell (`dizzy add`, from the shell hook).
    Jump,
}

impl Use {
    fn kind(self) -> Kind {
        match self {
            Use::Open => Kind::Open,
            Use::Reveal => Kind::Reveal,
            Use::Copy => Kind::Copy,
            Use::Jump => Kind::Jump,
        }
    }
}

/// How much an event counts as a use; zero for the events that are choices, not uses.
fn weight(k: Kind) -> f64 {
    match k {
        Kind::Open | Kind::Jump => 1.0,
        Kind::Reveal | Kind::Copy => 0.5,
        Kind::Seed(w) => w as f64,
        _ => 0.0,
    }
}

/// The weights of the ranking's features: tuned by replay on personas fitted to real usage,
/// except `long`, `start` and `generated`, which that replay cannot see
/// (`docs/design/usage-ranking.md`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Weights {
    /// The name without its extension equals the first word typed.
    pub equal: f64,
    /// The name starts with it.
    pub start: f64,
    /// A word inside the name starts with it.
    pub word: f64,
    /// ln(1 + short-term score).
    pub short: f64,
    /// ln(1 + long-term score).
    pub long: f64,
    /// Picked before for text that starts with what is typed now.
    pub typed: f64,
    /// Opened right after the item opened last, before.
    pub follows: f64,
    /// Modified in the last week, by anyone: 1 / (1 + age / 6 h).
    pub fresh: f64,
    /// ln(1 + the short-term score of its folder).
    pub folder: f64,
    /// Per folder level of its path.
    pub depth: f64,
    /// Inside a folder that tools fill (dependencies, caches).
    pub generated: f64,
}

pub(crate) const WEIGHTS: Weights = Weights {
    equal: 1.6,
    start: 0.6,
    word: 0.8,
    short: 1.1,
    long: 0.4,
    typed: 3.0,
    follows: 2.0,
    fresh: 3.8,
    folder: 1.3,
    depth: -0.04,
    generated: -1.0,
};

/// Folders that tools fill: an entry under one is lowered.
const GENERATED: &[&[u8]] = &[
    b"node_modules",
    b".git",
    b"__pycache__",
    b".cache",
    b".venv",
    b"site-packages",
    b".tox",
    b".gradle",
    b".npm",
    b".nuget",
];

/// What a time-decayed value is with nothing in it.
const NONE: f64 = f64::NEG_INFINITY;

fn add(v: &mut f64, lam: f64, t: f64, w: f64) {
    let cur = if v.is_finite() {
        (lam * (*v - t)).exp()
    } else {
        0.0
    };
    *v = t + (cur + w).ln() / lam;
}

fn value(v: f64, lam: f64, now: f64) -> f64 {
    if v.is_finite() {
        (lam * (v - now)).exp()
    } else {
        0.0
    }
}

fn lambda(days: f64) -> f64 {
    std::f64::consts::LN_2 / (days * DAY)
}

/// One path the history knows.
#[derive(Clone, Debug)]
pub(crate) struct Item {
    pub path: Vec<u8>,
    /// Where the last component starts in `path`.
    name_at: usize,
    short: f64,
    long: f64,
    pub uses: u32,
    /// Unix seconds of the last use; 0 for none.
    pub last: i64,
    /// Unix seconds it was last opened from the window or the terminal's list; 0 for never.
    pub opened: i64,
    pub home: bool,
    pub lowered: bool,
}

impl Item {
    pub fn name(&self) -> &[u8] {
        &self.path[self.name_at..]
    }

    pub(crate) fn parent(&self) -> &[u8] {
        rank::parent_bytes(&self.path)
    }

    pub fn used(&self) -> bool {
        self.short.is_finite()
    }
}

/// Whether a byte of a path separates its components: `/`, and on Windows `\\` too. On
/// other systems a backslash is part of a name.
pub(crate) fn is_sep(b: u8) -> bool {
    b == b'/' || (cfg!(windows) && b == b'\\')
}

/// Where the last component of a path starts.
fn name_start(path: &[u8]) -> usize {
    let trimmed = path.len() - path.iter().rev().take_while(|&&b| is_sep(b)).count();
    path[..trimmed]
        .iter()
        .rposition(|&b| is_sep(b))
        .map_or(0, |i| i + 1)
}

/// The tables computed from the events.
#[derive(Default)]
pub(crate) struct Model {
    ids: HashMap<Vec<u8>, u32>,
    pub items: Vec<Item>,
    /// A folder's short-term score from the uses of what is in it, by the folder's path.
    folders: HashMap<Vec<u8>, f64>,
    /// Text typed (folded) to the items picked for it, with a count that grows by
    /// `0.9 c + 1` a pick (Firefox's adaptive history).
    typed: HashMap<String, Vec<(u32, f64)>>,
    /// What was opened next after an item, within ten minutes, and how often.
    next: HashMap<u32, Vec<(u32, f64)>>,
    /// The item used last and when.
    last: Option<(u32, i64)>,
    /// Pins: typed text (folded) to the item always first for it.
    pins: HashMap<String, u32>,
    /// Items pinned to the first view, in the order pinned.
    pub home: Vec<u32>,
    ls: f64,
    ll: f64,
}

/// The form typed text is kept and compared in: the words of a query, folded as `Fold::Bare`
/// folds them (case and accents ignored), joined by one space.
pub(crate) fn typed_key(words: &[Vec<u8>]) -> String {
    let parts: Vec<String> = words
        .iter()
        .map(|w| String::from_utf8_lossy(&fold_name(w, Fold::Bare)).into_owned())
        .filter(|w| !w.is_empty())
        .collect();
    parts.join(" ")
}

/// The typed key of a raw search text: its words, without its filters. Pins for a text are
/// kept under this key, so `UsedItem::pins` holds keys of this form.
pub fn key_of_text(text: &str) -> String {
    match crate::query::parse(text, 0) {
        Ok(q) => typed_key(&q.terms),
        Err(_) => String::new(),
    }
}

impl Model {
    fn new() -> Model {
        Model {
            ls: lambda(SHORT_HALF_LIFE_DAYS),
            ll: lambda(LONG_HALF_LIFE_DAYS),
            ..Model::default()
        }
    }

    fn id(&mut self, path: &[u8]) -> u32 {
        if let Some(&id) = self.ids.get(path) {
            return id;
        }
        let id = self.items.len() as u32;
        self.items.push(Item {
            path: path.to_vec(),
            name_at: name_start(path),
            short: NONE,
            long: NONE,
            uses: 0,
            last: 0,
            opened: 0,
            home: false,
            lowered: false,
        });
        self.ids.insert(path.to_vec(), id);
        id
    }

    pub fn id_of(&self, path: &[u8]) -> Option<u32> {
        self.ids.get(path).copied()
    }

    pub fn get(&self, path: &[u8]) -> Option<&Item> {
        self.ids.get(path).map(|&id| &self.items[id as usize])
    }

    fn apply(&mut self, e: &Event) {
        let id = self.id(&e.path);
        let t = e.at as f64;
        match e.kind {
            Kind::Pin => {
                let key = key_of_text(&e.text);
                if !key.is_empty() {
                    self.pins.insert(key, id);
                }
            }
            Kind::Unpin => {
                let key = key_of_text(&e.text);
                if self.pins.get(&key) == Some(&id) {
                    self.pins.remove(&key);
                }
            }
            Kind::Home => {
                if !self.items[id as usize].home {
                    self.items[id as usize].home = true;
                    self.home.push(id);
                }
            }
            Kind::Unhome => {
                self.items[id as usize].home = false;
                self.home.retain(|&h| h != id);
            }
            Kind::Lower => self.items[id as usize].lowered = true,
            Kind::Unlower => self.items[id as usize].lowered = false,
            k => {
                let w = weight(k);
                let (ls, ll) = (self.ls, self.ll);
                let it = &mut self.items[id as usize];
                add(&mut it.short, ls, t, w);
                add(&mut it.long, ll, t, w);
                if !matches!(k, Kind::Seed(_)) {
                    it.uses += 1;
                }
                it.last = it.last.max(e.at);
                if matches!(k, Kind::Open) {
                    it.opened = it.opened.max(e.at);
                }
                let parent = it.parent().to_vec();
                if !parent.is_empty() {
                    add(self.folders.entry(parent).or_insert(NONE), ls, t, 0.5 * w);
                }
                if matches!(k, Kind::Seed(_)) {
                    return;
                }
                let key = key_of_text(&e.text);
                if !key.is_empty() {
                    let picks = self.typed.entry(key).or_default();
                    match picks.iter_mut().find(|(i, _)| *i == id) {
                        Some((_, c)) => *c = 0.9 * *c + 1.0,
                        None => picks.push((id, 1.0)),
                    }
                }
                if let Some((prev, at)) = self.last {
                    if prev != id && (0..=600).contains(&(e.at - at)) {
                        let n = self.next.entry(prev).or_default();
                        match n.iter_mut().find(|(i, _)| *i == id) {
                            Some((_, c)) => *c += 1.0,
                            None => n.push((id, 1.0)),
                        }
                    }
                }
                if self.last.is_none_or(|(_, at)| e.at >= at) {
                    self.last = Some((id, e.at));
                }
            }
        }
    }

    pub fn short(&self, it: &Item, now: f64) -> f64 {
        value(it.short, self.ls, now)
    }

    pub fn long(&self, it: &Item, now: f64) -> f64 {
        value(it.long, self.ll, now)
    }

    /// Usage features of an item, everything but what needs the text typed (`typed`), the
    /// last use (`follows`) or its entry (`fresh`).
    pub fn features(&self, it: &Item, now: f64, first: &[u8], fold: Fold) -> Features {
        let (equal, start, word) = match_features(it.name(), first, fold);
        let comps = components_of(&it.path);
        Features {
            equal,
            start,
            word,
            short: self.short(it, now).ln_1p(),
            long: self.long(it, now).ln_1p(),
            folder: self.folder_score(rank::parent_bytes(&it.path), now).ln_1p(),
            depth: comps.len() as f64,
            generated: generated(&comps) as u8 as f64,
            ..Features::default()
        }
    }

    /// The short-term score of a folder from what was used in it.
    /// Every folder something was used in, with its decayed score's stored form.
    pub fn folders(&self) -> impl Iterator<Item = (&Vec<u8>, &f64)> {
        self.folders.iter()
    }

    pub fn folder_score(&self, folder: &[u8], now: f64) -> f64 {
        self.folders
            .get(folder)
            .map_or(0.0, |&v| value(v, self.ls, now))
    }

    /// The boost from text picks: for each stored text that starts with `key`, picks / (picks
    /// + 2), doubled for the exact text; the largest. And the picks behind it.
    pub fn typed_boost(&self, key: &str) -> HashMap<u32, (f64, f64)> {
        let mut out: HashMap<u32, (f64, f64)> = HashMap::new();
        if key.is_empty() {
            return out;
        }
        for (text, picks) in &self.typed {
            if !text.starts_with(key) {
                continue;
            }
            let exact = if text == key { 2.0 } else { 1.0 };
            for &(id, c) in picks {
                let b = c / (c + 2.0) * exact;
                let e = out.entry(id).or_insert((0.0, 0.0));
                if b > e.0 {
                    *e = (b, c);
                }
            }
        }
        out
    }

    /// The pinned item for this text: of the pins whose words `key`'s words start with
    /// (`starts_with_words`), the one with the longest text.
    pub fn pinned_for(&self, key: &str) -> Option<u32> {
        if key.is_empty() {
            return None;
        }
        self.pins
            .iter()
            .filter(|(t, _)| starts_with_words(key, t))
            .max_by_key(|(t, _)| t.len())
            .map(|(_, &id)| id)
    }

    /// The texts an item is pinned for.
    pub fn pins_of(&self, id: u32) -> Vec<String> {
        let mut v: Vec<String> = self
            .pins
            .iter()
            .filter(|(_, &i)| i == id)
            .map(|(t, _)| t.clone())
            .collect();
        v.sort();
        v
    }

    /// How much following the last-used item points at each item now.
    pub fn follows(&self, now: i64) -> HashMap<u32, f64> {
        let mut out = HashMap::new();
        if let Some((last, at)) = self.last {
            if now - at <= 1800 {
                for &(id, n) in self.next.get(&last).into_iter().flatten() {
                    out.insert(id, (n / 3.0).min(1.0));
                }
            }
        }
        out
    }
}

/// Whether the words of `key` start with the words of `pin`, both typed keys: each word of the
/// pin is the word in its place, except the last, which the word in its place need only start
/// with. Decided so that a pin keeps holding while its last word is being finished: a pin for
/// "alpi" holds for "alpine" (`pins_lowers_and_forgetting`), and one for "rep" for "reply" as
/// for "report". Earlier words must be whole: a pin for "a b" does not hold for "ab b".
fn starts_with_words(key: &str, pin: &str) -> bool {
    let mut typed = key.split(' ');
    let mut words = pin.split(' ').peekable();
    while let Some(w) = words.next() {
        let Some(t) = typed.next() else {
            return false;
        };
        let last = words.peek().is_none();
        if !(t == w || last && t.starts_with(w)) {
            return false;
        }
    }
    true
}

/// The features of one candidate, before weighting.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Features {
    pub equal: f64,
    pub start: f64,
    pub word: f64,
    pub short: f64,
    pub long: f64,
    pub typed: f64,
    pub follows: f64,
    pub fresh: f64,
    pub folder: f64,
    pub depth: f64,
    pub generated: f64,
}

impl Features {
    pub fn score(&self, w: &Weights) -> f64 {
        w.equal * self.equal
            + w.start * self.start
            + w.word * self.word
            + w.short * self.short
            + w.long * self.long
            + w.typed * self.typed
            + w.follows * self.follows
            + w.fresh * self.fresh
            + w.folder * self.folder
            + w.depth * self.depth
            + w.generated * self.generated
    }
}

/// Match-quality features of a name for the first word typed, both folded as `fold` says.
pub(crate) fn match_features(name: &[u8], first: &[u8], fold: Fold) -> (f64, f64, f64) {
    if first.is_empty() {
        return (0.0, 0.0, 0.0);
    }
    let n = fold_name(name, fold);
    let stem = match index_core::extension_of(name) {
        Some(ext) if ext.len() + 1 < name.len() => {
            fold_name(&name[..name.len() - ext.len() - 1], fold)
        }
        _ => n.clone(),
    };
    let equal = (stem == first || n == first) as u8 as f64;
    let start = n.starts_with(first) as u8 as f64;
    let word = (0..n.len())
        .filter(|&i| i == 0 || !n[i - 1].is_ascii_alphanumeric() && n[i - 1] < 0x80)
        .any(|i| n[i..].starts_with(first)) as u8 as f64;
    (equal, start, word)
}

/// The components of a path as the index stores them, from the path alone.
pub(crate) fn components_of(path: &[u8]) -> Vec<Vec<u8>> {
    ingest::plain_components(Path::new(&crate::os(path)))
}

/// Whether a path lies inside a folder that tools fill.
pub(crate) fn generated(comps: &[Vec<u8>]) -> bool {
    comps
        .iter()
        .rev()
        .skip(1)
        .any(|c| GENERATED.iter().any(|g| c.eq_ignore_ascii_case(g)))
}

/// Freshness of a modified time: 1 / (1 + age / 6 h) within a week, else 0.
pub(crate) fn freshness(modified: i64, now: i64) -> f64 {
    let age = (now - modified) as f64;
    if (0.0..7.0 * DAY).contains(&age) {
        1.0 / (1.0 + age / (6.0 * HOUR))
    } else {
        0.0
    }
}

/// The most a similar row's use adds to its match score (`similar_bonus`): four matched
/// characters' worth in `index_core::fuzzy` units, so that use reorders close matches and
/// never lifts a clearly worse one (Arke's cap).
pub(crate) const SIMILAR_BONUS_CAP: i32 = 64;

/// What use adds to a similar row's match score, in `index_core::fuzzy` units:
/// `min(64, round(24 ln(1 + short + long)))`, from the item's decayed short- and long-term
/// scores (`docs/design/usage-ranking.md`, "Similar names").
pub(crate) fn similar_bonus(m: &Model, it: &Item, now: f64) -> i32 {
    if it.lowered {
        return 0;
    }
    let used = m.short(it, now) + m.long(it, now);
    ((24.0 * used.ln_1p()).round() as i32).min(SIMILAR_BONUS_CAP)
}

/// Whether `name` holds every word and none of the excluded ones, folded as `fold` says.
pub(crate) fn name_matches(name: &[u8], words: &[Vec<u8>], not: &[Vec<u8>], fold: Fold) -> bool {
    words.iter().all(|w| contains_folded(name, w, fold))
        && !not.iter().any(|w| contains_folded(name, w, fold))
}

/// The history, and where its items were last found in the index.
#[derive(Default)]
pub(crate) struct Usage {
    pub history: History,
    pub resolver: rank::Resolver,
}

impl Default for History {
    fn default() -> History {
        History::in_memory()
    }
}

/// The history: its file, if any, the events, and the tables computed from them.
pub(crate) struct History {
    log: Option<Log>,
    events: Vec<Event>,
    pub model: Model,
    /// Why the file could not be read or written, until it can.
    pub error: Option<String>,
}

/// Uses older than this are dropped when the file is compacted: at the long half-life they
/// count for less than a sixteenth.
const KEEP_DAYS: i64 = 730;
/// Compact the file once it holds this many events.
const COMPACT_AT: usize = 200_000;
/// How many events compaction keeps at most: well under `COMPACT_AT`, so that the file is
/// rewritten once per hundred thousand events, not on every start.
const COMPACT_TO: usize = 100_000;

/// What compaction keeps of `events`, in their order: every choice (pins, homes, lowers: made
/// by hand, so few, and never out of date), and the newest uses of the last `KEEP_DAYS`, up to
/// `COMPACT_TO` events in all.
fn compacted(events: &[Event], now: i64) -> Vec<Event> {
    let is_use = |e: &Event| weight(e.kind) > 0.0;
    let choices = events.iter().filter(|e| !is_use(e)).count();
    let room = COMPACT_TO.saturating_sub(choices);
    let mut uses: Vec<usize> = (0..events.len())
        .filter(|&i| is_use(&events[i]) && now - events[i].at < KEEP_DAYS * 86_400)
        .collect();
    if uses.len() > room {
        // Newest first; of two at the same second, the one written later.
        uses.sort_by_key(|&i| std::cmp::Reverse((events[i].at, i)));
        uses.truncate(room);
    }
    let mut keep: Vec<bool> = events.iter().map(|e| !is_use(e)).collect();
    for i in uses {
        keep[i] = true;
    }
    events
        .iter()
        .zip(keep)
        .filter(|(_, k)| *k)
        .map(|(e, _)| e.clone())
        .collect()
}

impl History {
    /// A history kept in memory only.
    pub fn in_memory() -> History {
        History {
            log: None,
            events: Vec::new(),
            model: Model::new(),
            error: None,
        }
    }

    /// The history in the file at `path`; a missing file is an empty history.
    pub fn open(path: PathBuf) -> History {
        let mut h = History::in_memory();
        let mut log = Log::at(path);
        match log.read_all() {
            Ok(events) => {
                h.log = Some(log);
                h.replace(events);
                if h.events.len() >= COMPACT_AT {
                    if let Err(e) = h.compact(crate::now(), COMPACT_AT) {
                        h.error = Some(format!("the history cannot be rewritten: {e}"));
                    }
                }
            }
            Err(e) => {
                h.error = Some(format!(
                    "the history in {} cannot be read: {e}",
                    log.path().display()
                ));
                // Kept, so that a later refresh reads it once it can be.
                h.log = Some(log);
            }
        }
        h
    }

    pub fn path(&self) -> Option<&Path> {
        self.log.as_ref().map(|l| l.path())
    }

    fn replace(&mut self, mut events: Vec<Event>) {
        events.sort_by_key(|e| e.at);
        self.model = Model::new();
        for e in &events {
            self.model.apply(e);
        }
        self.events = events;
    }

    /// Take in what was appended to the file since the last look, by any process.
    pub fn refresh(&mut self) {
        if let Err(e) = self.try_refresh() {
            self.error = Some(format!("the history cannot be read: {e}"));
        }
    }

    fn try_refresh(&mut self) -> io::Result<()> {
        let Some(log) = &mut self.log else {
            return Ok(());
        };
        match log.refresh()? {
            Fresh::Same => {}
            Fresh::More(new) => self.take_in(new),
            Fresh::Replaced(all) => self.replace(all),
        }
        Ok(())
    }

    /// Apply events and keep them.
    fn take_in(&mut self, events: Vec<Event>) {
        for e in &events {
            self.model.apply(e);
        }
        self.events.extend(events);
    }

    /// Record events. With a file, they are appended to it and then read back with whatever
    /// other processes appended, so each is applied once and in the file's order, however the
    /// appends interleave. Without one, or while it cannot be written, they are kept in memory.
    pub fn push(&mut self, events: Vec<Event>) {
        let Some(log) = &mut self.log else {
            self.take_in(events);
            return;
        };
        match log.append(&events) {
            Ok(()) => {
                self.error = None;
                self.refresh();
            }
            Err(e) => {
                self.error = Some(format!(
                    "the history cannot be saved to {}: {e}",
                    log.path().display()
                ));
                self.take_in(events);
            }
        }
    }

    /// Rebuild the tables from the file, or without one from the events kept: after a panic
    /// that may have left them half updated.
    pub(crate) fn reload(&mut self) {
        if let Some(log) = &mut self.log {
            match log.read_all() {
                Ok(all) => return self.replace(all),
                Err(e) => self.error = Some(format!("the history cannot be read: {e}")),
            }
        }
        let events = std::mem::take(&mut self.events);
        self.replace(events);
    }

    /// Delete for good every event about `path` and everything under it.
    pub fn forget(&mut self, path: &[u8]) -> io::Result<usize> {
        let under = |p: &[u8]| {
            p == path
                || p.strip_prefix(path).is_some_and(|rest| {
                    rest.first().is_some_and(|&b| is_sep(b))
                        || path.last().is_some_and(|&b| is_sep(b))
                })
        };
        let mut gone = 0;
        self.rewrite(|events| {
            let kept: Vec<Event> = events.iter().filter(|e| !under(&e.path)).cloned().collect();
            gone = events.len() - kept.len();
            Some(kept)
        })?;
        Ok(gone)
    }

    /// Delete the whole history.
    pub fn clear(&mut self) -> io::Result<()> {
        self.rewrite(|_| Some(Vec::new()))
    }

    /// Drop old uses and keep at most `COMPACT_TO` events (`compacted`), if the history holds
    /// at least `from` once every append so far is read.
    fn compact(&mut self, now: i64, from: usize) -> io::Result<()> {
        self.rewrite(|events| (events.len() >= from).then(|| compacted(events, now)))
    }

    /// Replace the file with what `keep` makes of every event in it, or leave it when `keep`
    /// gives `None`. Appends from every process wait meanwhile (`Log::lock_alone`), and the
    /// events are read to the end once they do, so no append is lost to the rewrite.
    fn rewrite(&mut self, keep: impl FnOnce(&[Event]) -> Option<Vec<Event>>) -> io::Result<()> {
        let _alone = self.log.as_ref().map(Log::lock_alone).transpose()?;
        self.try_refresh()?;
        let Some(events) = keep(&self.events) else {
            return Ok(());
        };
        if let Some(log) = &mut self.log {
            log.rewrite(&events)?;
        }
        self.replace(events);
        Ok(())
    }

    /// Past searches: the texts typed when something was opened, revealed or copied, with
    /// runs of whitespace made one space, best first. Texts that differ only in case count as
    /// one, written as last typed. A text scores as a use does (both half-lives, weighted as
    /// the use was), so what was searched often and lately comes first.
    pub fn past_searches(&self, now: f64, limit: usize) -> Vec<String> {
        let (ls, ll) = (self.model.ls, self.model.ll);
        let mut by: HashMap<String, (f64, i64, String)> = HashMap::new();
        for e in &self.events {
            if !matches!(e.kind, Kind::Open | Kind::Reveal | Kind::Copy) {
                continue;
            }
            let text = e.text.split_whitespace().collect::<Vec<_>>().join(" ");
            if text.is_empty() {
                continue;
            }
            let age = (now - e.at as f64).max(0.0);
            let s = weight(e.kind) * ((-ls * age).exp() + (-ll * age).exp());
            let v = by
                .entry(text.to_lowercase())
                .or_insert((0.0, i64::MIN, String::new()));
            v.0 += s;
            if e.at >= v.1 {
                v.1 = e.at;
                v.2 = text;
            }
        }
        let mut v: Vec<(f64, i64, String)> = by.into_values().collect();
        v.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)).then(a.2.cmp(&b.2)));
        v.truncate(limit);
        v.into_iter().map(|(_, _, t)| t).collect()
    }

    pub fn events(&self) -> &[Event] {
        &self.events
    }
}

#[cfg(test)]
mod tests;
