//! What the disk space window has set aside to delete together (`appcore::aside`): the strip
//! above its bottom bar, the list of it, and the one step that sends all of it to the bin.
//!
//! Nothing goes on one press unless all of it goes to a bin that takes it and is as it was when
//! it was set aside. Anything else is said first, with the no highlighted: what would be deleted
//! for good, what a cloud service would delete elsewhere too, what changed, and very large
//! batches. The yes carries exactly the list that was asked about, and each entry is looked at
//! once more just before it goes.
//!
//! Setting aside is instant, with the size the index has. What is said and compared before a
//! delete is measured on the disk: the index leaves names and places out (`.git`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use engine::{Engine, QueryWatch};
use iced::widget::{button, column, container, row, tooltip, Space};
use iced::{Alignment, Element, Length, Padding, Task};

use appcore::aside::{self, Aside, Changed, Held, Kept};
use appcore::tidy::{Extra, Known};

use crate::ease::Eases as _;
use crate::recycle::{self, Bin, Measured, Synced};
use crate::tokens::{self as tk, Tokens};
use crate::view::{cut_label, file_icon, hfill, hline, label, mid, quiet, secondary, Cut};
use crate::{blocking, data, finishing, group, space, store, styles, system};
use crate::{Batch, Message, Press, SANS_SEMIBOLD};

type El<'a> = Element<'a, Message>;

#[derive(Default)]
pub struct Tray {
    held: Aside,
    /// What may not be set aside, once it is read.
    places: Option<Arc<Places>>,
    /// The list of what is set aside shows, and which line of it is selected.
    pub review: bool,
    at: usize,
    stage: Stage,
    /// The plans asked for, counted: one made for a list that changed since is dropped.
    seq: u64,
    /// Where a batch keeps what it could not do, for a window opened later: this one may be
    /// closed by then.
    dir: Option<PathBuf>,
    /// What an earlier batch kept there.
    last: Vec<String>,
}

#[derive(Debug)]
pub struct Places {
    pub kept: Kept,
    pub synced: Vec<Synced>,
    /// What suggestions go by.
    pub known: Known,
}

#[derive(Default)]
enum Stage {
    #[default]
    Idle,
    /// The list is compared with the disk before anything goes.
    Checking(#[allow(dead_code)] Checking),
    /// Asked, and whether the yes is highlighted.
    Asks(Box<Plan>, bool),
    /// On its way, this many entries.
    Going(usize),
    Done(Box<Done>),
}

/// Going through large folders takes a while: dropped with its stage, it ends the walk.
struct Checking(Arc<QueryWatch>);

impl Drop for Checking {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// What one press would do.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Plan {
    /// To the bin, and deleted for good.
    bin: Vec<Held>,
    gone: Vec<Held>,
    /// What to say before, a line each.
    notes: Vec<String>,
    /// What is not what it was when it was set aside: off the list.
    off: Vec<PathBuf>,
    /// What was in the folders that are deleted for good (`Measured::print`).
    prints: HashMap<PathBuf, u64>,
}

/// What became of a plan.
#[derive(Debug, Clone, Default)]
pub struct Done {
    binned: Vec<PathBuf>,
    deleted: Vec<PathBuf>,
    bytes: u64,
    /// Why some are still there.
    trouble: Vec<String>,
    /// When it began: what the bin holds under these names from before is not brought back.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    since: Option<SystemTime>,
}

impl Done {
    /// What is not where it was any more.
    pub fn gone(&self) -> Vec<PathBuf> {
        [&self.binned[..], &self.deleted].concat()
    }
}

#[derive(Debug, Clone)]
pub enum Msg {
    Places(Arc<Places>),
    /// Set the selected entry aside, or take it back.
    Toggle,
    Hold(Box<Result<Held, String>>),
    /// Set all of these aside, and what came of that: why some were not.
    All(Vec<Picked>),
    Held(Vec<Held>, Option<String>),
    Drop(PathBuf),
    Clear,
    Review(bool),
    Select(usize),
    /// Send all of it to the bin, or delete it for good.
    Go {
        for_good: bool,
    },
    Planned(u64, Box<Plan>),
    Yes,
    No,
    Done(Box<Done>),
    /// Put away what became of the last one.
    Seen,
    /// What a batch could not do after its window was closed.
    Left(Vec<String>),
    ShowBin,
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Restore,
    /// Things came back from the bin, or why not all did.
    Back(Option<String>),
    #[cfg_attr(not(windows), allow(dead_code))]
    Empty,
    Said(Option<String>),
}

/// An entry of the window.
#[derive(Debug, Clone)]
pub struct Picked {
    pub path: PathBuf,
    pub size: u64,
    /// The bytes and files of a folder that were measured beside the index.
    pub beside: (u64, u64),
    /// Where it goes because it is the same as another file: that is to stay so.
    pub copy: Option<Box<Extra>>,
}

fn say(m: Msg) -> Message {
    Message::Space(space::Msg::Tray(m))
}

fn name(path: &Path) -> String {
    let name = path.file_name().unwrap_or(path.as_os_str());
    data::shown(&name.to_string_lossy()).into_owned()
}

fn items(n: usize) -> String {
    crate::counted(n as u64, "item")
}

/// The first few of `paths` by name, and how many more.
fn names(paths: &[&Path]) -> String {
    const SAID: usize = 3;
    let mut s: Vec<String> = paths.iter().take(SAID).map(|p| name(p)).collect();
    if paths.len() > SAID {
        s.push(format!("{} more", group((paths.len() - SAID) as u64)));
    }
    s.join(", ")
}

/// `words` as one list: "a, b and c".
fn and(mut words: Vec<String>) -> String {
    match words.pop() {
        Some(last) if !words.is_empty() => format!("{} and {last}", words.join(", ")),
        last => last.unwrap_or_default(),
    }
}

/// What to say of a folder on the list by what the disk says it holds: `held` bytes were known
/// of it, `beside` of them from a measure, and `for_good` it does not go to a bin.
fn of_folder(name: &str, held: u64, beside: u64, now: &Measured, for_good: bool) -> Vec<String> {
    let mut v = Vec::new();
    let differs = match beside {
        0 => aside::drifted(held, now.bytes),
        // The space files take, which is more than how long they are: only growth can be told.
        _ => now.bytes > held && aside::drifted(held, now.bytes),
    };
    let explained = !aside::drifted(held + now.left_out_bytes, now.bytes);
    let told = beside > 0;
    if !now.left_out.is_empty() && (for_good || differs && explained && !told) {
        const SAID: usize = 3;
        let left_out = now.left_out.iter();
        let mut words: Vec<String> = left_out
            .take(SAID)
            .map(|n| data::shown(&n.to_string_lossy()).into_owned())
            .collect();
        if now.left_out.len() > SAID {
            words.push(format!(
                "{} more",
                group((now.left_out.len() - SAID) as u64)
            ));
        }
        v.push(format!(
            "{name} also holds {}, which searches leave out: {} in all.",
            and(words),
            data::size(now.left_out_bytes)
        ));
    }
    if differs && (now.left_out.is_empty() || !explained || told) {
        v.push(format!(
            "{name} holds {} now. It held {} when you set it aside.",
            data::size(now.bytes),
            data::size(held)
        ));
    }
    if now.unread > 0 {
        v.push(format!(
            "Not all of {name} can be read: it holds at least {}.",
            data::size(now.bytes)
        ));
    }
    match now.online {
        0 => {}
        1 => v.push(format!(
            "1 file in {name} is kept online only and frees no space here."
        )),
        n => v.push(format!(
            "{} files in {name} are kept online only and free no space here.",
            group(n)
        )),
    }
    v
}

/// Read what may never be set aside. Waits for the disk.
fn places(engine: &Engine) -> Places {
    let own = [engine.index_folder().map(|f| f.now), store::default_dir()];
    let own: Vec<PathBuf> = own.into_iter().flatten().collect();
    let synced = recycle::synced();
    let known = Known::here();
    let emptied = [&known.temp[..], &known.dumps].concat();
    Places {
        kept: recycle::kept(&own, &synced).but(&known.caches, &emptied),
        synced,
        known,
    }
}

/// The places nothing is deleted from.
pub(crate) fn kept(engine: &Engine) -> Kept {
    places(engine).kept
}

/// The bytes and files of the folder at `path` by the index, whatever a search leaves of it.
/// What is online only counts, as it does when the folder is measured before it goes.
fn total(space: Option<&engine::Space>, path: &Path) -> Option<(u64, u64)> {
    let space = space?;
    let folder = space.folder(path)?;
    let (bytes, files) = space.total(folder);
    Some((bytes + space.online(folder), files))
}

/// `picked` as something set aside, or why it may not be. `space` is the index as it is now.
fn hold(space: Option<&engine::Space>, picked: Picked, kept: &Kept) -> Result<Held, String> {
    let Picked {
        path,
        size,
        beside,
        copy,
    } = picked;
    let (bytes, files) = match (total(space, &path), beside) {
        // A file.
        (None, (_, 0)) => (size, 1),
        (all, (bytes, files)) => {
            let all = all.unwrap_or_default();
            (all.0 + bytes, all.1 + files)
        }
    };
    let held = recycle::hold(&path, bytes, files, kept)?;
    if let Some(c) = copy {
        let other = recycle::stamp(&c.other).ok().flatten();
        if held.stamp != c.stamp || other != Some(c.other_stamp) {
            return Err(format!(
                "{} or {}, which it was a copy of, changed since they were compared",
                name(&path),
                name(&c.other)
            ));
        }
    }
    Ok(Held {
        beside: beside.0,
        ..held
    })
}

/// Compare `held` with the disk and say what one press would do. `bin` says what the bin of a
/// path's drive takes. Goes through every folder on the list, which can take long: `stop` ends
/// it, and what it then gives is not to be used.
fn plan(
    index: Option<&engine::Space>,
    held: Vec<Held>,
    places: &Places,
    for_good: bool,
    bin: impl Fn(&Path) -> Bin,
    stop: impl Fn() -> bool,
) -> Plan {
    let mut plan = Plan::default();
    let mut much = Aside::default();
    let mut drives: Vec<(recycle::Room, u64)> = Vec::new();
    let (mut gone, mut changed) = (Vec::new(), Vec::new());
    let (mut folders, mut online, mut large, mut binless) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut clouds: Vec<(&str, usize)> = Vec::new();
    for h in &held {
        if stop() {
            return Plan::default();
        }
        let (was, beside) = (h.bytes, h.beside);
        let stamp = recycle::stamp(&h.path).ok().flatten();
        if let Err(why) = aside::check(h, stamp.as_ref(), None) {
            match why {
                Changed::Gone => gone.push(h.path.as_path()),
                _ => changed.push(h.path.as_path()),
            }
            plan.off.push(h.path.clone());
            continue;
        }
        // Its place may be another one by now: a folder above it became a link.
        let Ok(mut h) = recycle::hold(&h.path, h.bytes, h.files, &places.kept) else {
            changed.push(h.path.as_path());
            plan.off.push(h.path.clone());
            continue;
        };
        let now = h.stamp.is_dir.then(|| {
            let mapped = |p: &Path| index.is_some_and(|s| s.folder(p).is_some());
            recycle::measure(&h.path, mapped, &stop)
        });
        if let Some(now) = &now {
            (h.bytes, h.files, h.online) = (now.bytes, now.files, now.online_bytes);
        }
        let real = recycle::real(&h.path).unwrap_or_else(|_| h.path.clone());
        let mut synced = places.synced.iter();
        if let Some(s) = synced.find(|s| oskit::path::below(&real, &s.folder)) {
            match clouds.iter_mut().find(|(name, _)| *name == s.service) {
                Some((_, n)) => *n += 1,
                None => clouds.push((&s.service, 1)),
            }
        }
        if h.stamp.online {
            online.push(h.path.clone());
        }
        much.add([h.clone()]);
        // What is online only never reaches the bin.
        let bytes = h.bytes - h.online;
        let stays = !for_good
            && match bin(&h.path) {
                Bin::Refuses => {
                    binless.push(h.path.clone());
                    false
                }
                Bin::Takes(Some(room)) if bytes > room.most => {
                    large.push(h.path.clone());
                    false
                }
                Bin::Takes(None) => true,
                Bin::Takes(Some(room)) => {
                    match drives.iter_mut().find(|(r, _)| *r == room) {
                        Some((_, sum)) => *sum += bytes,
                        None => drives.push((room, bytes)),
                    }
                    true
                }
            };
        if let Some(now) = now {
            folders.extend(of_folder(&name(&h.path), was, beside, &now, !stays));
            if !stays {
                plan.prints.insert(h.path.clone(), now.print);
            }
        }
        match stays {
            true => plan.bin.push(h),
            false => plan.gone.push(h),
        }
    }

    let bin = system::TRASH;
    let notes = &mut plan.notes;
    let of = |v: &[PathBuf]| names(&v.iter().map(PathBuf::as_path).collect::<Vec<_>>());
    if for_good && !plan.gone.is_empty() {
        notes.push(format!(
            "Deleted for good: they do not go to the {bin}, and cannot be brought back."
        ));
    }
    if !binless.is_empty() {
        notes.push(format!(
            "Deleted for good, because their drive has no {bin}: {}.",
            of(&binless)
        ));
    }
    if !large.is_empty() {
        notes.push(format!(
            "Deleted for good, because they are larger than the {bin} holds: {}.",
            of(&large)
        ));
    }
    if drives.iter().any(|(room, sum)| *sum > room.left) {
        notes.push(format!(
            "The {bin} has not enough room: the oldest things in it are deleted for good."
        ));
    }
    for (service, n) in clouds {
        notes.push(format!(
            "{} in {service}: deleted there and on your other devices too. To bring them back, \
             use the bin on {service}\u{2019}s website.",
            items(n)
        ));
    }
    if !online.is_empty() {
        notes.push(format!(
            "Kept online only, so they free no space here: {}.",
            of(&online)
        ));
    }
    notes.extend(folders);
    if !changed.is_empty() {
        notes.push(format!(
            "Changed since you set them aside, so they stay: {}.",
            names(&changed)
        ));
    }
    if !gone.is_empty() {
        notes.push(format!("Not there any more: {}.", names(&gone)));
    }
    if much.is_much() {
        notes.push(format!(
            "This is a lot at once: {} files, {}.",
            group(much.files()),
            data::size(much.bytes())
        ));
    }
    plan
}

/// Whether `h` may still go, or why not. `asked`: the person may have taken a while to say yes,
/// so a folder is measured again. One that goes for good, whose files had `print`, is to hold
/// the very same; one that goes to the bin can be brought back, and may differ a little.
fn still(h: &Held, asked: bool, print: Option<u64>) -> Result<(), String> {
    let stamp = recycle::stamp(&h.path).ok().flatten();
    let now = (asked && h.stamp.is_dir).then(|| recycle::measure(&h.path, |_| false, || false));
    let same = match (&now, print) {
        (Some(now), Some(print)) => now.print == print,
        _ => true,
    };
    if !same || aside::check(h, stamp.as_ref(), now.map(|n| n.bytes)).is_err() {
        let name = name(&h.path);
        return Err(format!("{name} changed just now and was left alone"));
    }
    Ok(())
}

/// Whether nothing got mounted in `h` by now, or why it stays.
fn unmounted(h: &Held) -> Result<(), String> {
    match recycle::mounted(&h.path) {
        None => Ok(()),
        Some(at) => Err(format!(
            "{} was left alone: another drive or folder is mounted at {}",
            name(&h.path),
            at.display()
        )),
    }
}

/// Do what `plan` says. Each entry is looked at once more first.
fn carry_out(plan: Plan) -> Done {
    let mut done = Done {
        since: Some(SystemTime::now()),
        ..Done::default()
    };
    // Without a question it was all measured just now.
    let asked = !plan.notes.is_empty();
    let mut ok = |r: Result<(), String>| r.map_err(|why| done.trouble.push(why)).is_ok();
    let mut bin = plan.bin;
    bin.retain(|h| ok(still(h, asked, None)));
    bin.retain(|h| ok(unmounted(h)));

    let paths: Vec<PathBuf> = bin.iter().map(|h| h.path.clone()).collect();
    let said = recycle::move_all(&paths);
    let left = recycle::left(&paths);
    if !left.is_empty() {
        let left: Vec<&Path> = left.iter().map(PathBuf::as_path).collect();
        let why = said.err().map(|e| format!(" ({e})")).unwrap_or_default();
        done.trouble
            .push(format!("Not moved: {}{why}", names(&left)));
    }
    for h in bin.iter().filter(|h| !left.contains(&h.path)) {
        done.bytes += h.frees();
        done.binned.push(h.path.clone());
    }
    for h in plan.gone {
        let print = plan.prints.get(&h.path).copied();
        if let Err(why) = still(&h, asked, print).and_then(|()| unmounted(&h)) {
            done.trouble.push(why);
            continue;
        }
        match recycle::delete(&h.path) {
            Ok(()) => {
                done.bytes += h.frees();
                done.deleted.push(h.path);
            }
            Err(e) => {
                let why = format!("Could not delete all of {}: {e}", name(&h.path));
                done.trouble.push(why);
            }
        }
    }
    done
}

impl Tray {
    /// Read what may not be set aside, and what an earlier batch left in `dir`.
    pub fn open(&mut self, engine: &Engine, dir: Option<PathBuf>) -> Task<Message> {
        self.dir = dir;
        let engine = engine.clone();
        let places = blocking(move || Arc::new(places(&engine)), |p| say(Msg::Places(p)));
        Task::batch([places, self.take_left(Vec::new())])
    }

    /// Read what batches left in the file, which is then gone. `said` shows already.
    fn take_left(&self, said: Vec<String>) -> Task<Message> {
        let Some(dir) = self.dir.clone() else {
            return Task::none();
        };
        let take = move || {
            let mut left = store::take_left(&dir);
            left.retain(|l| !said.contains(l));
            left
        };
        finishing(take, |left| say(Msg::Left(left)))
    }

    /// What may not be set aside, once it is read.
    pub fn places(&self) -> Option<&Arc<Places>> {
        self.places.as_ref()
    }

    /// Whether `path` may be offered to be set aside.
    pub fn offers(&self, path: &Path) -> bool {
        let known = self.places.as_ref();
        known.is_some_and(|p| p.kept.offers(path)) && !matches!(self.stage, Stage::Going(_))
    }

    /// Whether `path` goes with what is set aside: `Some(true)` as an entry of its own.
    pub fn holds(&self, path: &Path) -> Option<bool> {
        self.held.holds(path)
    }

    /// Whether `picked` is a copy of what is set aside: then it stays.
    fn last_copy(&self, picked: &Picked) -> bool {
        let copy = picked.copy.as_ref();
        copy.is_some_and(|c| self.holds(&c.other).is_some())
    }

    /// Whether the strip shows.
    fn shows(&self) -> bool {
        !self.held.is_empty() || !self.last.is_empty() || !matches!(self.stage, Stage::Idle)
    }

    /// The list changed: a plan made for it before is not for it any more.
    fn touched(&mut self) {
        self.seq += 1;
        if !matches!(self.stage, Stage::Going(_)) {
            self.stage = Stage::Idle;
        }
        self.at = self.at.min(self.held.items().len().saturating_sub(1));
        self.review &= !self.held.is_empty();
    }

    pub fn update(&mut self, m: Msg, engine: &Engine, selected: Option<Picked>) -> Task<Message> {
        // What is on its way is not touched.
        let going = matches!(self.stage, Stage::Going(_));
        match m {
            Msg::Places(p) => self.places = Some(p),
            Msg::Toggle => {
                let Some(picked) = selected.filter(|_| !going) else {
                    return Task::none();
                };
                match self.holds(&picked.path) {
                    Some(true) => return self.update(Msg::Drop(picked.path), engine, None),
                    Some(false) => return Task::none(),
                    None => {}
                }
                if self.last_copy(&picked) {
                    let why = "The file it is a copy of is set aside already.";
                    return Task::done(say(Msg::Said(Some(why.into()))));
                }
                let Some(places) = self.places.clone() else {
                    return Task::none();
                };
                let engine = engine.clone();
                return blocking(
                    move || {
                        let space = engine.space(&QueryWatch::default());
                        Box::new(hold(space.as_ref(), picked, &places.kept))
                    },
                    |held| say(Msg::Hold(held)),
                );
            }
            Msg::Hold(held) => match *held {
                Ok(_) if going => {}
                Ok(h) => {
                    if self.held.add([h]) {
                        self.touched();
                    }
                }
                Err(why) => return Task::done(say(Msg::Said(Some(why)))),
            },
            Msg::All(mut all) if !going => {
                all.retain(|p| self.holds(&p.path).is_none() && !self.last_copy(p));
                let Some(places) = self.places.clone().filter(|_| !all.is_empty()) else {
                    return Task::none();
                };
                let engine = engine.clone();
                return blocking(
                    move || {
                        let space = engine.space(&QueryWatch::default());
                        let (mut held, mut not) = (Vec::new(), Vec::new());
                        for p in all {
                            match hold(space.as_ref(), p, &places.kept) {
                                Ok(h) => held.push(h),
                                Err(why) => not.push(why),
                            }
                        }
                        let first = not.first().cloned();
                        let why = first.map(|why| match not.len() {
                            1 => why,
                            n => format!("{} were not set aside. {why}", items(n)),
                        });
                        (held, why)
                    },
                    |(held, why)| say(Msg::Held(held, why)),
                );
            }
            Msg::Held(held, why) => {
                if !going && self.held.add(held) {
                    self.touched();
                }
                if why.is_some() {
                    return Task::done(say(Msg::Said(why)));
                }
            }
            Msg::Drop(path) if !going => {
                if self.held.remove([&path]) {
                    self.touched();
                }
            }
            Msg::Clear if !going => {
                self.held.clear();
                self.touched();
            }
            Msg::Review(on) => {
                self.review = on && !self.held.is_empty();
                self.at = 0;
            }
            Msg::Select(i) => self.at = i.min(self.held.items().len().saturating_sub(1)),
            Msg::Go { for_good } if !going && !self.held.is_empty() => {
                let Some(places) = self.places.clone() else {
                    return Task::none();
                };
                let watch = Arc::new(QueryWatch::default());
                self.stage = Stage::Checking(Checking(watch.clone()));
                self.seq += 1;
                let (seq, held, engine) = (self.seq, self.held.items().to_vec(), engine.clone());
                return blocking(
                    move || {
                        let index = engine.space(&watch);
                        let (bin, stop) = (recycle::bin, || watch.stopped());
                        Box::new(plan(index.as_ref(), held, &places, for_good, bin, stop))
                    },
                    move |plan| say(Msg::Planned(seq, plan)),
                );
            }
            Msg::Planned(seq, plan) => {
                if seq != self.seq || !matches!(self.stage, Stage::Checking(_)) {
                    return Task::none();
                }
                self.held.remove(&plan.off);
                self.review &= !self.held.is_empty();
                self.at = 0;
                // Sizes as they are now.
                self.held.renew(plan.bin.iter().chain(&plan.gone));
                if plan.notes.is_empty() {
                    return self.start(*plan, engine);
                }
                self.stage = Stage::Asks(plan, false);
            }
            Msg::Yes => {
                // A second press may come before the question is off the screen.
                if let Stage::Asks(plan, _) = &mut self.stage {
                    let plan = std::mem::take(&mut **plan);
                    return self.start(plan, engine);
                }
            }
            Msg::No if !going => self.stage = Stage::Idle,
            Msg::Seen => {
                if matches!(self.stage, Stage::Done(_)) {
                    self.stage = Stage::Idle;
                }
                self.last.clear();
            }
            Msg::Left(left) => self.last.extend(left),
            Msg::Done(done) => {
                self.held.remove(done.binned.iter().chain(&done.deleted));
                self.stage = Stage::Idle;
                self.touched();
                let said = done.trouble.clone();
                self.stage = Stage::Done(done);
                if !said.is_empty() {
                    return self.take_left(said);
                }
            }
            Msg::ShowBin => return said(recycle::show),
            Msg::Restore =>
            {
                #[cfg(target_os = "linux")]
                if let Stage::Done(done) = &self.stage {
                    let (paths, since) = (done.binned.clone(), done.since);
                    self.stage = Stage::Idle;
                    let restore = move || {
                        let since = since.ok_or("Nothing was moved")?;
                        let n = recycle::restore(&paths, since)?;
                        match n == paths.len() {
                            true => Ok(()),
                            false => Err(format!("Only {} came back", items(n))),
                        }
                    };
                    return finishing(move || restore().err(), |why| say(Msg::Back(why)));
                }
            }
            Msg::Empty => {
                #[cfg(windows)]
                return said(recycle::empty);
            }
            // The window says it (`space_update`).
            Msg::Said(_) | Msg::Back(_) => {}
            Msg::All(_) | Msg::Drop(_) | Msg::Clear | Msg::Go { .. } | Msg::No => {}
        }
        Task::none()
    }

    fn start(&mut self, plan: Plan, engine: &Engine) -> Task<Message> {
        let n = plan.bin.len() + plan.gone.len();
        if n == 0 {
            self.stage = Stage::Idle;
            return Task::none();
        }
        self.stage = Stage::Going(n);
        // Counted from now: stopping waits for it, even if its worker has not started.
        let batch = Batch::start();
        let (dir, engine) = (self.dir.clone(), engine.clone());
        blocking(
            move || {
                let _batch = batch;
                let done = carry_out(plan);
                engine.gone(&done.binned);
                engine.gone(&done.deleted);
                if let Some(dir) = dir.filter(|_| !done.trouble.is_empty()) {
                    // Taken out again by the window that says it (`Msg::Done`).
                    let _ = store::add_left(&dir, &done.trouble);
                }
                Box::new(done)
            },
            |done| say(Msg::Done(done)),
        )
    }

    /// A key while it asks, or while its list shows; `None` for one that is not its own.
    pub fn key(&self, key: Press) -> Option<Msg> {
        if let Stage::Asks(plan, yes) = &self.stage {
            let can = plan.bin.len() + plan.gone.len() > 0;
            return match key {
                Press::Enter if *yes && can => Some(Msg::Yes),
                Press::Enter | Press::Esc => Some(Msg::No),
                // Nothing else gets past the question.
                _ => Some(Msg::Said(None)),
            };
        }
        if key == Press::Esc && matches!(self.stage, Stage::Checking(_)) {
            return Some(Msg::No);
        }
        if !self.review {
            let said = matches!(self.stage, Stage::Done(_)) || !self.last.is_empty();
            return (key == Press::Esc && said).then_some(Msg::Seen);
        }
        if let Some(at) = key.moves(self.at, self.held.items().len()) {
            return Some(Msg::Select(at));
        }
        Some(match key {
            Press::Delete | Press::Backspace => {
                Msg::Drop(self.held.items().get(self.at)?.path.clone())
            }
            Press::ShiftDelete => Msg::Go { for_good: true },
            Press::Esc => Msg::Review(false),
            // Not for what is selected behind the list.
            Press::Enter => Msg::Said(None),
            _ => return None,
        })
    }

    /// Whether Enter is the tray's, not the window's: it answers, or its list shows.
    pub fn has_enter(&self) -> bool {
        self.review || matches!(self.stage, Stage::Asks(..))
    }

    /// The highlight goes to the other answer.
    pub fn turn(&mut self) -> bool {
        match &mut self.stage {
            Stage::Asks(_, yes) => {
                *yes = !*yes;
                true
            }
            _ => false,
        }
    }
}

/// Do `f` off this thread and say what went wrong, if anything did.
fn said(f: impl FnOnce() -> Result<(), String> + Send + 'static) -> Task<Message> {
    finishing(move || f().err(), |e| say(Msg::Said(e)))
}

// ---------- the view ----------

/// The strip above the bottom bar; nothing while nothing is set aside.
pub fn strip<'a>(t: Tokens, tray: &'a Tray, width: f32) -> Option<El<'a>> {
    if !tray.shows() {
        return None;
    }
    let s = tk::sizes();
    let wide = width >= tk::NARROW;
    let bold = |words: String| -> El { label(words, s.body, t.ink).font(SANS_SEMIBOLD).into() };
    let faint = |words: String| -> El { label(words, s.caption, t.ink_muted).into() };
    let bin = system::TRASH;
    let primary = |words: String, msg: Msg| -> El {
        button(mid(label(words, s.caption, t.on_spell).font(SANS_SEMIBOLD)))
            .height(tk::CONTROL)
            .padding([0.0, tk::SPACE_LG])
            .on_press(say(msg))
            .primary_eased(t, tk::RADIUS_SM)
    };
    let second =
        |words: &'static str, msg: Msg| secondary(t, label(words, s.caption, t.ink), say(msg));
    let plain = |words: &'static str, msg: Msg| {
        quiet(t, label(words, s.caption, t.ink_muted), false, say(msg))
    };
    let line = |lead: El<'a>, rest: Vec<El<'a>>| {
        row![lead]
            .extend(rest)
            .spacing(tk::SPACE_MD)
            .align_y(Alignment::Center)
    };
    // As many as there are: they scroll, and the buttons stay on the screen.
    let lines = |lines: &[String], ink| -> El {
        const MOST: f32 = 120.0;
        let one = |l: &String| label(l.clone(), s.caption, ink).width(Length::Fill).into();
        let c = column(lines.iter().map(one)).spacing(tk::SPACE_XS);
        container(crate::view::thin_scrollable(t, c).height(Length::Shrink))
            .max_height(MOST)
            .into()
    };
    let held = &tray.held;
    let content: El = match &tray.stage {
        Stage::Idle => {
            let n = held.items().len();
            let lead = bold(format!(
                "Set aside: {} \u{b7} {}",
                items(n),
                data::size(held.bytes())
            ));
            let mut rest = Vec::new();
            if wide {
                let paths: Vec<&Path> = held.items().iter().map(|h| h.path.as_path()).collect();
                let room = (width - 760.0).max(80.0);
                let (at, words) = (tooltip::Position::Top, names(&paths));
                rest.push(cut_label(
                    t,
                    &words,
                    s.caption,
                    t.ink_muted,
                    false,
                    room,
                    Cut::End,
                    at,
                ));
            }
            rest.push(hfill().into());
            if wide {
                rest.push(faint(format!("space comes back when the {bin} is emptied")));
            }
            rest.push(plain("Clear", Msg::Clear));
            rest.push(match tray.review {
                true => second("Close list", Msg::Review(false)),
                false => second("Review list", Msg::Review(true)),
            });
            let go = Msg::Go { for_good: false };
            rest.push(primary(format!("Move to the {bin}"), go));
            line(lead, rest).into()
        }
        Stage::Checking(_) => line(
            bold("Checking what you set aside\u{2026}".into()),
            vec![hfill().into(), second("Cancel", Msg::No)],
        )
        .into(),
        Stage::Going(n) => line(
            bold(format!("Moving {}\u{2026}", items(*n))),
            vec![faint("You can go on working, or close the window.".into())],
        )
        .into(),
        Stage::Asks(plan, yes) => {
            let (binned, gone) = (plan.bin.len(), plan.gone.len());
            let bytes: u64 = plan.bin.iter().chain(&plan.gone).map(|h| h.bytes).sum();
            let what = format!("{}, {}", items(binned + gone), data::size(bytes));
            let (ask, answer) = match (binned, gone) {
                (0, 0) => ("Nothing is left to delete.".into(), None),
                (0, _) => (
                    format!("Delete {what}, for good?"),
                    Some("Delete for good".into()),
                ),
                (_, 0) => (
                    format!("Move {what}, to the {bin}?"),
                    Some(format!("Move to the {bin}")),
                ),
                _ => (
                    format!("Delete {what}: {} of them for good?", group(gone as u64)),
                    Some("Delete".into()),
                ),
            };
            let no = if answer.is_some() { "Cancel" } else { "OK" };
            let mut rest = vec![hfill().into()];
            // The highlighted one is what Enter does.
            match (answer, yes) {
                (Some(a), false) => {
                    let b = button(mid(label(a, s.caption, t.danger)))
                        .height(tk::CONTROL)
                        .padding([0.0, tk::SPACE_MD])
                        .on_press(say(Msg::Yes))
                        .style(styles::outlined(t, tk::RADIUS_SM, false));
                    rest.push(b.into());
                    rest.push(primary(no.into(), Msg::No));
                }
                (Some(a), true) => {
                    rest.push(primary(a, Msg::Yes));
                    rest.push(second(no, Msg::No));
                }
                (None, _) => rest.push(primary(no.into(), Msg::No)),
            }
            let notes =
                container(lines(&plan.notes, t.ink)).padding(Padding::ZERO.bottom(tk::SPACE_SM));
            column![notes, line(bold(ask), rest)].into()
        }
        Stage::Done(done) => {
            let mut said = Vec::new();
            let size = data::size(done.bytes);
            if !done.binned.is_empty() {
                let n = items(done.binned.len());
                said.push(format!("Moved {n} to the {bin}"));
            }
            if !done.deleted.is_empty() {
                said.push(format!("Deleted {} for good", items(done.deleted.len())));
            }
            if said.is_empty() {
                said.push("Nothing was deleted".into());
            } else {
                said.push(size);
            }
            let mut rest = vec![hfill().into()];
            if !done.binned.is_empty() {
                if wide {
                    rest.push(faint(format!("space comes back when the {bin} is emptied")));
                }
                if cfg!(target_os = "linux") {
                    rest.push(second("Restore", Msg::Restore));
                }
                rest.push(match cfg!(windows) {
                    true => second("Open Recycle Bin", Msg::ShowBin),
                    false => second("Open Trash", Msg::ShowBin),
                });
                if cfg!(windows) {
                    rest.push(second("Empty Recycle Bin\u{2026}", Msg::Empty));
                }
            }
            rest.push(plain("Done", Msg::Seen));
            let mut c = column![line(bold(said.join(" \u{b7} ")), rest)].spacing(tk::SPACE_XS);
            if !done.trouble.is_empty() {
                c = c.push(lines(&done.trouble, t.danger));
            }
            c.into()
        }
    };
    let content = if tray.last.is_empty() {
        content
    } else {
        let head = bold("Last time, not everything was deleted".into());
        let rest = vec![hfill().into(), plain("Done", Msg::Seen)];
        let c = column![line(head, rest)].spacing(tk::SPACE_XS);
        let c = c.push(lines(&tray.last, t.danger));
        match tray.stage {
            Stage::Idle if held.is_empty() => c.into(),
            _ => column![c, content].spacing(tk::SPACE_MD).into(),
        }
    };
    let content = container(content)
        .width(Length::Fill)
        .padding([tk::SPACE_MD, tk::SPACE_XL])
        .align_y(Alignment::Center);
    let raised = crate::view::fill(content, t.surface_raised).width(Length::Fill);
    Some(column![hline(t.divider, 1.0), raised].into())
}

/// The list of what is set aside, in place of the window's own lists. It can be thousands long:
/// only the lines in view are made.
pub fn list<'a>(t: Tokens, tray: &'a Tray, room: f32) -> El<'a> {
    let s = tk::sizes();
    let items = tray.held.items();
    let line = move |i| line(t, &items[i], i, i == tray.at, room);
    let rows = crate::tall::rows(
        s.row.to_bits().into(),
        items.len(),
        0.0,
        move |_| s.row,
        line,
    );
    let head = "Delete takes one off the list, Shift+Delete deletes all of it for good";
    let head = container(label(head, s.caption, t.ink_muted))
        .height(tk::CONTROL)
        .padding([0.0, tk::ROW_PAD])
        .align_y(Alignment::Center);
    let rows = crate::view::thin_scrollable(t, rows).width(Length::Fill);
    column![head, hline(t.divider, 1.0), rows, Space::new()].into()
}

/// Line `i` of the list: `h`, `room` pixels wide with the scrollbar.
fn line<'a>(t: Tokens, h: &'a Held, i: usize, selected: bool, room: f32) -> El<'a> {
    const SIZE_W: f32 = 90.0;
    const OFF_W: f32 = 90.0;
    let s = tk::sizes();
    let inner = room - 2.0 * tk::ROW_PAD - styles::THUMB;
    let left = (inner - SIZE_W - OFF_W - s.icon - 4.0 * tk::SPACE_MD).max(0.0);
    let own = left * 0.4;
    let at = tooltip::Position::Top;
    let ext = h.path.extension().unwrap_or_default().to_string_lossy();
    let folder = h.path.parent().unwrap_or(&h.path).display().to_string();
    let content = row![
        file_icon(t, &h.path, h.stamp.is_dir, &ext.to_lowercase()),
        container(cut_label(
            t,
            &name(&h.path),
            s.body,
            t.ink,
            false,
            own,
            Cut::Middle,
            at
        ))
        .width(own),
        container(cut_label(
            t,
            &folder,
            s.caption,
            t.ink_muted,
            false,
            left - own,
            Cut::Start,
            at
        ))
        .width(Length::Fill),
        container(label(data::size(h.bytes), s.caption, t.ink))
            .width(SIZE_W)
            .align_x(Alignment::End),
        container(quiet(
            t,
            label("Keep it", s.caption, t.ink_muted),
            false,
            say(Msg::Drop(h.path.clone()))
        ))
        .width(OFF_W)
        .align_x(Alignment::End),
    ]
    .spacing(tk::SPACE_MD)
    .align_y(Alignment::Center);
    button(mid(content))
        .height(s.row)
        .width(Length::Fill)
        .padding([0.0, tk::ROW_PAD])
        .on_press(say(Msg::Select(i)))
        .flat_row(t, tk::RADIUS_MD, selected)
}

#[cfg(test)]
pub fn nothing_kept() -> Places {
    Places {
        kept: Kept::default(),
        synced: Vec::new(),
        known: Known::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::run;
    use crate::App;
    use appcore::themes::Theming;
    use recycle::Room;

    fn dir(files: &[(&str, usize)]) -> testkit::TempDir {
        let d = testkit::TempDir::new();
        for (path, size) in files {
            let path = d.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, vec![0; *size]).unwrap();
        }
        d
    }

    fn held(d: &testkit::TempDir, names: &[&str]) -> Vec<Held> {
        let hold = |n: &&str| recycle::hold(&d.join(n), 0, 1, &Kept::default()).unwrap();
        names.iter().map(hold).collect()
    }

    fn paths(v: &[Held]) -> Vec<String> {
        v.iter().map(|h| name(&h.path)).collect()
    }

    fn roomy(_: &Path) -> Bin {
        Bin::Takes(None)
    }

    #[test]
    fn only_an_unchanged_list_that_a_bin_takes_goes_without_asking() {
        let d = dir(&[("a", 10), ("b", 20)]);
        let p = plan(
            None,
            held(&d, &["a", "b"]),
            &nothing_kept(),
            false,
            roomy,
            || false,
        );
        assert_eq!(paths(&p.bin), ["a", "b"]);
        assert!(p.gone.is_empty() && p.notes.is_empty() && p.off.is_empty());

        let p = plan(
            None,
            held(&d, &["a", "b"]),
            &nothing_kept(),
            true,
            roomy,
            || false,
        );
        assert_eq!(paths(&p.gone), ["a", "b"]);
        assert!(p.bin.is_empty());
        assert!(p.notes[0].contains("cannot be brought back"));
    }

    #[test]
    fn what_the_bin_does_not_take_is_said_to_go_for_good() {
        let d = dir(&[("big", 100), ("small", 10), ("other", 15)]);
        let all = || held(&d, &["big", "small", "other"]);
        let refuses = |p: &Path| match p.ends_with("small") {
            true => Bin::Refuses,
            false => Bin::Takes(None),
        };
        let p = plan(None, all(), &nothing_kept(), false, refuses, || false);
        assert_eq!(
            (paths(&p.gone), paths(&p.bin).len()),
            (vec!["small".into()], 2)
        );
        assert_eq!(p.notes.len(), 1);
        assert!(p.notes[0].contains("has no") && p.notes[0].ends_with(": small."));

        let room = |left| move |_: &Path| Bin::Takes(Some(Room { most: 50, left }));
        let p = plan(None, all(), &nothing_kept(), false, room(50), || false);
        assert_eq!(paths(&p.gone), ["big"]);
        assert_eq!(p.notes.len(), 1);
        assert!(p.notes[0].contains("larger than") && p.notes[0].ends_with(": big."));
        // The two that fit one by one do not fit together.
        let p = plan(None, all(), &nothing_kept(), false, room(20), || false);
        assert_eq!(paths(&p.bin), ["small", "other"]);
        assert!(p.notes[1].contains("oldest things"));
    }

    #[test]
    fn what_changed_or_went_stays_out_and_is_named() {
        let d = dir(&[("same", 1), ("written", 1), ("gone", 1)]);
        let list = held(&d, &["same", "written", "gone"]);
        std::fs::write(d.join("written"), b"more").unwrap();
        std::fs::remove_file(d.join("gone")).unwrap();
        let p = plan(None, list, &nothing_kept(), false, roomy, || false);
        assert_eq!(paths(&p.bin), ["same"]);
        assert_eq!(p.off, [d.join("written"), d.join("gone")]);
        assert!(p.notes[0].contains("so they stay: written."));
        assert_eq!(p.notes[1], "Not there any more: gone.");
    }

    #[test]
    fn a_folder_that_grew_says_what_it_holds_now() {
        let d = dir(&[("films/a", 1_000), ("films/b", 1_000)]);
        let engine = Engine::new(vec![d.to_path_buf()]);
        engine.index_once();
        let index = engine.space(&QueryWatch::default());
        let hold = |bytes| recycle::hold(&d.join("films"), bytes, 2, &Kept::default());
        let go = |bytes| {
            let list = vec![hold(bytes).unwrap()];
            plan(index.as_ref(), list, &nothing_kept(), false, roomy, || {
                false
            })
        };
        assert!(go(2_000).notes.is_empty());
        let p = go(500);
        assert_eq!(p.bin[0].bytes, 2_000);
        assert!(p.off.is_empty() && p.notes[0].starts_with("films holds"));
    }

    #[test]
    fn a_synced_folder_names_its_service_and_a_lot_is_said_so() {
        let d = dir(&[("Cloud/a", 1), ("Cloud/b", 1), ("c", 1)]);
        let places = Places {
            synced: vec![Synced {
                folder: d.join("Cloud"),
                service: "Dropbox".into(),
            }],
            ..nothing_kept()
        };
        let mut list = held(&d, &["Cloud/a", "Cloud/b", "c"]);
        list[2].files = aside::MANY + 1;
        let p = plan(None, list, &places, false, roomy, || false);
        assert_eq!(p.notes.len(), 2);
        assert!(p.notes[0].starts_with("2 items in Dropbox: deleted there"));
        assert!(p.notes[1].starts_with("This is a lot at once: 10,003 files"));
    }

    /// The same folder as the system names it and as the index does, or through a link.
    #[test]
    fn a_synced_folder_is_known_by_any_of_its_names() {
        let d = dir(&[("Cloud/a", 1)]);
        let mut ways = vec![d.join("Cloud/a")];
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(d.join("Cloud"), d.join("way")).unwrap();
            ways.push(d.join("way/a"));
        }
        #[cfg(windows)]
        ways.push(d.join("CLOUD/A").canonicalize().unwrap());
        let places = Places {
            synced: vec![Synced {
                folder: recycle::real(&d.join("Cloud").canonicalize().unwrap()).unwrap(),
                service: "Dropbox".into(),
            }],
            ..nothing_kept()
        };
        for way in ways {
            let list = vec![recycle::hold(&way, 0, 1, &Kept::default()).unwrap()];
            let p = plan(None, list, &places, false, roomy, || false);
            assert!(p.notes[0].contains("in Dropbox"), "{}", way.display());
        }
    }

    #[test]
    fn what_changes_between_the_question_and_the_yes_is_left_alone() {
        let d = dir(&[("a", 1), ("b", 1)]);
        let p = plan(
            None,
            held(&d, &["a", "b"]),
            &nothing_kept(),
            true,
            roomy,
            || false,
        );
        std::fs::write(d.join("a"), b"mine").unwrap();
        let done = carry_out(p);
        assert_eq!(done.deleted, [d.join("b")]);
        assert_eq!(done.bytes, 1);
        assert!(d.join("a").exists() && !d.join("b").exists());
        assert!(done.trouble[0].starts_with("a changed just now"));
    }

    /// `d` in the index, with the folder `proj` in it as setting it aside holds it.
    fn mapped(d: &testkit::TempDir) -> (engine::Space, Held) {
        let engine = Engine::new(vec![d.to_path_buf()]);
        engine.index_once();
        let space = engine.space(&QueryWatch::default()).unwrap();
        let path = d.join("proj");
        let (bytes, files) = total(Some(&space), &path).unwrap();
        let held = recycle::hold(&path, bytes, files, &Kept::default()).unwrap();
        (space, held)
    }

    #[test]
    fn what_the_map_leaves_out_of_a_folder_is_measured_and_named() {
        let files = [
            ("proj/a", 1_000),
            ("proj/.git/x", 6_000),
            ("proj/web/node_modules/m/y", 3_000),
        ];
        let d = dir(&files);
        let (space, held) = mapped(&d);
        assert_eq!((held.bytes, held.files), (1_000, 1));
        let go = |held: &Held, for_good, bin: fn(&Path) -> Bin| {
            let list = vec![held.clone()];
            plan(Some(&space), list, &nothing_kept(), for_good, bin, || false)
        };
        let named = format!(
            "proj also holds .git and node_modules, which searches leave out: {} in all.",
            data::size(9_000)
        );
        let p = go(&held, false, roomy);
        assert_eq!((p.bin[0].bytes, p.bin[0].files), (10_000, 3));
        assert_eq!(p.notes, [named.as_str()]);
        // After a Cancel the list has the measured size: nothing changed since.
        let measured = p.bin[0].clone();
        assert!(go(&measured, false, roomy).notes.is_empty());
        // What goes for good is named each time, whoever decides that it does.
        assert_eq!(go(&measured, true, roomy).notes[1..], [named.as_str()]);
        assert_eq!(go(&measured, false, |_| Bin::Refuses).notes[1..], [named]);
        // The bin has room for what the map shows, and not for all of it.
        let small = |_: &Path| {
            Bin::Takes(Some(Room {
                most: 5_000,
                left: 5_000,
            }))
        };
        let p = go(&held, false, small);
        assert!(p.bin.is_empty() && p.notes[0].contains("larger than"));
    }

    #[test]
    fn what_is_online_only_does_not_look_like_a_folder_that_grew() {
        let d = dir(&[("proj/a", 1_000), ("proj/films/b", 90_000)]);
        let engine = Engine::new(vec![d.to_path_buf()]);
        engine.index_once();
        engine.pretend_online(&[&d.join("proj/films/b")]);
        let space = engine.space(&QueryWatch::default()).unwrap();
        let path = d.join("proj");
        assert_eq!(space.total(space.folder(&path).unwrap()), (1_000, 2));
        let (bytes, files) = total(Some(&space), &path).unwrap();
        assert_eq!((bytes, files), (91_000, 2));
        let held = recycle::hold(&path, bytes, files, &Kept::default()).unwrap();
        let list = vec![held];
        let p = plan(Some(&space), list, &nothing_kept(), false, roomy, || false);
        assert!(p.notes.is_empty(), "{:?}", p.notes);
    }

    #[test]
    fn a_little_that_the_map_leaves_out_needs_no_question_on_its_way_to_the_bin() {
        let d = dir(&[("proj/a", 100_000), ("proj/.git/x", 500)]);
        let (space, held) = mapped(&d);
        assert_eq!(held.bytes, 100_000);
        let list = vec![held];
        let p = plan(Some(&space), list, &nothing_kept(), false, roomy, || false);
        assert_eq!(p.bin[0].bytes, 100_500);
        assert!(p.notes.is_empty(), "{:?}", p.notes);
    }

    #[test]
    fn what_a_folder_holds_is_said_with_what_is_not_known_of_it() {
        let mut now = Measured {
            bytes: 1_000,
            left_out: [".git", "a", "b", "c", "d"].map(Into::into).into(),
            left_out_bytes: 100,
            ..Measured::default()
        };
        // What the map leaves out is not why it grew.
        let grown = of_folder("p", 500, 0, &now, false);
        assert!(grown.len() == 1 && grown[0].starts_with("p holds"));
        let v = of_folder("p", 900, 0, &now, true);
        assert!(v.len() == 1 && v[0].starts_with("p also holds .git, a, b and 2 more, which"));
        // Measured, that is in what was held, by the space it takes.
        assert!(of_folder("p", 1_100, 200, &now, false).is_empty());
        assert_eq!(of_folder("p", 1_100, 200, &now, true), v[..]);
        let grown = of_folder("p", 700, 200, &now, false);
        assert!(grown.len() == 1 && grown[0].starts_with("p holds"));
        // Also with nothing of it in the index.
        assert_eq!(of_folder("p", 700, 700, &now, false), grown);
        now.left_out.clear();
        (now.unread, now.online) = (1, 2);
        let v = of_folder("p", 1_000, 0, &now, false);
        assert_eq!(v.len(), 2);
        assert!(v[0].contains("at least"));
        assert!(v[1].starts_with("2 files in p are kept online only"));
        now.online = 1;
        let v = of_folder("p", 1_000, 0, &now, false);
        assert!(v[1].starts_with("1 file in p is kept online only"));
    }

    #[test]
    fn a_folder_that_changes_before_the_yes_is_not_deleted_for_good() {
        type Change = fn(&Path);
        let changes: [Change; 4] = [
            |p| std::fs::write(p.join("new"), b"").unwrap(),
            |p| std::fs::remove_file(p.join("sub/b")).unwrap(),
            |p| std::fs::rename(p.join("a"), p.join("sub/a")).unwrap(),
            // As large as it was.
            |p| {
                let f = std::fs::File::options().write(true).open(p.join("a"));
                let at = SystemTime::now() + std::time::Duration::from_secs(5);
                f.unwrap().set_modified(at).unwrap();
            },
        ];
        for (i, change) in changes.into_iter().enumerate() {
            let files = [("proj/a", 1_000), ("proj/sub/b", 5), ("same/c", 1)];
            let d = dir(&files);
            let list = held(&d, &["proj", "same"]);
            let p = plan(None, list, &nothing_kept(), true, roomy, || false);
            assert_eq!(paths(&p.gone), ["proj", "same"]);
            change(&d.join("proj"));
            let done = carry_out(p);
            assert_eq!(done.deleted, [d.join("same")], "{i}");
            assert_eq!(done.trouble, ["proj changed just now and was left alone"]);
            assert!(d.join("proj").exists());
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_folder_asked_about_goes_to_the_bin_only_if_it_did_not_grow_much() {
        let d = dir(&[("a/x", 100_000), ("b/x", 100_000)]);
        let list = held(&d, &["a", "b"]);
        // Set aside with no size known: it is asked about.
        let p = plan(None, list, &nothing_kept(), false, roomy, || false);
        assert!(p.notes.len() == 2 && p.bin.len() == 2);
        std::fs::write(d.join("a/little"), [0; 10]).unwrap();
        std::fs::write(d.join("b/much"), [0; 9_000]).unwrap();
        let done = carry_out(p);
        assert_eq!(done.binned, [d.join("a")]);
        assert_eq!(done.trouble, ["b changed just now and was left alone"]);
        assert!(d.join("b/much").exists());
        assert_eq!(recycle::restore(&done.binned, done.since.unwrap()), Ok(1));
    }

    #[test]
    fn a_check_can_be_cancelled_and_ends() {
        let d = dir(&[("a/x", 1)]);
        let list = held(&d, &["a"]);
        let p = plan(None, list, &nothing_kept(), false, roomy, || true);
        assert_eq!(p, Plan::default());

        let watch = Arc::new(QueryWatch::default());
        let mut tray = Tray {
            stage: Stage::Checking(Checking(watch.clone())),
            ..Tray::default()
        };
        let no = tray.key(Press::Esc).unwrap();
        assert!(matches!(no, Msg::No) && !watch.stopped());
        let _ = tray.update(no, &Engine::new(Vec::new()), None);
        assert!(watch.stopped() && matches!(tray.stage, Stage::Idle));
        // The plan that comes all the same changes nothing.
        let late = Msg::Planned(tray.seq, Box::new(p));
        let _ = tray.update(late, &Engine::new(Vec::new()), None);
        assert!(matches!(tray.stage, Stage::Idle));
    }

    #[test]
    fn a_second_yes_before_the_next_frame_changes_nothing() {
        let d = dir(&[("a", 1)]);
        let engine = Engine::new(vec![d.to_path_buf()]);
        let p = plan(None, held(&d, &["a"]), &nothing_kept(), true, roomy, || {
            false
        });
        let mut tray = Tray {
            stage: Stage::Asks(Box::new(p), false),
            ..Tray::default()
        };
        assert!(tray.update(Msg::Yes, &engine, None).units() > 0);
        assert!(matches!(tray.stage, Stage::Going(1)));
        assert_eq!(tray.update(Msg::Yes, &engine, None).units(), 0);
        assert!(matches!(tray.stage, Stage::Going(1)));
    }

    #[test]
    fn a_question_starts_at_no_and_lets_no_other_key_through() {
        let d = dir(&[("a", 1)]);
        let p = plan(None, held(&d, &["a"]), &nothing_kept(), true, roomy, || {
            false
        });
        let mut tray = Tray {
            stage: Stage::Asks(Box::new(p), false),
            ..Tray::default()
        };
        assert!(matches!(tray.key(Press::Enter), Some(Msg::No)));
        for k in [Press::Delete, Press::ShiftDelete, Press::Backspace] {
            assert!(matches!(tray.key(k), Some(Msg::Said(None))));
        }
        assert!(tray.turn());
        assert!(matches!(tray.key(Press::Enter), Some(Msg::Yes)));
        assert!(matches!(tray.key(Press::Esc), Some(Msg::No)));
        // With nothing left there is nothing to say yes to.
        tray.stage = Stage::Asks(Box::default(), true);
        assert!(matches!(tray.key(Press::Enter), Some(Msg::No)));
    }

    #[test]
    fn stopping_waits_for_a_batch() {
        let batch = Batch::start();
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let it = done.clone();
        let worker = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            it.store(true, std::sync::atomic::Ordering::SeqCst);
            drop(batch);
        });
        crate::wait_for_batches();
        assert!(done.load(std::sync::atomic::Ordering::SeqCst));
        worker.join().unwrap();
    }

    /// The window was closed, or the program stopped, before a batch was done.
    #[test]
    fn what_a_batch_could_not_do_is_said_by_the_next_window_or_by_this_one_once() {
        let d = dir(&[("a", 1)]);
        let own = d.join("own");
        let engine = Engine::new(Vec::new());
        let batch = |app: &mut App| {
            let p = plan(None, held(&d, &["a"]), &nothing_kept(), true, roomy, || {
                false
            });
            std::fs::write(d.join("a"), b"changed since").unwrap();
            let engine = app.engine.clone();
            app.space.as_mut().unwrap().tray.start(p, &engine)
        };
        let open = || {
            let (mut app, _) = App::space(
                engine.clone(),
                Theming::default(),
                Some(d.to_path_buf()),
                String::new(),
            );
            let task = app
                .space
                .as_mut()
                .unwrap()
                .tray
                .open(&engine, Some(own.clone()));
            run(&mut app, task);
            app
        };
        let last = |app: &App| app.space.as_ref().unwrap().tray.last.clone();
        let said = ["a changed just now and was left alone"];

        let mut app = open();
        assert!(last(&app).is_empty());
        let task = batch(&mut app);
        // Closed while it runs: what the batch answers reaches nobody.
        app.space = None;
        run(&mut app, task);
        let mut app = open();
        assert_eq!(last(&app), said);
        let tray = &app.space.as_ref().unwrap().tray;
        assert!(strip(tk::LIGHT, tray, 900.0).is_some());
        assert!(matches!(tray.key(Press::Esc), Some(Msg::Seen)));
        // Once.
        assert!(last(&open()).is_empty());

        // One that is still there says it itself.
        let task = app.update(say(Msg::Seen));
        run(&mut app, task);
        assert!(strip(tk::LIGHT, &app.space.as_ref().unwrap().tray, 900.0).is_none());
        std::fs::write(d.join("a"), b"x").unwrap();
        let task = batch(&mut app);
        run(&mut app, task);
        let tray = &app.space.as_ref().unwrap().tray;
        assert!(matches!(&tray.stage, Stage::Done(done) if done.trouble == said));
        assert!(tray.last.is_empty() && last(&open()).is_empty());
    }
}
