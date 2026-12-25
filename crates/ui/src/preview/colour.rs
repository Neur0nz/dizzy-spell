//! The colours of code: the grammars, and the thread that keeps and runs them.

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::Path;
use std::sync::{mpsc, OnceLock};
use std::time::Duration;

use syntect::parsing::SyntaxSet;

use super::Run;
use crate::textfile;

/// The thread that colours code, which keeps the grammars while previews use them. Each
/// grammar's patterns are compiled on first use, and each compiled pattern keeps a search cache
/// for every thread that runs it (regex-automata's pool), sized to the pattern: TypeScript's
/// alone came to 200 MB once the preview workers had each coloured a few files. On one thread
/// there is one cache per pattern. Nothing in the set is needed between previews: the thread
/// drops it once no preview asked for colours for `GRAMMARS_IDLE`, asks the engine for a trim
/// (glibc keeps what was freed resident until one), and reads it again for the next (a few ms,
/// then tens of ms to compile what the first file uses). Saved grammar states
/// (`textfile::Colours`) name contexts by index, which a set read again from the same bytes
/// keeps, so they stay good.
pub(super) fn colouring() -> &'static Keeper<SyntaxSet> {
    static COLOURING: OnceLock<Keeper<SyntaxSet>> = OnceLock::new();
    COLOURING.get_or_init(|| {
        Keeper::spawn(
            "dizzy-colour",
            two_face::syntax::extra_newlines,
            GRAMMARS_IDLE,
            engine::ask_for_trim,
        )
    })
}
const GRAMMARS_IDLE: Duration = Duration::from_secs(20);

/// A thread that runs jobs with a value it keeps: made for the first job, kept while jobs come
/// at least every `idle`, then dropped (and `gone` called), and made again for the next job.
/// While it holds none it waits for a job and never wakes.
pub(super) struct Keeper<T> {
    jobs: mpsc::Sender<ToKeeper<T>>,
    make: fn() -> T,
}

enum ToKeeper<T> {
    Run(Box<dyn FnOnce(&T) + Send>),
    /// Drop the value now, then answer.
    Release(mpsc::SyncSender<()>),
}

impl<T: 'static> Keeper<T> {
    fn spawn(name: &str, make: fn() -> T, idle: Duration, gone: fn()) -> Self {
        let (jobs, rx) = mpsc::channel();
        // A thread that does not start drops `rx`, and `run` then does each job itself.
        let _ = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || keep(rx, make, idle, gone));
        Keeper { jobs, make }
    }

    /// `f` with the value, on the keeper's thread; a panic in `f` is the caller's. Should that
    /// thread not have started, on the caller's, with a value made for the call: each preview
    /// then as slow as the first after an idle, but still in colour.
    fn run<R: Send + 'static>(&self, f: impl FnOnce(&T) -> R + Send + 'static) -> R {
        let (done, result) = mpsc::sync_channel(1);
        let job: Box<dyn FnOnce(&T) + Send> = Box::new(move |value: &T| {
            let _ = done.send(catch_unwind(AssertUnwindSafe(|| f(value))));
        });
        if let Err(mpsc::SendError(ToKeeper::Run(job))) = self.jobs.send(ToKeeper::Run(job)) {
            job(&(self.make)());
        }
        match result.recv() {
            Ok(Ok(r)) => r,
            Ok(Err(panic)) => std::panic::resume_unwind(panic),
            // `make` panicked, which ended the thread before the job ran.
            Err(_) => panic!("the keeper's thread ended before the job ran"),
        }
    }

    /// Drop the value now, as an idle without jobs does, and return once it is gone.
    pub(super) fn release(&self) {
        let (done, gone) = mpsc::sync_channel(1);
        if self.jobs.send(ToKeeper::Release(done)).is_ok() {
            let _ = gone.recv();
        }
    }
}

/// The loop of a `Keeper`'s thread, until the keeper is dropped.
fn keep<T>(jobs: mpsc::Receiver<ToKeeper<T>>, make: fn() -> T, idle: Duration, gone: fn()) {
    let mut held = None;
    loop {
        let next = match &held {
            Some(_) => jobs.recv_timeout(idle),
            // Nothing to let go of: no need to wake before a job comes.
            None => jobs
                .recv()
                .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
        };
        match next {
            Ok(ToKeeper::Run(job)) => job(held.get_or_insert_with(make)),
            Ok(ToKeeper::Release(done)) => {
                if held.take().is_some() {
                    gone();
                }
                let _ = done.send(());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                held = None;
                gone();
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        }
    }
}

fn themes() -> &'static two_face::theme::EmbeddedLazyThemeSet {
    static SET: OnceLock<two_face::theme::EmbeddedLazyThemeSet> = OnceLock::new();
    SET.get_or_init(two_face::theme::extra)
}

/// The name of the grammar for `path`, if there is one. From a table of extensions (about 600
/// of them, tens of KB), built once from a set of grammars read for it and dropped at once, so
/// that telling a file's kind never keeps the grammars or reaches the colouring thread.
pub(crate) fn syntax_for(path: &Path) -> Option<String> {
    static BY_EXT: OnceLock<std::collections::HashMap<String, String>> = OnceLock::new();
    let table = BY_EXT.get_or_init(|| {
        // As `find_syntax_by_extension`: the last grammar naming an extension wins, case
        // ignored. Read from a set of its own, dropped at once.
        let set = two_face::syntax::extra_newlines();
        let mut t = std::collections::HashMap::new();
        for s in set.syntaxes() {
            for e in &s.file_extensions {
                t.insert(e.to_ascii_lowercase(), s.name.clone());
            }
        }
        t
    });
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    // Whole names first (Makefile, Dockerfile), then the extension.
    table
        .get(&name)
        .or_else(|| table.get(&path.extension()?.to_string_lossy().to_ascii_lowercase()))
        .cloned()
}

/// `lines`, which start at line `from` of their file, in colour, on the colouring thread: with
/// the file's saved grammar states and the `lead` they ask for before that line
/// (`textfile::Colours`), both carried along. `lines` come back for when they stay grey.
///
/// Text only, never a path: what holds this thread holds up the colours of every preview.
#[allow(clippy::type_complexity)]
pub(super) fn colour_lines(
    mut colours: textfile::Colours,
    lead: (usize, Vec<String>),
    lines: Vec<String>,
    from: usize,
) -> (textfile::Colours, Option<Vec<Vec<Run>>>, Vec<String>) {
    colouring().run(move |set| {
        let got = colours.colour(set, (lead.0, &lead.1), &lines, from);
        (colours, got, lines)
    })
}

/// The colour theme for code in a light or a dark pane.
pub(crate) fn theme(dark: bool) -> &'static syntect::highlighting::Theme {
    use two_face::theme::EmbeddedThemeName;
    themes().get(if dark {
        EmbeddedThemeName::OneHalfDark
    } else {
        EmbeddedThemeName::OneHalfLight
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    #[test]
    fn grammars_are_named_as_syntect_finds_them() {
        // `syntax_for` reads its own table so that a kind check never loads the grammars; it
        // must pick what syntect's own lookup picked: the whole name first, then the extension.
        let set = two_face::syntax::extra_newlines();
        let find = |n: &str| set.find_syntax_by_extension(n);
        let syntect = |p: &Path| {
            let name = p.file_name()?.to_string_lossy();
            find(&name)
                .or_else(|| {
                    let ext = p.extension()?.to_string_lossy();
                    find(&ext).or_else(|| find(&ext.to_ascii_lowercase()))
                })
                .map(|s| s.name.clone())
        };
        let mut names: Vec<String> = set
            .syntaxes()
            .iter()
            .flat_map(|s| s.file_extensions.iter().cloned())
            .collect();
        names.extend(["README", "Makefile", "x", ""].map(String::from));
        // `textfile::Colours::new` finds the grammar by the name the table gives.
        let mut seen = std::collections::HashSet::new();
        for s in set.syntaxes() {
            assert!(seen.insert(&s.name), "two grammars named {:?}", s.name);
        }
        for n in names {
            for v in [n.clone(), n.to_ascii_uppercase()] {
                for p in [format!("a/b.{v}"), format!("a/{v}")] {
                    let p = Path::new(&p);
                    assert_eq!(syntax_for(p), syntect(p), "{}", p.display());
                }
            }
        }
        assert_eq!(syntax_for(Path::new("x.TS")).as_deref(), Some("TypeScript"));
    }

    #[test]
    fn the_colouring_thread_keeps_its_value_until_idle_and_makes_it_again() {
        use std::sync::atomic::AtomicUsize;
        static MADE: AtomicUsize = AtomicUsize::new(0);
        static DROPPED: AtomicUsize = AtomicUsize::new(0);
        static GONE: AtomicUsize = AtomicUsize::new(0);
        struct Value(usize);
        impl Drop for Value {
            fn drop(&mut self) {
                DROPPED.fetch_add(1, Ordering::SeqCst);
            }
        }
        fn make() -> Value {
            Value(MADE.fetch_add(1, Ordering::SeqCst) + 1)
        }
        fn gone() {
            GONE.fetch_add(1, Ordering::SeqCst);
        }
        let counts = || [&MADE, &DROPPED, &GONE].map(|n| n.load(Ordering::SeqCst));

        // An idle no test outlasts: made for the first job and kept for the next ones.
        let k = Keeper::spawn("test-keeper", make, Duration::from_secs(3600), gone);
        assert_eq!(counts(), [0, 0, 0], "made before a job");
        assert_eq!(k.run(|v| v.0), 1);
        assert_eq!(k.run(|v| v.0), 1);
        // A job's panic is its caller's; the thread goes on, with the same value.
        let panicked = catch_unwind(AssertUnwindSafe(|| k.run(|_| panic!("a job's panic"))));
        assert!(panicked.is_err());
        assert_eq!(k.run(|v| v.0), 1);
        assert_eq!(counts(), [1, 0, 0]);
        // Dropped when told, before `release` returns, and made again for the next job.
        k.release();
        assert_eq!(counts(), [1, 1, 1]);
        k.release();
        assert_eq!(counts(), [1, 1, 1], "nothing held, nothing let go");
        assert_eq!(k.run(|v| v.0), 2);
        k.release();
        drop(k);
        assert_eq!(counts(), [2, 2, 2]);

        // A short idle: dropped once no job came for that long, then made again. It waits for
        // the drop instead of sleeping a set time, so a slow machine only makes it slower.
        let k = Keeper::spawn("test-keeper", make, Duration::from_millis(1), gone);
        assert_eq!(k.run(|v| v.0), 3);
        let t0 = std::time::Instant::now();
        while GONE.load(Ordering::SeqCst) < 3 {
            assert!(t0.elapsed() < Duration::from_secs(30), "never dropped");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(counts(), [3, 3, 3]);
        assert_eq!(k.run(|v| v.0), 4);
        k.release();
        assert_eq!(counts(), [4, 4, 4]);

        // A thread that did not start: each job runs on its caller, with a value of its own.
        let (jobs, _) = mpsc::channel();
        let k = Keeper { jobs, make };
        assert_eq!(k.run(|v| v.0), 5);
        assert_eq!(k.run(|v| v.0), 6);
        assert!(catch_unwind(AssertUnwindSafe(|| k.run(|_| panic!("a job's panic")))).is_err());
        k.release();
        assert_eq!(counts(), [7, 7, 4]);
    }
}
