//! Where the system keeps its own record of what changed, as the watcher uses it: the change
//! journal of an NTFS volume (`journal`) on Windows, MediaStore's generations (`media`) on
//! Android. Either one answers the same three questions, so the watcher and catch-up know
//! nothing of which it is:
//!
//! - where the record stands now (`sample`), saved with the index as its mark
//!   (`Writer::set_mark`) once every change before it has reached the index;
//! - what to list again, walk, or walk whole to bring an index saved with a mark up to date
//!   (`plan`): at the next start, and after the watcher lost events (an inotify overflow, as
//!   after the system froze the app);
//! - on Android, when the record moved on (`observe`), so that folders without a watch of
//!   their own are looked at only then, rather than polled on a timer.

use crate::journal::{JournalNow, Plan};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

/// Called when the system's record may have moved on; must return at once. The source may
/// keep only a weak reference: whoever asked keeps it alive.
pub(crate) type Wake = Arc<dyn Fn() + Send + Sync>;

/// A record of changes the system keeps, for the watcher's roots under one settings key.
pub(crate) trait Changes: Send + Sync {
    /// Where the record stands, as a mark, with when it stood there: every change made
    /// before that moment is in the record before the mark. Usually now; a source whose
    /// position is costly to take whole may give an earlier one it still holds (a mark from
    /// earlier only makes catch-up read more). `None` when no root has a record.
    fn sample(&self) -> Option<(Instant, Vec<u8>)>;

    /// What to do to bring an index saved with `saved` (a mark from `sample`) up to date.
    fn plan(&self, saved: Option<&[u8]>) -> Plan;

    /// `plan`, for after the watcher lost events: nothing the source holds from before may
    /// stand in for asking the system now.
    fn plan_fresh(&self, saved: Option<&[u8]>) -> Plan {
        self.plan(saved)
    }

    /// `mark` without the roots in `drop` (roots still waiting to be walked): `None` when no
    /// root is left, or `mark` is not one of this source's.
    fn without(&self, mark: &[u8], drop: &[PathBuf]) -> Option<Vec<u8>>;

    /// The same source for other roots or settings, keeping what it learnt that still holds.
    fn renew(&self, settings: u64, roots: &[PathBuf]) -> Box<dyn Changes>;

    /// `sample`, taken whole now: for after the watches were set up anew.
    fn sample_now(&self) -> Option<(Instant, Vec<u8>)> {
        self.sample()
    }

    /// Every folder under the roots that the record knows of, for a watcher that watches one
    /// folder at a time (inotify) to watch after a catch-up that walked nothing: `None` where
    /// the record cannot say (the watcher then needs no list: Windows watches whole trees).
    fn folders(&self) -> Option<Vec<PathBuf>> {
        None
    }

    /// How fast each record fills (the NTFS journal); empty where that means nothing.
    fn fill(&self) -> Vec<JournalNow> {
        Vec::new()
    }

    /// Ask to be woken whenever the record may have moved on. False when the source cannot
    /// tell (the watcher then polls as before).
    fn observe(&self, _wake: Wake) -> bool {
        false
    }

    /// Folders named by changes since the last call (the first call starts counting), for
    /// the watcher's live use after `observe` woke it. Only what the record says cheaply:
    /// files changed in place, which a folder's modified time does not show. `None` when it
    /// could not tell (a query failed, too much changed): every folder may have changed, and
    /// the caller looks at all it does not watch; counting goes on from now either way.
    fn since_last(&self) -> Option<Vec<PathBuf>> {
        Some(Vec::new())
    }
}

impl Changes for crate::journal::Journal {
    fn sample(&self) -> Option<(Instant, Vec<u8>)> {
        let now = Instant::now();
        crate::journal::Journal::sample(self).map(|m| (now, m.encode()))
    }

    fn plan(&self, saved: Option<&[u8]>) -> Plan {
        crate::journal::Journal::plan(self, saved)
    }

    fn without(&self, mark: &[u8], drop: &[PathBuf]) -> Option<Vec<u8>> {
        let mut m = crate::journal::Mark::decode(mark)?;
        m.roots.retain(|(r, _)| !drop.contains(r));
        (!m.roots.is_empty()).then(|| m.encode())
    }

    fn renew(&self, settings: u64, roots: &[PathBuf]) -> Box<dyn Changes> {
        Box::new(crate::journal::Journal::renew(self, settings, roots))
    }

    fn fill(&self) -> Vec<JournalNow> {
        crate::journal::Journal::fill(self)
    }
}

/// This platform's record of changes for `roots`: the NTFS journal on Windows, MediaStore on
/// Android once the app registered it (`set_media_store`), none elsewhere.
pub(crate) fn system(settings: u64, roots: &[PathBuf]) -> Option<Box<dyn Changes>> {
    if let Some(vols) = crate::journal::system() {
        return Some(Box::new(crate::journal::Journal::new(
            vols, settings, roots,
        )));
    }
    let store = crate::media::registered()?;
    Some(Box::new(crate::media::Media::new(store, settings, roots)))
}

/// Whether `p` is at or under one of `roots`.
pub(crate) fn under(roots: &[PathBuf], p: &Path) -> bool {
    roots.iter().any(|r| p.starts_with(r))
}
