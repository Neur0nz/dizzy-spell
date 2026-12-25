//! Work spread over threads, and the memory accounting helpers every layer shares. Kept below
//! the base so that the name index's builders (dictionary, compression, signatures) can use them
//! without depending on the base.

/// Heap bytes a vector has allocated and no element fills.
pub fn spare<T>(v: &Vec<T>) -> usize {
    (v.capacity() - v.len()) * std::mem::size_of::<T>()
}

/// Runs every job and returns their results in job order. The first job runs on the calling
/// thread and each other job on a scoped thread of its own; a job whose thread the OS refuses
/// to start (a thread, process or memory limit) runs on the calling thread instead, after the
/// first. A job that panics panics the caller once every job has finished.
pub fn run_all<T: Send, F: FnOnce() -> T + Send>(jobs: impl IntoIterator<Item = F>) -> Vec<T> {
    use std::sync::Mutex;
    let mut jobs = jobs.into_iter();
    let Some(head) = jobs.next() else {
        return Vec::new();
    };
    // A job stays in its slot when its thread does not start: `spawn_scoped` drops the closure
    // it was given, which holds only a reference to the slot.
    let rest: Vec<Mutex<Option<F>>> = jobs.map(|j| Mutex::new(Some(j))).collect();
    let take = |slot: &Mutex<Option<F>>| {
        let job = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        job.expect("each job runs once")
    };
    #[cfg(any(test, feature = "test-support"))]
    let watch = panic_watch::current();
    std::thread::scope(|sc| {
        let started: Vec<_> = rest
            .iter()
            .map(|slot| {
                #[cfg(any(test, feature = "test-support"))]
                let watch = watch.clone();
                std::thread::Builder::new()
                    .spawn_scoped(sc, move || {
                        #[cfg(any(test, feature = "test-support"))]
                        panic_watch::set(watch);
                        take(slot)()
                    })
                    .ok()
            })
            .collect();
        let mut out = Vec::with_capacity(rest.len() + 1);
        out.push(head());
        for (slot, thread) in rest.iter().zip(started) {
            out.push(match thread {
                Some(t) => t.join().unwrap_or_else(|p| std::panic::resume_unwind(p)),
                None => take(slot)(),
            });
        }
        out
    })
}

/// In tests, the counter a panic on this thread adds to: the one a test set to watch for
/// panics that the store catches (`store::tests::without_panics`), handed on to the threads
/// that `run_all` and the store's lanes start, so that a panic on one of them counts too.
#[cfg(any(test, feature = "test-support"))]
pub mod panic_watch {
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    pub(crate) type Watch = Option<Arc<AtomicUsize>>;

    thread_local! {
        static WATCH: RefCell<Watch> = const { RefCell::new(None) };
    }

    pub fn current() -> Watch {
        WATCH.with(|w| w.borrow().clone())
    }

    /// Watch this thread with `w`; returns the watch it had.
    pub fn set(w: Watch) -> Watch {
        WATCH.with(|c| c.replace(w))
    }

    /// Count a panic on this thread, if it is watched. Called from the panic hook.
    #[cfg_attr(loom, allow(dead_code))] // the store's tests, which loom builds leave out
    pub fn note() {
        if let Some(w) = current() {
            w.fetch_add(1, Ordering::Relaxed);
        }
    }
}
