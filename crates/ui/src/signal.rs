//! The newest value of something that changes outside the window, told to it from any thread.
//!
//! What comes while the window is busy is one value, the newest: a height, a step of a
//! gesture, "there are new icons". Where every value counts, a queue is the thing instead
//! (`system::ask`).

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use iced::futures::channel::mpsc;
use iced::futures::{stream, Stream, StreamExt};

pub struct Signal<T>(Mutex<State<T>>);

struct State<T> {
    /// Whoever listens; a new listener takes an old one's place.
    listener: Option<mpsc::UnboundedSender<T>>,
    /// The last value sent, for one that listens later, where that is wanted.
    last: Option<T>,
    keep: bool,
}

impl<T: Copy + Send + 'static> Signal<T> {
    /// What is sent while nobody listens is lost.
    pub const fn new() -> Signal<T> {
        Signal::with(false)
    }

    /// Whoever starts to listen hears the last value sent first.
    pub const fn keeping_the_last() -> Signal<T> {
        Signal::with(true)
    }

    const fn with(keep: bool) -> Signal<T> {
        Signal(Mutex::new(State {
            listener: None,
            last: None,
            keep,
        }))
    }

    pub fn send(&self, value: T) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if state.keep {
            state.last = Some(value);
        }
        if let Some(listener) = &state.listener {
            let _ = listener.unbounded_send(value);
        }
    }

    /// Each value from now on, or the newest of those that came within `gather` of the
    /// first or while the last one was dealt with.
    pub fn newest(&self, gather: Duration) -> impl Stream<Item = T> + 'static {
        let (tx, rx) = mpsc::unbounded();
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(last) = state.last {
            let _ = tx.unbounded_send(last);
        }
        state.listener = Some(tx);
        stream::unfold(rx, move |mut rx| async move {
            let mut value = rx.next().await?;
            if !gather.is_zero() {
                tokio::time::sleep(gather).await;
            }
            while let Ok(next) = rx.try_recv() {
                value = next;
            }
            Some((value, rx))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iced::futures::executor::block_on;
    use iced::futures::FutureExt;

    #[test]
    fn values_that_came_while_the_window_was_busy_are_one() {
        let signal = Signal::new();
        signal.send(1);
        let mut heard = Box::pin(signal.newest(Duration::ZERO));
        assert_eq!(heard.next().now_or_never(), None, "nobody listened to 1");
        signal.send(2);
        signal.send(3);
        assert_eq!(block_on(heard.next()), Some(3));
        assert_eq!(heard.next().now_or_never(), None);
        signal.send(4);
        assert_eq!(block_on(heard.next()), Some(4));
    }

    #[test]
    fn a_late_listener_hears_the_last_value_where_it_is_kept() {
        let signal = Signal::keeping_the_last();
        signal.send(1);
        signal.send(2);
        for _ in 0..2 {
            let mut heard = Box::pin(signal.newest(Duration::ZERO));
            assert_eq!(block_on(heard.next()), Some(2));
        }
    }
}
