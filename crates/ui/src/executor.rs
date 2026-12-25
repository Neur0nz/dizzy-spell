//! What runs the window's background work: iced's own tokio runtime, but one that does not
//! hold up quitting.
//!
//! Dropping a tokio runtime waits, without limit, for every blocking call it started to return.
//! iced drops its runtime when the program quits, so the program stayed up until the slowest
//! of them was done: a wait for the next change of the index (up to 5 seconds), a preview
//! being decoded, a look at a file on a share that does not answer, a folder dialog left open.
//! Here they are left behind, and end with the process. What must not be cut short is waited
//! for before that (`Shell::quit`): the engine's save, and changes on disk (`finishing`).

use iced::futures::io;
use std::future::Future;

type Tokio = iced::executor::Default;

/// The runtime; `None` only while it is dropped.
pub struct Executor(Option<Tokio>);

impl Executor {
    fn tokio(&self) -> &Tokio {
        self.0.as_ref().expect("held until dropped")
    }
}

impl iced::Executor for Executor {
    fn new() -> Result<Self, io::Error> {
        <Tokio as iced::Executor>::new().map(|t| Executor(Some(t)))
    }

    fn spawn(&self, future: impl Future<Output = ()> + Send + 'static) {
        iced::Executor::spawn(self.tokio(), future);
    }

    fn enter<R>(&self, f: impl FnOnce() -> R) -> R {
        iced::Executor::enter(self.tokio(), f)
    }

    fn block_on<T>(&self, future: impl Future<Output = T>) -> T {
        iced::Executor::block_on(self.tokio(), future)
    }
}

impl Drop for Executor {
    fn drop(&mut self) {
        if let Some(t) = self.0.take() {
            t.shutdown_background();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    /// The regression: quitting took until a blocking wait was over.
    #[test]
    fn dropping_it_does_not_wait_for_a_blocking_call() {
        let ex = <Executor as iced::Executor>::new().unwrap();
        let (started, running) = mpsc::channel();
        let (release, held) = mpsc::channel::<()>();
        iced::Executor::spawn(&ex, async move {
            let _ = tokio::task::spawn_blocking(move || {
                started.send(()).unwrap();
                let _ = held.recv_timeout(Duration::from_secs(30));
            })
            .await;
        });
        running.recv().unwrap();
        let began = Instant::now();
        drop(ex);
        assert!(began.elapsed() < Duration::from_secs(10));
        drop(release);
    }
}
