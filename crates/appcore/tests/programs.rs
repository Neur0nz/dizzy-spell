//! The list of running programs keeps its promises whatever runs, starts, ends and is asked of it:
//! a plain model of the last reading says what each line must be. The law of the fuzz target
//! `programs`, which includes this file.

use appcore::procs::{ask, read_name, using};
use appcore::procs::{By, Enter, Id, Key, Line, List, Order, Process, Snapshot, Target};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::sample::Index;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Few of each, so that processes share them: case, a letter that folds to two, blanks, and what
/// all programs of some systems end with.
const NAMES: [&str; 7] = ["fox", "Fox", "web fox", "İx", "x.exe", ".exe", "sh"];
const FILES: [&str; 4] = ["/bin/fox", "/opt/Fox", "/bin/sh", "/"];
const COMMANDS: [&str; 3] = ["fox --as=web", "sh /opt/İx", "x"];
const WORDS: [&str; 9] = [
    "", "fox", "FOX", "web fo", "i", "x sh", "7", "\"fox\" ", "nowhere",
];

/// A process that starts.
#[derive(Clone, Debug)]
pub struct Start {
    /// Few, so that one gets another's.
    pid: u32,
    parent: u32,
    /// Ticks since the one before it: many start within one.
    after: u64,
    name: usize,
    file: Option<usize>,
    title: Option<usize>,
    command: Option<usize>,
    memory: u64,
    cpu: Option<u32>,
    own: bool,
}

#[derive(Clone, Debug)]
pub enum Step {
    /// These end and those start, and it is read anew.
    Read {
        end: Vec<Index>,
        start: Vec<Start>,
        /// The pointer is over the list.
        hold: bool,
        /// Which have the file open that is asked about, if one is.
        holders: Option<Vec<Index>>,
    },
    Search(usize),
    Order(By, bool),
    Select(Index),
    Toggle(Index),
    /// What the selected line stands for is asked to close.
    Close,
    /// `kill:` in place of `ps:`, or back.
    Firm(bool),
    Wait(u64),
}

fn start() -> impl Strategy<Value = Start> + Clone {
    let few = |n: usize| prop_oneof![Just(None), (0..n).prop_map(Some)];
    let memory = prop_oneof![0..4u64, 0..1u64 << 34, Just(u64::MAX)];
    (
        (0..24u32, 0..24u32, 0..2u64),
        (0..NAMES.len(), few(FILES.len()), few(NAMES.len())),
        few(COMMANDS.len()),
        (memory, prop::option::of(0..=1000u32), any::<bool>()),
    )
        .prop_map(|(ids, (name, file, title), command, takes)| Start {
            pid: ids.0,
            parent: ids.1,
            after: ids.2,
            name,
            file,
            title,
            command,
            memory: takes.0,
            cpu: takes.1,
            own: takes.2,
        })
}

pub fn input() -> impl Strategy<Value = Vec<Step>> + Clone {
    let some = || vec(any::<Index>(), 0..4);
    let read = (
        some(),
        vec(start(), 0..8),
        any::<bool>(),
        prop::option::weighted(0.2, some()),
    );
    let read = read.prop_map(|(end, start, hold, holders)| Step::Read {
        end,
        start,
        hold,
        holders,
    });
    let by = prop::sample::select(By::ALL.to_vec());
    let step = prop_oneof![
        5 => read,
        2 => (0..WORDS.len()).prop_map(Step::Search),
        1 => (by, any::<bool>()).prop_map(|(by, reversed)| Step::Order(by, reversed)),
        2 => any::<Index>().prop_map(Step::Select),
        2 => any::<Index>().prop_map(Step::Toggle),
        1 => Just(Step::Close),
        1 => any::<bool>().prop_map(Step::Firm),
        1 => (0..40u64).prop_map(Step::Wait),
    ];
    vec(step, 1..24)
}

/// The list, and what it was told.
struct World {
    list: List,
    runs: Vec<Process>,
    clock: u64,
    now: Instant,
    words: &'static str,
    holders: Option<HashSet<Id>>,
    asked: HashSet<Id>,
}

pub fn property(steps: Vec<Step>) -> Result<(), TestCaseError> {
    let mut w = World {
        list: List::default(),
        runs: Vec::new(),
        clock: 1,
        now: Instant::now(),
        words: "",
        holders: None,
        asked: HashSet::new(),
    };
    for step in steps {
        w.step(step)?;
        w.lines_are_of_what_runs()?;
        w.programs_are_those_of_the_model()?;
    }
    Ok(())
}

impl World {
    fn step(&mut self, step: Step) -> Result<(), TestCaseError> {
        let before: Vec<Line> = self.list.lines().to_vec();
        let selected = self.selected();
        let chosen = self.list.chosen();
        let stood = selected.as_ref().map(|k| self.list.targets(k));
        match step {
            Step::Read {
                end,
                start,
                hold,
                holders,
            } => {
                self.change(end, start);
                let of = |all: Vec<Index>| {
                    let some = all.iter().filter(|_| !self.runs.is_empty());
                    some.map(|i| i.get(&self.runs).id).collect::<HashSet<Id>>()
                };
                self.holders = holders.map(of);
                self.list.holders = self.holders.clone();
                self.list.take(self.snapshot(), hold, self.now);
                let total = (Some(self.clock as u32), (self.clock, 1 << 34));
                prop_assert_eq!(self.list.total(), Some(total));
                if hold || chosen || self.list.firm {
                    self.keeps_places(&before)?;
                } else {
                    self.is_sorted()?;
                    self.is_as_new()?;
                }
                // What the person chose, or Enter would close, is never another.
                if chosen || self.list.firm && selected.is_some() {
                    let now = self.selected();
                    prop_assert!(now.is_none() || now == selected, "{now:?} for {selected:?}");
                    // Nor one of the same name that started since.
                    let runs = |t: &Target| self.runs.iter().any(|p| p.id == t.id);
                    prop_assert!(now.is_none() || stood.unwrap().iter().any(runs));
                }
            }
            Step::Search(i) => {
                self.words = WORDS[i];
                if self.list.search(self.words, None, self.now) {
                    self.is_sorted()?;
                    prop_assert!(!self.list.chosen());
                }
                prop_assert_eq!(self.list.searches(), !self.words.is_empty());
            }
            Step::Order(by, reversed) => {
                self.list.set_order(Order { by, reversed }, self.now);
                self.is_sorted()?;
                if chosen {
                    prop_assert_eq!(self.selected(), selected);
                }
            }
            Step::Select(_) | Step::Toggle(_) if before.is_empty() => {}
            Step::Select(i) => {
                let i = i.index(before.len());
                self.list.select(i);
                prop_assert_eq!(self.list.selected(), Some((i, &before[i])));
            }
            Step::Toggle(i) => {
                let i = i.index(before.len());
                let head = before[..=i].iter().rposition(|l| !l.under()).unwrap();
                self.list.toggle(i, self.now);
                let line = &self.list.lines()[head];
                prop_assert_eq!(&line.key, &before[head].key);
                prop_assert_eq!(line.open, before[head].open.map(|open| !open));
                self.keeps_places(&before)?;
            }
            Step::Close => {
                if let Some(key) = &selected {
                    let targets = self.list.targets(key);
                    self.asked.extend(targets.iter().map(|t| t.id));
                    self.list.asked(&targets, self.now);
                    self.keeps_places(&before)?;
                    let line = self.list.selected().map(|(_, l)| l);
                    prop_assert!(line.is_some_and(|l| l.key == *key && l.asked.is_some()));
                }
            }
            Step::Firm(firm) => self.list.firm = firm,
            Step::Wait(seconds) => self.now += Duration::from_secs(seconds),
        }
        Ok(())
    }

    fn selected(&self) -> Option<Key> {
        self.list.selected().map(|(_, l)| l.key.clone())
    }

    fn change(&mut self, end: Vec<Index>, start: Vec<Start>) {
        for i in end {
            if !self.runs.is_empty() {
                self.runs.swap_remove(i.index(self.runs.len()));
            }
        }
        for s in start {
            self.clock += s.after;
            self.runs.retain(|p| p.id.pid != s.pid);
            self.runs.push(Process {
                id: Id {
                    pid: s.pid,
                    started: self.clock,
                },
                parent: s.parent,
                name: NAMES[s.name].into(),
                title: s.title.map(|t| NAMES[t].into()),
                exe: s.file.map(|f| Path::new(FILES[f]).into()),
                command: s.command.map(|c| COMMANDS[c].into()),
                memory: s.memory,
                cpu: s.cpu,
                own: s.own,
            });
        }
    }

    fn snapshot(&self) -> Arc<Snapshot> {
        Arc::new(Snapshot {
            processes: self.runs.clone(),
            cpu: Some(self.clock as u32),
            memory: (self.clock, 1 << 34),
        })
    }

    fn heads(&self) -> impl Iterator<Item = &Line> {
        self.list.lines().iter().filter(|l| !l.under())
    }

    /// The processes that a line stands for; none if one of them has ended.
    fn processes(&self, targets: &[Target]) -> Option<Vec<&Process>> {
        let of = |t: &Target| self.runs.iter().find(|p| p.id == t.id);
        targets.iter().map(of).collect()
    }

    /// Each line says what the processes that it stands for say, which are in no other.
    fn lines_are_of_what_runs(&self) -> Result<(), TestCaseError> {
        let all = self.list.lines();
        let keys: HashSet<&Key> = all.iter().map(|l| &l.key).collect();
        prop_assert_eq!(keys.len(), all.len(), "a line is there twice");
        let mut seen = HashSet::new();
        let mut lines = all.iter().peekable();
        while let Some(line) = lines.next() {
            let targets = self.list.targets(&line.key);
            prop_assert_eq!(targets.len(), line.count);
            prop_assert!(targets.iter().any(|t| t.root), "no root: {line:?}");
            let of = self.processes(&targets);
            prop_assert!(of.is_some(), "{line:?} has one that ended");
            let of = of.unwrap();
            prop_assert!(of.iter().all(|p| seen.insert(p.id)), "in two lines");
            let memory = of.iter().fold(0u64, |sum, p| sum.saturating_add(p.memory));
            prop_assert_eq!(line.memory, memory);
            let cpu = of.iter().filter_map(|p| p.cpu).reduce(|a, b| a + b);
            prop_assert_eq!(line.cpu, cpu);
            prop_assert_eq!(line.own, of.iter().all(|p| p.own));
            prop_assert!(!line.name.is_empty());
            let asked = of.iter().any(|p| self.asked.contains(&p.id));
            prop_assert!(asked || line.asked.is_none());
            prop_assert_eq!(line.open.is_some(), line.count > 1);
            // Under it, if it is open, is each of them.
            let mut under = HashSet::new();
            while let Some(one) = lines.next_if(|l| l.under()) {
                let Key::One(id) = one.key else {
                    unreachable!()
                };
                prop_assert_eq!(one.pid, Some(id.pid));
                under.insert(id);
            }
            let each: HashSet<Id> = match line.open {
                Some(true) => targets.iter().map(|t| t.id).collect(),
                _ => HashSet::new(),
            };
            prop_assert_eq!(under, each);
        }
        prop_assert_eq!(self.list.shown(), (seen.len(), self.heads().count()));
        if let Some((at, line)) = self.list.selected() {
            prop_assert_eq!(&all[at], line);
        }
        Ok(())
    }

    /// Which processes each line stands for, and which of them no other of its own started, worked
    /// out from the rules alone: what one file runs and started itself is one program, and what
    /// hides its file goes with the nearest above it of its name and user.
    fn programs_are_those_of_the_model(&self) -> Result<(), TestCaseError> {
        if !self.list.is_read() {
            return Ok(());
        }
        let parent = |p: &Process| {
            let mut all = self.runs.iter();
            let up = all.find(|up| up.id.pid == p.parent && up.id != p.id)?;
            (up.id.started <= p.id.started).then_some(up)
        };
        let above = |p: &Process| {
            let Some(exe) = &p.exe else {
                let mut up = parent(p);
                for _ in 0..16 {
                    let one = up?;
                    if one.name == p.name && one.own == p.own {
                        return Some(one).filter(|one| one.id != p.id);
                    }
                    up = parent(one);
                }
                return None;
            };
            parent(p).filter(|up| up.exe.as_ref() == Some(exe))
        };
        let words = self.words.replace('"', "").to_lowercase();
        let matches = |p: &Process| {
            let file = p.exe.as_ref().map(|e| e.to_string_lossy());
            let says = [
                Some(&*p.name),
                p.title.as_deref(),
                p.command.as_deref(),
                file.as_deref(),
            ];
            let says = says.map(|s| s.unwrap_or_default().to_lowercase());
            let mut words = words.split_whitespace();
            words.all(|w| w == p.id.pid.to_string() || says.iter().any(|s| s.contains(w)))
        };
        let mut tops = Vec::new();
        for p in &self.runs {
            let (mut top, mut steps) = (p, 0);
            while let Some(up) = above(top) {
                top = up;
                steps += 1;
                // Each started by the other, which no rule has an answer for.
                if steps > self.runs.len() {
                    return Ok(());
                }
            }
            tops.push((p, top));
        }
        let holds = |top: Id| {
            let of = |ids: &HashSet<Id>| {
                let mut of = tops.iter().filter(|(_, t)| t.id == top);
                of.any(|(p, _)| ids.contains(&p.id))
            };
            self.holders.as_ref().is_none_or(of)
        };
        let mut want: HashMap<_, BTreeSet<Id>> = HashMap::new();
        for (p, top) in &tops {
            if (matches(p) || matches(top)) && holds(top.id) {
                let program = want.entry((&top.exe, &top.name)).or_default();
                program.insert(p.id);
            }
        }
        let mut is = BTreeSet::new();
        for line in self.heads() {
            let targets = self.list.targets(&line.key);
            let ids: BTreeSet<Id> = targets.iter().map(|t| t.id).collect();
            for t in &targets {
                let p = self.runs.iter().find(|p| p.id == t.id).unwrap();
                let started = above(p).is_some_and(|up| ids.contains(&up.id));
                prop_assert_eq!(t.root, !started, "{:?} of {:?}", t, line);
            }
            is.insert(ids);
        }
        prop_assert_eq!(is, want.into_values().collect::<BTreeSet<_>>());
        Ok(())
    }

    /// Those that were there are in their old order, and those that came are after them.
    fn keeps_places(&self, before: &[Line]) -> Result<(), TestCaseError> {
        let old = |l: &Line| before.iter().position(|b| b.key == l.key);
        let places = self.heads().map(|l| old(l).unwrap_or(usize::MAX));
        let places: Vec<usize> = places.collect();
        prop_assert!(places.is_sorted(), "{places:?}");
        Ok(())
    }

    /// Without words the lines are in the order that was asked for.
    fn is_sorted(&self) -> Result<(), TestCaseError> {
        let Order { by, reversed } = self.list.order();
        let compare = |a: &&Line, b: &&Line| match by {
            By::Name => a.name.to_lowercase() <= b.name.to_lowercase(),
            By::Cpu => a.cpu >= b.cpu,
            By::Memory => a.memory >= b.memory,
        };
        let mut heads: Vec<&Line> = self.heads().collect();
        if reversed {
            heads.reverse();
        }
        let sorted = heads.is_sorted_by(compare);
        prop_assert!(sorted || !self.words.is_empty());
        Ok(())
    }

    /// Nothing held, the list is what one that never saw the past makes of the same reading.
    fn is_as_new(&self) -> Result<(), TestCaseError> {
        let mut new = List::default();
        new.set_order(self.list.order(), self.now);
        new.holders = self.holders.clone();
        new.search(self.words, None, self.now);
        new.take(self.snapshot(), false, self.now);
        let plain = |l: &Line| Line {
            asked: None,
            open: None,
            ..l.clone()
        };
        let want: Vec<Line> = new.lines().iter().map(plain).collect();
        let is: Vec<Line> = self.heads().map(plain).collect();
        prop_assert_eq!(is, want);
        Ok(())
    }
}

/// Text in the query line.
pub fn line() -> impl Strategy<Value = String> + Clone {
    let known = vec![
        "ps", "KILL", "proc", "using", ":", "\"", " ", "\u{a0}", "/a b", "é", "פד",
    ];
    let known = prop::sample::select(known).prop_map(str::to_string);
    vec(prop_oneof![known, ".{0,3}"], 0..8).prop_map(|parts| parts.concat())
}

/// What is asked is what is written, and the line for a file asks for that file.
pub fn line_is_read(line: String) -> Result<(), TestCaseError> {
    if let Some(a) = ask(&line) {
        let name = &line[a.name.0..a.name.1];
        prop_assert!(name.ends_with(':') && line[..a.name.0].trim().is_empty());
        prop_assert_eq!(a.words, a.words.trim());
        let closes = name.eq_ignore_ascii_case("kill:");
        prop_assert_eq!(a.enter == Enter::Closes, closes);
        // With a colon before it, it is the same.
        let mut colon = format!(":{}", line.trim_start());
        read_name(&mut colon, None);
        let again = ask(&colon).map(|b| (b.words, b.file));
        prop_assert_eq!(again, Some((a.words, a.file)));
    }
    // No name on Windows has a quote.
    let path = format!("/{line}");
    if !(cfg!(windows) && path.contains('"')) {
        let line = using(Path::new(&path));
        let asked = ask(&line).unwrap();
        prop_assert_eq!((asked.file, asked.words), (Some(&*path), ""));
    }
    Ok(())
}

/// The entry point of the fuzz target.
pub fn fuzz_one(data: &[u8]) {
    testkit::run_bytes(data, input(), property);
    testkit::run_bytes(data, line(), line_is_read);
    if let Ok(text) = std::str::from_utf8(data) {
        line_is_read(text.into()).unwrap();
    }
}

proptest! {
    #![proptest_config(testkit::config(2000))]

    #[test]
    fn lines_are_what_runs(steps in input()) {
        property(steps)?;
    }

    #[test]
    fn a_line_asks_for_what_it_says(text in line()) {
        line_is_read(text)?;
    }
}

#[test]
fn saved_fuzz_inputs_still_pass() {
    testkit::replay_bytes("programs", fuzz_one);
}
