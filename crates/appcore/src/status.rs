//! The status panel: the bottom bar's status opens it, at any time. It says what the app
//! holds and is doing: each place with its entries and how fresh they are, how the index is
//! held and what it costs, the app's own use of the machine, and while a walk runs, how fast
//! it goes, its threads and listings in flight, what holds it back, and the indexing speed.
//!
//! The engine's facts (`engine::Overview`) are read when the panel opens and every `EVERY`
//! while it stays open; the entries under each place are counted off the interface thread,
//! when it opens and whenever a walk ends with the panel open.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::data;
use engine::admin::{LastRead, Reading};
use engine::{
    JournalReach, Limit, Overview, Profile, ShareNow, Status, Storage, WalkNow, WatchRoom,
};

/// How often the open panel reads the engine's facts again.
pub const EVERY: Duration = Duration::from_secs(2);

/// What the open panel shows.
#[derive(Clone, Debug, Default)]
pub struct Panel {
    pub overview: Overview,
    /// Entries beneath each place, once counted.
    pub counts: Option<Vec<(PathBuf, u64)>>,
    /// A walk (the first index, catching up, or a share's rescan) ran at the last read.
    pub walking: bool,
    /// A walk ended since the count in hand, or the one under way, began: the places are
    /// counted again once no count is under way.
    pub recount: bool,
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
    fn of(status: &Status, share: Option<&ShareNow>) -> Reach {
        match status {
            _ if share.is_some_and(|s| s.offline) => Reach::Offline,
            Status::Indexing { .. } | Status::CatchingUp { .. } => Reach::Busy,
            Status::Ready { .. } => Reach::Live,
            Status::Idle | Status::ReadOnly(_) | Status::Failed(_) => Reach::Offline,
        }
    }
}

/// One line of the places: a place the index covers, or a share mounted inside one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaceLine {
    pub path: PathBuf,
    /// Its name in a word: "Home", or the folder's own name.
    pub name: String,
    /// Entries beneath it, once counted.
    pub count: Option<u64>,
    /// How fresh its entries are, in words.
    pub fresh: String,
    pub reach: Reach,
}

/// The places the panel lists: each root, and each share kept current by rescans that is not
/// a root itself (a share mounted inside one).
pub fn places(
    roots: &[PathBuf],
    home: Option<&Path>,
    status: &Status,
    panel: &Panel,
    now: Instant,
) -> Vec<PlaceLine> {
    let o = &panel.overview;
    let mut paths: Vec<PathBuf> = roots.to_vec();
    for s in &o.shares {
        if !paths.contains(&s.path) {
            paths.push(s.path.clone());
        }
    }
    paths
        .into_iter()
        .map(|p| {
            let share = o.shares.iter().find(|s| s.path == p);
            let journal = o
                .catch_up
                .as_ref()
                .is_some_and(|c| c.journal_roots.contains(&p));
            let count = panel
                .counts
                .as_ref()
                .and_then(|c| c.iter().find(|(q, _)| *q == p))
                .map(|(_, n)| *n);
            PlaceLine {
                name: place_name(&p, home),
                fresh: fresh_words(status, share, journal, now),
                reach: Reach::of(status, share),
                count,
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

/// How fresh a place's entries are: being read, kept live by the change journal or by
/// watching, or (a share) when it was listed in full and when it is looked at again.
pub fn fresh_words(
    status: &Status,
    share: Option<&ShareNow>,
    journal: bool,
    now: Instant,
) -> String {
    if share.is_some_and(|s| s.offline) {
        return "offline, kept as last listed".into();
    }
    match status {
        Status::Idle => return "not read yet".into(),
        Status::Indexing { .. } => return "being read".into(),
        Status::ReadOnly(_) => return "as last saved, not followed".into(),
        Status::Failed(_) => return "as last read; indexing stopped".into(),
        Status::CatchingUp { .. } | Status::Ready { .. } => {}
    }
    let catching_up = matches!(status, Status::CatchingUp { .. });
    let Some(s) = share else {
        return match (catching_up, journal) {
            (true, _) => "catching up".into(),
            (false, true) => "live, from the change journal".into(),
            (false, false) => "live, watched for changes".into(),
        };
    };
    let mut parts = vec![if catching_up {
        "catching up"
    } else {
        "watched"
    }
    .to_string()];
    if let Some(full) = s.full {
        parts.push(format!("fully listed {}", when_lower(full)));
    }
    if let (Some(at), Some(every)) = (s.rescanned, s.every) {
        let due = at + every;
        parts.push(if due > now {
            format!("looked at again in {}", span_words(due - now))
        } else {
            "looked at again when next in use".into()
        });
    }
    parts.join(" \u{b7} ")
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

/// A span of time in a word or two: "40 s", "12 min", "5 h", "6 days".
pub fn span_words(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..=59 => format!("{s} s"),
        60..=5399 => format!("{} min", (s + 30) / 60),
        5400..=129_599 => format!("{} h", (s + 1800) / 3600),
        _ => format!("{} days", (s + 43_200) / 86_400),
    }
}

/// A latency: "0.8 ms", "12 ms", "1.4 s".
pub fn latency_words(d: Duration) -> String {
    let ms = d.as_secs_f64() * 1000.0;
    if ms < 10.0 {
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
        Reading::Table { total: 0, .. } => "Reading the drive's list of files".into(),
        Reading::Table { done, total } => {
            let percent = (done.min(total) as u128 * 100 / total as u128) as u64;
            format!("Reading the drive's list of files, {percent}%")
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
            let (n, s) = (crate::group(*entries), took.as_secs_f64());
            format!("Last time it read {n} entries from {drives} in {s:.1} s.")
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
    let wait = f
        .and_then(|f| f.last)
        .map(latency_words)
        .unwrap_or_default();
    let best = f
        .and_then(|f| f.base)
        .map(latency_words)
        .unwrap_or_default();
    match w.limit() {
        Limit::ShareDown => {
            let since = f.and_then(|f| f.down).unwrap_or_default();
            format!(
                "The share stopped answering {} ago. It is tried again every few seconds, and \
                 its folders go on when it is back.",
                span_words(since)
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
        Limit::ShareQueue => format!(
            "Held back by the share: it answers slower than it can, each listing waiting {wait} \
             against {best} at best, so fewer are sent at once."
        ),
        Limit::RoundTrips if wait.is_empty() => {
            "Held back by round trips to the share, while finding how many listings it takes at \
             once."
                .into()
        }
        Limit::RoundTrips => format!(
            "Held back by round trips to the share: each listing waits {wait} ({best} at best), \
             and more are sent at once while that holds."
        ),
        Limit::FewFolders => {
            "Held back by the folders' shape: they are found a few at a time (a deep or narrow \
             tree), so threads wait."
                .into()
        }
        Limit::Drive => "Held back by the drive: every thread is busy listing.".into(),
    }
}

/// The walk's threads, in a line: "6 of 8 threads listing, low priority · 24 listings in
/// flight on the share (up to 24 now, 32 at most)".
pub fn threads_words(w: &WalkNow) -> String {
    let mut s = format!(
        "{} of {} {} listing, {} priority",
        w.listing.min(w.workers),
        w.workers,
        if w.workers == 1 { "thread" } else { "threads" },
        if w.low_priority { "low" } else { "normal" }
    );
    if let Some(f) = w.flight {
        s.push_str(&format!(
            " \u{b7} {} in flight on the share (up to {} now, {} at most)",
            f.in_flight, f.limit, f.peak
        ));
    }
    s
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

/// The index's memory and the `disk` its save folder takes, and the limit: "412 MB in memory · 1.1 GB on disk · 2.0 GB
/// limit".
pub fn cost_words(o: &Overview, disk: Option<u64>) -> String {
    let mut parts = Vec::new();
    if let Some(m) = o.memory {
        parts.push(format!("{} in memory", crate::data::size(m)));
    }
    if let Some(d) = disk {
        parts.push(format!("{} on disk", crate::data::size(d)));
    }
    if let Some(l) = o.limit {
        parts.push(format!("{} limit", crate::data::size(l)));
    }
    parts.join(" \u{b7} ")
}

/// How many failed folders the panel lists by name; the rest are counted.
pub const FAILED_SHOWN: usize = 6;

/// The folders that could not be read, in a line: "3 folders couldn't be read. The rest was
/// indexed." `None` when every folder was read.
pub fn failed_words(f: &engine::FailedFolders) -> Option<String> {
    let n = f.total();
    (n > 0).then(|| {
        format!(
            "{} couldn\u{2019}t be read. The rest was indexed.",
            crate::counted(n, "folder")
        )
    })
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

/// When the index's shares were last listed in full, in words.
pub fn full_listing_words(o: &Overview) -> Option<String> {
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
        Status::Idle | Status::Indexing { .. } | Status::CatchingUp { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::FlightNow;

    #[test]
    fn reading_a_drive_says_how_far_it_is_and_how_it_went() {
        let table = |done, total| reading_words(Reading::Table { done, total });
        assert!(table(0, 0).ends_with("files"));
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
            threads_words(&w),
            "6 of 8 threads listing, low priority \u{b7} 24 in flight on the share \
             (up to 24 now, 32 at most)"
        );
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
        assert_eq!(failed_words(&none), None);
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
            failed_words(&some).as_deref(),
            Some("3 folders couldn\u{2019}t be read. The rest was indexed.")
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
        assert_eq!(span_words(Duration::from_secs(40)), "40 s");
        assert_eq!(span_words(Duration::from_secs(700)), "12 min");
        assert_eq!(span_words(Duration::from_secs(5 * 3600)), "5 h");
        assert_eq!(span_words(Duration::from_secs(6 * 86_400)), "6 days");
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
            offline: false,
            rescanned: Some(now),
            used: None,
            full: None,
            every: Some(Duration::from_secs(3 * 86_400)),
        };
        let gone = ShareNow {
            path: PathBuf::from("/mnt/backup"),
            offline: true,
            rescanned: None,
            used: None,
            full: None,
            every: None,
        };
        let mut panel = Panel::default();
        panel.overview.shares = vec![gone.clone(), nas.clone()];
        panel.counts = Some(vec![(PathBuf::from("/home/ada"), 12)]);
        let home = PathBuf::from("/home/ada");
        let lines = places(
            &[home.clone(), nas.path.clone()],
            Some(&home),
            &ready,
            &panel,
            now,
        );
        let words: Vec<(&str, &str, Option<u64>, Reach)> = lines
            .iter()
            .map(|l| (l.name.as_str(), l.fresh.as_str(), l.count, l.reach))
            .collect();
        assert_eq!(
            words,
            [
                ("Home", "live, watched for changes", Some(12), Reach::Live),
                (
                    "nas",
                    "watched \u{b7} looked at again in 3 days",
                    None,
                    Reach::Live
                ),
                (
                    "backup",
                    "offline, kept as last listed",
                    None,
                    Reach::Offline
                ),
            ]
        );
        assert_eq!(
            fresh_words(&Status::Indexing { entries: 1 }, Some(&nas), false, now),
            "being read"
        );
        assert_eq!(
            fresh_words(&ready, None, true, now),
            "live, from the change journal"
        );
    }
}
