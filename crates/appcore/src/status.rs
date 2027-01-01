//! The status panel: the bottom bar's status opens it, at any time. It says what the app
//! holds and is doing: each place with its entries and how fresh they are, how the index is
//! held and what it costs, the app's own use of the machine, and while a walk runs, how fast
//! it goes, its threads and listings in flight, what holds it back, and the indexing speed.
//!
//! The engine's facts (`engine::Overview`) are read when the panel opens and every `EVERY`
//! while it stays open; the entries under each place are counted off the interface thread
//! (`Counted`), when it opens and each time the index changed.
//!
//! Every word the app says of the index's state is made here, for all the places that say it:
//! the bottom bars, the panel, Settings, the empty list. A number is only said when it says
//! something. What is not known yet, or does not apply, is said in words or left out: never a 0,
//! a dash or an empty place where a number should be. The types see to it where they can
//! (`engine::Progress`, `Count`), and a test of the window goes through every state on every
//! surface (`view::numbers`).

use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::data;
use engine::admin::{LastRead, Reading};
use engine::{
    CheckHow, CheckNow, EverythingWhy, JournalReach, Limit, Overview, PlaceCounts, Profile,
    Progress, ShareNow, StartCheck, Status, Storage, WalkNow, WatchRoom, WhyWalked,
};

/// How often the open panel reads the engine's facts again.
pub const EVERY: Duration = Duration::from_secs(2);

/// What the open panel shows.
#[derive(Clone, Debug, Default)]
pub struct Panel {
    pub overview: Overview,
}

/// The entries of the places, as last counted. Kept while the panel is closed, so that it opens
/// with the numbers it had, and counted again whenever the index changed since, as often as
/// that is worth its cost.
#[derive(Clone, Debug, Default)]
pub struct Counted {
    last: Option<Tally>,
    /// The count under way: of which index, and since when.
    under_way: Option<(Basis, Instant)>,
}

/// What a count is of.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Basis {
    generation: u64,
    places: Vec<PathBuf>,
    /// The index was still being built or brought up to date.
    partial: bool,
}

#[derive(Clone, Debug)]
struct Tally {
    of: Basis,
    /// `None` where there was no index to count in.
    counts: Option<PlaceCounts>,
    ended: Instant,
    took: Duration,
}

impl Counted {
    /// Whether to count `places` now, in the index at `generation`: it changed since the last
    /// count began, and that is at least `EVERY` ago and 20 times as long as it took. The caller
    /// then does so, and calls `came` with what it got.
    pub fn begin(
        &mut self,
        places: &[PathBuf],
        generation: u64,
        status: &Status,
        now: Instant,
    ) -> bool {
        if self.under_way.is_some() {
            return false;
        }
        let of = Basis {
            generation,
            places: places.to_vec(),
            partial: index_partial(status),
        };
        let due = self.last.as_ref().is_none_or(|l| {
            let rested = now.duration_since(l.ended) >= EVERY.max(l.took * 20);
            let other = l.of.places != of.places || l.of.partial != of.partial;
            other || (rested && l.of.generation != of.generation)
        });
        if due {
            self.under_way = Some((of, now));
        }
        due
    }

    /// The count under way is over. `Err` where it was lost: another follows, and until then
    /// what was counted before stands.
    pub fn came(&mut self, counts: Result<Option<PlaceCounts>, ()>, now: Instant) {
        let Some((of, began)) = self.under_way.take() else {
            return;
        };
        if let Ok(counts) = counts {
            let took = now.duration_since(began);
            self.last = Some(Tally {
                of,
                counts,
                ended: now,
                took,
            });
        }
    }

    pub fn under_way(&self) -> bool {
        self.under_way.is_some()
    }

    /// The last counts that say something of the index as it is now: not those made while it was
    /// half built once it is whole.
    fn now(&self, status: &Status) -> Option<&Tally> {
        let whole = !index_partial(status);
        self.last.as_ref().filter(|l| !(whole && l.of.partial))
    }

    /// The entries at and beneath `place`.
    pub fn of(&self, place: &Path, status: &Status) -> Count {
        let Some(last) = self.now(status) else {
            return Count::Counting;
        };
        let Some(counts) = &last.counts else {
            return Count::None;
        };
        match counts.places.iter().find(|(p, _)| p == place) {
            Some((_, n)) => NonZeroU64::new(*n).map_or(Count::None, Count::Entries),
            None => Count::Counting,
        }
    }

    /// All entries of the index, as of when the places were counted: those that `of` adds up to.
    pub fn total(&self, status: &Status) -> Option<u64> {
        Some(self.now(status)?.counts.as_ref()?.total)
    }
}

/// The entries of a place, for the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Count {
    Entries(NonZeroU64),
    /// The index holds nothing of it.
    None,
    /// Nobody knows yet.
    Counting,
}

impl Count {
    /// "1,204,551", or in a word why there is no number.
    pub fn words(self, status: &Status) -> String {
        match self {
            Count::Entries(n) => crate::group(n.get()),
            Count::None if index_partial(status) => "none yet".into(),
            Count::None => "none".into(),
            Count::Counting => "counting".into(),
        }
    }
}

/// Whether a place's entries follow the disk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    Live,
    /// It is being read, or caught up with.
    Busy,
    /// It cannot be read now, or is not followed.
    Offline,
}

impl Reach {
    fn of(status: &Status, share: Option<&ShareNow>, waits: bool) -> Reach {
        match status {
            _ if waits || share.is_some_and(|s| s.offline) => Reach::Offline,
            Status::Indexing(_) | Status::CatchingUp(_) => Reach::Busy,
            Status::Ready { .. } if share.is_some_and(|s| !checked(s)) => Reach::Busy,
            Status::Ready { .. } => Reach::Live,
            Status::Idle | Status::ReadOnly(_) | Status::Failed(_) => Reach::Offline,
        }
    }
}

/// Whether the share's check after the start is behind it, or it had none.
fn checked(s: &ShareNow) -> bool {
    s.start
        .is_none_or(|c| matches!(c.now, CheckNow::Done | CheckNow::Partly))
}

/// One line of the places: a place the index covers, or a share mounted inside one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaceLine {
    pub path: PathBuf,
    /// Its name in a word: "Home", or the folder's own name.
    pub name: String,
    /// Entries at and beneath it.
    pub count: Count,
    /// How fresh its entries are, in words.
    pub fresh: String,
    pub reach: Reach,
}

/// What the panel lists as places, and what is counted for it: each root, and each share kept
/// current by rescans that is not a root itself (a share mounted inside one).
pub fn listed_places(roots: &[PathBuf], o: &Overview) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = roots.to_vec();
    for s in &o.shares {
        if !paths.contains(&s.path) {
            paths.push(s.path.clone());
        }
    }
    paths
}

/// The panel's line for each of `listed_places`.
pub fn places(
    roots: &[PathBuf],
    home: Option<&Path>,
    status: &Status,
    panel: &Panel,
    counted: &Counted,
    now: Instant,
) -> Vec<PlaceLine> {
    let o = &panel.overview;
    listed_places(roots, o)
        .into_iter()
        .map(|p| {
            let share = o.shares.iter().find(|s| s.path == p);
            let waits = o.waiting.contains(&p);
            let mut walked = o.catch_up.iter().flat_map(|c| &c.walked_why);
            let why = walked.find(|(root, _)| *root == p).map(|(_, why)| *why);
            PlaceLine {
                name: place_name(&p, home),
                fresh: fresh_words(status, share, waits, why, now),
                reach: Reach::of(status, share, waits),
                count: counted.of(&p, status),
                path: p,
            }
        })
        .collect()
}

/// "Home", or the folder's own name, or the whole path for a drive or share root.
pub fn place_name(p: &Path, home: Option<&Path>) -> String {
    if Some(p) == home {
        return "Home".into();
    }
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

/// What the index is doing, in a few words, for a bottom bar.
pub fn state_words(status: &Status, reading: Option<Reading>) -> String {
    match (status, reading) {
        (Status::Indexing(_) | Status::CatchingUp(_), Some(r)) => reading_words(r),
        (Status::Indexing(p), None) => match p {
            Progress::Starting => "Getting ready".into(),
            Progress::Listing(l) => format!("Reading, {} so far", crate::group(l.entries())),
            Progress::Finishing => "Almost ready".into(),
        },
        (Status::CatchingUp(p), None) => match p {
            Progress::Starting => "Catching up".into(),
            Progress::Listing(l) => {
                format!("Catching up, {} so far", crate::group(l.entries()))
            }
            Progress::Finishing => "Catching up, almost done".into(),
        },
        (Status::Idle, _) => "Not read yet".into(),
        (Status::Ready { unsaved: None, .. }, _) => "Live".into(),
        // Searching works; only saving does not. A quiet word, not an error.
        (Status::Ready { .. }, _) => "Live, changes not saved".into(),
        (Status::ReadOnly(_), _) => "As last saved".into(),
        (Status::Failed(_), _) => "Stopped".into(),
    }
}

/// The panel's first line: what the index is doing or holds, with all there is to say of it.
/// `rate` is the walk's (`pace::Clock`).
pub fn head_words(
    status: &Status,
    reading: Option<Reading>,
    rate: Option<f64>,
    counted: &Counted,
) -> String {
    let walk = |verb: &str, l| format!("{verb} \u{b7} {}", crate::pace::head(l, rate));
    match (status, reading) {
        (Status::Indexing(Progress::Listing(l)), None) => walk("Reading", *l),
        (Status::CatchingUp(Progress::Listing(l)), None) => walk("Catching up", *l),
        (Status::Ready { entries, unsaved }, _) => {
            // As many as the places under it add up to, which were counted a moment ago.
            let held = match counted.total(status).unwrap_or(*entries) {
                0 => "nothing indexed".into(),
                n => entries_words(n),
            };
            let live = format!("Live \u{b7} {held}");
            match unsaved {
                Some(why) => format!("{live} \u{b7} changes not saved: {why}"),
                None => live,
            }
        }
        (Status::ReadOnly(why), _) => format!("As last saved \u{b7} {why}"),
        (Status::Failed(why), _) => format!("Stopped \u{b7} {why}"),
        _ => state_words(status, reading),
    }
}

/// "1 entry", "1,204,551 entries".
pub fn entries_words(n: u64) -> String {
    match n {
        1 => "1 entry".into(),
        n => format!("{} entries", crate::group(n)),
    }
}

/// What the index holds, and the `memory` it takes: "1,204,551 entries indexed, 96 MB in memory".
pub fn held_words(entries: u64, memory: Option<u64>) -> String {
    if entries == 0 {
        return "Nothing indexed".into();
    }
    let held = format!("{} indexed", entries_words(entries));
    match memory.filter(|&m| m > 0) {
        Some(m) => format!("{held}, {} in memory", data::size(m)),
        None => held,
    }
}

/// How far a walk that the settings asked for is: "Re-indexing, 1,204,551 of about 1,961,697".
pub fn applying_words(status: &Status) -> String {
    match status.progress() {
        Some(Progress::Listing(l)) => {
            let n = crate::group(l.entries());
            match l.of().filter(|&of| of > l.entries()) {
                Some(of) => format!("Re-indexing, {n} of about {}", crate::group(of)),
                None => format!("Re-indexing, {n} so far"),
            }
        }
        Some(Progress::Finishing) => "Re-indexing, almost done".into(),
        Some(Progress::Starting) | None => "Re-indexing".into(),
    }
}

/// The same for a rebuild of the index that was asked for, in a sentence.
pub fn rebuilding_words(status: &Status) -> String {
    match status.progress() {
        Some(Progress::Listing(l)) => {
            let n = crate::group(l.entries());
            match l.of().filter(|&of| of > l.entries()) {
                Some(of) => format!("Rebuilding: {n} of about {} read.", crate::group(of)),
                None => format!("Rebuilding: {n} read so far."),
            }
        }
        Some(Progress::Finishing) => "Rebuilding: almost done.".into(),
        Some(Progress::Starting) | None => "Rebuilding.".into(),
    }
}

/// Why a search that found nothing may find something yet; `None` once the index is whole.
pub fn more_to_come_words(status: &Status) -> Option<String> {
    let so_far = |l: &engine::Listed| entries_words(l.entries());
    Some(match status {
        Status::Indexing(Progress::Listing(l)) => {
            format!("{} read so far, so more can still appear.", so_far(l))
        }
        Status::Idle | Status::Indexing(_) => {
            "Your files are still being read, so more can still appear.".into()
        }
        Status::CatchingUp(Progress::Listing(l)) => format!(
            "Checking for changes since last time, {} so far, so more can still appear.",
            so_far(l)
        ),
        Status::CatchingUp(_) => {
            "Checking for changes since last time, so more can still appear.".into()
        }
        Status::Ready { .. } | Status::ReadOnly(_) | Status::Failed(_) => return None,
    })
}

/// How fresh a place's entries are: being read, kept live by watching, waiting for the computer
/// to be idle (`waits`), or (a share) when it was listed in full and when it is looked at again;
/// and what was read of it at the start, with the reason where that was all of it (`walked`: a
/// place that is no share was, for this one).
pub fn fresh_words(
    status: &Status,
    share: Option<&ShareNow>,
    waits: bool,
    walked: Option<WhyWalked>,
    now: Instant,
) -> String {
    if share.is_some_and(|s| s.offline) {
        return "offline, kept as last listed".into();
    }
    match status {
        Status::Idle => return "not read yet".into(),
        Status::Indexing(_) => return "being read".into(),
        Status::ReadOnly(_) => return "as last saved, not followed".into(),
        Status::Failed(_) => return "as last read; indexing stopped".into(),
        Status::CatchingUp(_) | Status::Ready { .. } => {}
    }
    if waits {
        return "as last saved, checked once the computer is idle".into();
    }
    let catching_up = matches!(status, Status::CatchingUp(_));
    let Some(s) = share else {
        return match (catching_up, walked) {
            (true, _) => "catching up".into(),
            (false, None) => "live, watched for changes".into(),
            (false, Some(why)) => format!(
                "live, watched for changes \u{b7} read in full at the start, as {}",
                walked_words(why)
            ),
        };
    };
    let mut parts = Vec::new();
    match s.start {
        Some(c) if !checked(s) => parts.push(check_words(c)),
        _ if catching_up => parts.push("catching up".into()),
        _ => parts.push("watched".into()),
    }
    if let Some(full) = s.full {
        parts.push(format!("fully listed {}", when_lower(full)));
    }
    if !checked(s) {
        return parts.join(" \u{b7} ");
    }
    parts.extend(s.start.map(check_words));
    if let (Some(at), Some(every)) = (s.rescanned, s.every) {
        let due = (at + every).checked_sub(s.behind);
        parts.push(match due.filter(|due| *due > now) {
            Some(due) => format!("looked at again in {}", span_words(due - now)),
            None => "looked at again when next in use".into(),
        });
    }
    if let Some(why) = &s.not_shared {
        parts.push(format!("not shared with other computers: {why}"));
    }
    parts.join(" \u{b7} ")
}

/// What the check of a share after the start reads or read, and why that is everything.
fn check_words(c: StartCheck) -> String {
    let why = match c.how {
        CheckHow::Skipped { closed } => {
            return format!(
                "not checked at the start, as Dizzy was closed for {}",
                span_words(closed)
            )
        }
        CheckHow::Copied => {
            return "taken from the list another computer keeps of it".into();
        }
        CheckHow::Changes => {
            return match c.now {
                CheckNow::Waiting => "waiting to be checked for changes",
                CheckNow::Running => "being checked for changes, and for folders not read yet",
                CheckNow::Done => "checked for changes at the start",
                CheckNow::Partly => "checked at the start, but not all of it could be read",
            }
            .into()
        }
        CheckHow::Everything(EverythingWhy::NotKept) => "no full reading of it was on record",
        CheckHow::Everything(EverythingWhy::OtherSettings) => {
            "the settings had changed since the last full reading"
        }
        CheckHow::Everything(EverythingWhy::Old) => "the last full reading was too long ago",
    };
    let doing = match c.now {
        CheckNow::Waiting => "waiting to be read in full",
        CheckNow::Running => "being read in full",
        CheckNow::Done => "read in full at the start",
        CheckNow::Partly => "read at the start as far as it could be",
    };
    format!("{doing}, as {why}")
}

/// Why a place on a drive was read in full at the start.
fn walked_words(why: WhyWalked) -> &'static str {
    match why {
        WhyWalked::NoMark => "no earlier reading of it was on record",
        WhyWalked::OtherSettings => "the settings had changed",
        WhyWalked::NoJournal => "its drive keeps no record of changes",
        WhyWalked::Replaced => "its drive's record of changes was started anew",
        WhyWalked::Wrapped => "its drive's record of changes no longer reached back far enough",
        WhyWalked::TooMany => "too many of its folders had changed",
        WhyWalked::Unreadable => "its drive's record of changes could not be read",
    }
}

/// `data::when` for the middle of a sentence: "today 09:14", "yesterday 17:03", "10 Nov 14:31".
fn when_lower(unix: i64) -> String {
    let w = crate::data::when(unix);
    for (big, small) in [("Today", "today"), ("Yesterday", "yesterday")] {
        if let Some(rest) = w.strip_prefix(big) {
            return format!("{small}{rest}");
        }
    }
    format!("on {w}")
}

/// A span of time in a word or two: "under a second", "40 s", "12 min", "5 h", "6 days".
pub fn span_words(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0 => "under a second".into(),
        1..=59 => format!("{s} s"),
        60..=5399 => format!("{} min", (s + 30) / 60),
        5400..=129_599 => format!("{} h", (s + 1800) / 3600),
        _ => format!("{} days", (s + 43_200) / 86_400),
    }
}

/// A latency: "0.8 ms", "12 ms", "1.4 s".
pub fn latency_words(d: Duration) -> String {
    let ms = d.as_secs_f64() * 1000.0;
    if ms < 0.05 {
        "under 0.1 ms".into()
    } else if ms < 10.0 {
        format!("{ms:.1} ms")
    } else if ms < 1000.0 {
        format!("{ms:.0} ms")
    } else {
        format!("{:.1} s", ms / 1000.0)
    }
}

/// A walk behind a live index, in a line: a share's rescan, or a folder walked again after
/// its watch was lost. "Rescanning a share for 12 min."
pub fn background_walk_words(w: &WalkNow) -> String {
    let what = if w.remote {
        "Rescanning a share"
    } else {
        "Walking a folder again"
    };
    format!("{what} for {}.", span_words(w.took))
}

/// What a walk waits for before it lists folders, when it reads the drives' own tables.
pub fn reading_words(r: Reading) -> String {
    match r {
        Reading::Asking => "Waiting for your answer to Windows".into(),
        Reading::Table { done, total } => {
            let percent = (done.min(total) as u128 * 100).checked_div(total as u128);
            match percent.filter(|&p| p > 0) {
                Some(p) => format!("Reading the drive's list of files, {p}%"),
                None => "Reading the drive's list of files".into(),
            }
        }
    }
}

/// How the last try to read the drives' own tables went, in a sentence.
pub fn last_read_words(r: &LastRead) -> String {
    match r {
        LastRead::Read {
            drives,
            entries,
            took,
        } => {
            let drives = match drives {
                1 => "one drive".into(),
                n => format!("{n} drives"),
            };
            let (n, took) = (crate::group(*entries), latency_words(*took));
            format!("Last time it read {n} entries from {drives} in {took}.")
        }
        LastRead::Declined => {
            "Last time Windows was told no, so every folder was read the usual way.".into()
        }
        LastRead::NoDrive => {
            "None of your folders is on a local NTFS drive, so they are read the usual way.".into()
        }
        LastRead::Failed(why) => {
            format!("Last time it did not work, so folders were read the usual way: {why}.")
        }
    }
}

/// `C:` rather than `C:\\`: a sentence reads better, and ends, with it.
fn letter(drive: &Path) -> String {
    drive.display().to_string().trim_end_matches('\\').into()
}

/// How far back each drive's change journal reaches, in a sentence each.
pub fn journal_words(all: &[JournalReach]) -> String {
    const MONTHS: Duration = Duration::from_secs(60 * 24 * 60 * 60);
    let of = |j: &JournalReach| {
        let drive = letter(&j.drive);
        match j.holds() {
            _ if j.size == 0 => format!("{drive} keeps no record."),
            None => format!("{drive} keeps up to {} of changes.", data::size(j.size)),
            Some(d) if d > MONTHS => format!("{drive} keeps months of changes."),
            Some(d) => format!("{drive} keeps about {} of changes.", span_words(d)),
        }
    };
    all.iter().map(of).collect::<Vec<_>>().join(" ")
}

/// What it takes to have those that fall short reach back further, and what comes of it; `None`
/// when none does.
pub fn longer_journals_words(all: &[JournalReach]) -> Option<String> {
    let of = |j: &JournalReach| {
        let (size, drive) = (data::size(j.wanted), letter(&j.drive));
        match j.would_hold() {
            Some(d) => format!("{size} on {drive} for about {}", span_words(d)),
            None => format!("{size} on {drive}"),
        }
    };
    let short: Vec<String> = all.iter().filter(|j| j.is_short()).map(of).collect();
    (!short.is_empty()).then(|| {
        format!(
            "A larger record takes about {}. Windows asks for administrator rights.",
            short.join(", and ")
        )
    })
}

/// What it means that the limit on watched folders falls short.
pub fn watch_room_words(r: &WatchRoom) -> String {
    let (limit, polled) = (crate::group(r.limit), crate::group(r.polled));
    format!(
        "Linux lets all your programs watch {limit} folders together. {polled} of the folders \
         indexed go without, so Dizzy Spell looks at them in turn: what changes there shows \
         later, and that never quite lets the computer rest."
    )
}

/// What a higher limit brings and takes; `None` where it would not help.
pub fn higher_limit_words(r: &WatchRoom) -> Option<String> {
    r.is_short().then(|| {
        let whom = if r.gains() == r.polled {
            "all of them".into()
        } else {
            format!("{} of them", crate::group(r.gains()))
        };
        format!(
            "A limit of {} is enough for {whom}, whose watches take about {} of memory. Linux \
             asks for an administrator's password, and keeps the limit after a restart.",
            crate::group(r.wanted),
            data::size(r.takes())
        )
    })
}

/// What holds the walk back most, in a sentence or two.
pub fn limit_words(w: &WalkNow) -> String {
    let f = w.flight;
    // What each listing waits, and the least one did, once both are known.
    let waits = f.and_then(|f| Some((latency_words(f.last?), latency_words(f.base?))));
    match w.limit() {
        Limit::ShareDown => {
            let since = f.and_then(|f| f.down).map(span_words);
            let since = since.map_or(String::new(), |s| format!(" {s} ago"));
            format!(
                "The share stopped answering{since}. It is tried again every few seconds, and \
                 its folders go on when it is back."
            )
        }
        Limit::Pace => {
            "Held back by the Background speed while you use the PC: a couple of folders at a \
             time."
                .into()
        }
        Limit::HardDrive => {
            "Held back by a hard drive, read one folder at a time so that it does not seek.".into()
        }
        Limit::ShareQueue => match waits {
            Some((wait, best)) => format!(
                "Held back by the share: listings queue there, each listing waiting {wait} \
                 against {best} before, so no more are sent at once."
            ),
            None => {
                "Held back by the share: listings queue there, so no more are sent at once.".into()
            }
        },
        Limit::RoundTrips => match waits {
            Some((wait, best)) => format!(
                "Held back by round trips to the share: each listing waits {wait} ({best} \
                 before), and more are sent at once while that holds."
            ),
            None => {
                "Held back by round trips to the share, while finding how many listings it takes \
                 at once."
                    .into()
            }
        },
        Limit::FewFolders => {
            "Held back by the folders' shape: they are found a few at a time (a deep or narrow \
             tree), so threads wait."
                .into()
        }
        Limit::Drive => "Held back by the drive: every thread is busy listing.".into(),
    }
}

/// The walk's threads, in a line: "6 of 8 threads listing, low priority · 24 in flight on the
/// share (up to 24 now, 32 at most)". `None` before it has any.
pub fn threads_words(w: &WalkNow) -> Option<String> {
    let threads = crate::counted(w.workers as u64, "thread");
    let mut s = match (w.workers, w.listing.min(w.workers)) {
        (0, _) => return None,
        (_, 0) => format!("{threads}, none listing just now"),
        (_, n) => format!("{n} of {threads} listing"),
    };
    let priority = if w.low_priority { "low" } else { "normal" };
    s.push_str(&format!(", {priority} priority"));
    if let Some(f) = w.flight.filter(|f| f.in_flight > 0) {
        s.push_str(&format!(
            " \u{b7} {} in flight on the share (up to {} now, {} at most)",
            f.in_flight,
            f.limit.max(f.in_flight),
            f.peak.max(f.in_flight)
        ));
    }
    Some(s)
}

/// A layout of the index in plain words, for the Storage choice.
pub fn profile_name(p: Profile) -> &'static str {
    match p {
        Profile::Auto => "Auto",
        Profile::Full => "Fastest",
        Profile::Packed => "Compact",
        Profile::RowsOnDisk => "Partly on disk",
        Profile::Tiny => "Smallest",
    }
}

/// How the index is held, in words: "Fastest", "Compact (names compressed), picked by Auto",
/// and the layout chosen to come, when it differs. Without an index yet, the profile it will
/// be held by.
pub fn storage_words(s: &Storage) -> String {
    let held = if !s.loaded {
        s.in_use
    } else if s.tiny {
        Profile::Tiny
    } else if s.rows_on_disk {
        Profile::RowsOnDisk
    } else if s.packed {
        Profile::Packed
    } else {
        Profile::Full
    };
    let mut w = profile_name(held).to_string();
    if s.names_compressed && !s.tiny {
        w.push_str(" (names compressed)");
    }
    if s.loaded && s.in_use == Profile::Auto {
        w.push_str(", picked by Auto");
    }
    if s.chosen != s.in_use {
        w.push_str(&format!("; {} from the next start", profile_name(s.chosen)));
    }
    w
}

/// The index's memory and the `disk` its save folder takes, and the limit: "412 MB in memory ·
/// 1.1 GB on disk · 2.0 GB limit".
pub fn cost_words(o: &Overview, disk: Option<u64>) -> String {
    let mut parts = Vec::new();
    if let Some(m) = o.memory.filter(|&m| m > 0) {
        parts.push(format!("{} in memory", crate::data::size(m)));
    }
    if let Some(d) = disk.filter(|&d| d > 0) {
        parts.push(format!("{} on disk", crate::data::size(d)));
    }
    if let Some(l) = o.limit {
        parts.push(format!("{} limit", crate::data::size(l)));
    }
    parts.join(" \u{b7} ")
}

/// The folders that could not be read, in a line: "3 folders couldn't be read. The rest was
/// indexed." `None` when every folder was read, or was so far.
pub fn failed_words(f: &engine::FailedFolders, status: &Status) -> Option<String> {
    let n = f.total();
    let folders = crate::counted(n, "folder");
    let rest = match status {
        Status::Indexing(_) | Status::CatchingUp(_) => " so far.",
        Status::Ready { .. } | Status::ReadOnly(_) => ". The rest was indexed.",
        Status::Idle | Status::Failed(_) => ".",
    };
    (n > 0).then(|| format!("{folders} couldn\u{2019}t be read{rest}"))
}

/// Those that are only counted (`engine::FailedFolders::not_kept`), for under the list of the
/// others: "and 1,204 more, too many to name". `None` when every one is listed.
pub fn not_named_words(f: &engine::FailedFolders) -> Option<String> {
    let n = f.not_kept;
    (n > 0).then(|| format!("and {} more, too many to name", crate::group(n)))
}

/// Why one folder could not be read, and what happens next: "no permission", "not
/// reachable", "read error, retry in 2 min".
pub fn failure_words(f: &engine::FolderFailure, now: Instant) -> String {
    let why = match f.kind {
        engine::FailureKind::NoPermission => "no permission",
        engine::FailureKind::Unreachable => "not reachable",
        engine::FailureKind::ReadError => "read error",
    };
    match f.next_try {
        Some(at) if at > now => format!("{why}, retry in {}", span_words(at - now)),
        Some(_) => format!("{why}, retrying"),
        None => why.to_string(),
    }
}

/// When the index's shares were last listed in full, in words. Nothing while that may not be
/// over for one of them (`ShareNow::full`).
pub fn full_listing_words(o: &Overview) -> Option<String> {
    if o.shares.iter().any(|s| s.full.is_none()) {
        return None;
    }
    let f = o.full_listing?;
    let age = Some(oskit::now() - f).filter(|&a| a >= 0)?;
    Some(format!(
        "Shares last listed in full {}, {} ago",
        when_lower(f),
        span_words(Duration::from_secs(age as u64))
    ))
}

/// Whether the index is still being built or brought up to date, so that a search over it may
/// miss what is still to come.
pub fn index_partial(s: &Status) -> bool {
    matches!(
        s,
        Status::Idle | Status::Indexing(_) | Status::CatchingUp(_)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::FlightNow;

    /// A window that counts its places, and the index it counts in: what `Counted` is told, and
    /// what is so.
    #[derive(Clone)]
    struct Counting {
        counted: Counted,
        /// Of the index: its changes so far, and whether they are all in.
        generation: u64,
        status: Status,
        places: Vec<PathBuf>,
        now: Instant,
        /// The places, the index and whether it was whole when the count under way began.
        began: Option<(Vec<PathBuf>, u64, bool)>,
    }

    #[derive(Clone, Copy, Debug)]
    enum Step {
        /// The index is caught up with, or built again.
        Walks,
        Whole,
        Grows,
        /// A place is added, or taken away again.
        OtherPlaces,
        /// The open panel looks.
        Look,
        Counted,
        Lost,
        Second,
        Hour,
    }

    impl Counting {
        fn new() -> Counting {
            Counting {
                counted: Counted::default(),
                generation: 1,
                status: Status::Idle,
                places: vec!["/a".into()],
                now: Instant::now(),
                began: None,
            }
        }

        /// What counting gives: no two indexes and no two lists of places have the same.
        fn count(places: &[PathBuf], generation: u64, whole: bool) -> PlaceCounts {
            let each = |i: usize| 100 * generation + 10 * i as u64 + u64::from(whole);
            let each = |(i, p): (usize, &PathBuf)| (p.clone(), each(i));
            let places: Vec<_> = places.iter().enumerate().map(each).collect();
            PlaceCounts {
                total: places.iter().map(|p| p.1).sum(),
                places,
            }
        }

        fn is_whole(&self) -> bool {
            !index_partial(&self.status)
        }

        fn step(&mut self, step: Step) {
            match step {
                Step::Walks => self.status = Status::CatchingUp(Progress::Starting),
                Step::Whole => {
                    self.status = Status::Ready {
                        entries: 1,
                        unsaved: None,
                    }
                }
                Step::Grows => {}
                Step::OtherPlaces if self.places.len() == 1 => self.places.push("/b".into()),
                Step::OtherPlaces => self.places.truncate(1),
                Step::Look => {
                    let (places, now) = (&self.places, self.now);
                    if self
                        .counted
                        .begin(places, self.generation, &self.status, now)
                    {
                        assert!(self.began.is_none(), "one count at a time");
                        self.began = Some((places.clone(), self.generation, self.is_whole()));
                    }
                }
                Step::Counted => {
                    if let Some((places, generation, whole)) = self.began.take() {
                        let counts = Counting::count(&places, generation, whole);
                        self.counted.came(Ok(Some(counts)), self.now);
                    }
                }
                Step::Lost => {
                    self.began = None;
                    self.counted.came(Err(()), self.now);
                }
                Step::Second => self.now += Duration::from_secs(1),
                Step::Hour => self.now += Duration::from_secs(3600),
            }
            if matches!(
                step,
                Step::Walks | Step::Whole | Step::Grows | Step::OtherPlaces
            ) {
                self.generation += 1;
            }
        }

        /// What the panel shows: the total, and each place's.
        fn shown(&self) -> (Option<u64>, Vec<Count>) {
            let of = |p: &PathBuf| self.counted.of(p, &self.status);
            let each = self.places.iter().map(of).collect();
            (self.counted.total(&self.status), each)
        }

        fn check(&self, after: &[Step]) {
            let (total, each) = self.shown();
            if let Some(total) = total {
                assert!(total > 0);
                // No number of an index that was not all there, once it is.
                assert!(!self.is_whole() || total % 10 != 0, "{after:?}: {total}");
            }
            // The places add up to the total, when it is of the same ones.
            let numbers: Vec<u64> = each
                .iter()
                .filter_map(|c| match c {
                    Count::Entries(n) => Some(n.get()),
                    _ => None,
                })
                .collect();
            let same = self.counted.last.as_ref().map(|l| l.of.places.len());
            if let Some(total) = total.filter(|_| same == Some(each.len())) {
                assert_eq!(numbers.iter().sum::<u64>(), total, "{after:?}");
            }

            // From here on nothing more happens but that the panel looks: however it came to be
            // like this, it comes to show what is so, with nothing left to count.
            let mut end = self.clone();
            end.step(Step::Lost);
            let rest = end.counted.last.as_ref().map_or(EVERY, |l| l.took * 20);
            end.now += rest.max(EVERY);
            end.step(Step::Look);
            end.step(Step::Counted);
            let so = Counting::count(&end.places, end.generation, end.is_whole());
            let (total, each) = end.shown();
            assert_eq!(total, Some(so.total), "{after:?}");
            let so = so.places.iter().map(|(_, n)| NonZeroU64::new(*n));
            let so: Vec<_> = so.map(|n| Count::Entries(n.unwrap())).collect();
            assert_eq!(each, so, "{after:?}");
        }
    }

    /// Whatever happens to the index and to the counts, in every order of six steps, the panel
    /// shows no number of a half-built index as the whole's, its places add up, and it never
    /// stays at "counting" or at an old number. `Counted` keeps two things, the last count and
    /// the one under way, and a few steps bring them to anything they can be.
    #[test]
    fn no_order_of_events_leaves_a_wrong_count() {
        use Step::*;
        fn go(at: &Counting, after: &mut Vec<Step>) {
            at.check(after);
            if after.len() == 6 {
                return;
            }
            for step in [
                Walks,
                Whole,
                Grows,
                OtherPlaces,
                Look,
                Counted,
                Lost,
                Second,
                Hour,
            ] {
                let mut next = at.clone();
                next.step(step);
                after.push(step);
                go(&next, after);
                after.pop();
            }
        }
        go(&Counting::new(), &mut Vec::new());
    }

    #[test]
    fn reading_a_drive_says_how_far_it_is_and_how_it_went() {
        let table = |done, total| reading_words(Reading::Table { done, total });
        assert!(table(0, 0).ends_with("files"));
        assert!(table(19, 2000).ends_with("files"), "not 0%");
        assert!(table(999, 2000).ends_with(" 49%"));
        assert!(table(u64::MAX, 2000).ends_with(" 100%"));
        let read = |drives| {
            last_read_words(&LastRead::Read {
                drives,
                entries: 4_200_000,
                took: Duration::from_millis(3140),
            })
        };
        assert_eq!(
            read(1),
            "Last time it read 4,200,000 entries from one drive in 3.1 s."
        );
        assert!(read(2).contains("from 2 drives"));
    }

    #[test]
    fn how_far_back_the_journals_reach_and_what_more_would_take() {
        const MB: u64 = 1 << 20;
        let journal = |drive: &str, size, per_day, wanted| JournalReach {
            drive: drive.into(),
            volume: [0; 16],
            size,
            per_day,
            wanted,
        };
        let c = journal("C:\\", 32 * MB, Some(220 * MB), 1540 * MB);
        let d = journal("D:\\", 0, None, 512 * MB);
        let e = journal("E:\\", 32 * MB, Some(MB / 100), 512 * MB);
        assert_eq!(
            journal_words(&[c.clone(), d.clone(), e.clone()]),
            "C: keeps about 3 h of changes. D: keeps no record. E: keeps months of changes."
        );
        assert_eq!(
            longer_journals_words(&[c.clone(), d, e.clone()]).unwrap(),
            "A larger record takes about 1.5 GB on C: for about 7 days, and 512 MB on D:. \
             Windows asks for administrator rights."
        );
        assert_eq!(longer_journals_words(&[e]), None);
        let young = JournalReach { per_day: None, ..c };
        assert_eq!(journal_words(&[young]), "C: keeps up to 32 MB of changes.");
    }

    #[test]
    fn what_a_higher_limit_on_watched_folders_brings_and_takes() {
        let mut r = WatchRoom {
            limit: 134_000,
            watched: 67_000,
            polled: 120_000,
            wanted: 524_288,
            share: 0.5,
        };
        assert!(watch_room_words(&r).starts_with(
            "Linux lets all your programs watch 134,000 folders together. 120,000 of the folders"
        ));
        assert!(higher_limit_words(&r).unwrap().starts_with(
            "A limit of 524,288 is enough for all of them, whose watches take about 150 MB"
        ));
        r.polled = 600_000;
        assert!(higher_limit_words(&r)
            .unwrap()
            .starts_with("A limit of 524,288 is enough for 195,144 of them, whose"));
        r.wanted = r.limit;
        assert_eq!(higher_limit_words(&r), None);
    }

    fn walk() -> WalkNow {
        WalkNow {
            took: Duration::from_secs(5),
            threads: 8,
            most: 64,
            workers: 8,
            listing: 6,
            waiting: 0,
            remote: true,
            spinning: false,
            low_priority: true,
            held_back: false,
            flight: Some(FlightNow {
                in_flight: 24,
                limit: 24,
                peak: 32,
                base: Some(Duration::from_millis(12)),
                last: Some(Duration::from_millis(48)),
                down: None,
            }),
        }
    }

    #[test]
    fn a_count_names_one_or_many() {
        let said = [0, 1, 2345].map(|n| crate::counted(n, "file"));
        assert_eq!(said, ["0 files", "1 file", "2,345 files"]);
    }

    #[test]
    fn a_share_that_stopped_answering_in_words() {
        let mut w = walk();
        w.flight.as_mut().unwrap().down = Some(Duration::from_secs(40));
        assert_eq!(
            limit_words(&w),
            "The share stopped answering 40 s ago. It is tried again every few seconds, and its \
             folders go on when it is back."
        );
    }

    #[test]
    fn a_walk_in_words() {
        let w = walk();
        assert_eq!(
            threads_words(&w).unwrap(),
            "6 of 8 threads listing, low priority \u{b7} 24 in flight on the share \
             (up to 24 now, 32 at most)"
        );
        let mut quiet = w;
        quiet.listing = 0;
        quiet.flight.as_mut().unwrap().in_flight = 0;
        assert_eq!(
            threads_words(&quiet).unwrap(),
            "8 threads, none listing just now, low priority"
        );
        quiet.workers = 0;
        assert_eq!(threads_words(&quiet), None);
        assert!(
            limit_words(&w).contains("waiting 48 ms against 12 ms"),
            "{}",
            limit_words(&w)
        );
        let local = WalkNow {
            remote: false,
            flight: None,
            waiting: 40,
            listing: 8,
            ..w
        };
        assert_eq!(
            limit_words(&local),
            "Held back by the drive: every thread is busy listing."
        );
        assert_eq!(background_walk_words(&w), "Rescanning a share for 5 s.");
        assert_eq!(
            background_walk_words(&local),
            "Walking a folder again for 5 s."
        );
    }

    #[test]
    fn failed_folders_in_words() {
        let now = Instant::now();
        let none = engine::FailedFolders::default();
        let ready = Status::Ready {
            entries: 9,
            unsaved: None,
        };
        assert_eq!(failed_words(&none, &ready), None);
        assert_eq!(not_named_words(&none), None);
        let f = |kind, next_try| engine::FolderFailure {
            path: PathBuf::from("/mnt/nas/x"),
            kind,
            error: "Input/output error".into(),
            at: std::time::SystemTime::now(),
            attempts: 1,
            next_try,
        };
        let some = engine::FailedFolders {
            folders: vec![f(engine::FailureKind::NoPermission, None)],
            not_kept: 2,
        };
        assert_eq!(
            failed_words(&some, &ready).as_deref(),
            Some("3 folders couldn\u{2019}t be read. The rest was indexed.")
        );
        assert_eq!(
            failed_words(&some, &Status::Indexing(Progress::Finishing)).as_deref(),
            Some("3 folders couldn\u{2019}t be read so far.")
        );
        assert_eq!(
            not_named_words(&some).as_deref(),
            Some("and 2 more, too many to name")
        );
        assert_eq!(
            failure_words(&f(engine::FailureKind::NoPermission, None), now),
            "no permission"
        );
        assert_eq!(
            failure_words(
                &f(
                    engine::FailureKind::ReadError,
                    Some(now + Duration::from_secs(120))
                ),
                now
            ),
            "read error, retry in 2 min"
        );
        assert_eq!(
            failure_words(&f(engine::FailureKind::Unreachable, Some(now)), now),
            "not reachable, retrying"
        );
    }

    #[test]
    fn spans_and_latencies() {
        assert_eq!(span_words(Duration::from_millis(900)), "under a second");
        assert_eq!(span_words(Duration::from_secs(40)), "40 s");
        assert_eq!(span_words(Duration::from_secs(700)), "12 min");
        assert_eq!(span_words(Duration::from_secs(5 * 3600)), "5 h");
        assert_eq!(span_words(Duration::from_secs(6 * 86_400)), "6 days");
        assert_eq!(latency_words(Duration::from_micros(8)), "under 0.1 ms");
        assert_eq!(latency_words(Duration::from_micros(800)), "0.8 ms");
        assert_eq!(latency_words(Duration::from_millis(48)), "48 ms");
        assert_eq!(latency_words(Duration::from_millis(1400)), "1.4 s");
    }

    #[test]
    fn storage_in_words() {
        let s = Storage {
            chosen: engine::Profile::Auto,
            in_use: engine::Profile::Auto,
            loaded: true,
            packed: true,
            names_compressed: true,
            ..Storage::default()
        };
        assert_eq!(
            storage_words(&s),
            "Compact (names compressed), picked by Auto"
        );
        let full = Storage {
            chosen: engine::Profile::Tiny,
            in_use: engine::Profile::Full,
            loaded: true,
            ..Storage::default()
        };
        assert_eq!(
            storage_words(&full),
            "Fastest; Smallest from the next start"
        );
        // Nothing is held yet: no word of how.
        for (in_use, words) in [
            (engine::Profile::Auto, "Auto"),
            (engine::Profile::Packed, "Compact"),
        ] {
            let none = Storage {
                chosen: in_use,
                in_use,
                ..Storage::default()
            };
            assert_eq!(storage_words(&none), words);
        }
    }

    #[test]
    fn places_say_how_fresh_they_are() {
        let now = Instant::now();
        let ready = Status::Ready {
            entries: 10,
            unsaved: None,
        };
        let nas = ShareNow {
            path: PathBuf::from("/mnt/nas"),
            rescanned: Some(now),
            every: Some(Duration::from_secs(3 * 86_400)),
            ..ShareNow::default()
        };
        let gone = ShareNow {
            path: PathBuf::from("/mnt/backup"),
            offline: true,
            ..ShareNow::default()
        };
        let mut panel = Panel::default();
        panel.overview.shares = vec![gone.clone(), nas.clone()];
        panel.overview.waiting = vec![PathBuf::from("/data")];
        let home = PathBuf::from("/home/ada");
        let roots = [home.clone(), nas.path.clone(), PathBuf::from("/data")];
        let mut counted = Counted::default();
        assert!(counted.begin(&roots, 1, &ready, now));
        let counts = PlaceCounts {
            total: 12,
            places: vec![(home.clone(), 12), (nas.path.clone(), 0)],
        };
        counted.came(Ok(Some(counts)), now);
        let lines = places(&roots, Some(&home), &ready, &panel, &counted, now);
        let words: Vec<(&str, String, String, Reach)> = lines
            .into_iter()
            .map(|l| match l.path.file_name().unwrap().to_str().unwrap() {
                "ada" => ("Home", l.fresh, l.count.words(&ready), l.reach),
                "nas" => ("nas", l.fresh, l.count.words(&ready), l.reach),
                "data" => ("data", l.fresh, l.count.words(&ready), l.reach),
                _ => ("backup", l.fresh, l.count.words(&ready), l.reach),
            })
            .collect();
        let line = |name, fresh: &str, count: &str, reach| {
            (name, fresh.to_string(), count.to_string(), reach)
        };
        assert_eq!(
            words,
            [
                line("Home", "live, watched for changes", "12", Reach::Live),
                line(
                    "nas",
                    "watched \u{b7} looked at again in 3 days",
                    "none",
                    Reach::Live
                ),
                line(
                    "data",
                    "as last saved, checked once the computer is idle",
                    "counting",
                    Reach::Offline
                ),
                line(
                    "backup",
                    "offline, kept as last listed",
                    "counting",
                    Reach::Offline
                ),
            ]
        );
        assert_eq!(
            fresh_words(
                &Status::Indexing(Progress::listing(1, None)),
                Some(&nas),
                false,
                None,
                now
            ),
            "being read"
        );
    }

    /// What was read of a place at the start, and why.
    #[test]
    fn places_say_why_they_were_read_in_full() {
        let now = Instant::now();
        let ready = Status::Ready {
            entries: 10,
            unsaved: None,
        };
        let share = |how, state, behind| ShareNow {
            rescanned: Some(now),
            every: Some(Duration::from_secs(3 * 86_400)),
            behind: Duration::from_secs(behind),
            start: Some(StartCheck { how, now: state }),
            ..ShareNow::default()
        };
        let old = CheckHow::Everything(EverythingWhy::Old);
        let closed = CheckHow::Skipped {
            closed: Duration::from_secs(40),
        };
        for (share, says, reach) in [
            (
                share(CheckHow::Changes, CheckNow::Waiting, 0),
                "waiting to be checked for changes",
                Reach::Busy,
            ),
            (
                share(old, CheckNow::Running, 0),
                "being read in full, as the last full reading was too long ago",
                Reach::Busy,
            ),
            (
                share(old, CheckNow::Done, 0),
                "watched \u{b7} read in full at the start, as the last full reading was too long \
                 ago \u{b7} looked at again in 3 days",
                Reach::Live,
            ),
            (
                ShareNow {
                    not_shared: Some("Permission denied".into()),
                    ..share(CheckHow::Copied, CheckNow::Done, 0)
                },
                "watched \u{b7} taken from the list another computer keeps of it \u{b7} looked at \
                 again in 3 days \u{b7} not shared with other computers: Permission denied",
                Reach::Live,
            ),
            // It was last looked at a day before this run, which the wait counts from.
            (
                share(closed, CheckNow::Done, 86_400),
                "watched \u{b7} not checked at the start, as Dizzy was closed for 40 s \u{b7} \
                 looked at again in 2 days",
                Reach::Live,
            ),
            (
                share(closed, CheckNow::Done, 9 * 86_400),
                "watched \u{b7} not checked at the start, as Dizzy was closed for 40 s \u{b7} \
                 looked at again when next in use",
                Reach::Live,
            ),
        ] {
            assert_eq!(fresh_words(&ready, Some(&share), false, None, now), says);
            assert_eq!(Reach::of(&ready, Some(&share), false), reach, "{says}");
        }
        assert_eq!(
            fresh_words(&ready, None, false, Some(WhyWalked::TooMany), now),
            "live, watched for changes \u{b7} read in full at the start, as too many of its \
             folders had changed"
        );
    }

    /// The numbers the panel had show until newer ones came; those of a half-built index do not
    /// outlive the building; and no index has "none", not nothing.
    #[test]
    fn the_places_are_counted_again_as_the_index_changes() {
        let t = Instant::now();
        let at = |ms| t + Duration::from_millis(ms);
        let home = PathBuf::from("/home/ada");
        let roots = std::slice::from_ref(&home);
        let ready = Status::Ready {
            entries: 7,
            unsaved: None,
        };
        let reading = Status::Indexing(Progress::listing(5, None));
        let some = |n: u64| {
            Some(PlaceCounts {
                total: n,
                places: vec![(home.clone(), n)],
            })
        };
        let mut c = Counted::default();
        let says = |c: &Counted, s: &Status| c.of(&home, s).words(s);
        assert_eq!(says(&c, &reading), "counting");
        assert!(c.begin(roots, 1, &reading, at(0)) && !c.begin(roots, 2, &reading, at(1)));
        c.came(Ok(None), at(2));
        assert_eq!(says(&c, &reading), "none yet", "there is no index");
        assert_eq!(c.total(&reading), None);
        assert!(!c.begin(roots, 2, &reading, at(1000)), "too soon");
        assert!(c.begin(roots, 2, &reading, at(2100)));
        c.came(Ok(some(3)), at(2300));
        assert_eq!(says(&c, &reading), "3");

        // The walk is over: what was counted during it is not the whole.
        assert_eq!(
            (says(&c, &ready), c.total(&ready)),
            ("counting".into(), None)
        );
        assert!(c.begin(roots, 3, &ready, at(2400)), "at once");
        c.came(Ok(some(7)), at(2600));
        assert_eq!((says(&c, &ready), c.total(&ready)), ("7".into(), Some(7)));
        // As it took 200 ms, not every 2 s, though the index changes.
        assert!(!c.begin(roots, 3, &ready, at(60_000)), "nothing changed");
        assert!(!c.begin(roots, 4, &ready, at(6000)));
        assert!(c.begin(roots, 4, &ready, at(6700)));
        assert_eq!(says(&c, &ready), "7", "until the next is there");
        // Lost: what was counted stands, and it is counted again.
        c.came(Err(()), at(6800));
        assert_eq!(says(&c, &ready), "7");
        assert!(c.begin(roots, 4, &ready, at(6900)));
        c.came(Ok(some(0)), at(7000));
        assert_eq!(says(&c, &ready), "none");
        // Another place: counted at once, and until then not blank.
        let two = [home.clone(), PathBuf::from("/data")];
        assert_eq!(c.of(&two[1], &ready), Count::Counting);
        assert!(c.begin(&two, 4, &ready, at(7001)));
    }

    #[test]
    fn what_the_index_is_doing_in_words() {
        let ready = |entries, unsaved: Option<&str>| Status::Ready {
            entries,
            unsaved: unsaved.map(String::from),
        };
        let listing = Progress::listing(1200, Some(5000));
        let all = [
            (Status::Idle, "Not read yet"),
            (Status::Indexing(Progress::Starting), "Getting ready"),
            (Status::Indexing(listing), "Reading, 1,200 so far"),
            (Status::Indexing(Progress::Finishing), "Almost ready"),
            (Status::CatchingUp(Progress::Starting), "Catching up"),
            (Status::CatchingUp(listing), "Catching up, 1,200 so far"),
            (
                Status::CatchingUp(Progress::Finishing),
                "Catching up, almost done",
            ),
            (ready(7, None), "Live"),
            (ready(7, Some("no room")), "Live, changes not saved"),
            (Status::ReadOnly("why".into()), "As last saved"),
            (Status::Failed("why".into()), "Stopped"),
        ];
        for (status, words) in all {
            assert_eq!(state_words(&status, None), words);
        }
        let none = Counted::default();
        let head = |s: Status, rate| head_words(&s, None, rate, &none);
        assert_eq!(
            head(Status::CatchingUp(listing), Some(400.0)),
            "Catching up \u{b7} 1,200 of about 5,000 \u{b7} 400 a second \u{b7} under a minute left"
        );
        assert_eq!(
            head(Status::CatchingUp(Progress::Starting), None),
            "Catching up"
        );
        assert_eq!(head(ready(0, None), None), "Live \u{b7} nothing indexed");
        assert_eq!(
            head(ready(1200, Some("no room")), None),
            "Live \u{b7} 1,200 entries \u{b7} changes not saved: no room"
        );
        let applying = |p| applying_words(&Status::CatchingUp(p));
        assert_eq!(applying(listing), "Re-indexing, 1,200 of about 5,000");
        assert_eq!(
            applying(Progress::listing(1200, Some(900))),
            "Re-indexing, 1,200 so far"
        );
        assert_eq!(applying(Progress::Starting), "Re-indexing");
        assert_eq!(applying(Progress::Finishing), "Re-indexing, almost done");
    }
}
