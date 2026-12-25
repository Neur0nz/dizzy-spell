//! Searching without the window: what Android's file picker provider (`SearchProvider.java`)
//! asks, through `crates/android/src/headless.rs`.
//!
//! The picker can ask at any time: while the window runs in the same process, or with the
//! app closed, when Android starts the process for the provider alone. So a search uses the
//! window's engine while there is one (`window_started`) and it has an index installed, and
//! its live index answers with every change it has followed. Without the window it opens the save read-only
//! (`Engine::read_save`) and never walks: a walk of shared storage would run inside another
//! app's Open dialog. That engine is let go once searches stop for `IDLE` (`release_idle`), so
//! a process kept for the picker holds no index, and as soon as the window's engine can
//! answer instead.
//!
//! A background job (`catch_up`, Android's JobScheduler woken when MediaStore changes) brings
//! the save up to date while the window is closed: it takes the save's writer, so it never
//! runs once the window has started in the process (`window_starting`), and the window stops
//! a running one and waits for it to save before it opens the save itself.

use engine::{CatchUpReport, Engine, Row, Sort, WeakEngine};
use oskit::lock;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How long the engine opened for searches stays after the last one. The picker asks once
/// per keystroke, so a person typing never waits for the save to open twice.
pub const IDLE: Duration = Duration::from_secs(60);

/// The window's engine, once it started.
static WINDOW: Mutex<Option<WeakEngine>> = Mutex::new(None);

/// The engine opened here when there was no window, and when it last answered.
static OWN: Mutex<Option<(Engine, Instant)>> = Mutex::new(None);

/// The catch-up job's engine while it runs; `JOB_DONE` wakes whoever waits for it to end.
static JOB: Mutex<Option<Engine>> = Mutex::new(None);
static JOB_DONE: Condvar = Condvar::new();

/// Set once the window starts in this process: from then on its engine follows changes and
/// holds the save, and the process ends with it, so no job runs here again.
static WINDOW_SEEN: AtomicBool = AtomicBool::new(false);

/// The longest the window waits for a stopped job to save: the catch-up stops at its next
/// step, and the save of what it applied takes a moment. Past it the window opens the save
/// read-only, as it does when another program holds it.
pub const JOB_STOP_WAIT: Duration = Duration::from_secs(10);

/// The window started with `engine`: searches use it once it has an index installed, and the
/// engine opened here, if any, goes then. Never waits for a save being opened here.
pub fn window_started(engine: &Engine) {
    *lock(&WINDOW) = Some(engine.downgrade());
}

/// Call before the window's engine opens the save: no job starts after this, and one that runs
/// is stopped and waited for, up to `JOB_STOP_WAIT` in all, so the window gets the save's
/// writer.
pub fn window_starting() {
    WINDOW_SEEN.store(true, Ordering::SeqCst);
    stop_job();
    let began = std::time::Instant::now();
    let mut job = lock(&JOB);
    while job.is_some() {
        let left = JOB_STOP_WAIT.saturating_sub(began.elapsed());
        if left.is_zero() {
            break;
        }
        job = JOB_DONE
            .wait_timeout(job, left)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
    }
}

/// Why the catch-up job did not catch up.
#[derive(Debug, PartialEq, Eq)]
pub enum Skipped {
    /// The window started in this process: its engine follows changes itself.
    WindowRuns,
    /// Nothing is saved yet: the first index is the window's to build, never a background
    /// walk of the whole disk.
    NothingSaved,
    /// Another job runs.
    Running,
    /// Catching up would have walked (`Engine::catch_up_without_walking`), or the job was
    /// stopped: the save stays as it was, for the window's next start. Why, for the log.
    NotCaughtUp(String),
}

/// Bring the save in `dir` (for `roots`, empty: the settings' places) up to date with the
/// disk from the system's record of changes, never walking, and save it: for a background
/// job with the window closed. Blocks until saved. The engine opened here for searches,
/// which shows the save from before, goes once it is saved. `mark_wait` is
/// `Engine::catch_up_once`'s.
pub fn catch_up(
    dir: &Path,
    roots: &[PathBuf],
    mark_wait: Duration,
) -> Result<CatchUpReport, Skipped> {
    if !engine::indexed_before(dir) {
        return Err(Skipped::NothingSaved);
    }
    let e = {
        let mut job = lock(&JOB);
        // Checked under JOB's lock, which `window_starting` takes after setting it.
        if WINDOW_SEEN.load(Ordering::SeqCst) {
            return Err(Skipped::WindowRuns);
        }
        if job.is_some() {
            return Err(Skipped::Running);
        }
        let e = Engine::saved(roots.to_vec(), dir.to_path_buf());
        *job = Some(e.clone());
        e
    };
    /// However the catch-up ends, a panic included: stop the engine, so that it lets go of
    /// the save (`shutdown` again after a normal end does nothing), then clear `JOB` and wake
    /// `window_starting`.
    struct Done(Engine);
    impl Drop for Done {
        fn drop(&mut self) {
            if std::thread::panicking() {
                // On a thread of its own: a second panic here (a lock the first one poisoned)
                // would abort the process, while there it only ends that thread.
                let e = self.0.clone();
                let _ = oskit::spawn("shutdown", move || e.shutdown()).join();
            } else {
                self.0.shutdown();
            }
            *lock(&JOB) = None;
            JOB_DONE.notify_all();
        }
    }
    let done = Done(e.clone());
    let report = e.catch_up_without_walking(mark_wait);
    drop(done);
    // A search during the job opened the save as it was before: let it go, so the next one
    // opens what was just saved.
    *lock(&OWN) = None;
    report.map_err(Skipped::NotCaughtUp)
}

/// Stop the running job, if any (the system took its time back, or the window starts): it
/// saves what it applied and `catch_up` returns. Returns at once; the stop and the save run
/// on a thread of their own, since this is called on Android's main thread.
pub fn stop_job() {
    let Some(e) = lock(&JOB).clone() else {
        return;
    };
    let stop = e.clone();
    let stopping = std::thread::Builder::new()
        .name("dizzy-job-stop".into())
        .spawn(move || stop.shutdown());
    if stopping.is_err() {
        // No thread to spare: stop here rather than not at all.
        e.shutdown();
    }
}

/// Why a search found nothing to search.
#[derive(Debug)]
pub enum Refused {
    /// Nothing is saved yet, or the save cannot be read.
    NoIndex(String),
    /// The query does not parse, or asks about what the index lacks.
    Query(String),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refused::NoIndex(why) => write!(f, "nothing to search: {why}"),
            Refused::Query(e) => f.write_str(e),
        }
    }
}

/// The first `limit` matches of `text`, in the window's default order, from the window's
/// engine or else from what is saved in `dir` for `roots` (empty: the places in the
/// settings, as the window indexes them).
pub fn search(
    dir: &Path,
    roots: &[PathBuf],
    text: &str,
    limit: usize,
) -> Result<Vec<Row>, Refused> {
    let engine = engine(dir, roots)?;
    let handle = engine
        .search(text, Sort::default())
        .map_err(|e| Refused::Query(e.to_string()))?;
    let rows = handle.try_rows(0, limit);
    rows.map_err(|e| Refused::Query(e.to_string()))
}

/// The engine to search: the window's while it runs and has an index (not yet while it opens
/// the save or walks a first time), else the one opened here, opened now if need be.
fn engine(dir: &Path, roots: &[PathBuf]) -> Result<Engine, Refused> {
    let window = lock(&WINDOW).as_ref().and_then(WeakEngine::upgrade);
    if let Some(e) = window.filter(Engine::searchable) {
        *lock(&OWN) = None;
        return Ok(e);
    }
    // Held while opening, so that searches that arrive together open the save once.
    let mut own = lock(&OWN);
    if let Some((e, used)) = own.as_mut() {
        *used = Instant::now();
        return Ok(e.clone());
    }
    let e = Engine::saved(roots.to_vec(), dir.to_path_buf());
    e.read_save().map_err(Refused::NoIndex)?;
    *own = Some((e.clone(), Instant::now()));
    Ok(e)
}

/// Let the engine opened here go if no search used it for `idle`. Whether one is still held.
pub fn release_idle(idle: Duration) -> bool {
    let mut own = lock(&OWN);
    if own.as_ref().is_some_and(|(_, used)| used.elapsed() >= idle) {
        *own = None;
    }
    own.is_some()
}

/// Whether an engine opened here is held (not the window's).
pub fn holds_own() -> bool {
    lock(&OWN).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The statics are shared by the tests in this module; one at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn fresh() -> testkit::TempDir {
        let dir = testkit::TempDir::new();
        std::fs::create_dir_all(dir.join("root/docs")).unwrap();
        std::fs::write(dir.join("root/docs/report.txt"), "x").unwrap();
        std::fs::write(dir.join("root/notes.md"), "x").unwrap();
        dir
    }

    /// Save an index of `dir/root` in `dir/index` the way the window does, and close it.
    fn save(dir: &Path) {
        let e = Engine::saved(vec![dir.join("root")], dir.join("index"));
        e.index_now();
        e.shutdown();
    }

    fn reset() {
        *lock(&WINDOW) = None;
        *lock(&OWN) = None;
        *lock(&JOB) = None;
        WINDOW_SEEN.store(false, Ordering::SeqCst);
    }

    #[test]
    fn searches_the_save_without_the_window_and_lets_it_go_when_idle() {
        let _one = lock(&SERIAL);
        reset();
        let dir = fresh();
        save(&dir);
        let roots = [dir.join("root")];
        let rows = search(&dir.join("index"), &roots, "report", 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].path, dir.join("root/docs/report.txt"));
        assert!(holds_own());
        let r = search(&dir.join("index"), &roots, "path:regex:a.{20}b", 10);
        assert!(matches!(r, Err(Refused::Query(_))), "{r:?}");
        let r = search(&dir.join("index"), &roots, "owner:me", 10);
        assert!(matches!(r, Err(Refused::Query(_))), "{r:?}");
        // A file made since is not walked: the save answers as it is.
        std::fs::write(dir.join("root/report2.txt"), "x").unwrap();
        assert_eq!(
            search(&dir.join("index"), &roots, "report", 10)
                .unwrap()
                .len(),
            1
        );
        assert!(release_idle(IDLE), "used just now");
        assert!(!release_idle(Duration::ZERO));
        reset();
    }

    #[test]
    fn refuses_without_a_save_and_never_walks() {
        let _one = lock(&SERIAL);
        reset();
        let dir = fresh();
        let roots = [dir.join("root")];
        let r = search(&dir.join("index"), &roots, "report", 10);
        assert!(matches!(r, Err(Refused::NoIndex(_))), "{r:?}");
        assert!(!holds_own());
        let saved = std::fs::read_dir(dir.join("index")).map_or(0, |d| d.count());
        assert_eq!(saved, 0, "nothing was walked or saved");
        reset();
    }

    #[test]
    fn uses_the_window_engine_while_it_runs() {
        let _one = lock(&SERIAL);
        reset();
        let dir = fresh();
        save(&dir);
        let roots = [dir.join("root")];
        assert_eq!(
            search(&dir.join("index"), &roots, "notes", 10)
                .unwrap()
                .len(),
            1
        );
        assert!(holds_own());
        // The window indexes a folder of its own: its answers show it is the one asked.
        let other = dir.join("other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(other.join("window-only.txt"), "x").unwrap();
        let window = Engine::new(vec![other.clone()]);
        window_started(&window);
        // Nothing installed yet: the save still answers.
        assert_eq!(
            search(&dir.join("index"), &roots, "notes", 10)
                .unwrap()
                .len(),
            1
        );
        window.index_once();
        let rows = search(&dir.join("index"), &roots, "window-only", 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(!holds_own(), "the engine opened for searches went");
        assert!(search(&dir.join("index"), &roots, "notes", 10)
            .unwrap()
            .is_empty());
        // Once the window has gone, the save answers again.
        drop(window);
        assert_eq!(
            search(&dir.join("index"), &roots, "notes", 10)
                .unwrap()
                .len(),
            1
        );
        reset();
    }

    #[test]
    fn refuses_a_save_whose_tiny_file_cannot_be_read() {
        let _one = lock(&SERIAL);
        reset();
        let dir = fresh();
        save(&dir);
        // The store beside a tiny file stopped following the disk when the file took over.
        std::fs::write(dir.join("index").join("tiny"), "x").unwrap();
        let roots = [dir.join("root")];
        let r = search(&dir.join("index"), &roots, "report", 10);
        assert!(matches!(r, Err(Refused::NoIndex(_))), "{r:?}");
        reset();
    }

    #[test]
    fn the_job_never_walks_and_leaves_the_save_as_it_was() {
        let _one = lock(&SERIAL);
        reset();
        let dir = fresh();
        let roots = [dir.join("root")];
        assert_eq!(
            catch_up(&dir.join("index"), &roots, Duration::ZERO).unwrap_err(),
            Skipped::NothingSaved,
            "never a first walk in the background"
        );
        save(&dir);
        assert!(search(&dir.join("index"), &roots, "added", 10)
            .unwrap()
            .is_empty());
        assert!(holds_own());
        std::fs::write(dir.join("root/added.txt"), "x").unwrap();
        // No record of changes on this test file system: catching up would walk, so it
        // does not.
        let r = catch_up(&dir.join("index"), &roots, Duration::from_millis(50));
        assert!(
            matches!(&r, Err(Skipped::NotCaughtUp(why)) if why.contains("walk")),
            "{r:?}"
        );
        assert!(!holds_own(), "the picker's engine from before the job went");
        assert!(lock(&JOB).is_none());
        assert!(search(&dir.join("index"), &roots, "added", 10)
            .unwrap()
            .is_empty());
        // The save is whole and free: the window's start catches it up.
        let app = Engine::saved(roots.to_vec(), dir.join("index"));
        app.index_now();
        let h = app.search("added", Sort::default()).unwrap();
        assert_eq!(h.rows(0, 10).len(), 1);
        app.shutdown();
        reset();
    }

    #[test]
    fn no_job_runs_once_the_window_started() {
        let _one = lock(&SERIAL);
        reset();
        let dir = fresh();
        save(&dir);
        window_starting();
        let r = catch_up(&dir.join("index"), &[dir.join("root")], Duration::ZERO);
        assert_eq!(r.unwrap_err(), Skipped::WindowRuns);
        reset();
    }

    #[test]
    fn the_window_waits_for_a_running_job_to_end() {
        let _one = lock(&SERIAL);
        reset();
        *lock(&JOB) = Some(Engine::new(Vec::new()));
        let ends = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(200));
            *lock(&JOB) = None;
            JOB_DONE.notify_all();
        });
        let began = std::time::Instant::now();
        window_starting();
        assert!(lock(&JOB).is_none(), "returned once the job ended");
        assert!(began.elapsed() >= Duration::from_millis(150));
        assert!(began.elapsed() < JOB_STOP_WAIT);
        ends.join().unwrap();
        reset();
    }

    #[test]
    fn a_query_that_does_not_parse_says_so() {
        let _one = lock(&SERIAL);
        reset();
        let dir = fresh();
        save(&dir);
        let roots = [dir.join("root")];
        let r = search(&dir.join("index"), &roots, "regex:(", 10);
        assert!(matches!(r, Err(Refused::Query(_))), "{r:?}");
        reset();
    }
}
