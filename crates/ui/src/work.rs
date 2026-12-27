//! Work off the window's thread: tasks for the worker threads, the thread that writes settings
//! files in order, and what stopping waits for.

use crate::*;
use std::panic::AssertUnwindSafe;
use std::sync::{mpsc, Condvar, LazyLock, Mutex, PoisonError};

/// How long `gather` waits after a result for others to join it: one frame at 60 Hz.
const GATHER: Duration = Duration::from_millis(16);

/// How long the first rows wait for the top hits, which stand over them: shown without, the rows
/// would be pushed down a moment later. Only a first search takes the top hits longer than a
/// frame.
const TOP_WAIT: Duration = Duration::from_millis(50);

/// How long `gather` lets a run's first rows have the processor to themselves: then what is
/// beside the rows begins too, and top hits show without them. Rows that take much longer are
/// read from a disk or out of files, and may take seconds.
const ROWS_ALONE: Duration = Duration::from_millis(30);

/// `message`, once `wait` has passed.
pub(crate) fn after<M: Send + 'static>(wait: Duration, message: M) -> Task<M> {
    // The timer is made when the task runs, inside the runtime.
    Task::future(async move {
        tokio::time::sleep(wait).await;
        message
    })
}

/// A result made by `f` on a blocking thread, as a message, for `gather`; begun when it is
/// first polled. If `f` panics, which `crash` logs, a message that does nothing
/// (`or_if_lost` for a job whose result something waits for).
pub(crate) fn worker<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
    to: impl FnOnce(T) -> Message + Send + 'static,
) -> BoxFuture<'static, Message> {
    use iced::futures::FutureExt;
    async move { on_worker(f).await.map_or(Message::Noop, to) }.boxed()
}

/// What `f` gives, made on a blocking thread; none if it panicked.
async fn on_worker<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(f).await.ok()
}

/// `f`, giving `lost` if it panics: for a job whose result ends a wait (a flag set until its
/// message comes), which would never end without one.
pub(crate) fn or_if_lost<T>(f: impl FnOnce() -> T, lost: T) -> impl FnOnce() -> T {
    move || std::panic::catch_unwind(AssertUnwindSafe(f)).unwrap_or(lost)
}

/// Drop `it` on a blocking thread. For the window's thread, of what may be large: the last
/// handle on an index that was replaced frees all of that index.
pub(crate) fn let_go(it: impl Send + 'static) {
    // None in a test that runs no tasks.
    match tokio::runtime::Handle::try_current() {
        Ok(rt) => drop(rt.spawn_blocking(move || drop(it))),
        Err(_) => drop(it),
    }
}

/// The results of a run of a search, for `gather`.
#[derive(Default)]
pub(crate) struct Results {
    /// The first rows, which everyone waits for.
    pub rows: Vec<BoxFuture<'static, Message>>,
    /// The top hits above them. Quick to find, and shown with the rows: later, they would push
    /// them down.
    pub top: Vec<BoxFuture<'static, Message>>,
    /// The counts and the rest beside the rows. Each is a scan of its own, which would take the
    /// processor from the rows', so they begin once those are in (or after `ROWS_ALONE`), and
    /// not at all for a search typed past by then.
    pub aside: Vec<BoxFuture<'static, Message>>,
}

/// The messages of a run's `results`, in few groups, each one message (`Message::Together`; a
/// result alone goes as itself): one view and one frame for each group, not for each result.
/// The rows and the top hits go as soon as both are in; anything else waits `GATHER` for
/// others to join it. Nothing once `live` has moved past `seq`.
///
/// `took` is told how long the first group took, in microseconds, and the most there is until
/// then: on the worker, as the window's thread may be drawing when it comes.
pub(crate) fn gather(
    results: Results,
    live: Arc<AtomicU64>,
    seq: u64,
    took: Arc<AtomicU64>,
) -> Task<Message> {
    use iced::futures::StreamExt;
    let began = Instant::now();
    took.store(u64::MAX, Ordering::Relaxed);
    let timed = groups(results, live, seq).enumerate().map(move |(i, m)| {
        if i == 0 {
            took.store(began.elapsed().as_micros() as u64, Ordering::Relaxed);
        }
        m
    });
    Task::run(timed, |m| m)
}

/// The stream `gather` runs.
fn groups(
    results: Results,
    live: Arc<AtomicU64>,
    seq: u64,
) -> impl iced::futures::Stream<Item = Message> {
    use iced::futures::stream;
    let mut g = Gather {
        live,
        seq,
        alone: None,
        rows: results.rows.len(),
        top: results.top.len(),
        pending: stream::FuturesUnordered::new(),
        aside: results.aside,
    };
    g.begin(Part::Rows, results.rows);
    g.begin(Part::Top, results.top);
    stream::unfold(g, |mut g| async move { Some((g.next().await?, g)) })
}

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Rows,
    Top,
    Aside,
}

struct Gather {
    live: Arc<AtomicU64>,
    seq: u64,
    /// Until when the rows run alone (`ROWS_ALONE`), set as the stream first runs.
    alone: Option<tokio::time::Instant>,
    /// The results of rows, and of top hits, still to come.
    rows: usize,
    top: usize,
    pending: iced::futures::stream::FuturesUnordered<BoxFuture<'static, (Part, Message)>>,
    /// What is beside the rows, until it begins.
    aside: Vec<BoxFuture<'static, Message>>,
}

impl Gather {
    fn begin(&mut self, part: Part, results: Vec<BoxFuture<'static, Message>>) {
        use iced::futures::FutureExt;
        let part = |r: BoxFuture<'static, Message>| r.map(move |m| (part, m)).boxed();
        self.pending.extend(results.into_iter().map(part));
    }

    /// Whether a newer run has begun.
    fn past(&self) -> bool {
        self.live.load(Ordering::Relaxed) != self.seq
    }

    /// The next group, as one message; none after the last, or once a newer run has begun.
    async fn next(&mut self) -> Option<Message> {
        use iced::futures::{FutureExt, StreamExt};
        use tokio::time::{timeout_at, Instant};
        let alone = *self
            .alone
            .get_or_insert_with(|| Instant::now() + ROWS_ALONE);
        let mut group = Vec::new();
        // When the group goes, whatever is still to come: once something is in it.
        let mut goes: Option<Instant> = None;
        loop {
            if !self.aside.is_empty() && (self.rows == 0 || Instant::now() >= alone) {
                if self.past() {
                    return None;
                }
                let aside = std::mem::take(&mut self.aside);
                self.begin(Part::Aside, aside);
            }
            let begins = (!self.aside.is_empty()).then_some(alone);
            let came = match goes.into_iter().chain(begins).min() {
                // Only what is in already: the timer would take up to 1 ms to say so.
                Some(at) if at <= Instant::now() => self.pending.next().now_or_never().ok_or(()),
                Some(at) => timeout_at(at, self.pending.next()).await.map_err(|_| ()),
                None => Ok(self.pending.next().await),
            };
            let now = Instant::now();
            let (part, m) = match came {
                Ok(Some(came)) => came,
                Ok(None) => break,
                Err(_) if goes.is_some_and(|at| at <= now) => break,
                // Time for what is beside the rows to begin.
                Err(_) => continue,
            };
            group.push(m);
            match part {
                Part::Rows => self.rows -= 1,
                Part::Top => self.top -= 1,
                Part::Aside => {}
            }
            let at = goes.get_or_insert(now + GATHER);
            if part == Part::Rows && self.top > 0 {
                *at = now + TOP_WAIT;
            }
            if part == Part::Aside || self.top > 0 {
                continue;
            }
            if self.rows > 0 {
                // The top hits wait for the rows.
                *at = alone.max(*at);
            } else if group.iter().any(finds_nothing) {
                // A moment more: similar names may come, or the other reading be the one that
                // was meant, and "No matches" would show for a frame before them.
                *at = now + GATHER;
            } else {
                *at = now;
            }
        }
        if group.is_empty() || self.past() {
            return None;
        }
        Some(match group.len() {
            1 => group.pop()?,
            _ => Message::Together(group),
        })
    }
}

/// Whether `m` brings a search's first rows and there are none.
fn finds_nothing(m: &Message) -> bool {
    matches!(m, Message::Rows { offset: 0, items, more: false, .. } if items.is_empty())
}

/// `task`, its messages dropped once `live` has moved past `seq`.
pub(crate) fn current(live: &Arc<AtomicU64>, seq: u64, task: Task<Message>) -> Task<Message> {
    let live = live.clone();
    task.then(move |m| {
        if live.load(Ordering::Relaxed) == seq {
            Task::done(m)
        } else {
            Task::none()
        }
    })
}

/// Run `f` on a blocking thread and map its result to a message; no message if `f` panics
/// (`or_if_lost` for a job whose result something waits for).
pub(crate) fn blocking<T: Send + 'static, M: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
    to: impl Fn(T) -> M + Send + 'static,
) -> Task<M> {
    Task::future(on_worker(f)).and_then(move |done| Task::done(to(done)))
}

/// As [`blocking`], for work that changes something on disk: stopping waits for it, for a
/// moment (`wait_for_running`). Anything else is cut short when the program stops.
pub(crate) fn finishing<T: Send + 'static, M: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
    to: impl Fn(T) -> M + Send + 'static,
) -> Task<M> {
    let running = Running::start();
    blocking(
        move || {
            let _running = running;
            f()
        },
        to,
    )
}

/// As [`finishing`], for the small files that hold the person's choices: one after another, in
/// the order asked for, so that of two quick changes to one file the later is the one kept.
/// The work is done even if the task is dropped.
pub(crate) fn in_turn<T: Send + 'static, M: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
    to: impl Fn(T) -> M + Send + 'static,
) -> Task<M> {
    let (done, answer) = iced::futures::channel::oneshot::channel();
    write_in_turn(move || {
        let _ = done.send(f());
    });
    // No answer from one that panicked.
    Task::future(async move { answer.await.ok() }).and_then(move |done| Task::done(to(done)))
}

type Write = Box<dyn FnOnce() + Send>;

/// `in_turn`, with no answer.
fn write_in_turn(f: impl FnOnce() + Send + 'static) {
    static WRITER: LazyLock<mpsc::Sender<Write>> = LazyLock::new(|| {
        let (asked, writes) = mpsc::channel::<Write>();
        std::thread::Builder::new()
            .name("dizzy-settings".into())
            .spawn(move || {
                for write in writes {
                    // One that panics is reported (`crash`), and does not stop the others.
                    let _ = std::panic::catch_unwind(AssertUnwindSafe(write));
                }
            })
            .expect("a thread for the settings files");
        asked
    });
    let running = Running::start();
    let write = move || {
        let _running = running;
        f();
    };
    // The thread goes on for as long as the program; were it gone, the write is not lost.
    if let Err(mpsc::SendError(write)) = WRITER.send(Box::new(write)) {
        write();
    }
}

/// Keep a preference: it counts at once, and its file is written `in_turn`, as the write waits
/// for the disk, which would hold up the window.
pub(crate) fn keep_pref(dir: &Path, key: &str, value: &str) {
    if store::keep_pref(dir, key, value).is_err() {
        return;
    }
    let dir = dir.to_path_buf();
    write_in_turn(move || {
        // Not saved only means the choice lasts until the app closes.
        let _ = store::write_prefs(&dir);
    });
}

/// `keep_pref` for one that is on or off.
pub(crate) fn keep_switch(dir: &Path, key: &str, on: bool) {
    keep_pref(dir, key, if on { "on" } else { "off" });
}

/// How many pieces of work that stopping waits for are running (`finishing`): opens, whose
/// history is still to be written, and other changes on disk.
static RUNNING: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

/// One piece of such work, counted in `RUNNING` from when it is asked for until its worker is done
/// (or the task is dropped without running).
pub(crate) struct Running;

impl Running {
    pub(crate) fn start() -> Running {
        *RUNNING.0.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Running
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        *RUNNING.0.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        RUNNING.1.notify_all();
    }
}

/// Work on the disk that stopping waits for however long it takes: a list of entries on its way
/// to the bin, which would otherwise end somewhere in the middle.
static BATCHES: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());

pub struct Batch;

impl Batch {
    pub fn start() -> Batch {
        *BATCHES.0.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        Batch
    }
}

impl Drop for Batch {
    fn drop(&mut self) {
        *BATCHES.0.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        BATCHES.1.notify_all();
    }
}

/// Whether a `Batch` is on its way.
pub fn batch_runs() -> bool {
    *BATCHES.0.lock().unwrap_or_else(PoisonError::into_inner) > 0
}

/// Wait until every `Batch` is done.
pub fn wait_for_batches() {
    let n = BATCHES.0.lock().unwrap_or_else(PoisonError::into_inner);
    drop(BATCHES.1.wait_while(n, |n| *n > 0));
}

/// Wait until none is running, or `limit` has passed. Whether none is.
pub fn wait_for_running(limit: Duration) -> bool {
    let n = RUNNING.0.lock().unwrap_or_else(PoisonError::into_inner);
    let (n, _) = RUNNING
        .1
        .wait_timeout_while(n, limit, |n| *n > 0)
        .unwrap_or_else(PoisonError::into_inner);
    *n == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;

    /// The messages `groups` yields for `results` of run 7, `live` moved to `moved` once the
    /// first is in.
    fn gathered(results: Results, moved: Option<u64>) -> Vec<Message> {
        let live = Arc::new(AtomicU64::new(7));
        collected(async {
            use iced::futures::StreamExt;
            let mut out = Vec::new();
            let mut s = std::pin::pin!(groups(results, live.clone(), 7));
            while let Some(m) = s.next().await {
                out.push(m);
                if let Some(seq) = moved {
                    live.store(seq, Ordering::Relaxed);
                }
            }
            out
        })
    }

    /// What `f` gives, run in a runtime of its own.
    fn collected<T>(f: impl Future<Output = T>) -> T {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        rt.block_on(f)
    }

    /// The messages of `task`.
    fn messages<M: 'static>(task: Task<M>) -> Vec<M> {
        use iced::futures::StreamExt;
        use iced_winit::runtime::{task::into_stream, Action};
        collected(async {
            into_stream(task)
                .expect("work to do")
                .filter_map(|a| async {
                    match a {
                        Action::Output(m) => Some(m),
                        _ => None,
                    }
                })
                .collect()
                .await
        })
    }

    /// Results with neither rows nor top hits.
    fn aside(aside: Vec<BoxFuture<'static, Message>>) -> Results {
        Results {
            aside,
            ..Results::default()
        }
    }

    fn kept_after(seq: u64, ms: u64) -> BoxFuture<'static, Message> {
        use iced::futures::FutureExt;
        async move {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            Message::Kept { seq }
        }
        .boxed()
    }

    fn seqs(m: &Message) -> Vec<u64> {
        match m {
            Message::Kept { seq } => vec![*seq],
            Message::Together(all) => all.iter().flat_map(seqs).collect(),
            other => panic!("unexpected {other:?}"),
        }
    }

    /// Results within a frame of each other come as one message; one that comes later comes
    /// by itself, as itself, without waiting for the slowest.
    #[test]
    fn results_that_come_close_together_are_one_message() {
        let all = vec![kept_after(1, 0), kept_after(2, 1), kept_after(3, 1000)];
        let out = gathered(aside(all), None);
        assert_eq!(out.len(), 2, "{out:?}");
        assert!(matches!(out[0], Message::Together(_)));
        let mut first = seqs(&out[0]);
        first.sort();
        assert_eq!(first, [1, 2]);
        assert!(matches!(out[1], Message::Kept { seq: 3 }));
    }

    /// Changes to the settings files keep their order however slow the disk is, one that
    /// fails stops none after it, and quitting waits for them.
    #[test]
    fn settings_are_written_in_the_order_they_were_changed() {
        let kept = Arc::new(Mutex::new(Vec::new()));
        for i in 0..4u64 {
            let kept = kept.clone();
            write_in_turn(move || {
                std::thread::sleep(Duration::from_millis(20 * (4 - i)));
                assert_ne!(i, 1, "a write that fails");
                kept.lock().unwrap().push(i);
            });
        }
        assert!(wait_for_running(Duration::from_secs(10)));
        assert_eq!(*kept.lock().unwrap(), [0, 2, 3]);
    }

    /// Once a newer run has begun, what an older one still brings never becomes a message.
    #[test]
    fn results_of_an_older_run_are_dropped() {
        let all = vec![kept_after(1, 0), kept_after(2, 1000)];
        let out = gathered(aside(all), Some(8));
        assert_eq!(out.len(), 1, "{out:?}");
        assert!(matches!(out[0], Message::Kept { seq: 1 }));
    }

    /// The rows go with the top hits, not with what takes longer.
    #[test]
    fn rows_and_top_hits_go_together_and_wait_for_nothing_else() {
        let out = gathered(
            Results {
                rows: vec![kept_after(1, 1)],
                top: vec![kept_after(2, 3)],
                aside: vec![kept_after(3, 1000), kept_after(4, 1000)],
            },
            None,
        );
        let groups: Vec<_> = out.iter().map(seqs).collect();
        assert_eq!(groups[0], [1, 2]);
        assert_eq!(out.len(), 2, "{groups:?}");
    }

    /// Top hits a frame or two late still come with the rows, which they would push down.
    #[test]
    fn rows_wait_a_moment_for_the_top_hits() {
        let results = |ms| Results {
            rows: vec![kept_after(1, 0)],
            top: vec![kept_after(2, ms)],
            aside: vec![],
        };
        assert_eq!(gathered(results(20), None).len(), 1);
        assert_eq!(gathered(results(1000), None).len(), 2);
    }

    /// A search with no rows waits a moment for its similar names, rather than say "No
    /// matches" for a frame.
    #[test]
    fn no_rows_wait_for_what_else_is_found() {
        let rows = |n: usize| Message::Rows {
            seq: 7,
            offset: 0,
            items: crate::testing::items(crate::testing::rows(n)),
            asked: 9,
            more: false,
        };
        let results = |n, ms| Results {
            rows: vec![Box::pin(std::future::ready(rows(n)))],
            top: vec![],
            aside: vec![kept_after(2, ms)],
        };
        assert_eq!(gathered(results(0, 3), None).len(), 1);
        assert_eq!(gathered(results(1, 300), None).len(), 2);
    }

    /// What is beside the rows leaves them the processor: it begins once they are in.
    #[test]
    fn what_is_beside_the_rows_begins_after_them() {
        let rows_in = Arc::new(AtomicU64::new(0));
        let (read, seen) = (rows_in.clone(), Arc::new(Mutex::new(None)));
        let begun = seen.clone();
        let out = gathered(
            Results {
                rows: vec![Box::pin(async move {
                    tokio::task::yield_now().await;
                    read.store(1, Ordering::Relaxed);
                    Message::Kept { seq: 1 }
                })],
                top: vec![],
                aside: vec![Box::pin(async move {
                    *begun.lock().unwrap() = Some(rows_in.load(Ordering::Relaxed));
                    Message::Kept { seq: 2 }
                })],
            },
            None,
        );
        assert_eq!(*seen.lock().unwrap(), Some(1));
        assert_eq!(out.iter().flat_map(seqs).collect::<Vec<_>>(), [1, 2]);
    }

    /// Rows read from a disk may take seconds: the counts and the top hits come before them.
    #[test]
    fn rows_that_take_long_hold_nothing_up() {
        let out = gathered(
            Results {
                rows: vec![kept_after(1, 1000)],
                top: vec![kept_after(2, 0)],
                aside: vec![kept_after(3, 0)],
            },
            None,
        );
        let all: Vec<u64> = out.iter().flat_map(seqs).collect();
        assert_eq!(all, [2, 3, 1]);
        assert_eq!(seqs(out.last().unwrap()), [1]);
    }

    /// Typing fast starts no scan for the counts of searches typed past.
    #[test]
    fn a_search_typed_past_begins_nothing_beside_its_rows() {
        let live = Arc::new(AtomicU64::new(7));
        let begun = Arc::new(AtomicU64::new(0));
        let (typed, ran) = (live.clone(), begun.clone());
        let results = Results {
            rows: vec![Box::pin(async move {
                typed.store(8, Ordering::Relaxed);
                Message::Kept { seq: 7 }
            })],
            top: vec![],
            aside: vec![Box::pin(async move {
                ran.store(1, Ordering::Relaxed);
                Message::Kept { seq: 7 }
            })],
        };
        let out = messages(gather(results, live, 7, Arc::default()));
        assert!(out.is_empty(), "{out:?}");
        assert_eq!(begun.load(Ordering::Relaxed), 0);
    }

    /// A job that panics costs its own message; one whose message something waits for still
    /// sends it.
    #[test]
    fn a_job_that_panics_costs_only_its_own_result() {
        let fails = || -> u64 { panic!("a job that fails") };
        let kept = |seq| Message::Kept { seq };
        let out = gathered(
            aside(vec![
                worker(fails, kept),
                worker(|| 2, kept),
                worker(or_if_lost(fails, 3), kept),
            ]),
            None,
        );
        let Some(Message::Together(all)) = out.first() else {
            panic!("{out:?}");
        };
        let mut all: Vec<_> = all
            .iter()
            .filter(|m| !matches!(m, Message::Noop))
            .flat_map(seqs)
            .collect();
        all.sort();
        assert_eq!(all, [2, 3]);

        assert!(messages(blocking(fails, |n| n)).is_empty());
        assert_eq!(messages(blocking(or_if_lost(fails, 3), |n| n)), [3]);
        assert_eq!(messages(finishing(or_if_lost(fails, 3), |n| n)), [3]);
        assert!(messages(in_turn(fails, |n| n)).is_empty());
        assert_eq!(messages(in_turn(|| 4, |n| n)), [4]);
        let both = Task::batch([blocking(fails, |n| n), blocking(|| 5, |n| n)]);
        assert_eq!(
            messages(both.collect()),
            [[5]],
            "what gathers them all ends"
        );
    }

    /// What is let go is dropped with a runtime to do it, and without one.
    #[test]
    fn what_is_let_go_is_dropped() {
        let it = Arc::new(());
        let_go(it.clone());
        assert_eq!(Arc::strong_count(&it), 1);
        let on = Arc::new(Mutex::new(None));
        struct Tells(Arc<Mutex<Option<std::thread::ThreadId>>>);
        impl Drop for Tells {
            fn drop(&mut self) {
                *self.0.lock().unwrap() = Some(std::thread::current().id());
            }
        }
        let tells = Tells(on.clone());
        // The runtime ends once its blocking threads have.
        collected(async move { let_go(tells) });
        let on = on.lock().unwrap().expect("dropped");
        assert_ne!(on, std::thread::current().id(), "not on this thread");
    }

    #[test]
    fn stopping_waits_for_running_opens() {
        let running = Running::start();
        let t = Instant::now();
        let ended = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(running);
        });
        assert!(wait_for_running(Duration::from_secs(10)));
        assert!(t.elapsed() >= Duration::from_millis(50));
        ended.join().unwrap();
    }
}
