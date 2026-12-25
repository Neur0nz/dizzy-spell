//! What can likely go, for the disk space window (`appcore::tidy`): looked for again as the
//! index changes, and the files that are the same as another one, which are read whole to be
//! told and so only when the person asks. Both run off the interface thread and end with their
//! window. The window's "Clean up" list and the panel at its right show what they found.

use std::fs::File;
use std::io::Read as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use accesskit::Role;
use engine::Engine;
use iced::widget::{button, column, container, row, tooltip};
use iced::{Alignment, Element, Length, Task};

use appcore::aside::Stamp;
use appcore::disk::{Page, Suggestion};
use appcore::rest::Beside;
use appcore::tidy::{self, By, Extra, Found, Known, Rule};

use crate::tokens::{self as tk, Tokens};
use crate::tray::Places;
use crate::view::{hfill, label, quiet, secondary, tip};
use crate::{after, blocking, data, recycle, space, styles};
use crate::{Message, SANS_SEMIBOLD};

type El<'a> = Element<'a, Message>;

/// The least time between two looks at the index, and how many times as long as the last one
/// took it is at least. Tests wait for all that was begun.
const REST: Duration = Duration::from_secs(if cfg!(test) { 0 } else { 60 });
const RESTS: u32 = if cfg!(test) { 0 } else { 50 };
/// How often a comparison says how far it is.
const TICK: Duration = Duration::from_millis(250);

#[derive(Default)]
pub struct Tidy {
    found: Arc<Found>,
    /// Looking at the index: its end stops it.
    run: Option<Stops>,
    /// When the last look at the index ended, and how long it took.
    last: Option<(Instant, Duration)>,
    /// What it was of: the index's generation, and what was measured beside it.
    of: Option<(u64, Weak<Beside>)>,
    /// Another look is due (`Msg::Due`).
    due: bool,
    same: Same,
    /// The comparisons begun, counted: what one that was stopped says is dropped.
    seq: u64,
}

/// The search for files that are the same as another.
#[derive(Default)]
enum Same {
    #[default]
    Not,
    Looking(Arc<Progress>, #[allow(dead_code)] Stops),
    Done,
}

/// Ends its work when it is dropped.
struct Stops(Arc<AtomicBool>);

impl Stops {
    fn new() -> (Stops, Arc<AtomicBool>) {
        let stop = Arc::<AtomicBool>::default();
        (Stops(stop.clone()), stop)
    }
}

impl Drop for Stops {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// The bytes compared so far, of all there are to compare.
#[derive(Default)]
struct Progress {
    seen: AtomicU64,
    all: AtomicU64,
}

#[derive(Debug, Clone)]
pub enum Msg {
    /// What a look at the index found, in this long.
    Found(Box<Found>, Duration),
    /// Time for another look.
    Due,
    /// Compare the large files.
    Compare,
    Stop,
    /// Show how far comparison `.0` is.
    Tick(u64),
    /// Which files comparison `.0` found to be the same as another.
    Same(u64, Vec<Extra>),
    /// Open or close what a rule found.
    Toggle(Rule),
    /// Show what a rule found.
    Show(Rule),
    /// Set all that a rule found aside.
    Aside(Rule),
}

pub fn say(m: Msg) -> Message {
    Message::Space(space::Msg::Tidy(m))
}

impl Tidy {
    pub fn found(&self) -> &Arc<Found> {
        &self.found
    }

    /// Whether the index was not gone through yet.
    fn is_new(&self) -> bool {
        self.last.is_none()
    }

    /// Look for what can go in what `page` was made of, if that changed since the last time and
    /// some time passed. What was measured by itself is new at once.
    pub fn look(
        &mut self,
        page: Option<&Page>,
        engine: &Engine,
        places: Option<&Arc<Places>>,
        beside: &Arc<Beside>,
    ) -> Task<Message> {
        let (Some(page), Some(places)) = (page, places) else {
            return Task::none();
        };
        // One with a search weighed has nothing of what was measured.
        let whole = page.ask.lens.is_empty() && page.is_with(beside);
        if self.run.is_some() || !whole {
            return Task::none();
        }
        let of = (page.generation(), Arc::downgrade(beside));
        let measured = match &self.of {
            Some((at, was)) if was.ptr_eq(&of.1) => {
                if *at == of.0 {
                    return Task::none();
                }
                false
            }
            _ => true,
        };
        if let Some((at, took)) = self.last.filter(|_| !measured) {
            let left = REST.max(took * RESTS).saturating_sub(at.elapsed());
            if !left.is_zero() {
                if std::mem::replace(&mut self.due, true) {
                    return Task::none();
                }
                return after(left, say(Msg::Due));
            }
        }
        self.of = Some(of);
        let (stops, stop) = Stops::new();
        self.run = Some(stops);
        let (page, engine, places) = (page.clone(), engine.clone(), places.clone());
        let work = move || {
            let from = Instant::now();
            let by = |stop: &AtomicBool| stop.load(Ordering::Relaxed);
            let found = with(&places, &|| by(&stop), |by| {
                tidy::find(&page, &engine, by, oskit::now())
            });
            Some((Box::new(found?), from.elapsed()))
        };
        blocking(work, |found| match found {
            Some((found, took)) => say(Msg::Found(found, took)),
            None => Message::Noop,
        })
    }

    pub fn update(
        &mut self,
        m: Msg,
        page: Option<&Page>,
        engine: &Engine,
        places: Option<&Arc<Places>>,
    ) -> Task<Message> {
        match m {
            Msg::Found(mut found, took) => {
                self.run = None;
                self.last = Some((Instant::now(), took));
                found.copies = self.found.copies.clone();
                // With nothing new the page on screen stays good.
                if *found != *self.found {
                    self.found = Arc::new(*found);
                }
            }
            Msg::Due => self.due = false,
            Msg::Compare => {
                let (Some(page), Some(places)) = (page, places) else {
                    return Task::none();
                };
                self.seq += 1;
                let seq = self.seq;
                let (stops, stop) = Stops::new();
                let progress = Arc::<Progress>::default();
                self.same = Same::Looking(progress.clone(), stops);
                let (page, engine, places) = (page.clone(), engine.clone(), places.clone());
                let work = move || {
                    let stopped = || stop.load(Ordering::Relaxed);
                    let groups = with(&places, &stopped, |by| {
                        let away = engine::remote(page.places());
                        tidy::same_size(&page, &engine, by, &away)
                    });
                    same(groups, &places.known, &progress, &stopped)
                };
                let work = blocking(work, move |same| match same {
                    Some(same) => say(Msg::Same(seq, same)),
                    None => Message::Noop,
                });
                return Task::batch([work, tick(seq)]);
            }
            Msg::Stop => self.same = Same::Not,
            Msg::Tick(seq) => {
                if seq == self.seq && matches!(self.same, Same::Looking(..)) {
                    return tick(seq);
                }
            }
            Msg::Same(seq, copies) => {
                if seq == self.seq && matches!(self.same, Same::Looking(..)) {
                    self.same = Same::Done;
                    let by_rule = self.found.by_rule.clone();
                    self.found = Arc::new(Found { by_rule, copies });
                }
            }
            // The window's: what its list shows, and what is set aside.
            Msg::Toggle(_) | Msg::Show(_) | Msg::Aside(_) => {}
        }
        Task::none()
    }

    /// The menu's entry for the comparison.
    pub fn offers(&self) -> (&'static str, Message) {
        match self.same {
            Same::Looking(..) => ("Stop comparing files", say(Msg::Stop)),
            _ => ("Look for duplicate files", say(Msg::Compare)),
        }
    }
}

fn tick(seq: u64) -> Task<Message> {
    after(TICK, say(Msg::Tick(seq)))
}

/// Do `f` with what `places` allow.
fn with<T>(places: &Places, stopped: &dyn Fn() -> bool, f: impl FnOnce(&By) -> T) -> T {
    let synced: Vec<PathBuf> = places.synced.iter().map(|s| s.folder.clone()).collect();
    f(&By {
        known: &places.known,
        offers: &|p| places.kept.offers(p),
        synced: &synced,
        came: &recycle::came,
        stopped,
    })
}

/// The most files of one size that are compared: each is open meanwhile.
const MOST: usize = 256;

/// Which files of `groups` are the same as another, and the one that stays. `None` when it was
/// stopped.
fn same(
    groups: Vec<Vec<PathBuf>>,
    known: &Known,
    progress: &Progress,
    stopped: &dyn Fn() -> bool,
) -> Option<Vec<Extra>> {
    let mut all: Vec<(PathBuf, Stamp)> = Vec::new();
    for path in groups.into_iter().flatten() {
        if stopped() {
            return None;
        }
        let Ok(Some(s)) = recycle::stamp(&path) else {
            continue;
        };
        // One that is online only would be fetched, and one with a second name frees nothing.
        let own = !s.is_dir && !s.link && !s.online && s.names <= 1;
        // The same file reached in two ways is one.
        if own && all.iter().all(|(_, a)| a.id != s.id) {
            all.push((path, s));
        }
    }
    all.sort_by(|a, b| b.1.size.cmp(&a.1.size).then_with(|| a.0.cmp(&b.0)));
    let groups = all.chunk_by(|a, b| a.1.size == b.1.size);
    let groups: Vec<_> = groups
        .filter(|g| g.len() > 1 && g[0].1.size > 0)
        .map(|g| &g[..g.len().min(MOST)])
        .collect();
    let bytes = groups.iter().map(|g| g[0].1.size * g.len() as u64).sum();
    progress.all.store(bytes, Ordering::Relaxed);
    let mut found = Vec::new();
    for g in groups {
        for mut alike in alike(g, progress, stopped)? {
            // Written to meanwhile, it may have been read half and half.
            alike.retain(|(p, was)| recycle::stamp(p).ok().flatten() == Some(*was));
            if alike.len() < 2 {
                continue;
            }
            let of = |(p, s): &(PathBuf, Stamp)| (p.clone(), s.written);
            let by_time: Vec<_> = alike.iter().map(of).collect();
            let stays = alike.swap_remove(tidy::stays(&by_time, &known.downloads));
            found.extend(alike.into_iter().map(|(path, stamp)| Extra {
                path,
                stamp,
                other: stays.0.clone(),
                other_stamp: stays.1,
            }));
        }
    }
    Some(found)
}

/// `files`, all of one size, by what is in them: those alike together. They are read side by
/// side, and one is let go as soon as it is like no other.
fn alike(
    files: &[(PathBuf, Stamp)],
    progress: &Progress,
    stopped: &dyn Fn() -> bool,
) -> Option<Vec<Vec<(PathBuf, Stamp)>>> {
    const ROOM: u64 = 16 << 20;
    let size = files[0].1.size;
    let seen = |n: u64| progress.seen.fetch_add(n, Ordering::Relaxed);
    let mut open = Vec::new();
    for f in files {
        match File::open(&f.0) {
            Ok(file) => open.push((file, f)),
            Err(_) => _ = seen(size),
        }
    }
    let mut classes = vec![open];
    let mut at = 0;
    while at < size && !classes.is_empty() {
        let n = classes.iter().map(Vec::len).sum::<usize>() as u64;
        // Long reads: a hard drive moves its head for each.
        let part = (ROOM / n.max(1)).clamp(256 << 10, 4 << 20).min(size - at);
        let mut next = Vec::new();
        for class in classes {
            let mut kinds: Vec<(Vec<u8>, Vec<_>)> = Vec::new();
            for (mut file, f) in class {
                if stopped() {
                    return None;
                }
                let mut buf = vec![0; part as usize];
                if file.read_exact(&mut buf).is_err() {
                    seen(size - at);
                    continue;
                }
                seen(part);
                match kinds.iter_mut().find(|(b, _)| *b == buf) {
                    Some((_, v)) => v.push((file, f)),
                    None => kinds.push((buf, vec![(file, f)])),
                }
            }
            for (_, v) in kinds {
                match v.len() {
                    1 => _ = seen(size - at - part),
                    _ => next.push(v),
                }
            }
        }
        classes = next;
        at += part;
    }
    let paths = |c: Vec<(File, &(PathBuf, Stamp))>| c.into_iter().map(|(_, f)| f.clone()).collect();
    Some(classes.into_iter().map(paths).collect())
}

// ---------- the view ----------

/// How sure it is that what `rule` finds is not missed, in two words.
pub fn sure(rule: Rule) -> &'static str {
    match rule.is_safe() {
        true => "usually safe",
        false => "check first",
    }
}

fn sum(all: &[Suggestion], safe: bool) -> u64 {
    let of = all.iter().filter(|s| s.rule.is_safe() == safe);
    of.map(|s| s.bytes).sum()
}

impl Tidy {
    /// The line above the list: how much there is of both, and the comparison of files.
    pub fn head<'a>(&self, t: Tokens, page: &Page) -> El<'a> {
        let s = tk::sizes();
        let faint = |w: String| label(w, s.caption, t.ink_muted);
        let part = |safe, words| match sum(page.tidy(), safe) {
            0 => None,
            n => Some(format!("{} {words}", data::size(n))),
        };
        let parts = [
            part(true, "usually safe to clear"),
            part(false, "to check first"),
        ];
        let parts: Vec<String> = parts.into_iter().flatten().collect();
        let words = |w: &'static str| label(w, s.caption, t.ink);
        let look = "Compares the contents of files over 100 MB that are the same size. It reads \
                    them whole, which can take a while.";
        let at = tooltip::Position::Top;
        let end: Vec<El> = match &self.same {
            _ if !page.ask.lens.is_empty() => Vec::new(),
            Same::Not => {
                let b = secondary(t, words("Look for duplicates"), say(Msg::Compare));
                vec![tip(t, b, look, at)]
            }
            Same::Looking(p, _) => {
                let all = p.all.load(Ordering::Relaxed).max(1);
                let share = p.seen.load(Ordering::Relaxed) * 100 / all;
                vec![
                    faint(format!("Comparing large files\u{2026} {}%", share.min(100))).into(),
                    quiet(t, words("Stop"), false, say(Msg::Stop)),
                ]
            }
            Same::Done => {
                let b = quiet(t, words("Again"), false, say(Msg::Compare));
                // Not how many: some may be listed as something else, or lie elsewhere.
                let said = match self.found.copies.is_empty() {
                    true => "No two files over 100 MB are the same",
                    false => "Files over 100 MB were compared",
                };
                vec![faint(said.into()).into(), tip(t, b, look, at)]
            }
        };
        container(
            row![label(parts.join(" \u{b7} "), s.caption, t.ink), hfill()]
                .extend(end)
                .spacing(tk::SPACE_MD)
                .align_y(Alignment::Center),
        )
        .height(tk::CONTROL + tk::SPACE_MD)
        .padding([0.0, tk::ROW_PAD])
        .align_y(Alignment::Center)
        .into()
    }

    /// What the list says when it has nothing.
    pub fn nothing(&self, page: &Page) -> &'static str {
        match page.ask.lens.is_empty() {
            false => "Clear the search above to see what can likely go.",
            true if self.is_new() => "Looking for what can likely go\u{2026}",
            true => "Nothing here that is likely not needed.",
        }
    }
}

/// The part of the window at the right: how much each rule found, each a way to its list.
pub fn panel<'a>(t: Tokens, page: &'a Page) -> Option<El<'a>> {
    let s = tk::sizes();
    let all = page.tidy();
    let mut halves = column![].spacing(tk::SPACE_LG);
    for safe in [true, false] {
        let bytes = sum(all, safe);
        if bytes == 0 {
            continue;
        }
        let head = if safe {
            "Usually safe to clear"
        } else {
            "Check first"
        };
        let line = |w: El<'a>, bytes, ink| {
            let size = label(data::size(bytes), s.caption, ink);
            row![w, hfill(), size].align_y(Alignment::Center)
        };
        let bold = label(head, s.caption, t.ink_muted).font(SANS_SEMIBOLD);
        let head = container(line(bold.into(), bytes, t.ink_muted)).height(tk::CONTROL);
        let mut half = column![head.align_y(Alignment::Center)].spacing(tk::SPACE_XS);
        for s in all.iter().filter(|s| s.rule.is_safe() == safe) {
            let name = label(s.rule.name(), tk::sizes().caption, t.ink).into();
            let b = button(line(name, s.bytes, t.ink_muted).width(Length::Fill))
                .padding([tk::SPACE_XXS, 0.0])
                .on_press(say(Msg::Show(s.rule)))
                .style(styles::link(t));
            let b = crate::a11y::named(b, Role::Button, format!("Show {}", s.rule.name()));
            half = half.push(tip(t, b, s.rule.why(), tooltip::Position::Left));
        }
        halves = halves.push(half);
    }
    (!all.is_empty()).then(|| halves.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_the_same_only_when_all_of_them_is() {
        let d = testkit::TempDir::new();
        let part = 5 << 20;
        let mut a = vec![7u8; part];
        let write = |name: &str, bytes: &[u8]| {
            let p = d.join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, bytes).unwrap();
            p
        };
        let one = write("Downloads/a", &a);
        let two = write("disks/b", &a);
        a[part - 1] = 8;
        let other = write("disks/c", &a);
        let third = write("d", &a);
        a.push(1);
        let long = write("long", &a);
        let linked = write("linked", &a);
        std::fs::hard_link(&linked, d.join("linked too")).unwrap();
        let known = Known {
            downloads: vec![d.join("Downloads")],
            ..Known::default()
        };
        let all = vec![vec![
            one.clone(),
            two.clone(),
            other.clone(),
            third.clone(),
            long,
            linked,
            d.join("linked too"),
            d.join("gone"),
        ]];
        let p = Progress::default();
        let found = same(all.clone(), &known, &p, &|| false).unwrap();
        let found: Vec<_> = found.into_iter().map(|e| (e.path, e.other)).collect();
        assert_eq!(found.len(), 2);
        assert!(found.contains(&(one, two)));
        // As old as each other, or nearly.
        let pair = [(other.clone(), third.clone()), (third, other)];
        assert!(pair.iter().any(|x| found.contains(x)));
        let at = |n: &AtomicU64| n.load(Ordering::Relaxed);
        assert_eq!(
            (at(&p.seen), at(&p.all)),
            (4 * part as u64, 4 * part as u64)
        );
        assert!(same(all, &known, &p, &|| true).is_none());
    }
}
