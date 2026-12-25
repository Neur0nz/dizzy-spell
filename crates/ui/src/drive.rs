//! The drive a disk space window is on: how full it is, how much of that is in the index, and
//! the measure of the rest of it (`engine::measure`), which nobody asked the index to hold.
//!
//! What the index skips in the indexed places, such as `node_modules`, is measured without
//! being asked for (`Drives::fill`), in the background and once a day; all of a drive when the
//! person asks, and again when they ask again. Only then is the drive read by its own table with
//! administrator rights, where the setting for that is on (`MeasureOptions::admin`). Nothing follows what changes there, so the
//! window says how old a measure is. It is kept beside the index (`appcore::rest`), and one
//! that no longer fits what is indexed, or whose drive is not there, is not shown.

use oskit::now;
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use engine::{Drive, Engine, Indexed};
use iced::widget::{button, column, container, row, tooltip, Space};
use iced::{Alignment, Element, Task};

use appcore::disk::{OnDrive, Page};
use appcore::rest::{self, Beside, Measured};
use appcore::status::{reading_words, span_words};

use crate::tokens::{self as tk, Tokens};
use crate::view::{cut_label, fill, hfill, label, quiet, secondary, swatch, tip, Cut};
use crate::{after, blocking, data, finishing, group, or_if_lost, space, styles};
use crate::{Message, SANS_SEMIBOLD};

type El<'a> = Element<'a, Message>;
/// What was measured, each drive's part by itself.
type Kept = Vec<Arc<Measured>>;

/// How often a measure on its way says how far it is.
const TICK: Duration = Duration::from_millis(250);
/// What the index skips is measured again when it was last measured this many seconds ago.
const OLD: i64 = 24 * 60 * 60;
/// How long what the drives say of themselves is good for.
const GOOD_FOR: Duration = Duration::from_secs(30);

#[derive(Default)]
pub struct Drives {
    all: Vec<Drive>,
    /// When the drives were last looked at.
    asked: Option<Instant>,
    /// All that was measured, and the drives: what a page picks from.
    beside: Arc<Beside>,
    /// Where it is kept; `None` keeps it in this window only.
    dir: Option<PathBuf>,
    run: Option<Run>,
    /// The measures begun, counted: what one that was stopped says is dropped.
    seq: u64,
    /// What was measured without being asked for since the window opened, which is not tried
    /// again: the drives, and what the index had of each (`Indexed::print`).
    filled: HashSet<(PathBuf, u64)>,
    /// What was measured by then is out of date (Unix seconds).
    since: i64,
    /// What was deleted, or moved to the bin, and is still to be taken out of what was measured;
    /// and whether some is being taken out now.
    gone: Vec<PathBuf>,
    taking_out: bool,
    /// The writes begun and the last one made, counted: an older one does not undo it.
    saves: u64,
    saved: Arc<Mutex<u64>>,
}

/// A measure on its way. Dropped with its window, it ends.
struct Run {
    top: PathBuf,
    /// Nobody asked for it.
    quiet: bool,
    seen: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    /// What was deleted since it began: it may have counted that.
    gone: Vec<PathBuf>,
}

impl Drop for Run {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[derive(Debug, Clone)]
pub enum Msg {
    /// The drives there are, and what was measured before; none when that cannot be read now.
    Read(Arc<(Vec<Drive>, Option<Kept>)>),
    /// The drives there are now.
    There(Vec<Drive>),
    /// Measure the rest of the drive at this path.
    Measure(PathBuf),
    Stop,
    /// Show how far measure `.0` is.
    Tick(u64),
    /// What measure `.0` made, and its drive by then.
    Measured(u64, Made),
    /// What was deleted is out of these measures: each as it was and as it is now. `.0` is the
    /// write that kept them.
    Less(u64, Vec<(Arc<Measured>, Arc<Measured>)>),
    Said(Option<String>),
}

/// To the top of the drive at `top`; on Unix the top of everything is `/`.
fn go_to(top: &Path) -> Message {
    let top = match top.parent() {
        None if cfg!(unix) => PathBuf::new(),
        _ => top.to_path_buf(),
    };
    Message::Space(space::Msg::Go(top))
}

fn say(m: Msg) -> Message {
    Message::Space(space::Msg::Drive(m))
}

type Made = Result<(Arc<Measured>, Drive), String>;

/// Measure what the drive at `top` holds beside what is `indexed`: all, or without `outside` only
/// what is skipped there; `admin` as in `MeasureOptions`; `low` gives way to everything else.
/// `None` when it was stopped.
fn measure(
    top: &Path,
    (indexed, admin): (Indexed, Option<u64>),
    outside: bool,
    low: bool,
    run: (Arc<AtomicU64>, Arc<AtomicBool>),
) -> Option<Made> {
    let print = indexed.print(top);
    // Nothing is outside of what is indexed as a whole.
    let outside = outside && !indexed.places.iter().any(|p| oskit::path::below(top, p));
    let mut how = rest::options(indexed, outside);
    (how.low, how.admin) = (low, admin);
    if cfg!(windows) {
        // What was deleted is told by its bin.
        how.except.insert(top.join("$Recycle.Bin"));
    }
    (how.progress, how.cancel) = (Some(run.0), Some(run.1));
    let failed = |why: &str| Some(Err(format!("Cannot measure {}: {why}", top.display())));
    let at = now();
    let Some(before) = Drive::at(top) else {
        return failed("it is not there");
    };
    let measure = match engine::measure(top, &how) {
        Ok(m) => m?,
        Err(e) => return failed(&e.to_string()),
    };
    // Taken out, on Unix its folder is there still, on another drive.
    let same = |d: &Drive| d.id == before.id;
    let Some(drive) = Drive::at(top).filter(same) else {
        return failed("it was taken out");
    };
    let made = Measured {
        at,
        drive: drive.id,
        print,
        outside,
        measure,
    };
    Some(Ok((Arc::new(made), drive)))
}

/// Put each of `less` in the place of what it was made from, where that is still among `all`:
/// one measured again since is newer.
fn put_less(all: &mut [Arc<Measured>], less: &[(Arc<Measured>, Arc<Measured>)]) {
    for (was, now) in less {
        if let Some(m) = all.iter_mut().find(|m| Arc::ptr_eq(m, was)) {
            *m = now.clone();
        }
    }
}

impl Drives {
    /// Read the drives, and what was measured before from `dir`, the index's folder.
    pub fn open(&mut self, dir: Option<PathBuf>) -> Task<Message> {
        self.dir = dir.clone();
        self.asked = Some(Instant::now());
        blocking(
            move || {
                let kept = dir.map_or(Some(Vec::new()), |d| rest::read(&d).ok());
                Arc::new((engine::drives(), kept))
            },
            |read| say(Msg::Read(read)),
        )
    }

    /// What a page is to be made with.
    pub fn beside(&self) -> &Arc<Beside> {
        &self.beside
    }

    /// `measured` and the drives are what there is now. With nothing new in them the pages made
    /// before are still good.
    fn set(&mut self, measured: Vec<Arc<Measured>>) {
        let was = &self.beside;
        let ptrs = |v: &[Arc<Measured>]| v.iter().map(Arc::as_ptr).collect::<Vec<_>>();
        let mut drives = was.drives.iter().zip(&self.all);
        let same = ptrs(&was.measured) == ptrs(&measured)
            && was.drives.len() == self.all.len()
            && drives.all(|(a, b)| a.0 == b.path && a.1 == b.id);
        if !same {
            let drives = self.all.iter().map(|d| (d.path.clone(), d.id)).collect();
            self.beside = Arc::new(Beside { measured, drives });
        }
    }

    /// The drive `page` is on, and what the page has of it.
    fn of<'a>(&'a self, page: &'a Page) -> Option<(&'a Drive, &'a OnDrive)> {
        let on = page.drive()?;
        Some((self.all.iter().find(|d| d.path == on.path)?, on))
    }

    /// See which drives there are by now and how full the one of `page` is, but not too often.
    pub fn look(&mut self, page: &Page) -> Task<Message> {
        if self.asked.is_some_and(|at| at.elapsed() < GOOD_FOR) {
            return Task::none();
        }
        self.asked = Some(Instant::now());
        let known = self.all.clone();
        // At the top all that was measured counts: each of those is to be the one it was of.
        let top = page.ask.folder.as_os_str().is_empty();
        let on = page.drive().map(|d| &d.path);
        let shown = |d: &&OnDrive| Some(&d.path) == on || top && d.measured.is_some();
        let shown = page.drives().iter().filter(shown);
        let ask: Vec<PathBuf> = shown.map(|d| d.path.clone()).collect();
        blocking(
            move || engine::drives_after(&known, &ask),
            |all| say(Msg::There(all)),
        )
    }

    /// Measure what the index skips, on the first drive of `page`, the one on screen, where
    /// that is not known, or not for a day. Not on a share, which is no drive here, nor
    /// without a folder to keep it in: it would be measured each time the window opens.
    pub fn fill(&mut self, page: &Page) -> Task<Message> {
        if self.run.is_some() || self.dir.is_none() || !page.is_with(&self.beside) {
            return Task::none();
        }
        let (indexed, now) = (page.index(), now());
        let due = page.drives().iter().find_map(|d| {
            // One made with administrator rights knows more than this would, however old.
            let good = |m: &Arc<Measured>| {
                m.at > self.since && (m.measure.from_table || now.saturating_sub(m.at) < OLD)
            };
            // Once the person asked for all of a drive, it is measured as a whole each time.
            let id = self.all.iter().find(|a| a.path == d.path)?.id;
            let mut before = self.beside.measured.iter();
            let whole = before.any(|m| m.top() == d.path && m.drive == id && m.outside);
            let wanted = whole || indexed.touching(&d.path).next().is_some();
            if !wanted || d.measured.as_ref().is_some_and(good) {
                return None;
            }
            let key = (d.path.clone(), indexed.print(&d.path));
            (!self.filled.contains(&key)).then_some((key, whole))
        });
        let Some((key, whole)) = due else {
            return Task::none();
        };
        let top = key.0.clone();
        self.filled.insert(key);
        let indexed = indexed.clone();
        self.begin(top, true, move || (indexed, None), whole)
    }

    /// `paths` were deleted, or moved to the bin: they are not to show as if they were there.
    pub fn gone(&mut self, paths: &[PathBuf]) -> Task<Message> {
        if let Some(r) = &mut self.run {
            r.gone.extend_from_slice(paths);
        }
        self.gone.extend_from_slice(paths);
        self.take_out()
    }

    #[cfg(test)]
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// Whether what was deleted is being taken out of what was measured: a page made now would
    /// show it as if it were there still.
    pub fn taking_out(&self) -> bool {
        self.taking_out
    }

    /// Take what is `gone` out of what was measured, off this thread, as it goes through all of
    /// that: 0.2 s for 100,000 folders. One such work at a time, so that the next starts from
    /// what this one made. It keeps that for the next window too, as this one may be closed.
    fn take_out(&mut self) -> Task<Message> {
        if self.taking_out || self.gone.is_empty() {
            return Task::none();
        }
        let gone = std::mem::take(&mut self.gone);
        let was = self.beside.measured.clone();
        if was.is_empty() {
            return Task::none();
        }
        self.taking_out = true;
        let keep = self.next_save();
        let n = self.saves;
        let work = move || {
            let less = |m: &Arc<Measured>| Some((m.clone(), Arc::new(m.without(&gone)?)));
            let less: Vec<_> = was.iter().filter_map(less).collect();
            if !less.is_empty() {
                let mut all = was;
                put_less(&mut all, &less);
                // Measured again where that fails.
                let _ = keep(&all);
            }
            less
        };
        finishing(or_if_lost(work, Vec::new()), move |less| {
            say(Msg::Less(n, less))
        })
    }

    /// Things came back from the bin: what was measured before is out of date.
    pub fn back(&mut self, page: Option<&Page>) -> Task<Message> {
        self.since = now();
        self.filled.clear();
        page.map_or(Task::none(), |p| self.fill(p))
    }

    /// Keep what was measured for the next window. `quiet` says nothing where that fails.
    fn save(&mut self, quiet: bool) -> Task<Message> {
        let (keep, all) = (self.next_save(), self.beside.clone());
        finishing(
            move || {
                let e = keep(&all.measured).err().filter(|_| !quiet)?;
                Some(format!("What was measured could not be saved: {e}"))
            },
            |why| match why {
                Some(_) => say(Msg::Said(why)),
                None => Message::Noop,
            },
        )
    }

    /// The next write of what was measured, to be made off this thread: it does nothing once
    /// one begun after it was made.
    fn next_save(&mut self) -> impl FnOnce(&[Arc<Measured>]) -> io::Result<()> + Send + 'static {
        self.saves += 1;
        let (dir, saved, n) = (self.dir.clone(), self.saved.clone(), self.saves);
        move |all| {
            let Some(dir) = dir else {
                return Ok(());
            };
            let mut last = saved.lock().unwrap_or_else(PoisonError::into_inner);
            if *last > n {
                return Ok(());
            }
            *last = n;
            rest::write(&dir, all)
        }
    }

    /// Show how far measure `seq` is, and again in a moment.
    pub fn tick(&self, seq: u64) -> Task<Message> {
        match seq == self.seq && self.run.is_some() {
            true => tick(seq),
            false => Task::none(),
        }
    }

    /// `page` is the one on screen.
    pub fn update(&mut self, m: Msg, engine: &Engine, page: Option<&Page>) -> Task<Message> {
        match m {
            Msg::Read(read) => {
                self.all = read.0.clone();
                if read.1.is_none() {
                    // There, but not to be read now: this window keeps to itself what it
                    // measures, rather than write over the file.
                    self.dir = None;
                }
                let mut kept = read.1.clone().unwrap_or_default();
                // One made since this was asked for is newer.
                for m in &self.beside.measured {
                    rest::put_in(&mut kept, m.clone());
                }
                self.set(kept);
            }
            Msg::There(all) => {
                self.all = all;
                self.set(self.beside.measured.clone());
            }
            Msg::Measure(top) => {
                // What it stops of another drive is to be begun again after it.
                if let Some(r) = self.run.as_ref().filter(|r| r.quiet) {
                    self.filled.retain(|f| f.0 != r.top);
                }
                let engine = engine.clone();
                // As the disk has them: a place can be typed otherwise, or be reached through a
                // link.
                let before = move || {
                    let indexed = engine.indexed(engine::real_roots(&engine.roots()));
                    (indexed, engine.admin_measures())
                };
                return self.begin(top, false, before, true);
            }
            Msg::Stop => self.run = None,
            Msg::Measured(seq, made) => {
                if seq != self.seq {
                    return Task::none();
                }
                // It may have counted what was deleted since it began: that goes out first.
                let run = self.run.as_mut().filter(|r| !r.gone.is_empty());
                if let (Some(r), Ok((m, drive))) = (run, &made) {
                    let (gone, m, drive) = (std::mem::take(&mut r.gone), m.clone(), drive.clone());
                    let less = move || {
                        let less = m.without(&gone).map(Arc::new);
                        (less.unwrap_or(m), drive)
                    };
                    let lost = Err("it stopped in the middle".into());
                    return blocking(or_if_lost(|| Ok(less()), lost), move |made| {
                        say(Msg::Measured(seq, made))
                    });
                }
                let Some(run) = self.run.take() else {
                    return Task::none();
                };
                let quiet = run.quiet;
                let (made, drive) = match made {
                    Ok(made) => made,
                    // Nobody waits for it.
                    Err(_) if quiet => return Task::none(),
                    Err(why) => return Task::done(say(Msg::Said(Some(why)))),
                };
                let top = drive.path.clone();
                let mut on = page.into_iter().flat_map(Page::drives);
                let known = |d: &OnDrive| d.measured.as_ref().is_some_and(|m| m.outside || d.whole);
                let first = !on.any(|d| d.path == top && known(d));
                if let Some(was) = self.all.iter_mut().find(|d| d.path == top) {
                    *was = drive;
                }
                // It takes the place of one that fitted what was indexed before.
                self.filled.retain(|f| f.0 != top || f.1 == made.print);
                let mut kept = self.beside.measured.clone();
                rest::put_in(&mut kept, made);
                self.set(kept);
                // What was asked for is there: show it.
                let show = match first && !quiet {
                    true => Task::done(go_to(&top)),
                    false => Task::none(),
                };
                return Task::batch([self.save(quiet), show]);
            }
            Msg::Less(n, less) => {
                self.taking_out = false;
                let mut all = self.beside.measured.clone();
                put_less(&mut all, &less);
                self.set(all);
                // Something was measured meanwhile, and kept beside what this took out.
                let save = match less.is_empty() || self.saves == n {
                    true => Task::none(),
                    false => self.save(true),
                };
                return Task::batch([save, self.take_out()]);
            }
            // The window's: it has the line for what is said, and a tick changes nothing.
            Msg::Said(_) | Msg::Tick(_) => {}
        }
        Task::none()
    }

    /// Measure the drive at `top`, `quiet` when nobody asked for it, in place of what is being
    /// measured.
    fn begin(
        &mut self,
        top: PathBuf,
        quiet: bool,
        before: impl FnOnce() -> (Indexed, Option<u64>) + Send + 'static,
        outside: bool,
    ) -> Task<Message> {
        self.seq += 1;
        let seq = self.seq;
        let (seen, stop) = (Arc::<AtomicU64>::default(), Arc::<AtomicBool>::default());
        self.run = Some(Run {
            top: top.clone(),
            quiet,
            seen: seen.clone(),
            stop: stop.clone(),
            gone: Vec::new(),
        });
        let work = blocking(
            move || measure(&top, before(), outside, quiet, (seen, stop)),
            move |made| match made {
                Some(made) => say(Msg::Measured(seq, made)),
                None => Message::Noop,
            },
        );
        match quiet {
            true => work,
            false => Task::batch([work, tick(seq)]),
        }
    }

    /// What the menu offers for the drive of `page`: the words, and what they do.
    pub fn offers(&self, page: &Page) -> Option<(String, Message)> {
        let (d, on) = self.of(page)?;
        let name = d.path.display();
        Some(match (&self.run, State::of(on)) {
            (Some(r), _) if r.top == d.path && !r.quiet => {
                ("Stop measuring".into(), say(Msg::Stop))
            }
            (_, State::Whole(None)) => return None,
            (_, State::Not(_)) => (
                format!("Measure the rest of {name}"),
                say(Msg::Measure(d.path.clone())),
            ),
            (_, State::Whole(Some(_)) | State::At(_)) => (
                format!("Measure {name} again"),
                say(Msg::Measure(d.path.clone())),
            ),
        })
    }

    /// The part of the window about the drive of `page`, `room` wide.
    pub fn view<'a>(&'a self, t: Tokens, page: &'a Page, room: f32) -> Option<El<'a>> {
        let (d, on) = self.of(page)?;
        let s = tk::sizes();
        let state = State::of(on);
        let parts = Parts::of(d, on.indexed, &state);

        let name = cut_label(
            t,
            &format!("Drive {}", d.path.display()),
            s.caption,
            t.ink_muted,
            false,
            room * 0.6,
            Cut::Middle,
            tooltip::Position::Left,
        );
        let title = row![
            button(name)
                .padding(0)
                .on_press(go_to(&d.path))
                .style(styles::link(t)),
            hfill(),
            label(data::size(d.total), s.caption, t.ink_muted)
        ]
        .align_y(Alignment::Center);
        // One colour for what is counted, the measured part lighter.
        let measured = t.spell.scale_alpha(0.5);
        let colours = [t.spell, measured, t.border_strong, t.surface_sunken];
        let all = parts.bytes.iter().sum::<u64>().max(1);
        let mut strip = row![].spacing(1.0);
        let mut legend = column![].spacing(tk::SPACE_SM);
        for (i, &bytes) in parts.bytes.iter().enumerate() {
            let Some(name) = parts.name(i) else {
                continue;
            };
            let w = (bytes as f64 / all as f64) as f32 * (room - 3.0);
            if bytes > 0 {
                let part = Space::new().width(w.max(1.0)).height(12);
                strip = strip.push(fill(part, colours[i]));
            }
            let what = row![
                swatch(colours[i]),
                label(name, s.caption, t.ink),
                hfill(),
                label(data::size(bytes), s.caption, t.ink_muted)
            ]
            .spacing(tk::SPACE_MD)
            .align_y(Alignment::Center);
            legend = legend.push(match parts.why(i) {
                Some(why) => tip(t, what, why, tooltip::Position::Left),
                None => what.into(),
            });
        }
        Some(
            column![
                container(title)
                    .height(tk::CONTROL)
                    .align_y(Alignment::Center),
                container(strip).width(room).clip(true),
                legend,
            ]
            .push(self.measuring(t, d, &state, asks(page)))
            .spacing(tk::SPACE_LG)
            .into(),
        )
    }

    /// The button that measures, how far that is, or how old what was measured is.
    /// `asks`: Windows asks for administrator rights first, if the drive is NTFS.
    fn measuring<'a>(&'a self, t: Tokens, d: &Drive, state: &State, asks: bool) -> Option<El<'a>> {
        let s = tk::sizes();
        let go = || say(Msg::Measure(d.path.clone()));
        let words = |w: &'a str| label(w, s.caption, t.ink);
        let run = self.run.as_ref().filter(|r| r.top == d.path);
        if let Some(r) = run.filter(|r| !r.quiet) {
            let far = match engine::admin::reading() {
                Some(r) => reading_words(r),
                None => format!("{} looked at", group(r.seen.load(Ordering::Relaxed))),
            };
            let line = row![
                label(far, s.caption, t.ink_muted),
                hfill(),
                quiet(t, words("Stop"), false, say(Msg::Stop)),
            ];
            return Some(line.align_y(Alignment::Center).into());
        }
        Some(match state {
            State::Whole(None) if run.is_some() => {
                label("Adding up what the index skips", s.caption, t.ink_muted).into()
            }
            State::Whole(None) => return None,
            State::Not(_) => tip(
                t,
                secondary(t, words("Measure the rest").font(SANS_SEMIBOLD), go()),
                match asks {
                    false => {
                        "Adds up what is outside your indexed folders. It is only shown here, \
                         not searched."
                    }
                    true => {
                        "Adds up what is outside your indexed folders. It is only shown here, \
                         not searched. Windows may ask for administrator rights first."
                    }
                },
                tooltip::Position::Left,
            ),
            State::Whole(Some(m)) | State::At(m) => row![
                label(age(m.at, now()), s.caption, t.ink_muted),
                hfill(),
                tip(
                    t,
                    quiet(t, words("Again"), false, go()),
                    match asks {
                        false => "Nothing follows what changes there: measure it again",
                        true => {
                            "Nothing follows what changes there: measure it again. Windows may \
                             ask for administrator rights first."
                        }
                    },
                    tooltip::Position::Left
                ),
            ]
            .align_y(Alignment::Center)
            .into(),
        })
    }
}

/// Whether Windows asks before the drive of `page` is measured, as the person chose in Settings.
fn asks(page: &Page) -> bool {
    engine::admin::available() && page.index().settings.admin_access
}

fn tick(seq: u64) -> Task<Message> {
    after(TICK, say(Msg::Tick(seq)))
}

/// How long ago something was measured, in words.
fn age(at: i64, now: i64) -> String {
    match now.saturating_sub(at) {
        ..60 => "Measured just now".into(),
        s => {
            let span = span_words(Duration::from_secs(s as u64));
            format!("Measured {span} ago")
        }
    }
}

/// What is known of a drive.
enum State<'a> {
    /// All of it is in an indexed place; with what the index skips there, once measured.
    Whole(Option<&'a Measured>),
    /// Of what is outside nothing is known.
    Not(Option<&'a Measured>),
    At(&'a Measured),
}

impl State<'_> {
    fn of(on: &OnDrive) -> State<'_> {
        match on.measured.as_deref() {
            m if on.whole => State::Whole(m),
            Some(m) if m.outside => State::At(m),
            m => State::Not(m),
        }
    }
}

const SKIPPED: &str = "Skipped by the index";

/// A drive as the parts of its bar: in the index, measured, neither, and free.
struct Parts {
    bytes: [u64; 4],
    /// What the second one is called, if there is one.
    measured: Option<&'static str>,
    /// Whether all there is was looked at.
    all: bool,
    /// Also the folders that the person may not list.
    closed: bool,
}

impl Parts {
    fn of(d: &Drive, index: u64, state: &State) -> Parts {
        let (m, name, all) = match state {
            State::At(m) => (Some(m), "Measured", true),
            State::Whole(m) => (m.as_ref(), SKIPPED, true),
            State::Not(m) => (m.as_ref(), SKIPPED, false),
        };
        let measured = m.map_or(0, |m| m.sums().bytes);
        // The index goes by the length of files, which can be more than they take.
        let other = d.used().saturating_sub(index).saturating_sub(measured);
        Parts {
            bytes: [index, measured, other, d.free],
            measured: m.map(|_| name),
            all,
            closed: m.is_some_and(|m| m.measure.from_table && !m.measure.folders[0].at_least),
        }
    }

    fn name(&self, i: usize) -> Option<&'static str> {
        Some(match i {
            0 => "In the index",
            1 => return self.measured,
            2 if self.all => "Not counted",
            2 => "The rest",
            _ => "Free",
        })
    }

    fn why(&self, i: usize) -> Option<&'static str> {
        Some(match i {
            1 if self.measured == Some(SKIPPED) => {
                "In your indexed folders but left out of searches, such as node_modules and .git."
            }
            1 => "Outside your indexed folders, or skipped in them. It shows in the map and the lists, and is not searched.",
            2 if self.all && self.closed => {
                "Used on the drive but found in no file here: the Recycle Bin and the \
                 system\u{2019}s own records."
            }
            2 if self.all => {
                "Used on the drive but found in no file here: folders \
                 that cannot be read, and the system\u{2019}s own records."
            }
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_drive_is_its_parts() {
        let d = Drive {
            path: "/".into(),
            total: 100,
            free: 30,
            id: 1,
        };
        assert_eq!(Parts::of(&d, 20, &State::Not(None)).bytes, [20, 0, 50, 30]);
        // Files can be longer than what they take on the disk.
        assert_eq!(Parts::of(&d, 90, &State::Whole(None)).bytes, [90, 0, 0, 30]);
    }

    #[test]
    fn its_age_is_said_in_words() {
        assert_eq!(age(100, 130), "Measured just now");
        // The clock was set back.
        assert_eq!(age(100, 50), "Measured just now");
        assert_eq!(age(0, 300), "Measured 5 min ago");
    }
}
