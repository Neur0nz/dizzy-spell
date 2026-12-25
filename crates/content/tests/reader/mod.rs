//! What the window installs as the engine's text source, over a session and maybe an index
//! (crates/ui/src/inside.rs), for the tests and the bench.

use std::path::Path;
use std::sync::Arc;

use content::index::{Answer, Id, Index, Told, Words};
use content::pool::{self, SHARE_AT_ONCE};
use content::session::{Asked, Learned, Session};
use engine::{Recall, Recalled, Row, Shares, TextSource, Unread};

pub struct Reader {
    pub session: Session,
    pub index: Option<Arc<Index>>,
    pub shares: Shares,
    /// Every file counts as one on a network share.
    pub all_shared: bool,
}

struct Recalls(Answer);

impl Recall for Recalls {
    fn of(&self, id: u64) -> Recalled {
        match self.0.of(Id(id)) {
            Told::Unknown => Recalled::Unknown,
            Told::Lacks => Recalled::Lacks,
            Told::Holds => Recalled::Holds,
            Told::Unread => Recalled::Unread,
            Told::Scanned => Recalled::Scanned,
        }
    }
}

impl Reader {
    /// Have the index keep the words of `rows`' files, on as many threads as a search reads
    /// with. How many it now has.
    pub fn learn(&self, rows: &[Row]) -> usize {
        let index = self.index.as_deref().expect("an index");
        let next = std::sync::atomic::AtomicUsize::new(0);
        let learn = || {
            let mut words = Words::default();
            let mut known = 0;
            let relaxed = std::sync::atomic::Ordering::Relaxed;
            while let Some(r) = rows.get(next.fetch_add(1, relaxed)) {
                let server = self.server(&r.path);
                let file = Asked {
                    path: &r.path,
                    size: r.size,
                    modified: r.modified,
                    server: server.as_deref(),
                };
                let learned = self.session.learn(index, file, &mut words, &|| false);
                known += usize::from(learned.expect("the index is written") == Learned::Kept);
            }
            known
        };
        let known = std::thread::scope(|s| {
            let threads: Vec<_> = (0..self.parallel()).map(|_| s.spawn(learn)).collect();
            threads.into_iter().map(|t| t.join().unwrap()).sum()
        });
        index.flush().expect("the index is written");
        known
    }

    fn server(&self, path: &Path) -> Option<String> {
        self.on_share(path).then(|| self.shares.server_of(path))
    }
}

impl TextSource for Reader {
    fn extensions(&self) -> &[&[u8]] {
        content::extensions()
    }

    fn on_share(&self, path: &Path) -> bool {
        self.all_shared || self.shares.holds(path)
    }

    fn text(
        &self,
        path: &Path,
        size: u64,
        modified: i64,
        stop: &dyn Fn() -> bool,
        take: &mut dyn FnMut(&str) -> bool,
    ) -> Result<(), Unread> {
        let server = self.server(path);
        let file = Asked {
            path,
            size,
            modified,
            server: server.as_deref(),
        };
        self.session
            .read(file, stop, take)
            .map_err(|why| match why {
                pool::Unread::Refused(_) => Unread::Refused,
                pool::Unread::Unavailable(_) => Unread::Unavailable,
                _ => Unread::Failed,
            })
    }

    fn recall(
        &self,
        words: &[String],
        stop: &(dyn Fn() -> bool + Sync),
    ) -> Option<Box<dyn Recall>> {
        let answer = self.index.as_ref()?.find(words, self.parallel(), stop)?;
        Some(Box::new(Recalls(answer)))
    }

    fn recall_id(&self, path: &Path, size: u64, modified: i64) -> u64 {
        Id::of(path, size, modified).0
    }

    fn rest(&self) {
        self.session.rest();
    }

    fn parallel(&self) -> usize {
        self.session.readers()
    }

    fn share_parallel(&self) -> usize {
        SHARE_AT_ONCE
    }
}
