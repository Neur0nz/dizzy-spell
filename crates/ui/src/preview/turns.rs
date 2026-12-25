//! Whose turn it is to read a preview, or a photo for a row (`thumbs`).
//!
//! A read is a blocking call on a thread of tokio's one pool, which every search takes its
//! threads from too, and nothing can stop it once it waits for a disk. Holding Down through a
//! folder on a share that went away started a read for each file passed, and none came back:
//! within seconds search itself had no thread left. So:
//!
//! - A few reads run at a time (`at_once`). A read waits for its turn without a thread, and by the time
//!   it comes a selection that was passed over is stale and gives it up: of a run through a
//!   folder only the first few files and the one stopped at are read.
//! - A read that takes longer than `overdue` gives its turn back and goes on without one, so a
//!   few files that never answer hold up the previews of others for a moment, not for good.
//! - It keeps its thread, and of those there are no more than `threads`. Past that the reads
//!   wait, with nothing shown but the file's facts, until one that hangs comes back.

use std::time::Duration;

use tokio::sync::{Semaphore, SemaphorePermit};

pub(crate) struct Turns {
    turns: Semaphore,
    threads: Semaphore,
    overdue: Duration,
}

/// Leave to read one file.
pub(crate) struct Turn {
    turn: SemaphorePermit<'static>,
    thread: SemaphorePermit<'static>,
    overdue: Duration,
}

impl Turns {
    pub(crate) const fn new(at_once: usize, threads: usize, overdue: Duration) -> Turns {
        Turns {
            turns: Semaphore::const_new(at_once),
            threads: Semaphore::const_new(threads),
            overdue,
        }
    }

    /// The next turn, once there is one.
    pub(crate) async fn next(&'static self) -> Option<Turn> {
        Some(Turn {
            turn: self.turns.acquire().await.ok()?,
            thread: self.threads.acquire().await.ok()?,
            overdue: self.overdue,
        })
    }

    /// What `read` gives on a thread of its own, once it is its turn; nothing if it is `stale`
    /// by then.
    pub(super) async fn take<T: Send + 'static>(
        &'static self,
        stale: impl Fn() -> bool,
        read: impl FnOnce() -> Option<T> + Send + 'static,
    ) -> Option<T> {
        let turn = self.next().await?;
        if stale() {
            return None;
        }
        turn.read(read).await
    }
}

impl Turn {
    /// What `read` gives on a thread of its own.
    pub(crate) async fn read<T: Send + 'static>(
        self,
        read: impl FnOnce() -> Option<T> + Send + 'static,
    ) -> Option<T> {
        let Turn {
            turn,
            thread,
            overdue,
        } = self;
        let mut read = tokio::task::spawn_blocking(move || {
            // Until the read is over, whoever still waits for it.
            let _thread = thread;
            read()
        });
        if let Ok(done) = tokio::time::timeout(overdue, &mut read).await {
            return done.ok()?;
        }
        drop(turn);
        read.await.ok()?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
    use std::sync::{mpsc, Arc};
    use tokio::task::JoinHandle;

    const AT_ONCE: usize = 4;
    const THREADS: usize = 16;
    /// Longer than the tests take, for those in which no read is overdue.
    const NEVER: Duration = Duration::from_secs(3600);

    /// A share that went away: a read of a file on it starts, and is over once it is back.
    #[derive(Clone, Default)]
    struct Share {
        started: Arc<AtomicUsize>,
        passed: Arc<AtomicBool>,
        hung: Arc<std::sync::Mutex<Vec<mpsc::Sender<()>>>>,
    }

    impl Share {
        /// The selection comes by a file on it.
        fn read(&self, turns: &'static Turns) -> JoinHandle<Option<()>> {
            let (s, passed) = (self.clone(), self.passed.clone());
            tokio::spawn(turns.take(
                move || passed.load(SeqCst),
                move || {
                    let (back, wait) = mpsc::channel();
                    s.hung.lock().unwrap().push(back);
                    s.started.fetch_add(1, SeqCst);
                    let _ = wait.recv();
                    Some(())
                },
            ))
        }

        /// Wait until `n` reads of it started.
        async fn started(&self, n: usize) {
            while self.started.load(SeqCst) < n {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
    }

    fn run<F: std::future::Future<Output = ()>>(overdue: Duration, f: fn(&'static Turns) -> F) {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        rt.block_on(f(Box::leak(Box::new(Turns::new(
            AT_ONCE, THREADS, overdue,
        )))));
        rt.shutdown_background();
    }

    #[test]
    fn files_passed_over_are_not_read() {
        run(NEVER, |turns| async move {
            let share = Share::default();
            let first: Vec<_> = (0..AT_ONCE).map(|_| share.read(turns)).collect();
            share.started(AT_ONCE).await;
            // Down is held through a hundred more; then it stops at one.
            let passed: Vec<_> = (0..100).map(|_| share.read(turns)).collect();
            let last = tokio::spawn(turns.take(|| false, || Some("read")));
            tokio::task::yield_now().await;
            assert!(!last.is_finished());
            share.passed.store(true, SeqCst);
            share.hung.lock().unwrap().clear();
            assert_eq!(last.await.unwrap(), Some("read"));
            for p in passed {
                assert_eq!(p.await.unwrap(), None);
            }
            for f in first {
                assert_eq!(f.await.unwrap(), Some(()));
            }
            assert_eq!(share.started.load(SeqCst), AT_ONCE);
        });
    }

    #[test]
    fn files_that_never_answer_do_not_hold_up_others() {
        run(Duration::from_millis(5), |turns| async move {
            let share = Share::default();
            for _ in 0..THREADS - 1 {
                share.read(turns);
            }
            share.started(THREADS - 1).await;
            assert_eq!(turns.take(|| false, || Some("read")).await, Some("read"));
            // The last thread previews may take: the next file waits for one to come back.
            share.read(turns);
            share.started(THREADS).await;
            let waits = tokio::spawn(turns.take(|| false, || Some("read")));
            tokio::time::sleep(Duration::from_millis(30)).await;
            assert!(!waits.is_finished());
            share.hung.lock().unwrap().pop();
            assert_eq!(waits.await.unwrap(), Some("read"));
        });
    }

    #[test]
    fn a_read_that_panics_gives_its_turn_back() {
        run(NEVER, |turns| async move {
            for _ in 0..2 * THREADS {
                assert_eq!(
                    turns
                        .take(|| false, || -> Option<()> { panic!("a decoder's") })
                        .await,
                    None
                );
            }
        });
    }
}
