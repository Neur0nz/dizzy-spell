//! `slow.log`, beside `startup.log`: the moments someone may have felt while using the
//! program, so that "it froze" comes with where the time went. Two kinds:
//!
//! - A freeze: one turn of the window's thread took [`FREEZE`] or longer, during which no
//!   window answered. The entry says what the turn was spent on and names the slowest message.
//! - A slow search: its first rows came [`SEARCH`] or longer after it was asked for, or had not
//!   come by then when it was typed past. The entry says which kinds of conditions it had, and
//!   over how many entries.
//!
//! Nothing that was typed, and no name or path of a file, goes in: of a message only its
//! variant's name ([`name`]), of a query only which of its fields are used ([`kinds`]). It
//! stays on the computer, as the other logs do. `slow_log = never` in `advanced.conf` turns it
//! off. At most one entry in [`APART`], but for one twice as slow as the last; the next one
//! tells of those between.

use std::fmt::{self, Write as _};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use engine::{KindFilter, Progress, Query, Status};
use iced_winit::turn::{self, Turn};

use crate::advanced;
use crate::shell::Msg;
use crate::Message;

/// How long the windows may go without answering before it counts as a freeze. Shorter ones
/// drop a few frames of an animation, no more.
const FREEZE: Duration = Duration::from_millis(100);
/// How long a search's first rows may take before it counts as slow.
const SEARCH: Duration = Duration::from_secs(1);
/// How far apart entries are.
const APART: Duration = Duration::from_secs(10);
/// The log, newest at the end, and the size it is cut back past.
const LOG: &str = "slow.log";
const LOG_MAX: u64 = 64 << 10;

static ON: AtomicBool = AtomicBool::new(false);

/// Begin, unless `advanced.conf` says never. Not on Android, where nobody can open the logs.
pub fn start() {
    if cfg!(target_os = "android") || advanced::get().slow_log == advanced::SlowLog::Never {
        return;
    }
    ON.store(true, Ordering::Relaxed);
    turn::watch(FREEZE, |t| record("freeze", t.took, || freeze(&t)));
}

/// Hold a message's name until it was handled, then note how long that took.
pub fn handling(msg: &Msg) -> Option<Handling> {
    ON.load(Ordering::Relaxed)
        .then(|| Handling(name(msg), Instant::now()))
}

pub struct Handling(Name, Instant);

impl Drop for Handling {
    fn drop(&mut self) {
        turn::message(self.0.as_str(), self.1.elapsed());
    }
}

/// A message's name, held without an allocation: every message has one made.
struct Name {
    bytes: [u8; 48],
    len: usize,
}

impl Name {
    fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..self.len]).unwrap_or("")
    }

    /// Add the name of `value`'s variant, and nothing it carries: derived `Debug` writes the
    /// name first, and the first character no name has ends the writing.
    fn add(&mut self, value: &dyn fmt::Debug) {
        let _ = write!(Until(self), "{value:?}");
    }

    fn push(&mut self, s: &str) {
        for b in s.bytes().filter(u8::is_ascii) {
            if self.len < self.bytes.len() {
                self.bytes[self.len] = b;
                self.len += 1;
            }
        }
    }
}

/// Writes into a name up to the first character that is in no variant's name.
struct Until<'a>(&'a mut Name);

impl fmt::Write for Until<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let end = s
            .find(|c: char| !c.is_ascii_alphanumeric())
            .unwrap_or(s.len());
        self.0.push(&s[..end]);
        if end < s.len() {
            return Err(fmt::Error);
        }
        Ok(())
    }
}

/// `Rows`, `Settings Folders`: the message a window got, or the shell's own.
fn name(msg: &Msg) -> Name {
    let mut n = Name {
        bytes: [0; 48],
        len: 0,
    };
    let inner: &dyn fmt::Debug = match msg {
        Msg::To(_, Message::Settings(m)) => {
            n.push("Settings ");
            match m {
                crate::settings::Msg::Edit(m) => m,
                crate::settings::Msg::Page(m) => m,
                m => m,
            }
        }
        Msg::To(_, Message::Space(m)) => {
            n.push("Space ");
            m
        }
        Msg::To(_, Message::Shell(m)) => m,
        Msg::To(_, m) => m,
        m => m,
    };
    n.add(inner);
    n
}

fn freeze(t: &Turn) -> String {
    let mut s = String::new();
    for (part, took) in t.parts.iter().filter(|(_, d)| d.as_millis() > 0) {
        let _ = writeln!(s, "{:>7} ms  {part:?}", took.as_millis());
    }
    if let Some((name, took)) = &t.slowest {
        let _ = writeln!(
            s,
            "messages: {}, the slowest {name}, {} ms",
            t.messages,
            took.as_millis()
        );
    }
    s
}

/// A search whose first rows have not come yet.
#[derive(Debug)]
pub struct Search {
    began: Instant,
    kinds: String,
    index: String,
}

impl Search {
    /// The search for `q` begins, in rows ordered by `sort`. None for one inside files, which
    /// shows how far it has read, and when nothing is logged.
    pub fn begin(q: &Query, sort: &dyn fmt::Debug, status: &Status) -> Option<Search> {
        if !ON.load(Ordering::Relaxed) || !q.content.is_empty() {
            return None;
        }
        Some(Search {
            began: Instant::now(),
            kinds: format!("{}; sorted by {sort:?}", kinds(q)),
            index: index(status),
        })
    }

    /// Its first rows are here (`came`), or another search takes its place.
    pub fn end(self, came: bool) {
        let took = self.began.elapsed();
        if took < SEARCH {
            return;
        }
        let what = if came {
            "slow search"
        } else {
            "slow search, typed past"
        };
        record(what, took, || {
            format!("query: {}\nindex: {}\n", self.kinds, self.index)
        });
    }
}

fn index(status: &Status) -> String {
    let far = |p: &Progress| match p {
        Progress::Starting => "nothing listed yet".into(),
        Progress::Listing(l) => format!("{} entries listed", l.entries()),
        Progress::Finishing => "all listed".to_string(),
    };
    match status {
        Status::Idle => "none".into(),
        Status::Indexing(p) => format!("being built, {}", far(p)),
        Status::CatchingUp(p) => format!("catching up, {}", far(p)),
        Status::Ready { entries, .. } => format!("{entries} entries"),
        // The reasons can hold paths.
        Status::ReadOnly(_) => "read only".into(),
        Status::Failed(_) => "failed".into(),
    }
}

/// What a query asks for, by the kinds of its conditions: `2 words, the shortest of 1
/// character; size; in a folder`.
fn kinds(q: &Query) -> String {
    let mut all = Vec::new();
    let chars = |t: &Vec<u8>| String::from_utf8_lossy(t).chars().count();
    if let Some(least) = q.terms.iter().map(chars).min() {
        all.push(format!("{} words, the shortest of {least}", q.terms.len()));
    }
    let paths = q.patterns.iter().filter(|p| p.path).count();
    for (n, what) in [
        (q.chains.len(), "words with folders"),
        (q.excluded.len(), "words left out"),
        (q.patterns.len() - paths, "patterns"),
        (paths, "path patterns"),
        (q.any_of.len(), "groups"),
    ] {
        if n > 0 {
            all.push(format!("{n} {what}"));
        }
    }
    for (used, what) in [
        (q.ext.is_some(), "extension"),
        (q.kind != KindFilter::Any, "files or folders only"),
        (q.size.is_some(), "size"),
        (q.modified.is_some(), "modified"),
        (q.created.is_some(), "created"),
        (q.accessed.is_some(), "accessed"),
        (q.owner.is_some(), "owner"),
        (q.flags.is_some(), "flags"),
        (q.scope.is_some() || q.scope_names.is_some(), "in a folder"),
        (q.file_type.is_some(), "type"),
    ] {
        if used {
            all.push(what.into());
        }
    }
    if all.is_empty() {
        return "everything".into();
    }
    all.join("; ")
}

/// What came too soon after the last entry to get its own.
#[derive(Default)]
struct Between {
    /// When the last entry was made, and of how long.
    wrote: Option<(Instant, Duration)>,
    skipped: u32,
    worst: Duration,
}

impl Between {
    /// Whether something slow at `now` gets an entry, and what to say of those before it.
    fn next(&mut self, now: Instant, took: Duration) -> Option<String> {
        let near = |(at, last): (Instant, Duration)| now - at < APART && took < last * 2;
        if self.wrote.is_some_and(near) {
            self.skipped += 1;
            self.worst = self.worst.max(took);
            return None;
        }
        let said = match self.skipped {
            0 => String::new(),
            n => format!(
                "and {n} more since the entry before this one, the longest {} ms\n",
                self.worst.as_millis()
            ),
        };
        *self = Between {
            wrote: Some((now, took)),
            ..Between::default()
        };
        Some(said)
    }
}

/// Put `what`, which took `took`, in the log, with `more` about it, unless there was an entry
/// just now. Written on a thread of its own: a disk that is slow may be why the entry is made.
fn record(what: &'static str, took: Duration, more: impl FnOnce() -> String) {
    static BETWEEN: Mutex<Option<Between>> = Mutex::new(None);
    let Ok(mut between) = BETWEEN.lock() else {
        return;
    };
    let next = between.get_or_insert_default().next(Instant::now(), took);
    drop(between);
    let Some(before) = next else {
        return;
    };
    let body = format!("took: {} ms\n{}{before}\n", took.as_millis(), more());
    let _ = std::thread::Builder::new()
        .name("dizzy-slow-log".into())
        .spawn(move || {
            crate::crash::write(LOG, LOG_MAX, &(crate::crash::header(what) + &body));
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::window;
    use iced_winit::turn::Part;

    fn named(m: Message) -> String {
        name(&Msg::To(window::Id::unique(), m)).as_str().into()
    }

    #[test]
    fn a_message_is_named_without_what_it_carries() {
        assert_eq!(
            named(Message::QueryChanged("my secret".into())),
            "QueryChanged"
        );
        assert_eq!(
            named(Message::SearchIn("/home/me/secret".into())),
            "SearchIn"
        );
        assert_eq!(named(Message::ClearScope), "ClearScope");
        assert_eq!(
            named(Message::Shell(crate::ForShell::TryGraphics)),
            "TryGraphics"
        );
        assert_eq!(name(&Msg::Tick).as_str(), "Tick");
        assert_eq!(name(&Msg::Keyboard(3.0)).as_str(), "Keyboard");
    }

    #[test]
    fn a_query_is_told_of_by_kind_only() {
        let q = engine::parse(
            r"secret ab size:>10mb in:C:\private !hidden regex:^priv.*$ path:secret\*",
            0,
        )
        .unwrap();
        let k = kinds(&q);
        assert_eq!(
            k,
            "2 words, the shortest of 2; 1 words left out; 1 patterns; 1 path patterns; size; \
             in a folder"
        );
        assert_eq!(kinds(&Query::default()), "everything");
        let failed = index(&Status::Failed("/home/me/secret".into()));
        assert_eq!(failed, "failed");
    }

    #[test]
    fn a_freeze_says_where_the_time_went() {
        let ms = Duration::from_millis;
        let s = freeze(&Turn {
            took: ms(160),
            parts: [
                (Part::Rest, ms(0)),
                (Part::Update, ms(130)),
                (Part::View, ms(30)),
                (Part::Layout, ms(0)),
                (Part::Input, ms(0)),
                (Part::Draw, ms(0)),
                (Part::Present, ms(0)),
            ],
            slowest: Some(("Rows".into(), ms(129))),
            messages: 3,
        });
        assert_eq!(
            s,
            "    130 ms  Update\n     30 ms  View\nmessages: 3, the slowest Rows, 129 ms\n"
        );
    }

    #[test]
    fn entries_close_together_are_counted_in_the_next() {
        let ms = Duration::from_millis;
        let t = Instant::now();
        let mut b = Between::default();
        assert_eq!(b.next(t, ms(200)).as_deref(), Some(""));
        assert_eq!(b.next(t + ms(500), ms(390)), None);
        assert_eq!(b.next(t + ms(9_000), ms(300)), None);
        let said = b.next(t + APART, ms(200)).unwrap();
        assert!(said.contains("2 more") && said.contains("390 ms"), "{said}");
        // One much worse is not lost among them.
        assert!(b.next(t + APART + ms(1), ms(5_000)).is_some());
        assert_eq!(b.next(t + APART + ms(2), ms(900)), None);
        assert!(b.next(t + APART * 3, ms(200)).unwrap().contains("1 more"));
        assert_eq!(b.next(t + APART * 4, ms(200)).as_deref(), Some(""));
    }
}
