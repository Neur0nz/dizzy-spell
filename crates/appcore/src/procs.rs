//! The running programs as the window lists them (`ps:chrome`, `kill:chrome`, and those that have a
//! file open, `using:"/a/file"`): what the query line asks for, the processes of a program as one
//! line that opens to each, which of them the words match, their order, and what keeps its place
//! while a person looks at it. The `procs` crate reads what runs and ends it.

use std::cell::OnceCell;
use std::cmp::{Ordering, Reverse};
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use engine::layout::Pair;

use crate::pages;
pub use procs::{holders, Id, No, Process, Reader, Snapshot};

/// Whether this system's programs can be listed: not a phone's, which shows an app only itself.
pub const fn offered() -> bool {
    cfg!(any(windows, target_os = "linux"))
}

/// What Enter does with a program of the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enter {
    /// Show what can be done with it (`ps:`).
    Shows,
    /// Ask it to close (`kill:`).
    Closes,
}

/// The words before a colon that list programs, those worth suggesting first.
const NAMES: [(&str, Enter); 4] = [
    ("ps", Enter::Shows),
    ("kill", Enter::Closes),
    ("proc", Enter::Shows),
    (USING, Enter::Shows),
];

/// The one that a file's path follows, which its menu writes.
const USING: &str = "using";

/// The names to suggest for one that starts as `start`.
pub fn suggestions(start: &str) -> impl Iterator<Item = &'static str> + '_ {
    let start = start.to_ascii_lowercase();
    let names = NAMES.iter().map(|(n, _)| *n).take(2);
    names.filter(move |n| n.starts_with(&start))
}

/// A query line that lists programs in place of files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ask<'a> {
    pub enter: Enter,
    /// What the programs are searched for, empty for all.
    pub words: &'a str,
    /// Only those that have the file of this path open.
    pub file: Option<&'a str>,
    /// Where the name starts in the line, and where its colon ends.
    pub name: (usize, usize),
}

/// Whether `line` lists programs: it begins with one of the names and a colon. In quotes, or
/// after another word, it is text to search files for.
pub fn ask(line: &str) -> Option<Ask<'_>> {
    let start = line.len() - line.trim_start().len();
    let (name, words) = line[start..].split_once(':')?;
    let (known, enter) = NAMES.iter().find(|(n, _)| name.eq_ignore_ascii_case(n))?;
    let words = words.trim();
    let (file, words) = match *known == USING {
        true => {
            let (file, words) = quoted(words);
            (Some(file), words)
        }
        false => (None, words),
    };
    Some(Ask {
        enter: *enter,
        words,
        file,
        name: (start, start + name.len() + 1),
    })
}

/// The path at the start of `text`, and the words after it. A name may hold a quote, but on Windows,
/// so that the last ends it.
fn quoted(text: &str) -> (&str, &str) {
    let Some(rest) = text.strip_prefix('"') else {
        return (text, "");
    };
    let end = match cfg!(windows) {
        true => rest.split_once('"'),
        false => rest.rsplit_once('"'),
    };
    let (path, words) = end.unwrap_or((rest, ""));
    (path, words.trim())
}

/// The line that lists what has the file at `path` open.
pub fn using(path: &Path) -> String {
    format!("{USING}:\"{}\"", path.display())
}

/// Why `line` cannot be answered outside the window, if it lists programs or the pages of the
/// system's settings.
pub fn only_in_window(line: &str) -> Option<String> {
    let (end, what) = match (ask(line), pages::ask(line)) {
        (Some(a), _) => (a.name.1, "what is running"),
        (_, Some(a)) => (a.name.1, "the pages of the system's settings"),
        _ => return None,
    };
    let name = line[..end].trim_start();
    Some(format!("{name} lists {what} in the window only"))
}

/// Rewrite the name at the start of `line` as `ask` reads it: typed on the other keyboard layout
/// of `pair` (`פד:` is `ps:`), or with a colon before it as filters may be (`:ps:`). The words
/// after it stay: they may be in either language (`List::search`).
pub fn read_name(line: &mut String, pair: Option<&Pair>) {
    read_own_name(line, pair, &NAMES.map(|(n, _)| n));
}

/// `read_name` for the `names` of any list that takes the place of files.
pub(crate) fn read_own_name(line: &mut String, pair: Option<&Pair>, names: &[&str]) {
    let start = line.len() - line.trim_start().len();
    let rest = &line[start..];
    let bare = rest.strip_prefix(':').unwrap_or(rest);
    let Some((name, _)) = bare.split_once(':') else {
        return;
    };
    let latin = pair.map_or_else(|| name.to_string(), |p| p.to_latin(name));
    let known = |n: &&str| latin.eq_ignore_ascii_case(n);
    if (bare.len() < rest.len() || latin != name) && names.iter().any(known) {
        let end = start + (rest.len() - bare.len()) + name.len();
        line.replace_range(start..end, &latin);
    }
}

/// What the list is ordered by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum By {
    Name,
    Cpu,
    Memory,
}

impl By {
    pub const ALL: [By; 3] = [By::Name, By::Cpu, By::Memory];

    pub fn title(self) -> &'static str {
        match self {
            By::Name => "Name",
            By::Cpu => "CPU",
            By::Memory => "Memory",
        }
    }
}

/// The heaviest first, and names from A to Z, unless `reversed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Order {
    pub by: By,
    pub reversed: bool,
}

impl Default for Order {
    fn default() -> Order {
        Order {
            by: By::Memory,
            reversed: false,
        }
    }
}

impl Order {
    /// The order after a click on the title of `by`.
    pub fn clicked(self, by: By) -> Order {
        Order {
            by,
            reversed: self.by == by && !self.reversed,
        }
    }

    /// Whether the largest or last comes first, as the arrow beside the title shows.
    pub fn descends(self) -> bool {
        (self.by == By::Name) == self.reversed
    }
}

/// The program that a process is part of: all that one file runs, started by each other or under
/// one name. A script goes by its own name and not under the file that runs scripts, while the
/// helpers of a browser, which it started itself, are part of it whatever they call themselves.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Program {
    exe: Option<Arc<Path>>,
    name: Arc<str>,
}

impl Hash for Program {
    /// By its name alone: few that are called the same are of two files, and a path takes longer
    /// to hash than all else that is done with it.
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name.hash(state);
    }
}

/// What a line of the list is of, for as long as that runs.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Key {
    Program(Program),
    /// One process of a program whose line is open.
    One(Id),
}

/// How it goes with a program that was asked to close.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asked {
    Closing,
    /// It had time to close and still runs: it may be asking whether to save.
    StillOpen,
}

/// Whether a program that is asked to close can offer to save. Linux tells it by a signal, at which
/// most just end.
pub const OFFERS_TO_SAVE: bool = cfg!(windows);

/// How long a program asked to close may take before the list says that it did not, and how long
/// after it was asked that is still news.
const CLOSES_IN: Duration = Duration::from_secs(6);
const NEWS_FOR: Duration = Duration::from_secs(60);

/// The tier of what the words match only in how it was started (`List::tier`).
const STARTED: u8 = 2;

/// One line of the list, as of the last reading.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub key: Key,
    /// What the program is called: "Google Chrome", or its file's name.
    pub name: String,
    /// The number of a line's one process.
    pub pid: Option<u32>,
    /// What tells it from others: how it was started, or its file.
    pub about: String,
    pub exe: Option<Arc<Path>>,
    /// How many processes it stands for.
    pub count: usize,
    /// For a program of several processes, whether they show under it.
    pub open: Option<bool>,
    pub memory: u64,
    /// Thousandths of the whole computer's; none until it was read twice.
    pub cpu: Option<u32>,
    /// Whether this user may end all of it.
    pub own: bool,
    /// Whether the words are found in what it is called, and not only in how it was started.
    pub called: bool,
    pub asked: Option<Asked>,
}

impl Line {
    /// Whether it is one process under its program's line.
    pub fn under(&self) -> bool {
        matches!(self.key, Key::One(_))
    }
}

/// A process to close or end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub id: Id,
    /// Whether no other of the same program started it: asked to close, it closes those it
    /// started itself.
    pub root: bool,
}

/// Processes, and what each is part of.
type Members<'a> = Vec<(&'a Process, &'a Member)>;

/// What a process is part of.
#[derive(Debug)]
struct Member {
    program: Program,
    /// What started it, of the same program.
    above: Option<Id>,
    /// Where the process at the top of those is in the reading.
    top: usize,
    /// How well the words match it or that one (`List::tier`); none where it does not show.
    tier: Option<u8>,
}

/// What shows of the running programs.
#[derive(Debug, Default)]
pub struct List {
    read: Option<Arc<Snapshot>>,
    /// What each process of `read` is part of.
    members: Vec<Member>,
    /// The words to match, in each way that they may be read.
    words: Vec<Vec<String>>,
    order: Order,
    open: HashSet<Program>,
    lines: Vec<Line>,
    /// The processes that show, and how many programs they are of.
    shown: (usize, usize),
    selected: Option<Key>,
    /// Where the selected line is, or was before it went.
    at: usize,
    /// Whether the person chose the selected line: it is the first until then.
    chosen: bool,
    /// The selected line has gone, and none is until the person chooses one or changes the words
    /// or the order.
    lost: bool,
    /// The lines keep their places, and the first stays the one selected, until the person changes
    /// the words or the order: for a list whose Enter closes what is selected.
    pub firm: bool,
    /// Only the programs that these are part of show: those that have a file open.
    pub holders: Option<HashSet<Id>>,
    asked: HashMap<Id, Instant>,
}

impl List {
    pub fn lines(&self) -> &[Line] {
        &self.lines
    }

    /// Whether what runs was read at all.
    pub fn is_read(&self) -> bool {
        self.read.is_some()
    }

    /// The processor time and the memory in use, and the memory there is.
    pub fn total(&self) -> Option<(Option<u32>, (u64, u64))> {
        self.read.as_ref().map(|r| (r.cpu, r.memory))
    }

    /// How many processes show, and of how many programs.
    pub fn shown(&self) -> (usize, usize) {
        self.shown
    }

    /// Whether only what matches some words shows.
    pub fn searches(&self) -> bool {
        self.words.iter().any(|w| !w.is_empty())
    }

    pub fn order(&self) -> Order {
        self.order
    }

    /// Whether the person chose the line that is selected.
    pub fn chosen(&self) -> bool {
        self.chosen
    }

    /// The selected line, and which it is.
    pub fn selected(&self) -> Option<(usize, &Line)> {
        let key = self.selected.as_ref()?;
        let line = self.lines.get(self.at).filter(|l| l.key == *key)?;
        Some((self.at, line))
    }

    /// Take a new reading. While the list is held, because the person chose a line or it is
    /// `firm`, or with `hold`, each line keeps its place and new ones go to the end.
    pub fn take(&mut self, read: Arc<Snapshot>, hold: bool, now: Instant) {
        let was = self.selected.as_ref().map(|k| self.targets(k));
        // Also as the one that was chosen goes: Down is then to the line that took its place.
        let held = hold || self.chosen || self.firm;
        self.members = members(&read.processes);
        let runs: HashSet<Id> = read.processes.iter().map(|p| p.id).collect();
        let news = |at: &Instant| now.saturating_duration_since(*at) < NEWS_FOR;
        self.asked.retain(|id, at| runs.contains(id) && news(at));
        self.read = Some(read);
        // One that was started anew is another program, which nobody chose.
        if was.is_some_and(|w| !w.is_empty() && w.iter().all(|t| !runs.contains(&t.id))) {
            self.leave_selected();
        }
        self.build(held, now);
    }

    /// Show only what `words` match, read as typed and on the other keyboard layout of `pair`.
    /// Whether they are others than before.
    pub fn search(&mut self, words: &str, pair: Option<&Pair>, now: Instant) -> bool {
        let split = |s: &str| -> Vec<String> {
            let words = s.split_whitespace().map(|w| w.replace('"', ""));
            let words = words.map(|w| w.to_lowercase());
            words.filter(|w| !w.is_empty()).collect()
        };
        let mut all = vec![split(words)];
        let other = pair.map(|p| split(&p.to_latin(words)));
        all.extend(other.filter(|o| *o != all[0]));
        if all == self.words {
            return false;
        }
        self.words = all;
        self.choose_none();
        self.build(false, now);
        true
    }

    pub fn set_order(&mut self, order: Order, now: Instant) {
        self.order = order;
        if !self.chosen {
            self.choose_none();
        }
        self.build(false, now);
    }

    /// The first line is the one selected.
    fn choose_none(&mut self) {
        self.selected = None;
        self.chosen = false;
        self.lost = false;
    }

    pub fn select(&mut self, i: usize) {
        if let Some(line) = self.lines.get(i) {
            self.selected = Some(line.key.clone());
            self.at = i;
            self.chosen = true;
            self.lost = false;
        }
    }

    /// The line of `key`, if it still runs.
    pub fn find(&self, key: &Key) -> Option<usize> {
        self.lines.iter().position(|l| l.key == *key)
    }

    /// Show the processes of the program at line `i` under it, or no longer. From one of those,
    /// its program closes.
    pub fn toggle(&mut self, i: usize, now: Instant) {
        let up = self
            .lines
            .get(..=i)
            .unwrap_or_default()
            .iter()
            .rposition(|l| !l.under());
        let Some(at) = up else {
            return;
        };
        let line = &self.lines[at];
        let (Key::Program(program), Some(_)) = (&line.key, line.open) else {
            return;
        };
        let program = program.clone();
        self.select(at);
        if !self.open.remove(&program) {
            self.open.insert(program);
        }
        self.build(true, now);
    }

    /// The processes that a line stands for, as last read, the roots first.
    pub fn targets(&self, key: &Key) -> Vec<Target> {
        let Some(read) = &self.read else {
            return Vec::new();
        };
        let of = |id: Id, m: &Member| match key {
            Key::One(one) => id == *one,
            Key::Program(k) => m.program == *k && m.tier.is_some(),
        };
        let all = read.processes.iter().map(|p| p.id).zip(&self.members);
        let all: Vec<(Id, &Member)> = all.filter(|(id, m)| of(*id, m)).collect();
        let ids: HashSet<Id> = all.iter().map(|(id, _)| *id).collect();
        // Of a few that a search picked out, or of one, what started them may be none.
        let root = |m: &Member| m.above.is_none_or(|up| !ids.contains(&up));
        let target = |&(id, m): &(Id, &Member)| Target { id, root: root(m) };
        let mut all: Vec<Target> = all.iter().map(target).collect();
        all.sort_by_key(|t| (!t.root, t.id));
        all
    }

    /// These were asked to close.
    pub fn asked(&mut self, targets: &[Target], now: Instant) {
        self.asked.extend(targets.iter().map(|t| (t.id, now)));
        self.build(true, now);
    }

    /// How well the words match a process: 0 where they start words of what it is called or are
    /// its number, 1 where they are in what it is called, 2 where they are in how it was started,
    /// which may name another program; none for not at all.
    fn tier(&self, p: &Process) -> Option<u8> {
        if self.words.is_empty() {
            return Some(0);
        }
        let fold = |s: &str| s.to_lowercase();
        let file = p.exe.as_ref().and_then(|e| e.file_name());
        let called = [
            Some(fold(&p.name)),
            p.title.as_deref().map(fold),
            // Mostly the name again.
            file.map(|f| f.to_string_lossy())
                .filter(|f| **f != *p.name)
                .map(|f| fold(&f)),
        ];
        let called = || called.iter().flatten();
        let pid = p.id.pid.to_string();
        // Only looked at where what it is called does not have a word.
        let started = OnceCell::new();
        let started = |w: &String| {
            let all = started.get_or_init(|| {
                [
                    p.command.as_deref().map(fold),
                    p.exe.as_ref().map(|e| fold(&e.to_string_lossy())),
                ]
            });
            all.iter().flatten().any(|c| c.contains(w))
        };
        let begins = |c: &String, w: &str| {
            let mut found = c.match_indices(w).map(|(i, _)| &c[..i]);
            found.any(|before| !before.ends_with(char::is_alphanumeric))
        };
        let of_word = |w: &String| {
            if *w == pid || called().any(|c| begins(c, w)) {
                Some(0)
            } else if called().any(|c| c.contains(w)) {
                Some(1)
            } else {
                started(w).then_some(STARTED)
            }
        };
        // As well as the word that matches it least.
        let of_all = |words: &Vec<String>| {
            let mut all = words.iter().map(of_word);
            all.try_fold(0, |worst, tier| Some(worst.max(tier?)))
        };
        self.words.iter().filter_map(of_all).min()
    }

    /// Match the words anew. A program shows whole where what started the rest of it matches: they
    /// are part of what was asked for.
    fn matched(&mut self, all: &[Process]) {
        let tiers: Vec<Option<u8>> = all.iter().map(|p| self.tier(p)).collect();
        let tops = self.holders.as_ref().map(|ids| -> HashSet<usize> {
            let holds = all.iter().zip(&self.members);
            let holds = holds.filter(|(p, _)| ids.contains(&p.id));
            holds.map(|(_, m)| m.top).collect()
        });
        for (m, own) in self.members.iter_mut().zip(&tiers) {
            let shows = tops.as_ref().is_none_or(|t| t.contains(&m.top));
            let tier = own.iter().chain(&tiers[m.top]).min().copied();
            m.tier = tier.filter(|_| shows);
        }
    }

    /// Make the lines anew. `held`, those that there were keep their order.
    fn build(&mut self, held: bool, now: Instant) {
        let Some(read) = self.read.clone() else {
            return;
        };
        self.matched(&read.processes);
        let places: HashMap<Key, usize> = match held {
            true => (self.lines.drain(..).enumerate())
                .map(|(i, l)| (l.key, i))
                .collect(),
            false => HashMap::new(),
        };
        let place = |key: &Key| places.get(key).copied().unwrap_or(usize::MAX);
        let mut groups: HashMap<&Program, (u8, Members)> = HashMap::new();
        for (p, m) in read.processes.iter().zip(&self.members) {
            if let Some(tier) = m.tier {
                let group = groups.entry(&m.program).or_insert((tier, Vec::new()));
                group.0 = group.0.min(tier);
                group.1.push((p, m));
            }
        }
        let count = groups.values().map(|(_, all)| all.len()).sum();
        self.shown = (count, groups.len());
        // Boxed, as a line is large to move about while they are sorted.
        let mut heads: Vec<Box<(usize, u8, Line, Members)>> = groups
            .into_iter()
            .map(|(program, (tier, all))| {
                let line = self.head(program, &all, now);
                Box::new((place(&line.key), tier, line, all))
            })
            .collect();
        heads.sort_by(|a, b| {
            let first = (a.0, a.1).cmp(&(b.0, b.1));
            first.then_with(|| self.compare(&a.2, &b.2))
        });
        let mut lines = Vec::with_capacity(heads.len());
        for (_, _, head, all) in heads.into_iter().map(|h| *h) {
            let open = head.open == Some(true);
            lines.push(head);
            if open {
                let mut under: Vec<Line> = all.iter().map(|(p, m)| self.one(p, m, now)).collect();
                under.sort_by(|a, b| {
                    let first = place(&a.key).cmp(&place(&b.key));
                    first.then_with(|| self.compare(a, b))
                });
                lines.extend(under);
            }
        }
        self.lines = lines;
        self.keep_selected();
    }

    /// The selected line has gone, and no other takes its place.
    fn leave_selected(&mut self) {
        if self.chosen || self.firm {
            self.selected = None;
            self.chosen = false;
            self.lost = true;
        }
    }

    /// Find the selected line again. One that has gone leaves no other selected, so that a second
    /// Enter does not close the program that came up into its place.
    fn keep_selected(&mut self) {
        let first = !self.chosen && (!self.firm || self.selected.is_none());
        if first && !self.lost {
            self.at = 0;
            self.selected = self.lines.first().map(|l| l.key.clone());
            return;
        }
        match self.selected.as_ref().and_then(|k| self.find(k)) {
            Some(i) => self.at = i,
            None => {
                if !self.lost {
                    self.leave_selected();
                }
                self.at = self.at.min(self.lines.len().saturating_sub(1));
            }
        }
    }

    /// Where the selection moves on from: the selected line, or where it was. Down from a line
    /// that has gone is the one that took its place.
    pub fn moves_from(&self) -> (usize, bool) {
        (self.at, self.selected.is_some())
    }

    fn compare(&self, a: &Line, b: &Line) -> Ordering {
        let names = || {
            // Without making a text of each: this is asked many times for each line.
            fn fold(l: &Line) -> impl Iterator<Item = char> + '_ {
                l.name.chars().flat_map(char::to_lowercase)
            }
            fold(a).cmp(fold(b)).then(a.pid.cmp(&b.pid))
        };
        let first = match self.order.by {
            By::Name => names(),
            By::Cpu => Reverse(a.cpu).cmp(&Reverse(b.cpu)),
            By::Memory => Reverse(a.memory).cmp(&Reverse(b.memory)),
        };
        let first = if self.order.reversed {
            first.reverse()
        } else {
            first
        };
        let heavier = || Reverse(a.memory).cmp(&Reverse(b.memory));
        // Two that are alike in all this keep their order from one reading to the next.
        let first = first.then_with(heavier).then_with(names);
        first.then_with(|| a.key.cmp(&b.key))
    }

    fn one(&self, p: &Process, m: &Member, now: Instant) -> Line {
        Line {
            key: Key::One(p.id),
            name: called(p),
            pid: Some(p.id.pid),
            about: about(p),
            exe: p.exe.clone(),
            count: 1,
            open: None,
            memory: p.memory,
            cpu: p.cpu,
            own: p.own,
            called: m.tier < Some(STARTED),
            asked: self.went([p.id].into_iter(), now),
        }
    }

    /// The line of a program, of the processes that show.
    fn head(&self, program: &Program, all: &[(&Process, &Member)], now: Instant) -> Line {
        let key = Key::Program(program.clone());
        if let [(p, m)] = all {
            let line = self.one(p, m, now);
            return Line { key, ..line };
        }
        // Named after what started the others, of several the one that runs longest.
        let first = all
            .iter()
            .min_by_key(|(p, m)| (m.above.is_some(), p.id.started));
        let name = first.map_or_else(|| program.name.to_string(), |(p, _)| called(p));
        let cpu = all.iter().filter_map(|(p, _)| p.cpu);
        Line {
            name,
            pid: None,
            about: program.exe.as_deref().map(shown).unwrap_or_default(),
            exe: program.exe.clone(),
            count: all.len(),
            open: Some(self.open.contains(program)),
            memory: (all.iter()).fold(0, |sum, (p, _)| sum.saturating_add(p.memory)),
            cpu: cpu.reduce(|a, b| a.saturating_add(b)),
            own: all.iter().all(|(p, _)| p.own),
            called: all.iter().any(|(_, m)| m.tier < Some(STARTED)),
            asked: self.went(all.iter().map(|(p, _)| p.id), now),
            key,
        }
    }

    /// How it goes with these since the last of them was asked to close.
    fn went(&self, ids: impl Iterator<Item = Id>, now: Instant) -> Option<Asked> {
        let last = ids.filter_map(|id| self.asked.get(&id)).max()?;
        Some(match now.saturating_duration_since(*last) < CLOSES_IN {
            true => Asked::Closing,
            false => Asked::StillOpen,
        })
    }
}

/// How far up a process with a hidden file looks for the one that it is a helper of. A browser's
/// are two or three below it.
const HELPER_OF: usize = 16;

/// What each process is part of.
fn members(all: &[Process]) -> Vec<Member> {
    let by_pid: HashMap<u32, usize> = (all.iter().enumerate())
        .map(|(i, p)| (p.id.pid, i))
        .collect();
    // What started `i`. The number of one that ended may have gone to a process that is younger.
    let parent = |i: usize| {
        let up = *by_pid.get(&all[i].parent)?;
        (up != i && all[up].id.started <= all[i].id.started).then_some(up)
    };
    // The one that `i` is a helper of.
    let above = |i: usize| match &all[i].exe {
        Some(_) => parent(i).filter(|&up| all[up].exe == all[i].exe),
        // A browser's helpers hide their file, and between them and it may be one that starts them.
        None => {
            let same = |up: &usize| (&all[*up].name, all[*up].own) == (&all[i].name, all[i].own);
            let ups = std::iter::successors(parent(i), |&up| parent(up));
            ups.take(HELPER_OF).find(same).filter(|&up| up != i)
        }
    };
    let mut above: Vec<Option<usize>> = (0..all.len()).map(above).collect();
    let tops = tops(&mut above);
    let member = |(top, above): (usize, Option<usize>)| Member {
        program: Program {
            exe: all[top].exe.clone(),
            name: all[top].name.clone(),
        },
        above: above.map(|up| all[up].id),
        top,
        tier: None,
    };
    tops.into_iter().zip(above).map(member).collect()
}

/// The end of each one's way up. Where a way goes round, as only a system that is wrong about who
/// started whom could say, it is cut, so that each has an end.
fn tops(above: &mut [Option<usize>]) -> Vec<usize> {
    let mut tops = vec![None; above.len()];
    // The way on which each was last met.
    let mut met = vec![usize::MAX; above.len()];
    let mut way = Vec::new();
    for from in 0..above.len() {
        let mut at = from;
        let top = loop {
            if let Some(top) = tops[at] {
                break top;
            }
            if std::mem::replace(&mut met[at], from) == from {
                above[at] = None;
                break at;
            }
            way.push(at);
            match above[at] {
                Some(up) => at = up,
                None => break at,
            }
        };
        way.drain(..).for_each(|i| tops[i] = Some(top));
    }
    tops.into_iter().flatten().collect()
}

/// What a process is called: its title, or its file's name without the ending that all have.
fn called(p: &Process) -> String {
    if let Some(title) = p.title.as_deref().filter(|t| !t.trim().is_empty()) {
        return title.trim().to_string();
    }
    let n = p.name.len().saturating_sub(4);
    match (p.name.get(..n), p.name.get(n..)) {
        (Some(name), Some(end)) if !name.is_empty() && end.eq_ignore_ascii_case(".exe") => {
            name.to_string()
        }
        _ => p.name.to_string(),
    }
}

fn about(p: &Process) -> String {
    let command = p.command.as_deref().filter(|c| !c.is_empty());
    let file = || p.exe.as_deref().map(shown).unwrap_or_default();
    command.map_or_else(file, str::to_string)
}

fn shown(path: &Path) -> String {
    path.display().to_string()
}

/// "12%", or "0.4%" where that says more; of the whole computer, all its processors.
pub fn share(thousandths: u32) -> String {
    match thousandths {
        0 => "0%".into(),
        1..100 => format!("{}.{}%", thousandths / 10, thousandths % 10),
        _ => format!("{}%", (thousandths + 5) / 10),
    }
}

/// Ask `targets` to close, the roots first: they close what they started. Where no root has a
/// window to ask, the others may. How many were asked, or why none was.
pub fn close(targets: &[Target]) -> Result<usize, No> {
    close_by(targets, procs::close)
}

/// End all `targets`, the roots first, so that none starts another again. What had ended already
/// is as good; else why some still run.
pub fn kill(targets: &[Target]) -> Result<(), No> {
    kill_by(targets, procs::kill)
}

fn close_by(targets: &[Target], mut close: impl FnMut(Id) -> Result<(), No>) -> Result<usize, No> {
    let (roots, rest): (Vec<Target>, Vec<Target>) = targets.iter().partition(|t| t.root);
    let mut why = None;
    for some in [roots, rest] {
        let mut asked = 0;
        for t in some {
            match close(t.id) {
                Ok(()) => asked += 1,
                Err(e) => why = Some(worse(why, e)),
            }
        }
        if asked > 0 {
            return Ok(asked);
        }
        if !matches!(why, None | Some(No::NoWindow | No::Gone)) {
            break;
        }
    }
    Err(why.unwrap_or(No::Gone))
}

fn kill_by(targets: &[Target], mut kill: impl FnMut(Id) -> Result<(), No>) -> Result<(), No> {
    let mut why = None;
    for t in targets {
        match kill(t.id) {
            Ok(()) | Err(No::Gone) => {}
            Err(e) => why = Some(worse(why, e)),
        }
    }
    why.map_or(Ok(()), Err)
}

/// Of two reasons, the one that tells the person more.
fn worse(a: Option<No>, b: No) -> No {
    let rank = |no: &No| match no {
        No::Gone => 0,
        No::NoWindow => 1,
        No::Failed(_) => 2,
        No::Critical => 3,
        No::NotAllowed => 4,
    };
    match a {
        Some(a) if rank(&a) >= rank(&b) => a,
        _ => b,
    }
}

/// Why `name` was not closed, or, with `force`, not ended, in a sentence for the person.
pub fn why_not(name: &str, no: &No, force: bool) -> String {
    match no {
        No::Gone => format!("{name} had ended already"),
        No::NotAllowed => format!("Ending {name} needs administrator rights"),
        No::NoWindow => format!("{name} has no window to close. Only a force kill ends it"),
        No::Critical => format!("The system needs {name} to run"),
        No::Failed(e) if force => format!("Could not end {name}: {e}"),
        No::Failed(e) => format!("Could not close {name}: {e}"),
    }
}

/// The words to list the processes of the app at `path`, called `name`, by. A launcher names the
/// program that it starts.
pub fn words_for(path: &Path, name: &str) -> String {
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase());
    match ext.as_deref() {
        Some("desktop") => engine::apps::program_of(path)
            .and_then(|p| Some(p.file_name()?.to_string_lossy().into_owned()))
            .unwrap_or_else(|| name.to_string()),
        Some("exe") => file_stem(path).unwrap_or_else(|| name.to_string()),
        // A shortcut that was found as a file.
        _ => name.strip_suffix(".lnk").unwrap_or(name).to_string(),
    }
}

fn file_stem(path: &Path) -> Option<String> {
    Some(path.file_stem()?.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;

    fn process(pid: u32, parent: u32, name: &str, memory: u64) -> Process {
        Process {
            id: Id {
                pid,
                started: u64::from(pid),
            },
            parent,
            name: name.into(),
            title: None,
            exe: Some(Path::new("/usr/bin").join(name).into()),
            command: None,
            memory: memory * MB,
            cpu: None,
            own: true,
        }
    }

    fn ran_by(exe: &str, p: Process) -> Process {
        Process {
            exe: Some(Path::new(exe).into()),
            ..p
        }
    }

    fn started(command: &str, p: Process) -> Process {
        Process {
            command: Some(command.into()),
            ..p
        }
    }

    fn list(processes: Vec<Process>) -> List {
        let mut list = List::default();
        list.take(read(processes), false, Instant::now());
        list
    }

    fn read(processes: Vec<Process>) -> Arc<Snapshot> {
        Arc::new(Snapshot {
            processes,
            ..Snapshot::default()
        })
    }

    fn names(list: &List) -> Vec<String> {
        let name = |l: &Line| match l.under() {
            true => format!("  {} {}", l.name, l.pid.unwrap_or_default()),
            false => match l.count {
                1 => l.name.clone(),
                n => format!("{} x{n}", l.name),
            },
        };
        list.lines().iter().map(name).collect()
    }

    fn browser() -> Vec<Process> {
        vec![
            process(10, 1, "firefox", 300),
            ran_by("/usr/bin/firefox", process(11, 10, "Web Content", 200)),
            ran_by("/usr/bin/firefox", process(12, 11, "Isolated Web", 100)),
            process(20, 1, "editor", 400),
        ]
    }

    #[test]
    fn a_program_is_not_part_of_the_other_that_started_it() {
        let list = list(vec![
            process(10, 1, "shell", 5),
            process(11, 10, "editor", 400),
            process(12, 11, "editor", 3),
        ]);
        assert_eq!(names(&list), ["editor x2", "shell"]);
        let shell = list.targets(&list.lines()[1].key);
        assert_eq!(shell.iter().map(|t| t.id.pid).collect::<Vec<_>>(), [10]);
    }

    #[test]
    fn a_helper_is_not_looked_for_without_end() {
        let hidden = |pid, name| Process {
            exe: None,
            ..process(pid, pid - 1, name, 1)
        };
        let far = |between: u32| {
            let mut all = vec![process(10, 1, "web", 9)];
            all.extend((11..11 + between).map(|pid| hidden(pid, "starter")));
            all.push(hidden(11 + between, "web"));
            let list = list(all);
            let web = list.lines().iter().filter(|l| l.name == "web");
            web.count()
        };
        assert_eq!(far(HELPER_OF as u32 - 1), 1);
        assert_eq!(far(HELPER_OF as u32), 2);
    }

    #[test]
    fn what_tells_a_program_from_others_is_how_it_was_started_or_its_file() {
        let of = |p| about(&p);
        assert_eq!(of(started("fox --x", process(1, 1, "fox", 1))), "fox --x");
        assert!(of(process(1, 1, "fox", 1)).ends_with("fox"));
    }

    #[test]
    fn the_reason_that_says_more_is_kept() {
        let of = |a, b| std::mem::discriminant(&worse(Some(a), b));
        let not_allowed = std::mem::discriminant(&No::NotAllowed);
        assert_eq!(of(No::NotAllowed, No::Gone), not_allowed);
        assert_eq!(of(No::Gone, No::NotAllowed), not_allowed);
        let failed = || No::Failed(std::io::Error::other("why"));
        assert_eq!(why_not("fox", &failed(), true), "Could not end fox: why");
        assert_eq!(why_not("fox", &failed(), false), "Could not close fox: why");
    }

    #[test]
    fn a_terminal_is_told_that_only_the_window_lists_programs() {
        let told = only_in_window(" ps: fox").unwrap();
        assert_eq!(told, "ps: lists what is running in the window only");
        assert_eq!(only_in_window("fox ps:"), None);
        assert!(only_in_window("settings:wifi").is_some_and(|w| w.starts_with("settings: ")));
    }

    #[test]
    fn a_line_asks_for_programs_by_its_first_word() {
        let of = |line| ask(line).map(|a| (a.enter, a.words));
        assert_eq!(of("ps:"), Some((Enter::Shows, "")));
        assert_eq!(of("ps:chrome"), Some((Enter::Shows, "chrome")));
        assert_eq!(of(" Proc: a b "), Some((Enter::Shows, "a b")));
        assert_eq!(of("KILL:chrome"), Some((Enter::Closes, "chrome")));
        for files in ["ps", "maps:x", "a ps:x", "\"ps:x\"", "ps :x", ":ps", ""] {
            assert_eq!(of(files), None, "{files}");
        }
        let line = "  ps:x";
        let (from, to) = ask(line).unwrap().name;
        assert_eq!(&line[from..to], "ps:");
    }

    #[test]
    fn a_name_is_read_with_a_colon_before_it() {
        let read = |s: &str| {
            let mut line = s.to_string();
            read_name(&mut line, None);
            line
        };
        assert_eq!(read(":ps:chrome"), "ps:chrome");
        assert_eq!(read(":ext:pdf"), ":ext:pdf");
        assert_eq!(read(":ps"), ":ps");
        assert_eq!(read("PS:x"), "PS:x");
    }

    #[test]
    fn the_name_and_the_words_are_read_on_the_other_keyboard_layout() {
        let hebrew = Pair::new(
            engine::layout::tables::us(),
            engine::layout::tables::hebrew(),
        );
        let mut line = "פד:בםגק".to_string();
        read_name(&mut line, Some(&hebrew));
        assert_eq!(line, "ps:בםגק");
        let mut list = list(vec![process(1, 0, "code", 1), process(2, 0, "bash", 1)]);
        list.search("בםגק", Some(&hebrew), Instant::now());
        assert_eq!(names(&list), ["code"]);
        list.search("בםגק", None, Instant::now());
        assert!(names(&list).is_empty());
    }

    #[test]
    fn the_names_are_suggested_as_they_are_written() {
        let of = |s| suggestions(s).collect::<Vec<_>>();
        assert_eq!(of(""), ["ps", "kill"]);
        assert_eq!(of("P"), ["ps"]);
        assert_eq!(of("k"), ["kill"]);
        assert!(of("x").is_empty());
    }

    #[test]
    fn a_program_is_one_line_with_what_it_started() {
        let list = list(browser());
        assert_eq!(names(&list), ["firefox x3", "editor"]);
        assert_eq!(list.lines()[0].memory, 600 * MB);
        assert_eq!(list.shown(), (4, 2));
    }

    #[test]
    fn scripts_of_one_interpreter_stay_apart() {
        let python = |p| ran_by("/usr/bin/python3", p);
        let list = list(vec![
            python(process(10, 1, "backup", 30)),
            python(process(11, 1, "server", 20)),
            python(process(12, 11, "worker", 5)),
        ]);
        assert_eq!(names(&list), ["backup", "server x2"]);
    }

    #[test]
    fn a_number_used_again_makes_no_parent() {
        // 30 ended, and a younger process of the same file has its number.
        let mut young = process(30, 1, "a", 1);
        young.id.started = 99;
        let old = ran_by("/usr/bin/a", process(31, 30, "b", 1));
        assert_eq!(list(vec![young, old]).lines().len(), 2);
    }

    #[test]
    fn a_ring_of_parents_ends() {
        let mut a = process(1, 2, "a", 1);
        let mut b = process(2, 1, "a", 1);
        a.id.started = 5;
        b.id.started = 5;
        assert_eq!(names(&list(vec![a, b])), ["a x2"]);
    }

    #[test]
    fn an_open_program_shows_each_of_its_processes() {
        let now = Instant::now();
        let mut list = list(browser());
        list.toggle(0, now);
        let open = [
            "firefox x3",
            "  firefox 10",
            "  Web Content 11",
            "  Isolated Web 12",
            "editor",
        ];
        assert_eq!(names(&list), open);
        // From a line under it, it closes and is selected.
        list.select(2);
        list.toggle(2, now);
        assert_eq!(names(&list), ["firefox x3", "editor"]);
        assert_eq!(list.selected().unwrap().0, 0);
        // A program of one process has nothing to open.
        list.toggle(1, now);
        assert_eq!(names(&list), ["firefox x3", "editor"]);
    }

    #[test]
    fn words_match_names_numbers_and_then_how_it_was_started() {
        let now = Instant::now();
        let mut list = list(vec![
            process(10, 1, "code", 100),
            started("node code/server.js", process(11, 1, "node", 900)),
            process(12, 1, "bash", 5),
        ]);
        let mut find = |words| {
            list.search(words, None, now);
            names(&list)
        };
        // The one called so is first, however heavy the other.
        assert_eq!(find("CODE"), ["code", "node"]);
        assert_eq!(find("node server"), ["node"]);
        assert_eq!(find("12"), ["bash"]);
        assert!(find("nothing").is_empty());
        assert_eq!(find("").len(), 3);
    }

    #[test]
    fn a_search_picks_processes_of_a_program_and_acts_on_those_alone() {
        let mut list = list(browser());
        list.search("isolated", None, Instant::now());
        assert_eq!(names(&list), ["Isolated Web"]);
        let targets = list.targets(&list.lines()[0].key);
        let pids: Vec<_> = targets.iter().map(|t| (t.id.pid, t.root)).collect();
        assert_eq!(pids, [(12, true)]);
    }

    #[test]
    fn a_program_whose_first_process_matches_shows_whole() {
        let script =
            |pid, parent, name: &str| ran_by("/usr/bin/python3", process(pid, parent, name, 9));
        let mut list = list(vec![
            script(10, 1, "server"),
            script(11, 10, "worker"),
            script(20, 1, "other"),
        ]);
        list.search("server", None, Instant::now());
        assert_eq!(names(&list), ["server x2"]);
        assert_eq!(list.targets(&list.lines()[0].key).len(), 2);
        list.search("worker", None, Instant::now());
        assert_eq!(names(&list), ["worker"]);
    }

    #[test]
    fn helpers_that_hide_their_file_are_part_of_their_program() {
        let hidden = |pid, parent, name: &str, memory| Process {
            exe: None,
            ..process(pid, parent, name, memory)
        };
        let list = list(vec![
            process(10, 1, "chrome", 100),
            hidden(11, 10, "chrome-sandbox", 1),
            hidden(12, 11, "chrome", 5),
            hidden(13, 12, "chrome", 900),
            Process {
                own: false,
                ..hidden(20, 10, "chrome", 0)
            },
        ]);
        // Nor is another user's of that name.
        assert_eq!(names(&list), ["chrome x3", "chrome-sandbox", "chrome"]);
        let targets = list.targets(&list.lines()[0].key);
        let roots: Vec<_> = targets.iter().map(|t| (t.id.pid, t.root)).collect();
        assert_eq!(roots, [(10, true), (12, false), (13, false)]);
    }

    #[test]
    fn the_start_of_a_word_matches_better() {
        let mut list = list(vec![
            process(1, 0, "1password", 900),
            process(2, 0, "microsoft word", 100),
            started("vim words.txt", process(3, 0, "vim", 999)),
        ]);
        list.search("word", None, Instant::now());
        assert_eq!(names(&list), ["microsoft word", "1password", "vim"]);
        let called: Vec<bool> = list.lines().iter().map(|l| l.called).collect();
        assert_eq!(called, [true, true, false]);
    }

    #[test]
    fn a_firm_list_keeps_the_first_that_was_seen() {
        let now = Instant::now();
        let mut list = list(browser());
        list.firm = true;
        let mut next = browser();
        next[3].memory = 5000 * MB;
        list.take(read(next.clone()), false, now);
        assert_eq!(list.selected().unwrap().1.name, "firefox");
        assert!(!list.chosen());
        // It ended: Enter is not to close the one after it.
        list.take(read(next.split_off(3)), false, now);
        assert_eq!(names(&list), ["editor"]);
        assert!(list.selected().is_none());
        // Other words are another list.
        list.search("e", None, now);
        assert_eq!(list.selected().unwrap().1.name, "editor");
    }

    #[test]
    fn a_program_started_anew_is_not_the_one_chosen() {
        let now = Instant::now();
        let mut list = list(browser());
        list.select(1);
        let mut next = browser();
        next[3].id = Id {
            pid: 77,
            started: 77,
        };
        list.take(read(next), false, now);
        assert_eq!(names(&list)[1], "editor");
        assert!(list.selected().is_none());
    }

    #[test]
    fn a_line_with_a_file_asks_what_has_it_open() {
        let of = |line| ask(line).and_then(|a| Some((a.file?, a.words)));
        assert_eq!(of("using:\"/a b/c.txt\""), Some(("/a b/c.txt", "")));
        assert_eq!(of("using:\"/a b.txt\" vim"), Some(("/a b.txt", "vim")));
        assert_eq!(of("using:/a b"), Some(("/a b", "")));
        assert_eq!(of("using:"), Some(("", "")));
        assert_eq!(of("ps:\"/a\""), None);
        let name = "/a \"b\"/c d.txt";
        let quoted = of(&using(Path::new(name))) == Some((name, ""));
        assert_eq!(quoted, !cfg!(windows), "no name has a quote there");
        assert!(!suggestions("").any(|n| n == USING));
    }

    #[test]
    fn a_program_shows_whole_when_a_part_of_it_has_the_file_open() {
        let mut list = List {
            holders: Some(
                [Id {
                    pid: 12,
                    started: 12,
                }]
                .into(),
            ),
            ..List::default()
        };
        list.take(read(browser()), false, Instant::now());
        assert_eq!(names(&list), ["firefox x3"]);
        assert_eq!(list.targets(&list.lines()[0].key).len(), 3);
        list.search("editor", None, Instant::now());
        assert!(list.lines().is_empty());
        list.holders = Some(HashSet::new());
        list.search("", None, Instant::now());
        assert!(list.lines().is_empty());
    }

    #[test]
    fn the_order_follows_the_title_clicked() {
        let now = Instant::now();
        let mut list = list(browser());
        let mut click = |by| {
            list.set_order(list.order().clicked(by), now);
            (names(&list)[0].clone(), list.order().descends())
        };
        assert_eq!(click(By::Memory), ("editor".into(), false));
        assert_eq!(click(By::Memory), ("firefox x3".into(), true));
        assert_eq!(click(By::Name), ("editor".into(), false));
        assert_eq!(click(By::Name), ("firefox x3".into(), true));
    }

    #[test]
    fn a_chosen_line_holds_the_order() {
        let now = Instant::now();
        let mut list = list(browser());
        list.select(1);
        let mut next = browser();
        next[3].memory = 5000 * MB;
        next.push(process(40, 1, "new", 9000));
        list.take(read(next.clone()), false, now);
        assert_eq!(names(&list), ["firefox x3", "editor", "new"]);
        assert_eq!(list.lines()[1].memory, 5000 * MB);
        assert_eq!(list.selected().unwrap().1.name, "editor");
        // New words order it afresh, and the first is selected.
        list.search("n", None, now);
        assert_eq!(names(&list)[0], "new");
        assert_eq!(list.selected().unwrap().0, 0);
        assert!(!list.chosen());
    }

    #[test]
    fn until_one_is_chosen_the_first_stays_selected() {
        let now = Instant::now();
        let mut list = list(browser());
        let mut next = browser();
        next[3].memory = 5000 * MB;
        list.take(read(next.clone()), false, now);
        assert_eq!(list.selected().unwrap().1.name, "editor");
        // The pointer over the list holds it as well.
        next[3].memory = MB;
        list.take(read(next), true, now);
        assert_eq!(names(&list), ["editor", "firefox x3"]);
    }

    #[test]
    fn nothing_is_selected_once_the_chosen_program_ended() {
        let now = Instant::now();
        let mut list = list(browser());
        list.select(0);
        let left = browser().split_off(3);
        list.take(read(left), false, now);
        assert_eq!(names(&list), ["editor"]);
        assert!(list.selected().is_none());
        assert_eq!(list.moves_from(), (0, false));
        // Nor later, while the heaviest come first again.
        let mut next = browser().split_off(3);
        next.push(process(40, 1, "new", 9000));
        list.take(read(next), false, now);
        assert_eq!(names(&list), ["new", "editor"]);
        assert!(list.selected().is_none());
        // Until the person orders it.
        list.set_order(list.order(), now);
        assert_eq!(list.selected().unwrap().1.name, "new");
    }

    #[test]
    fn a_program_asked_to_close_says_so_until_it_ended() {
        let now = Instant::now();
        let mut list = list(browser());
        let targets = list.targets(&list.lines()[0].key);
        assert_eq!(targets.iter().filter(|t| t.root).count(), 1);
        assert!(targets[0].root);
        list.asked(&targets, now);
        assert_eq!(list.lines()[0].asked, Some(Asked::Closing));
        assert_eq!(list.lines()[1].asked, None);
        list.take(read(browser()), false, now + CLOSES_IN);
        assert_eq!(list.lines()[0].asked, Some(Asked::StillOpen));
        list.take(read(browser()), false, now + NEWS_FOR);
        assert_eq!(list.lines()[0].asked, None);
        list.asked(&targets, now);
        list.take(read(Vec::new()), false, now);
        assert!(list.asked.is_empty());
    }

    #[test]
    fn closing_asks_the_roots_and_then_the_rest() {
        let target = |pid, root| Target {
            id: Id { pid, started: 0 },
            root,
        };
        let all = [target(1, true), target(2, false)];
        let mut asked = Vec::new();
        let mut run = |windows: &[u32], all: &[Target]| {
            asked.clear();
            let done = close_by(all, |id| {
                asked.push(id.pid);
                match windows.contains(&id.pid) {
                    true => Ok(()),
                    false => Err(No::NoWindow),
                }
            });
            (done.ok(), asked.clone())
        };
        assert_eq!(run(&[1, 2], &all), (Some(1), vec![1]));
        assert_eq!(run(&[2], &all), (Some(1), vec![1, 2]));
        assert_eq!(run(&[], &all), (None, vec![1, 2]));
        // One that may not be closed is not got round by closing its helpers.
        let mut asked = 0;
        let refused = close_by(&all, |_| {
            asked += 1;
            Err(No::NotAllowed)
        });
        assert!(matches!(refused, Err(No::NotAllowed)));
        assert_eq!(asked, 1);
    }

    #[test]
    fn ending_goes_on_past_one_that_refuses() {
        let target = |pid| Target {
            id: Id { pid, started: 0 },
            root: true,
        };
        let all = [target(1), target(2), target(3)];
        let mut asked = 0;
        let done = kill_by(&all, |id| {
            asked += 1;
            match id.pid {
                1 => Err(No::NotAllowed),
                2 => Err(No::Gone),
                _ => Ok(()),
            }
        });
        assert!(matches!(done, Err(No::NotAllowed)));
        assert_eq!(asked, 3);
        assert!(kill_by(&all, |_| Err(No::Gone)).is_ok());
    }

    #[test]
    fn a_name_loses_the_ending_that_all_have() {
        let of = |name: &str, title: Option<&str>| {
            called(&Process {
                title: title.map(Into::into),
                ..process(1, 0, name, 0)
            })
        };
        assert_eq!(of("chrome.EXE", None), "chrome");
        assert_eq!(of("chrome.exe", Some("Google Chrome")), "Google Chrome");
        assert_eq!(of("chrome.exe", Some(" ")), "chrome");
        assert_eq!(of("שלום", None), "שלום");
        assert_eq!(of(".exe", None), ".exe");
    }

    #[test]
    fn shares_are_short() {
        assert_eq!(share(0), "0%");
        assert_eq!(share(4), "0.4%");
        assert_eq!(share(99), "9.9%");
        assert_eq!(share(125), "13%");
        assert_eq!(share(1000), "100%");
    }
}
