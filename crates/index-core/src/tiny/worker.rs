//! A thread the tiny writer hands work to while it goes on.

use std::io;
use std::sync::mpsc::{sync_channel, SyncSender};
use std::thread::JoinHandle;

/// A thread that does the work sent to it one piece after another, in the order sent, on a
/// state it hands back at the end: the same as if the sender had done it in line.
pub(crate) struct Worker<T, S> {
    tx: Option<SyncSender<T>>,
    join: Option<JoinHandle<io::Result<S>>>,
}

impl<T: Send + 'static, S: Send + 'static> Worker<T, S> {
    /// At most `queue` pieces of work wait; with 0, a piece is taken when the one before is
    /// done.
    pub(crate) fn spawn(
        name: &str,
        queue: usize,
        mut state: S,
        mut work: impl FnMut(&mut S, T) -> io::Result<()> + Send + 'static,
    ) -> io::Result<Worker<T, S>> {
        let (tx, rx) = sync_channel::<T>(queue);
        let join = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                for t in rx {
                    work(&mut state, t)?;
                }
                Ok(state)
            })?;
        Ok(Worker {
            tx: Some(tx),
            join: Some(join),
        })
    }

    pub(crate) fn send(&mut self, t: T) -> io::Result<()> {
        let tx = self.tx.as_ref().expect("open until finished");
        if tx.send(t).is_err() {
            // The thread stopped on an error: that error is the one to report.
            return self.finish().map(|_| ());
        }
        Ok(())
    }

    /// The state, once everything sent is done.
    pub(crate) fn finish(&mut self) -> io::Result<S> {
        self.tx = None;
        match self.join.take().expect("finished once").join() {
            Ok(r) => r,
            Err(p) => std::panic::resume_unwind(p),
        }
    }
}

impl<T, S> Drop for Worker<T, S> {
    fn drop(&mut self) {
        // Left on an error elsewhere: let the thread end before the files of its state go.
        self.tx = None;
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}
