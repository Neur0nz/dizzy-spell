//! The workers: their shared stack of folders to list, how many run, and what each does.

use super::options::WalkOptions;
use super::seen::{ask_unchanged, to_keep, Compare, Seen};
use super::walked::NONE;
use crate::failed::FailureKind;
use crate::flight::{Flight, Flights, Ticket, START};
use crate::list::{list_at, At, Child, Rules};
use crate::outage::Gate;
use crate::tuning::tuning;
use index_core::ListedChild;
use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

/// The waits before listing again a folder whose server said it was too busy (an SMB
/// STATUS_INSUFFICIENT_RESOURCES, `ResourceBusy`): `list_retries`, then each twice the one
/// before up to `BUSY_WAIT_MOST`, `BUSY_TRIES` in all. With the default 1 s and 4 s: 1, 4, 8,
/// 16, 30 and 30 s, 89 s in all. A server under load gets listings well apart, each try
/// halving what is in flight to it as well, and the folder fails only if the server stays
/// busy that long.
fn busy_waits(
    retries: &[std::time::Duration],
) -> impl Iterator<Item = std::time::Duration> + use<'_> {
    let mut last = retries.last().copied();
    retries
        .iter()
        .copied()
        .chain(std::iter::from_fn(move || {
            last = last.map(|l| (l * 2).min(BUSY_WAIT_MOST).max(l));
            last
        }))
        .take(BUSY_TRIES.max(retries.len()))
}

/// How many times a folder whose server said it was too busy is listed again.
const BUSY_TRIES: usize = 6;

/// The longest wait between two of those tries.
const BUSY_WAIT_MOST: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Clone)]
pub(super) struct Job {
    pub(super) folder: u32,
    pub(super) path: PathBuf,
    /// Its modified time as its parent's listing gave it; `None` for a root.
    pub(super) modified: Option<i64>,
    /// The baseline's number for this folder (`Baseline`), when the walk has one and it holds
    /// the folder as listed: `NONE` otherwise.
    pub(super) base: u32,
    /// The open folder it was found in (`Child::at`).
    pub(super) at: At,
}

impl Job {
    /// Whether its listing is at hand, so that nothing is asked of its drive or server.
    fn at_hand(&self) -> bool {
        self.at.table.as_ref().is_some_and(|t| t.is_there())
    }

    fn to_watch(&self) -> ToWatch<'_> {
        let earlier = self.at.table.as_ref().is_some_and(|t| t.is_shared());
        // That of a root is not told: no time is the same as 0, so it is looked at again.
        let told = (earlier && self.at_hand()).then(|| self.modified.unwrap_or(0));
        (&self.path, told)
    }
}

struct Shared {
    jobs: Vec<Job>,
    /// Folders on a share set aside until a moment: ones to list again after a failure that
    /// may pass, and ones whose server is down. By that moment, then by a number that makes
    /// each key its own.
    later: BTreeMap<(Instant, u64), Later>,
    laid_aside: u64,
    /// Whether a worker waits for the first of `later`; the others wait to be woken.
    timing: bool,
    active: usize,
    /// Workers started.
    workers: usize,
    /// A worker panicked: the others stop at their next batch.
    stopped: bool,
    /// A batch was taken: this part of the walk gets somewhere.
    begun: bool,
    /// This part of the walk is over (`Rest`): what is still to list is left.
    resting: bool,
}

impl Shared {
    fn new(jobs: Vec<Job>, workers: usize) -> Shared {
        Shared {
            jobs,
            later: BTreeMap::new(),
            laid_aside: 0,
            timing: false,
            active: 0,
            workers,
            stopped: false,
            begun: false,
            resting: false,
        }
    }

    fn lay_aside(&mut self, until: Instant, l: Later) {
        self.laid_aside += 1;
        self.later.insert((until, self.laid_aside), l);
    }

    /// The first folder set aside that is due at `now`.
    fn take_due(&mut self, now: Instant) -> Option<Later> {
        let e = self.later.first_entry().filter(|e| e.key().0 <= now)?;
        Some(e.remove())
    }

    /// `server` answers again: its folders that waited for it are due.
    fn server_back(&mut self, server: &str) {
        let now = Instant::now();
        let waited = |l: &Later| l.server.as_deref() == Some(server);
        let back: Vec<Later> = self
            .later
            .extract_if(.., |_, l| waited(l))
            .map(|(_, l)| l)
            .collect();
        for mut l in back {
            l.server = None;
            if l.tries == Tries::default() && !l.hooked {
                self.jobs.push(l.job);
            } else {
                self.laid_aside += 1;
                self.later.insert((now, self.laid_aside), l);
            }
        }
    }
}

/// A folder set aside (`Shared::later`).
struct Later {
    job: Job,
    tries: Tries,
    /// Whether the walk's hook had it. Not while its server was down: the hook looks at the
    /// folder (`add_watches` reads its time), which would wait out a timeout for each.
    hooked: bool,
    /// The server it waits for, when that one is down.
    server: Option<Arc<str>>,
}

/// How often a folder's listing failed in this walk in a way that may pass.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Tries {
    /// The connection dropped or timed out, up to `WalkOptions::list_retries`.
    dropped: u8,
    /// The server was too busy, up to `busy_waits`.
    busy: u8,
    /// It was out of tries, but its server was down, up to `MOST_OUTAGES`.
    outages: u8,
}

/// How many outages a folder may wait through once it is out of tries: a folder whose listing
/// is what brings the server down must not do so for ever.
const MOST_OUTAGES: u8 = 3;

/// Called with folders just before they are listed: the watcher's chance to watch them first.
pub(crate) type Hook<'a> = &'a (dyn Fn(&[ToWatch<'_>]) + Sync);

/// A folder about to be listed, and its modified time (Unix seconds) as of its listing where that
/// was made earlier, by another computer: what changed since then is to be noticed.
pub(crate) type ToWatch<'a> = (&'a Path, Option<i64>);

/// How long a worker held back by the walk's pace waits before it looks again.
const PACE_TICK: std::time::Duration = std::time::Duration::from_millis(250);

/// The longest a worker waits for a folder set aside before it looks for a cancel.
const LATER_TICK: std::time::Duration = std::time::Duration::from_millis(50);

/// How a walk's worker threads run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Manner {
    /// Threads started with the walk.
    threads: usize,
    /// The most threads, once listings on a share need more (`WalkOptions::remote_threads`);
    /// `threads` when no root reaches a share.
    most: usize,
    /// A root is on a share, or has one mounted below it.
    remote: bool,
    /// Lower each worker's priority (`polite::lower_this_thread`) under `Speed::Auto`; the
    /// walk's `pace` may decide otherwise from batch to batch (`Pool::polite_now`).
    polite: bool,
    /// The roots are all on hard drives.
    spinning: bool,
    /// A walk of local disks, not all of them hard drives, may start workers past `threads`,
    /// up to `most`, while CPUs sit idle and folders wait (`grow`).
    grows: bool,
}

impl Manner {
    fn shape(self) -> crate::pace::WalkShape {
        crate::pace::WalkShape {
            threads: self.threads,
            most: self.most,
            remote: self.remote,
            polite: self.polite,
            spinning: self.spinning,
        }
    }
}

/// Worker threads for a walk of `roots`: up to `remote_threads` when any of them waits on a
/// network, as the walk's `Flight` lets more listings in; one, at background priority, for a
/// walk that can wait and reads only hard drives.
fn manner_for(roots: &[PathBuf], rules: &Rules, opt: &WalkOptions) -> Manner {
    let polite = opt.low_priority.as_ref().is_some_and(|f| f.load(Relaxed));
    let remote = roots.iter().any(|r| rules.net.any_under(r));
    let polite_now = opt.pace.as_ref().map_or(polite, |p| p.polite(polite));
    let hard_drives = !remote && crate::polite::all_spinning(roots);
    let spinning = polite_now && hard_drives;
    let threads = if spinning {
        // One folder after another: several threads would make the head seek between them.
        1
    } else {
        opt.threads.max(1)
    };
    let grows = !remote && !hard_drives && tuning().grow_local;
    let most = if remote {
        threads.max(opt.remote_threads)
    } else if grows {
        (threads * GROW_TIMES).clamp(threads, GROW_MOST)
    } else {
        threads
    };
    Manner {
        threads,
        most,
        remote,
        polite,
        spinning,
        grows,
    }
}

/// A walk of local disks grows to at most this many times its threads, and this many.
const GROW_TIMES: usize = 4;

const GROW_MOST: usize = 64;

/// How often a walk of local disks looks at how idle the CPUs were, and the share of idle time
/// at which it starts more workers.
const GROW_EVERY: std::time::Duration = std::time::Duration::from_millis(200);

const GROW_IDLE: f64 = 0.10;

/// A walk of local disks has one worker a core, which keeps the CPUs busy while what it lists
/// is in memory. Folders read from the disk make workers wait, and then the CPUs sit idle:
/// at 15M entries from a cold cache, a quarter of the time (docs/perf/floors.md). So every
/// `GROW_EVERY`, a worker that finds the machine's CPUs were idle at least `GROW_IDLE` of
/// the time since the last look, while folders wait to be listed, starts as many more workers
/// as there were idle cores, up to `Manner::most`. Never on hard drives (more workers make
/// the head seek), nor while the walk runs at low priority (the PC is someone's).
fn grow<'scope, 'env, 'p: 'env, O: Out + 'p>(
    s: &'scope std::thread::Scope<'scope, 'env>,
    pool: &'env Pool<'p, O>,
) {
    if !pool.manner.grows {
        return;
    }
    let Ok(mut last) = pool.grown.try_lock() else {
        return;
    };
    let now = std::time::Instant::now();
    if last.is_some_and(|(at, ..)| now.duration_since(at) < GROW_EVERY) {
        return;
    }
    let Some((idle, total)) = crate::polite::cpu_ticks() else {
        return;
    };
    let before = last.replace((now, idle, total));
    drop(last);
    let Some((_, idle0, total0)) = before else {
        return;
    };
    if total <= total0 || pool.polite_now() {
        return;
    }
    let idle = idle.saturating_sub(idle0) as f64 / (total - total0) as f64;
    if idle < GROW_IDLE {
        return;
    }
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let more = ((idle * cores as f64).round() as usize).max(1);
    for _ in 0..more {
        let mut g = pool.shared.lock().unwrap();
        if g.stopped || g.workers >= pool.manner.most || g.jobs.len() < 2 {
            return;
        }
        let Some(out) = pool.make.lock().unwrap().as_mut().map(|m| m()) else {
            return;
        };
        g.workers += 1;
        pool.note(&g);
        drop(g);
        spawn_worker(s, pool, out);
    }
}

/// The controller for listings on a share in a walk: the options' own, or a new one. `None`
/// when no root reaches a share.
fn flight_for(manner: Manner, opt: &WalkOptions) -> Option<Arc<Flights>> {
    manner.remote.then(|| {
        opt.flight
            .clone()
            .unwrap_or_else(|| Arc::new(Flights::new(START, 1, manner.most)))
    })
}

/// What a walk is given.
#[derive(Clone, Copy)]
pub(super) struct Walk<'a> {
    pub(super) roots: &'a [PathBuf],
    pub(super) rules: &'a Rules,
    pub(super) opt: &'a WalkOptions,
    pub(super) hook: Option<Hook<'a>>,
    pub(super) seen: Option<&'a Seen<'a>>,
    /// The number of the next folder found.
    pub(super) next: &'a AtomicU32,
    /// Set, the walk is one part of a longer one.
    pub(super) rest: Option<&'a Rest>,
}

/// Where a part of a long walk ends (`walk_parts`): once it is `until` and folders still wait to
/// be listed, the workers finish what they have in hand and leave the others here. A folder set
/// aside for a retry alone does not end a part: in the next one it would have all its tries again.
pub(super) struct Rest {
    pub(super) until: Instant,
    pub(super) left: Mutex<Vec<Job>>,
}

/// What every worker of one walk shares.
struct Pool<'a, O> {
    walk: Walk<'a>,
    shared: Mutex<Shared>,
    cv: Condvar,
    /// Makes the `Out` of each worker started later; dropped once the walk is over, so that a
    /// consumer waiting on what the outs hold sees the end.
    make: Mutex<Option<Box<dyn FnMut() -> O + Send + 'a>>>,
    /// Each worker's `Out`, as it finishes.
    outs: Mutex<Vec<O>>,
    flight: Option<Arc<Flights>>,
    /// When the walk began, which a server's outage is counted from (`outage_wait`).
    began: Instant,
    manner: Manner,
    /// The walk's place in its pace's `now`, while it runs.
    shown: Option<crate::pace::WalkGuard<'a>>,
    /// When `grow` last looked, and the CPU ticks then (`polite::cpu_ticks`).
    grown: Mutex<Option<(std::time::Instant, u64, u64)>>,
}

impl<O> Pool<'_, O> {
    /// Report the workers to the pace's `now` (`WalkGuard::note`); `g` is held.
    fn note(&self, g: &Shared) {
        if let Some(w) = &self.shown {
            w.note(g.workers, g.active, g.jobs.len() + g.later.len());
        }
    }

    /// Whether the workers should run at low priority now.
    fn polite_now(&self) -> bool {
        self.walk
            .opt
            .pace
            .as_ref()
            .map_or(self.manner.polite, |p| p.polite(self.manner.polite))
    }

    /// The most batches of folders being listed at once now (`Pace::most_listing`).
    fn most_listing(&self) -> usize {
        self.walk
            .opt
            .pace
            .as_ref()
            .map_or(usize::MAX, |p| p.most_listing())
    }

    fn end(&self) {
        drop(self.make.lock().unwrap_or_else(|e| e.into_inner()).take());
    }
}

/// Ends the walk's `make` when a worker panics, so that a consumer does not wait forever on
/// an `Out` that will never come; the scope then passes the panic on.
struct EndOnPanic<'p, 'a, O>(&'p Pool<'a, O>);

impl<O> Drop for EndOnPanic<'_, '_, O> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.cancel_and_end();
        }
    }
}

impl<O> Pool<'_, O> {
    fn cancel_and_end(&self) {
        let mut g = self.shared.lock().unwrap_or_else(|e| e.into_inner());
        g.stopped = true;
        g.jobs.clear();
        g.later.clear();
        drop(g);
        self.cv.notify_all();
        self.end();
    }

    /// Set a folder aside until `until`, or until the server it waits for answers. For the
    /// worker that has it, whose batch keeps the walk from ending meanwhile.
    fn lay_aside(&self, until: Instant, l: Later) {
        let mut g = self.shared.lock().unwrap();
        g.lay_aside(until, l);
        if !g.timing {
            self.cv.notify_one();
        }
    }

    /// `server` answers again: the folders set aside for it go on.
    fn server_back(&self, server: &str) {
        self.shared.lock().unwrap().server_back(server);
        self.cv.notify_all();
    }

    /// What to do with a folder on `server` now: `Ok` to list it, `Err` with when to ask again,
    /// or `Err(None)` when the server has been given up. Probes the server itself when it is
    /// this worker's turn to.
    fn may_list(&self, server: &str, f: &Flight) -> Result<(), Option<Instant>> {
        let gate = || f.gate(self.began, self.walk.opt.outage_wait);
        match gate() {
            Gate::Go => return Ok(()),
            Gate::Wait(t) => return Err(Some(t)),
            Gate::GaveUp => return Err(None),
            Gate::Probe => {}
        }
        // The share's own top where it is mounted, or the root the walk began at: folders that
        // listed before, when the share was there. Any of the server's shares will do: one
        // alone may be gone.
        let net = &self.walk.rules.net;
        let up = if cfg!(windows) {
            let mut tops = self
                .walk
                .roots
                .iter()
                .filter(|r| net.server_of(r) == server);
            tops.any(|t| crate::net::answers(t, net))
        } else {
            crate::net::answers(Path::new(server), net)
        };
        match f.probed(up) {
            None => {
                self.server_back(server);
                Ok(())
            }
            // Looked at now, since a folder that is due always finds a probe due too.
            Some(_) if gate() == Gate::GaveUp => Err(None),
            // This folder is the one to wake for the next probe.
            Some(next) => Err(Some(next)),
        }
    }

    /// The `Out` for another worker, when the share takes more listings in flight than there
    /// are workers, and folders wait for one. Counts it as started.
    fn another(&self, g: &mut Shared) -> Option<O> {
        let f = self.flight.as_ref()?;
        if g.stopped || g.workers >= self.manner.most || g.jobs.is_empty() {
            return None;
        }
        if f.limit() <= g.workers {
            return None;
        }
        let out = self.make.lock().unwrap().as_mut().map(|m| m())?;
        g.workers += 1;
        Some(out)
    }
}

fn spawn_worker<'scope, 'env, 'p: 'env, O: Out + 'p>(
    s: &'scope std::thread::Scope<'scope, 'env>,
    pool: &'env Pool<'p, O>,
    out: O,
) {
    s.spawn(move || {
        let _end = EndOnPanic(pool);
        let out = Worker {
            s,
            pool,
            out,
            found: Vec::new(),
            comparer: None,
            lowered: None,
        }
        .run();
        pool.outs.lock().unwrap().push(out);
    });
}

/// Run workers over `jobs`, each with an `Out` from `make`, and `during` on this thread
/// meanwhile. Starts `Manner::threads` workers, and more, up to `Manner::most`, while the
/// shares allow more listings in flight than there are workers and folders wait to be listed.
/// The walk shows in its pace's `now` until it returns.
pub(super) fn run<'a, O: Out + 'a, R>(
    walk: Walk<'a>,
    jobs: Vec<Job>,
    make: impl FnMut() -> O + Send + 'a,
    during: impl FnOnce() -> R,
) -> (Vec<O>, R) {
    let manner = manner_for(walk.roots, walk.rules, walk.opt);
    let flight = flight_for(manner, walk.opt);
    let shown = walk
        .opt
        .pace
        .as_ref()
        .map(|p| p.walk_began(manner.shape(), flight.clone()));
    let pool = Pool {
        walk,
        shared: Mutex::new(Shared::new(jobs, manner.threads)),
        cv: Condvar::new(),
        make: Mutex::new(Some(Box::new(make))),
        outs: Mutex::new(Vec::new()),
        flight,
        began: Instant::now(),
        manner,
        shown,
        grown: Mutex::new(None),
    };
    let r = std::thread::scope(|s| {
        let first: Vec<O> = {
            let mut make = pool.make.lock().unwrap();
            let make = make.as_mut().expect("not ended before the start");
            (0..manner.threads).map(|_| make()).collect()
        };
        for out in first {
            spawn_worker(s, &pool, out);
        }
        during()
    });
    (pool.outs.into_inner().unwrap(), r)
}

/// Where a worker puts what it lists.
pub(super) trait Out: Send {
    /// Record a folder's children, and the time to keep as listed (`Seen`). Number each child
    /// folder to go into, from `next`, and add a job for it.
    fn listed(
        &mut self,
        job: &Job,
        children: Vec<Child>,
        kept: Option<i64>,
        next: &AtomicU32,
        jobs: &mut Vec<Job>,
        bases: &[Option<u32>],
    );
    /// A folder listed as the walk's `Baseline` holds it (`bases` as for `listed`): kept as
    /// listed by those that keep no baseline.
    fn same(
        &mut self,
        job: &Job,
        children: Vec<Child>,
        kept: Option<i64>,
        next: &AtomicU32,
        jobs: &mut Vec<Job>,
        bases: &[Option<u32>],
    ) {
        self.listed(job, children, kept, next, jobs, bases)
    }
    /// A folder could not be listed; `cut_short` when for another reason than permission
    /// or the folder having gone (see `Walked::cut_short`).
    fn unreadable(&mut self, job: &Job, cut_short: bool);
    /// A batch of folders is listed, and its children are about to become jobs that other
    /// workers may take: pass on what was held back for them.
    fn batch_done(&mut self) {}
    /// The worker has finished: let go of anything the consumer waits on.
    fn done(&mut self) {}
}

/// What a worker gets to do next (`Pool::take`).
enum Take<O> {
    /// Folders to list, and the `Out` of a worker to start.
    Batch(Vec<Job>, Option<O>),
    /// A folder that was set aside, now due.
    Aside(Later),
    /// Nothing: the walk is over.
    Ended,
}

impl<O> Pool<'_, O> {
    /// Wait for something to do. A few folders at once, so that a hook can watch them in one
    /// call, but not more than a fair share of what is waiting. A folder set aside comes alone,
    /// with how often it was tried, once it is due.
    fn take(&self) -> Take<O> {
        let mut g = self.shared.lock().unwrap();
        loop {
            let cancel = self.walk.opt.cancel.as_deref();
            if cancel.is_some_and(|c| c.load(Relaxed)) {
                g.jobs.clear();
                g.later.clear();
            }
            if g.stopped {
                return Take::Ended;
            }
            if let Some(r) = self.walk.rest {
                g.resting |= g.begun && !g.jobs.is_empty() && Instant::now() >= r.until;
                if g.resting {
                    let mut left = r.left.lock().unwrap();
                    left.append(&mut g.jobs);
                    left.extend(std::mem::take(&mut g.later).into_values().map(|l| l.job));
                }
            }
            let now = (!g.later.is_empty()).then(Instant::now);
            let first = g.later.first_key_value().map(|((t, _), _)| *t);
            let due = now.is_some() && first <= now;
            if (due || !g.jobs.is_empty()) && g.active >= self.most_listing() {
                // Held back by the pace: look again soon, since a change of speed or of
                // whether the PC is in use wakes no one.
                g = self.cv.wait_timeout(g, PACE_TICK).unwrap().0;
                continue;
            }
            if let Some(l) = now.and_then(|now| g.take_due(now)) {
                g.active += 1;
                self.note(&g);
                // Another waits for the next.
                self.cv.notify_one();
                return Take::Aside(l);
            }
            if !g.jobs.is_empty() {
                // On a share each listing waits on round trips, so a batch is a few folders: a
                // worker holding many would keep them from the workers started as more
                // listings are let in flight.
                let most = if self.flight.is_some() { 4 } else { 64 };
                let k = (g.jobs.len() / g.workers).clamp(1, most);
                let at = g.jobs.len() - k;
                g.active += 1;
                g.begun = true;
                #[cfg(test)]
                if let Some(p) = &self.walk.opt.pace {
                    p.most_seen.fetch_max(g.active, Relaxed);
                }
                let batch = g.jobs.split_off(at);
                let more = self.another(&mut g);
                self.note(&g);
                if !g.later.is_empty() && !g.timing {
                    self.cv.notify_one();
                }
                return Take::Batch(batch, more);
            }
            if let (Some(now), Some(first), false) = (now, first, g.timing) {
                // This worker looks again when the first is due, and now and then for a
                // cancel, which wakes no one.
                g.timing = true;
                let wait = (first - now).min(LATER_TICK);
                g = self.cv.wait_timeout(g, wait).unwrap().0;
                g.timing = false;
                continue;
            }
            if g.active == 0 && g.later.is_empty() {
                self.cv.notify_all();
                drop(g);
                self.end();
                return Take::Ended;
            }
            g = self.cv.wait(g).unwrap();
        }
    }

    /// Room for a listing on `server`, or what `may_list` says when it is not to be asked.
    fn enter<'f>(&self, server: &str, f: &'f Flight) -> Result<Ticket<'f>, Option<Instant>> {
        // A server that stopped answering is not asked, folder by folder: looked at before the
        // wait for room, and after it, since that is when it may have.
        loop {
            self.may_list(server, f)?;
            let t = f.enter();
            if f.gate_open() {
                return Ok(t);
            }
        }
    }

    /// When to list a folder again whose listing on a share failed with `e` in a way that may
    /// pass, and the server to wait for when it is that one that is down; `None` once it is
    /// out of tries. Counts the try.
    ///
    /// Listing it again later beats leaving it out of this walk. Its ticket is given back
    /// before, and each try takes one again, so tries count against what the share takes in
    /// flight. Set aside, it holds no thread: the walk goes on with the other folders, and ends
    /// once these are done too.
    fn again(&self, f: &Flight, e: &io::Error, tries: &mut Tries) -> Option<(Instant, bool)> {
        let retries = &self.walk.opt.list_retries;
        let busy = crate::failed::too_busy(e);
        if !busy && !crate::failed::transient(e) {
            return None;
        }
        let wait = if busy {
            tries.busy += 1;
            busy_waits(retries).nth(usize::from(tries.busy) - 1)
        } else {
            tries.dropped = tries.dropped.saturating_add(1);
            retries.get(usize::from(tries.dropped) - 1).copied()
        };
        if let Some(wait) = wait {
            return Some((Instant::now() + wait, false));
        }
        // Out of tries, but it is the server that is down, not the folder.
        if !busy && tries.outages < MOST_OUTAGES && f.known_down() {
            tries.outages += 1;
            return Some((Instant::now() + crate::outage::PROBE_FIRST, true));
        }
        None
    }

    /// Keep the folders that could not be listed, and drop those that now could.
    fn record(&self, p: &Path, got: &io::Result<Vec<Child>>, cut_short: bool) {
        let failures = &self.walk.rules.learnt.failures;
        match got {
            Ok(children) => {
                failures.listed(p);
                failures.keep_in(p, children);
            }
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                failures.record(p, FailureKind::NoPermission, e, false)
            }
            // On a local disk too: an index built from this walk lacks what is inside it until
            // the watcher walks it again.
            Err(e) if cut_short => failures.record(p, FailureKind::ReadError, e, true),
            // Gone: its parent's listing drops it.
            Err(_) => {}
        }
    }
}

/// A folder a worker is about to list.
struct ToList {
    job: Job,
    tries: Tries,
    /// See `Later::hooked`.
    hooked: bool,
    /// Its time from its parent's listing when it is on a share and the walk keeps listed
    /// times. That time was read before this listing, so a change between the two moves the
    /// time away from the one kept.
    modified: Option<i64>,
    /// On a share, and the index holds it as it is: its entry is there from its parent's
    /// listing, and without a listing of its own sending the walk keeps the children the index
    /// holds.
    unchanged: bool,
}

/// One of a walk's workers.
struct Worker<'scope, 'env, 'p, O> {
    s: &'scope std::thread::Scope<'scope, 'env>,
    pool: &'env Pool<'p, O>,
    out: O,
    /// Child folders found, not yet handed to the pool.
    found: Vec<Job>,
    /// Made at the first folder the baseline holds (`Baseline::comparer`).
    comparer: Option<Box<dyn Compare + 'p>>,
    /// Whether this thread runs at low priority. Unknown at first: a thread starts at the
    /// priority of the one that started it, which on Linux may be low (a worker started by a
    /// lowered one, a walk started from a thread at low priority).
    lowered: Option<bool>,
}

impl<'scope, 'env, 'p: 'env, O: Out + 'p> Worker<'scope, 'env, 'p, O> {
    /// List folders until the walk is over.
    fn run(mut self) -> O {
        let depth_first = self.pool.flight.is_none() && tuning().depth_first;
        loop {
            let (jobs, tried) = match self.pool.take() {
                Take::Batch(jobs, more) => {
                    self.start(more);
                    (jobs, None)
                }
                Take::Aside(l) => (vec![l.job], Some((l.tries, l.hooked))),
                Take::Ended => {
                    self.out.done();
                    return self.out;
                }
            };
            self.set_priority();
            let mut batch = self.prepare(jobs, tried);
            while let Some(d) = batch.pop_front() {
                if d.unchanged {
                    if let Some(s) = self.pool.walk.seen {
                        s.skipped.fetch_add(1, Relaxed);
                    }
                    continue;
                }
                let Some((d, got)) = self.list_one(d) else {
                    continue;
                };
                match got {
                    Ok(children) => self.compare_and_hand_on(&d, children),
                    Err(cut_short) => self.out.unreadable(&d.job, cut_short),
                }
                grow(self.s, self.pool);
                if let Some(child) = depth_first.then(|| self.go_deeper()).flatten() {
                    batch.push_front(child);
                }
            }
            self.batch_done();
        }
    }

    /// Start another worker, with the `Out` `Pool::another` made for it.
    fn start(&self, more: Option<O>) {
        if let Some(out) = more {
            spawn_worker(self.s, self.pool, out);
        }
    }

    /// Run at the priority the walk's pace says now.
    fn set_priority(&mut self) {
        let polite = self.pool.polite_now();
        if self.lowered == Some(polite) {
            return;
        }
        let spinning = self.pool.manner.spinning;
        if polite {
            crate::polite::lower_this_thread(spinning);
        } else if self.lowered.is_some() || cfg!(any(target_os = "linux", target_os = "android")) {
            // On Windows a new thread starts at normal priority, whoever started it.
            crate::polite::raise_this_thread(spinning);
        }
        self.lowered = Some(polite);
    }

    /// Call the walk's hook with the folders of a batch, and look which of them need no
    /// listing. `tried` is a folder's that was set aside: its tries, and whether the hook had
    /// it.
    fn prepare(&self, jobs: Vec<Job>, tried: Option<(Tries, bool)>) -> VecDeque<ToList> {
        let pool = self.pool;
        let Walk {
            rules, hook, seen, ..
        } = pool.walk;
        let mut jobs = jobs;
        if let Some(s) = seen.filter(|s| !s.apart.is_empty()) {
            jobs.retain(|j| !s.apart.contains(&j.path));
        }
        // Not the folders whose server is down (see `Later::hooked`), nor one set aside that
        // the hook had before.
        let down = |j: &Job| {
            pool.flight.as_ref().is_some_and(|f| {
                let server = rules.net.server_of(&j.path);
                !server.is_empty() && !f.get(&server).gate_open()
            })
        };
        let hooked: Vec<bool> = match tried {
            Some((_, hooked)) => vec![hooked],
            None => jobs.iter().map(|j| hook.is_none() || !down(j)).collect(),
        };
        if let Some(h) = hook.filter(|_| tried.is_none()) {
            let had = jobs.iter().zip(&hooked).filter(|(_, hooked)| **hooked);
            h(&had.map(|(j, _)| j.to_watch()).collect::<Vec<_>>());
        }
        let modified: Vec<Option<i64>> = jobs
            .iter()
            .map(|job| {
                job.modified
                    .filter(|_| seen.is_some() && rules.net.is_remote(&job.path))
            })
            .collect();
        let unchanged = match seen.and_then(|s| s.index) {
            Some(index) => ask_unchanged(index, &jobs, &modified),
            None => Vec::new(),
        };
        let tries = tried.map(|(t, _)| t).unwrap_or_default();
        jobs.into_iter()
            .enumerate()
            .map(|(i, job)| ToList {
                job,
                tries,
                hooked: hooked[i],
                modified: modified[i],
                unchanged: unchanged.get(i) == Some(&true),
            })
            .collect()
    }

    /// List a folder: its children, or whether the listing was cut short (`Out::unreadable`).
    /// `None` when it was set aside, to be listed later.
    fn list_one(&self, mut d: ToList) -> Option<(ToList, Result<Vec<Child>, bool>)> {
        let pool = self.pool;
        let Walk { rules, hook, .. } = pool.walk;
        // Nothing is asked of the server for one whose listing is at hand.
        let remote = rules.net.is_remote(&d.job.path) && !d.job.at_hand();
        // Each server has its own controller: a slow one must not hold a fast one back.
        let server = pool.flight.as_ref().filter(|_| remote).map(|f| {
            let name = rules.net.server_of(&d.job.path);
            (f.get(&name), name)
        });
        // A listing on a share waits for room in flight; one on a local disk does not.
        let mut ticket = None;
        if let Some((f, name)) = &server {
            match pool.enter(name, f) {
                Ok(t) => ticket = Some(t),
                Err(Some(until)) => {
                    pool.lay_aside(until, d.later(Some(name)));
                    return None;
                }
                Err(None) => {
                    let got = Err(crate::net::no_answer());
                    pool.record(&d.job.path, &got, true);
                    return Some((d, Err(true)));
                }
            }
        }
        if let Some(h) = hook.filter(|_| !d.hooked) {
            h(&[d.job.to_watch()]);
        }
        d.hooked = true;
        let got = list_at(&d.job.path, &d.job.at, rules);
        let failed = got.as_ref().err();
        // Cut short: failed for another reason than permission, and not because the folder is
        // gone (which `gone` may stat the share to tell). Once a listing.
        let cut_short = failed.is_some_and(|e| {
            e.kind() != io::ErrorKind::PermissionDenied && !crate::net::gone(&d.job.path, e, remote)
        });
        // A server that said it is too busy is waited on longer (`busy_waits`): it is up, and
        // its folders would otherwise miss this walk. It took the listings in flight beside
        // this one: the limit is cut to them (`Ticket::refused`).
        let busy = failed.is_some_and(crate::failed::too_busy);
        // Whether the share broke the listing off, which halves what is in flight. A failure of
        // the folder's own (no permission, gone, a name the system cannot open) tells nothing
        // of the server's load, nor does one that comes back when the folder is tried again:
        // the server's other folders show whether it is still down. Such a ticket is dropped
        // unmeasured.
        let broke_off = cut_short
            && d.tries == Tries::default()
            && failed.is_some_and(crate::failed::pushes_back);
        match ticket {
            Some(t) if busy => t.refused(),
            Some(t) if got.is_ok() || broke_off => {
                // Room for more in flight than there are workers: start one now, rather than
                // after this batch.
                if t.end(broke_off) {
                    let more = pool.another(&mut pool.shared.lock().unwrap());
                    self.start(more);
                }
            }
            _ => {}
        }
        if let Some((f, name)) = &server {
            if failed.is_some_and(crate::net::unanswered) {
                f.dropped();
            } else if (!cut_short || busy) && f.answered() {
                pool.server_back(name);
            }
            let again = failed
                .filter(|_| cut_short || busy)
                .and_then(|e| pool.again(f, e, &mut d.tries));
            if let Some((until, down)) = again {
                pool.lay_aside(until, d.later(down.then_some(name)));
                return None;
            }
        }
        pool.record(&d.job.path, &got, cut_short);
        Some((d, got.map_err(|_| cut_short)))
    }

    /// Put a folder's children where the walk keeps them. Compared with the baseline here, on
    /// the walk's threads: what did not change is left out.
    fn compare_and_hand_on(&mut self, d: &ToList, children: Vec<Child>) {
        let Walk {
            opt, seen, next, ..
        } = self.pool.walk;
        let job = &d.job;
        let kept = seen.and_then(|s| to_keep(d.modified, s.began, &children));
        if let Some(p) = &opt.progress {
            p.fetch_add(children.len() as u64, Relaxed);
        }
        if job.base != NONE && self.comparer.is_none() {
            self.comparer = seen.and_then(|s| s.baseline).map(|b| b.comparer());
        }
        let compared = self
            .comparer
            .as_mut()
            .filter(|_| job.base != NONE)
            .map(|b| {
                let listing: Vec<ListedChild<'_>> = children
                    .iter()
                    .map(|c| ListedChild {
                        name: c.name.as_encoded_bytes(),
                        is_dir: c.meta.is_dir,
                        size: c.meta.size,
                        modified: c.meta.modified,
                        extra: c.meta.extra,
                    })
                    .collect();
                b.compare(job.base, &listing, kept)
            });
        // Sent before this folder's children become jobs, so a staged consumer always receives
        // a folder's listing before any of its children's.
        let found = &mut self.found;
        match compared {
            Some((true, bases)) => self.out.same(job, children, kept, next, found, &bases),
            Some((false, bases)) => self.out.listed(job, children, kept, next, found, &bases),
            None => self.out.listed(job, children, kept, next, found, &[]),
        }
    }

    /// Depth first, on a walk with no share: the last child folder found, for this worker to
    /// list next; the others are handed on now. Listing a folder right after its parent finds
    /// what both need still in memory; on Windows the fastest order measured
    /// (docs/perf/floors.md: 5.27 s on C: against 5.78 s level by level).
    fn go_deeper(&mut self) -> Option<ToList> {
        let pool = self.pool;
        let job = self.found.pop()?;
        let n = self.found.len();
        if n > 0 {
            // What this worker listed so far reaches a staged consumer before the folders
            // handed on can be listed (`Out::batch_done`).
            self.out.batch_done();
            pool.shared.lock().unwrap().jobs.append(&mut self.found);
            for _ in 0..n.min(pool.manner.most) {
                pool.cv.notify_one();
            }
        }
        if let Some(h) = pool.walk.hook {
            h(&[job.to_watch()]);
        }
        Some(ToList {
            job,
            tries: Tries::default(),
            hooked: true,
            modified: None,
            unchanged: false,
        })
    }

    /// The batch is listed: hand on the folders found.
    fn batch_done(&mut self) {
        let pool = self.pool;
        self.out.batch_done();
        let mut g = pool.shared.lock().unwrap();
        g.active -= 1;
        let n = self.found.len();
        g.jobs.append(&mut self.found);
        let idle = g.active == 0 && g.jobs.is_empty() && g.later.is_empty();
        let more = pool.another(&mut g);
        pool.note(&g);
        drop(g);
        self.start(more);
        // One worker for each folder found: on a share 256 may wait, for a folder that holds two.
        if idle || n >= pool.manner.most {
            pool.cv.notify_all();
        } else {
            for _ in 0..n {
                pool.cv.notify_one();
            }
        }
    }
}

impl ToList {
    /// To be set aside, waiting for `server` when that one is down.
    fn later(self, server: Option<&String>) -> Later {
        Later {
            job: self.job,
            tries: self.tries,
            hooked: self.hooked,
            server: server.map(|s| s.as_str().into()),
        }
    }
}

/// Bounded proofs, run with `cargo kani -p ingest` (the deep tier).
#[cfg(kani)]
mod proofs {
    use super::*;
    use std::time::Duration;

    /// For any of the walk's retry waits (one or two, each up to an hour; the default has
    /// two): the waits for a busy server are those, then each twice the one before up to
    /// `BUSY_WAIT_MOST` (never less than the one before), `BUSY_TRIES` in all. So a busy
    /// server is never asked again sooner than the walk's own waits would, and the whole wait
    /// is bounded. (No waits of the walk's own give none: `a_busy_server_is_waited_on_longer_
    /// and_longer`.)
    fn busy_waits_follow<const N: usize>() {
        let given: [Duration; N] = std::array::from_fn(|_| {
            let s: u16 = kani::any();
            kani::assume(s <= 3600);
            Duration::from_secs(s.into())
        });
        let mut waits = busy_waits(&given);
        let mut before = Duration::ZERO;
        for i in 0..BUSY_TRIES.max(N) {
            let w = waits.next().unwrap();
            if i < N {
                assert_eq!(w, given[i]);
            } else {
                assert!(w >= before);
                assert_eq!(w, (before * 2).min(BUSY_WAIT_MOST).max(before));
            }
            before = w;
        }
        assert!(waits.next().is_none());
    }

    #[kani::proof]
    #[kani::unwind(8)]
    fn busy_waits_follow_one_wait() {
        busy_waits_follow::<1>();
    }

    #[kani::proof]
    #[kani::unwind(8)]
    fn busy_waits_follow_two_waits() {
        busy_waits_follow::<2>();
    }
}

#[cfg(test)]
// Some tests are only for Linux.
#[cfg_attr(not(target_os = "linux"), allow(unused_imports))]
mod tests {
    use super::*;
    use crate::path::components;
    use crate::settings::{Attributes, IndexSettings};
    use crate::walk::options::WalkOptions;
    use crate::walk::testing::walk_with;
    use crate::walk::walked::Walked;
    use crate::walk::{walk, walk_normalised};
    use std::sync::atomic::{AtomicBool, AtomicU64};

    /// Every speed finds the same entries; `Background` lists at most `BUSY_LISTINGS`
    /// batches at once while the PC is in use, and all threads once it is not.
    #[test]
    fn speeds_change_how_fast_not_what() {
        use crate::pace::{Pace, Speed, BUSY_LISTINGS};
        let d = testkit::TempDir::new();
        for i in 0..30 {
            for j in 0..20 {
                let p = d.path().join(format!("f{i}/g{j}"));
                std::fs::create_dir_all(&p).unwrap();
                std::fs::write(p.join("file"), b"1").unwrap();
            }
        }
        // Every entry under the root, with its path, kind, size and time.
        let names = |w: &Walked| {
            let s = w.snapshot(&index_core::BuildOptions::default()).unwrap();
            let root = crate::path::normalise(d.path()).unwrap();
            let c = crate::path::components(&root);
            let refs: Vec<&[u8]> = c.iter().map(|v| v.as_slice()).collect();
            let mut out = Vec::new();
            let mut todo = vec![(s.folder_by_path(&refs).unwrap(), Vec::new())];
            while let Some((f, prefix)) = todo.pop() {
                for h in s.children(f).unwrap() {
                    let e = s.entry(h).unwrap();
                    let mut key: Vec<u8> = prefix.clone();
                    key.push(b'/');
                    key.extend_from_slice(&e.name);
                    out.push((key.clone(), e.is_dir, e.size, e.modified));
                    if let Some(g) = e.folder {
                        todo.push((g, key));
                    }
                }
            }
            out.sort();
            out
        };
        let run = |speed: Speed, busy: bool| {
            let pace = Arc::new(Pace::fake(Arc::new(AtomicBool::new(busy))));
            pace.set(speed);
            let opt = WalkOptions {
                threads: 8,
                pace: Some(pace.clone()),
                ..WalkOptions::default()
            };
            let w = walk(&[d.path().to_path_buf()], &opt).unwrap();
            (names(&w), pace.most_seen.load(Relaxed))
        };
        // On NTFS a folder's time as its parent lists it can trail a file just written into
        // it by a moment (one second, seen under load): walk until two walks agree.
        let mut want = run(Speed::Auto, true).0;
        for _ in 0..20 {
            let again = run(Speed::Auto, true).0;
            if again == want {
                break;
            }
            want = again;
        }
        assert_eq!(want.len(), 30 + 30 * 20 * 2);
        for (speed, busy) in [
            (Speed::Background, true),
            (Speed::Background, false),
            (Speed::Fast, true),
        ] {
            let (got, most) = run(speed, busy);
            assert_eq!(got, want, "{speed:?}, in use {busy}");
            if speed == Speed::Background && busy {
                assert!(most <= BUSY_LISTINGS, "{most} batches at once");
            }
        }
    }

    /// A walk started from a thread that runs at low priority (the engine's audit thread
    /// starts the reindex thread that walks again): its workers inherit that priority on
    /// Linux, and under `Fast` each must raise it before it lists, not take it for normal.
    #[cfg(target_os = "linux")]
    #[test]
    fn fast_workers_do_not_keep_an_inherited_low_priority() {
        use crate::pace::{Pace, Speed};
        let d = testkit::TempDir::new();
        for i in 0..8 {
            std::fs::create_dir_all(d.path().join(format!("f{i}/g"))).unwrap();
        }
        let root = crate::path::normalise(d.path()).unwrap();
        let rules = Rules::new(&[], &IndexSettings::default());
        let pace = Arc::new(Pace::new());
        pace.set(Speed::Fast);
        let opt = WalkOptions {
            threads: 4,
            pace: Some(pace),
            ..WalkOptions::default()
        };
        // ioprio_get of this thread: best effort, level 7 is what `lower_this_thread` sets.
        fn ioprio() -> libc::c_long {
            // SAFETY: a plain system call on this thread's own id; it takes no pointers.
            unsafe {
                libc::syscall(
                    libc::SYS_ioprio_get,
                    1 as libc::c_long,
                    libc::gettid() as libc::c_long,
                )
            }
        }
        let lowest = (2 << 13) | 7;
        let seen = Mutex::new(Vec::new());
        let hook = |_: &[ToWatch<'_>]| seen.lock().unwrap().push(ioprio());
        std::thread::scope(|s| {
            s.spawn(|| {
                crate::polite::lower_this_thread(false);
                assert_eq!(ioprio(), lowest, "lowered");
                walk_normalised(vec![root.clone()], &rules, &opt, Some(&hook), None);
            });
        });
        let seen = seen.into_inner().unwrap();
        assert!(!seen.is_empty());
        assert!(
            seen.iter().all(|&p| p != lowest),
            "Fast listed at the lowest I/O priority: {seen:?}"
        );
    }

    /// The speed changing back and forth while a walk runs finds the same entries, and the
    /// walk ends.
    #[test]
    fn a_speed_changed_mid_walk_finds_the_same() {
        use crate::pace::{Pace, Speed};
        let d = testkit::TempDir::new();
        for i in 0..20 {
            for j in 0..20 {
                std::fs::create_dir_all(d.path().join(format!("f{i}/g{j}"))).unwrap();
                std::fs::write(d.path().join(format!("f{i}/g{j}/x")), b"1").unwrap();
            }
        }
        let root = crate::path::normalise(d.path()).unwrap();
        let rules = Rules::new(&[], &IndexSettings::default());
        let busy = Arc::new(AtomicBool::new(true));
        let pace = Arc::new(Pace::fake(busy.clone()));
        let opt = WalkOptions {
            threads: 8,
            pace: Some(pace.clone()),
            ..WalkOptions::default()
        };
        let n = std::sync::atomic::AtomicUsize::new(0);
        let hook = |_: &[ToWatch<'_>]| {
            let k = n.fetch_add(1, Relaxed);
            pace.set(Speed::ALL[k % 3]);
            busy.store(k.is_multiple_of(2), Relaxed);
        };
        let plain = walk_normalised(
            vec![root.clone()],
            &rules,
            &WalkOptions::default(),
            None,
            None,
        );
        let w = walk_normalised(vec![root.clone()], &rules, &opt, Some(&hook), None);
        assert_eq!(w.entries(), plain.entries());
        assert!(n.load(Relaxed) > 3, "the speed changed while it ran");
    }

    /// A folder whose listing fails for another reason than permission (the share dropped
    /// mid-listing) is counted as cut short, and is not listed; the rest of the walk is.
    #[test]
    fn a_listing_that_fails_is_counted_as_cut_short() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::create_dir_all(root.join("b")).unwrap();
        std::fs::write(root.join("a/f"), b"1").unwrap();
        std::fs::write(root.join("b/g"), b"1").unwrap();
        let whole = walk_with(&root, Attributes::default());
        assert_eq!((whole.unreadable(), whole.cut_short()), (0, 0));

        let f = root.join("a/f");
        crate::net::FAULTS
            .lock()
            .unwrap()
            .push((f.clone(), io::ErrorKind::NotConnected));
        let cut = walk_with(&root, Attributes::default());
        crate::net::FAULTS.lock().unwrap().retain(|(p, _)| p != &f);
        assert_eq!((cut.unreadable(), cut.cut_short()), (1, 1));
        let folder = |name: &str| {
            let comps = components(&root.join(name));
            let f = (0..cut.folders.len()).find(|&f| cut.names_to(f) == comps);
            &cut.folders[f.unwrap()]
        };
        let a = folder("a");
        assert!(a.children.is_none());
        let b = folder("b");
        assert_eq!(b.children.as_ref().map(|r| r.len()), Some(1));
        assert!(cut.unreachable_roots().is_empty());
    }

    /// A folder that cannot be listed is recorded with why, and the rest of the walk goes on;
    /// on a local disk too it is tried again later, since an index built from the walk lacks
    /// what is inside it.
    #[test]
    fn a_folder_that_fails_is_recorded_and_the_walk_goes_on() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        for n in ["a", "b", "c"] {
            std::fs::create_dir_all(root.join(n)).unwrap();
            std::fs::write(root.join(n).join("f"), b"1").unwrap();
        }
        let failures = Arc::new(crate::failed::Failures::new());
        let opt = WalkOptions {
            failures: Some(failures.clone()),
            ..WalkOptions::default()
        };
        let whole = walk(std::slice::from_ref(&root), &opt).unwrap();
        assert!(failures.snapshot().is_empty());
        let f = root.join("b/f");
        crate::net::FAULTS
            .lock()
            .unwrap()
            .push((f.clone(), io::ErrorKind::InvalidData));
        let cut = walk(std::slice::from_ref(&root), &opt).unwrap();
        crate::net::FAULTS.lock().unwrap().retain(|(p, _)| p != &f);
        assert_eq!(cut.cut_short(), 1);
        assert_eq!(cut.entries(), whole.entries() - 1);
        let failed = failures.snapshot();
        assert_eq!(failed.total(), 1);
        let b = &failed.folders[0];
        assert_eq!(
            (b.path.as_path(), b.kind),
            (root.join("b").as_path(), FailureKind::ReadError)
        );
        assert!(!b.error.is_empty());
        assert!(b.next_try.is_some(), "tried again later");
        // The next walk of every root starts afresh, and lists it.
        walk(std::slice::from_ref(&root), &opt).unwrap();
        assert!(failures.snapshot().is_empty());
    }

    /// On a share, a listing that fails in a way that may pass (the connection dropped) is
    /// tried again within the walk: once it succeeds, the walk is the same as one that never
    /// failed, and nothing is recorded.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_share_listing_that_drops_for_a_moment_is_tried_again() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        for n in ["a", "b"] {
            std::fs::create_dir_all(root.join(n)).unwrap();
            std::fs::write(root.join(n).join("f"), b"1").unwrap();
        }
        let local = walk_with(&root, Attributes::default());
        let mut rules = Rules::new(&[], &IndexSettings::default());
        rules.net = Arc::new(crate::net::NetMounts::parse(&format!(
            "24 1 8:1 / / rw - ext4 /dev/sda1 rw\n30 24 0:40 / {} rw - cifs //nas/s rw\n",
            root.display()
        )));
        crate::net::MOUNTED.lock().unwrap().push(root.clone());
        let f = root.join("a/f");
        crate::net::FAULTS
            .lock()
            .unwrap()
            .push((f.clone(), io::ErrorKind::ConnectionReset));
        // The share comes back while the walk waits to try again.
        let back = {
            let f = f.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(30));
                crate::net::FAULTS.lock().unwrap().retain(|(p, _)| p != &f);
            })
        };
        let opt = WalkOptions {
            list_retries: vec![std::time::Duration::from_millis(400)],
            ..WalkOptions::default()
        };
        let w = walk_normalised(vec![root.clone()], &rules, &opt, None, None);
        back.join().unwrap();
        assert_eq!(w.cut_short(), 0);
        assert_eq!(w.entries(), local.entries());
        assert!(rules.learnt.failures.snapshot().is_empty());

        // One that stays down is recorded, to be tried again by the watcher.
        crate::net::FAULTS
            .lock()
            .unwrap()
            .push((f.clone(), io::ErrorKind::ConnectionReset));
        let opt = WalkOptions {
            list_retries: vec![std::time::Duration::ZERO; 2],
            ..WalkOptions::default()
        };
        let w = walk_normalised(vec![root.clone()], &rules, &opt, None, None);
        crate::net::FAULTS.lock().unwrap().retain(|(p, _)| p != &f);
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &root);
        assert_eq!(w.cut_short(), 1);
        let failed = rules.learnt.failures.snapshot();
        assert_eq!(failed.total(), 1);
        assert!(failed.folders[0].next_try.is_some());
    }

    /// The waits for a busy server: the walk's own, then doubling up to half a minute, six
    /// tries in all.
    #[test]
    fn a_busy_server_is_waited_on_longer_and_longer() {
        let s = |v: &[u64]| -> Vec<std::time::Duration> {
            v.iter()
                .map(|&s| std::time::Duration::from_secs(s))
                .collect()
        };
        let waits: Vec<_> = busy_waits(&s(&[1, 4])).collect();
        assert_eq!(waits, s(&[1, 4, 8, 16, 30, 30]));
        assert_eq!(busy_waits(&[]).count(), 0);
        let long: Vec<_> = busy_waits(&s(&[1; 8])).collect();
        assert_eq!(long, s(&[1; 8]));
    }

    /// A share whose server says it is too busy is listed again for longer than one that
    /// dropped: `BUSY_TRIES` more times, against once for each of `list_retries`. Either way a
    /// folder that never lists is given up.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_busy_share_is_waited_on_longer_than_a_dropped_one() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        for n in ["a", "b"] {
            std::fs::create_dir_all(root.join(n)).unwrap();
            std::fs::write(root.join(n).join("f"), b"1").unwrap();
        }
        let mut rules = Rules::new(&[], &IndexSettings::default());
        rules.net = Arc::new(crate::net::NetMounts::parse(&format!(
            "24 1 8:1 / / rw - ext4 /dev/sda1 rw\n30 24 0:40 / {} rw - cifs //nas/s rw\n",
            root.display()
        )));
        crate::net::MOUNTED.lock().unwrap().push(root.clone());
        let f = root.join("a/f");
        let opt = WalkOptions {
            list_retries: vec![std::time::Duration::from_millis(5); 2],
            ..WalkOptions::default()
        };
        let tries = |kind| {
            crate::net::FAULTS.lock().unwrap().push((f.clone(), kind));
            let w = walk_normalised(vec![root.clone()], &rules, &opt, None, None);
            crate::net::FAULTS.lock().unwrap().retain(|(p, _)| p != &f);
            assert_eq!(w.cut_short(), 1);
            let mut met = crate::net::FAULTED.lock().unwrap();
            met.extract_if(.., |p| p == &f).count()
        };
        assert_eq!(tries(io::ErrorKind::ResourceBusy), 1 + BUSY_TRIES);
        assert_eq!(tries(io::ErrorKind::ConnectionReset), 1 + 2);
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &root);
    }

    /// A walk of a share, whatever the listings in flight and however many workers it
    /// starts with, finds what a walk of the same tree on a local disk finds.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_share_walks_the_same_at_any_limit() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        for i in 0..40 {
            for j in 0..5 {
                let f = root.join(format!("a{i}/b{j}"));
                std::fs::create_dir_all(&f).unwrap();
                std::fs::write(f.join("x"), b"1").unwrap();
            }
        }
        let listing = |w: &Walked| {
            let mut v: Vec<_> = (0..w.folders.len())
                .filter_map(|f| {
                    let c = w.folders[f].children.as_ref()?;
                    Some((w.names_to(f).concat(), c.len()))
                })
                .collect();
            v.sort();
            (w.entries(), v)
        };
        let local = walk_with(&root, Attributes::default());
        let mut rules = Rules::new(&[], &IndexSettings::default());
        rules.net = Arc::new(crate::net::NetMounts::parse(&format!(
            "24 1 8:1 / / rw - ext4 /dev/sda1 rw\n30 24 0:40 / {} rw - cifs //nas/s rw\n",
            root.display()
        )));
        crate::net::MOUNTED.lock().unwrap().push(root.clone());
        for (threads, flight) in [
            (1, Flights::new(1, 1, 1)),
            (1, Flights::new(16, 16, 16)),
            (4, Flights::new(START, 1, 64)),
        ] {
            let flight = Arc::new(flight);
            let opt = WalkOptions {
                threads,
                flight: Some(flight.clone()),
                ..WalkOptions::default()
            };
            let w = walk_normalised(vec![root.clone()], &rules, &opt, None, None);
            assert_eq!(
                listing(&w),
                listing(&local),
                "{threads} threads, {flight:?}"
            );
        }
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &root);
    }

    /// How many listings a share still takes after a walk where `bad` folders of it fail with
    /// `kind`, from 64. No round of 64 ends on the folders that do list (there are fewer), so
    /// only the failures can change it.
    #[cfg(target_os = "linux")]
    fn limit_after_failures(bad: usize, kind: io::ErrorKind, retries: usize) -> usize {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        for i in 0..bad {
            let f = root.join(format!("bad{i}"));
            std::fs::create_dir(&f).unwrap();
            std::fs::write(f.join("x"), b"1").unwrap();
            crate::net::FAULTS.lock().unwrap().push((f.join("x"), kind));
        }
        for i in 0..20 {
            std::fs::create_dir(root.join(format!("good{i}"))).unwrap();
        }
        let mut rules = Rules::new(&[], &IndexSettings::default());
        rules.net = Arc::new(crate::net::NetMounts::parse(&format!(
            "24 1 8:1 / / rw - ext4 /dev/sda1 rw\n30 24 0:40 / {} rw - cifs //nas/s rw\n",
            root.display()
        )));
        crate::net::MOUNTED.lock().unwrap().push(root.clone());
        let flight = Arc::new(Flights::new(64, 1, 64));
        let opt = WalkOptions {
            flight: Some(flight.clone()),
            list_retries: vec![std::time::Duration::ZERO; retries],
            ..WalkOptions::default()
        };
        let w = walk_normalised(vec![root.clone()], &rules, &opt, None, None);
        crate::net::FAULTS
            .lock()
            .unwrap()
            .retain(|(p, _)| !p.starts_with(&root));
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &root);
        assert_eq!(w.unreadable(), bad as u64);
        flight.limit()
    }

    /// Folders that cannot be listed for a reason of their own (no permission, a name the
    /// system cannot open, a malformed answer) say nothing of the server's load: however many
    /// there are, as many listings stay in flight. Folders the share dropped halve them.
    #[cfg(target_os = "linux")]
    #[test]
    fn inaccessible_folders_do_not_slow_a_share_down() {
        for kind in [
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::InvalidFilename,
            io::ErrorKind::InvalidData,
            io::ErrorKind::Other,
        ] {
            assert_eq!(limit_after_failures(200, kind, 2), 64, "{kind:?}");
        }
        let dropped = limit_after_failures(200, io::ErrorKind::ConnectionReset, 0);
        assert!(dropped <= 32, "{dropped}");
    }

    /// A local root of 300 folders and a share of 200, whose server goes away as the walk
    /// reaches the share's folders and comes back after `away` (never, when `None`). Returns
    /// the walk, its failures, how many entries it had listed as the server came back, and
    /// what a walk of the same folders finds when nothing goes away.
    #[cfg(target_os = "linux")]
    fn walk_with_an_outage(
        away: Option<std::time::Duration>,
        outage_wait: std::time::Duration,
    ) -> (Walked, crate::failed::FailedFolders, u64, Walked) {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        let (local, nas) = (root.join("local"), root.join("nas"));
        for (r, n) in [(&local, 300), (&nas, 200)] {
            for i in 0..n {
                let f = r.join(format!("a{}/b{i}", i % 20));
                std::fs::create_dir_all(&f).unwrap();
                std::fs::write(f.join("x"), b"1").unwrap();
            }
        }
        let mut rules = Rules::new(&[], &IndexSettings::default());
        rules.net = Arc::new(crate::net::NetMounts::parse(&format!(
            "24 1 8:1 / / rw - ext4 /dev/sda1 rw\n30 24 0:40 / {} rw - cifs //nas/s rw\n",
            nas.display()
        )));
        crate::net::MOUNTED.lock().unwrap().push(nas.clone());
        let ms = std::time::Duration::from_millis;
        let progress = Arc::new(AtomicU64::new(0));
        let opt = WalkOptions {
            threads: 4,
            list_retries: vec![ms(50); 2],
            outage_wait,
            progress: Some(progress.clone()),
            ..WalkOptions::default()
        };
        let roots = vec![local.clone(), nas.clone()];
        let whole = walk_normalised(roots.clone(), &rules, &opt, None, None);
        progress.store(0, Relaxed);
        let began = std::sync::Once::new();
        let listed = Arc::new(AtomicU64::new(0));
        let hooked = std::sync::Mutex::new(Vec::new());
        let hook = |batch: &[ToWatch<'_>]| {
            let paths = batch.iter().map(|(p, _)| p.to_path_buf());
            hooked.lock().unwrap().extend(paths);
            if batch.iter().any(|(p, _)| p.starts_with(&nas) && *p != nas) {
                began.call_once(|| {
                    crate::net::DOWN.lock().unwrap().push(nas.clone());
                    let (nas, listed, progress) = (nas.clone(), listed.clone(), progress.clone());
                    if let Some(away) = away {
                        std::thread::spawn(move || {
                            std::thread::sleep(away);
                            listed.store(progress.load(Relaxed), Relaxed);
                            crate::net::DOWN.lock().unwrap().retain(|p| p != &nas);
                        });
                    }
                });
            }
        };
        let w = walk_normalised(roots, &rules, &opt, Some(&hook), None);
        crate::net::DOWN.lock().unwrap().retain(|p| p != &nas);
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &nas);
        let failed = rules.learnt.failures.snapshot();
        let mut hooked = hooked.into_inner().unwrap();
        let calls = hooked.len();
        hooked.sort();
        hooked.dedup();
        assert_eq!(calls, hooked.len(), "the hook has each folder once");
        if failed.is_empty() {
            // The roots, and 20 + 300 and 20 + 200 folders below them.
            assert_eq!(calls, 542, "and every folder that was listed");
        }
        (w, failed, listed.load(Relaxed), whole)
    }

    /// A NAS that goes away mid-walk and comes back costs the walk the time it was away: every
    /// folder is listed, none is recorded as failed, and the other root is walked meanwhile.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_walk_waits_for_a_share_that_went_away() {
        let ms = std::time::Duration::from_millis;
        let (w, failed, meanwhile, whole) = walk_with_an_outage(Some(ms(700)), ms(60_000));
        assert_eq!((w.entries(), w.cut_short()), (whole.entries(), 0));
        assert!(failed.is_empty(), "{failed:?}");
        // The local root's 20 + 300 folders and 300 files.
        assert!(meanwhile >= 620, "{meanwhile} listed while it was away");
    }

    /// A folder whose share is away when a walk of it begins is kept, and tried again later: it
    /// may be one inside a root, which nothing else walks again.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_tree_whose_share_is_away_is_tried_again() {
        let d = testkit::TempDir::new();
        let nas = crate::path::normalise(d.path()).unwrap();
        let sub = nas.join("sub");
        std::fs::create_dir(&sub).unwrap();
        let mut rules = Rules::new(&[], &IndexSettings::default());
        rules.net = Arc::new(crate::net::NetMounts::parse(&format!(
            "24 1 8:1 / / rw - ext4 /dev/sda1 rw\n30 24 0:40 / {} rw - cifs //nas/s rw\n",
            nas.display()
        )));
        crate::net::DOWN.lock().unwrap().push(nas.clone());
        let w = walk_normalised(
            vec![sub.clone()],
            &rules,
            &WalkOptions::default(),
            None,
            None,
        );
        crate::net::DOWN.lock().unwrap().retain(|p| p != &nas);
        assert_eq!(w.unreachable_roots(), std::slice::from_ref(&sub));
        let later = Instant::now() + std::time::Duration::from_secs(31);
        assert_eq!(rules.learnt.failures.due(later, 9), [sub]);
    }

    /// One that stays away is given up after `outage_wait`: the walk ends with the other root
    /// whole, and every folder it did not list is recorded, to be walked later.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_walk_gives_up_on_a_share_that_stays_away() {
        let ms = std::time::Duration::from_millis;
        let began = Instant::now();
        let (w, failed, _, whole) = walk_with_an_outage(None, ms(300));
        assert!(began.elapsed() < ms(10_000), "{:?}", began.elapsed());
        assert!(w.entries() < whole.entries() && w.entries() >= 620);
        assert!(w.cut_short() > 0);
        assert_eq!(failed.total(), w.cut_short());
        assert!(failed.folders.iter().all(|f| f.next_try.is_some()));
    }

    /// A walk that waits for a share ends at once when it is cancelled.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_that_waits_does_not_hold_up_a_cancel() {
        let d = testkit::TempDir::new();
        let root = crate::path::normalise(d.path()).unwrap();
        std::fs::create_dir(root.join("a")).unwrap();
        std::fs::write(root.join("a/f"), b"1").unwrap();
        let mut rules = Rules::new(&[], &IndexSettings::default());
        rules.net = Arc::new(crate::net::NetMounts::parse(&format!(
            "24 1 8:1 / / rw - ext4 /dev/sda1 rw\n30 24 0:40 / {} rw - cifs //nas/s rw\n",
            root.display()
        )));
        crate::net::MOUNTED.lock().unwrap().push(root.clone());
        let f = root.join("a/f");
        let fault = (f.clone(), io::ErrorKind::TimedOut);
        crate::net::FAULTS.lock().unwrap().push(fault);
        let cancel = Arc::new(AtomicBool::new(false));
        let opt = WalkOptions {
            list_retries: vec![std::time::Duration::from_secs(60)],
            cancel: Some(cancel.clone()),
            ..WalkOptions::default()
        };
        let began = Instant::now();
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(200));
                cancel.store(true, Relaxed);
            });
            walk_normalised(vec![root.clone()], &rules, &opt, None, None);
        });
        crate::net::FAULTS.lock().unwrap().retain(|(p, _)| p != &f);
        crate::net::MOUNTED.lock().unwrap().retain(|p| p != &root);
        let took = began.elapsed();
        assert!(took < std::time::Duration::from_secs(5), "{took:?}");
    }

    /// A folder that fails again when it is tried again counts once against its server, not
    /// once a try: here 40 folders of three tries each are fewer than a round.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_folder_that_keeps_failing_counts_once() {
        let limit = limit_after_failures(40, io::ErrorKind::ConnectionReset, 2);
        assert_eq!(limit, 64);
    }
}
