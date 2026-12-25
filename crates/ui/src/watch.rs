//! The index's changes as window messages.

use crate::*;
use std::sync::atomic::AtomicU64;

/// The least time between two `EngineChanged` while the index is built.
const INDEXING_CHANGES: Duration = Duration::from_millis(250);
/// The least time between two `EngineChanged` once it is ready.
const SETTLED_CHANGES: Duration = Duration::from_secs(1);
/// The same while no window shows: only the hidden summon window hears of it then, to search
/// again as it shows.
const HIDDEN_CHANGES: Duration = Duration::from_secs(5);
/// The longest time between two, however long a window takes to search again.
const SLOWEST_CHANGES: Duration = Duration::from_secs(15);
/// Searching again after changes takes at most one part in this many of the time.
const RERUN_SHARE: u32 = 20;

/// The least milliseconds between two `EngineChanged` once the index is ready.
static SETTLED: AtomicU64 = AtomicU64::new(SETTLED_CHANGES.as_millis() as u64);

/// Say whether any window shows, and how long the slowest took to search again after the last
/// change: with a large index or a costly query, changes that never end would otherwise keep a
/// window searching.
pub(crate) fn pace(shown: bool, rerun: Duration) {
    SETTLED.store(settled(shown, rerun).as_millis() as u64, Ordering::Relaxed);
}

fn settled(shown: bool, rerun: Duration) -> Duration {
    match shown {
        true => (rerun * RERUN_SHARE).clamp(SETTLED_CHANGES, SLOWEST_CHANGES),
        false => HIDDEN_CHANGES,
    }
}

/// The least time between two `EngineChanged` while the engine says `status`.
fn pause(status: &Status) -> Duration {
    match status {
        Status::Ready { .. } => Duration::from_millis(SETTLED.load(Ordering::Relaxed)),
        _ => INDEXING_CHANGES,
    }
}

/// The engine, and its `generation()` from before the first window asked it anything. The stream
/// starts only after that window's first view was made: counted from then, an index that opens
/// in between would show with the next change, whenever that is.
pub(crate) struct Watch(pub(crate) Engine, pub(crate) u64);

impl std::hash::Hash for Watch {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        "engine-changes".hash(state);
    }
}

/// Engine changes as a stream, waiting on a background thread.
pub(crate) fn watch(w: &Watch) -> impl iced::futures::Stream<Item = Message> {
    let (engine, seen) = (w.0.clone(), w.1);
    iced::stream::channel(
        4,
        async move |mut out: iced::futures::channel::mpsc::Sender<Message>| {
            use iced::futures::SinkExt;
            let mut seen = seen;
            loop {
                let e = engine.clone();
                // A change ends the wait, and so does shutting down; the time only bounds it.
                let g = tokio::task::spawn_blocking(move || {
                    e.wait_change(seen, Duration::from_secs(600))
                })
                .await
                .unwrap_or(seen);
                if g != seen {
                    seen = g;
                    if out.send(Message::EngineChanged).await.is_err() {
                        return;
                    }
                    // Shut down: nothing changes any more, and a thread waiting for it would
                    // only hold up quitting.
                    if engine.is_shut_down() {
                        return;
                    }
                    // At most a few re-runs a second while indexing, and one a second once
                    // it is done: a file written all the time would otherwise keep the window
                    // drawing (its list, top hits and counts each time). A longer pause looks
                    // each second whether it still holds, so that a window soon says that the
                    // index is catching up again. It only gets shorter: an index that was
                    // ready within the pause while it was built is told of as that one ends.
                    let began = Instant::now();
                    let mut pause_for = pause(&engine.status());
                    loop {
                        pause_for = pause_for.min(pause(&engine.status()));
                        let left = pause_for.saturating_sub(began.elapsed());
                        if left.is_zero() {
                            break;
                        }
                        tokio::time::sleep(left.min(SETTLED_CHANGES)).await;
                    }
                }
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use engine::Progress;

    #[test]
    fn changes_come_further_apart_the_longer_a_search_takes() {
        let ms = Duration::from_millis;
        assert_eq!(settled(true, ms(0)), SETTLED_CHANGES);
        assert_eq!(settled(true, ms(20)), SETTLED_CHANGES);
        assert_eq!(settled(true, ms(300)), ms(6000));
        assert_eq!(settled(true, ms(60_000)), SLOWEST_CHANGES);
        assert_eq!(settled(false, ms(0)), HIDDEN_CHANGES);
    }

    /// However far apart changes come, a window hears soon that the index is catching up.
    #[test]
    fn a_new_status_does_not_wait_for_the_next_change() {
        use iced::futures::StreamExt;
        pace(true, SLOWEST_CHANGES);
        let engine = Engine::new(Vec::new());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let mut heard = Box::pin(watch(&Watch(engine.clone(), engine.generation())));
        let ready = |entries| Status::Ready {
            entries,
            unsaved: None,
        };
        engine.set_status(ready(1));
        assert!(rt.block_on(heard.next()).is_some());
        engine.set_status(ready(2));
        let soon = Duration::from_millis(100);
        let next = rt.block_on(async { tokio::time::timeout(soon, heard.next()).await });
        assert!(next.is_err(), "the next change waits");
        let began = Instant::now();
        engine.set_status(Status::CatchingUp(Progress::listing(1, None)));
        assert!(rt.block_on(heard.next()).is_some());
        assert!(began.elapsed() < SLOWEST_CHANGES / 2);
        pace(true, Duration::ZERO);
        engine.shutdown();
    }

    /// An index ready soon after it was opened, as at most starts, is not said to be catching up
    /// for a second.
    #[test]
    fn an_index_is_soon_said_to_be_ready() {
        use iced::futures::StreamExt;
        let engine = Engine::new(Vec::new());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let mut heard = Box::pin(watch(&Watch(engine.clone(), engine.generation())));
        engine.set_status(Status::CatchingUp(Progress::listing(1, None)));
        assert!(rt.block_on(heard.next()).is_some());
        let began = Instant::now();
        let ready = async {
            // Within the pause that began with what was heard.
            tokio::time::sleep(INDEXING_CHANGES / 5).await;
            engine.set_status(Status::Ready {
                entries: 1,
                unsaved: None,
            });
        };
        let (_, next) = rt.block_on(async { iced::futures::join!(ready, heard.next()) });
        assert!(next.is_some());
        let took = began.elapsed();
        assert!(took >= INDEXING_CHANGES / 2, "{took:?}");
        assert!(took < SETTLED_CHANGES * 3 / 4, "{took:?}");
        engine.shutdown();
    }

    /// What changed before the stream started is told at once, and what did not is not.
    #[test]
    fn a_change_before_the_stream_starts_is_told() {
        use iced::futures::StreamExt;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        let engine = Engine::new(Vec::new());
        let first = engine.generation();
        engine.set_status(Status::CatchingUp(Progress::listing(1, None)));
        let told = |seen, limit| {
            let mut changes = Box::pin(watch(&Watch(engine.clone(), seen)));
            let next = async { tokio::time::timeout(limit, changes.next()).await };
            matches!(rt.block_on(next), Ok(Some(Message::EngineChanged)))
        };
        assert!(told(first, Duration::from_secs(20)));
        let now = engine.generation();
        assert!(!told(now, Duration::from_millis(50)));
        // Lets the thread that waits for a change go.
        engine.shutdown();
    }
}
