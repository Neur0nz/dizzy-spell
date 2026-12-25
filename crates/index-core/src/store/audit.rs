//! The audit: everything opening a saved index does not check, checked after it opened.
//!
//! Opening checks each page's checksum as it reads it, and the shape of what it reads, so
//! that every read stays in bounds; it reads the derived parts (the dictionary's helpers,
//! signatures, count tables, extensions, each segment's list, the directory and its folder
//! counts) instead of deriving them again. The audit derives each of them again from the
//! primary data and compares, and checks every invariant the validation of a built index
//! checks. It is what opening did before format 2, moved off the path to the first search:
//! about 3 s on one core at 20M entries.
//!
//! The engine runs it on a background thread at low priority right after opening, and makes
//! way between its steps while a search runs. A state that fails it is rebuilt from a walk.

use crate::base::dict_rank_below;
use crate::check_base::check_segment;
use crate::check_names::validate;
use crate::snapshot::Snapshot;
use crate::validate::validate_loaded;
use std::fmt;

/// Why an audit did not pass.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum AuditError {
    /// The state is damaged: what was found.
    Damaged(String),
    /// The caller asked it to stop.
    Stopped,
}

impl fmt::Display for AuditError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AuditError::Damaged(w) => write!(f, "the saved index is damaged: {w}"),
            AuditError::Stopped => write!(f, "the audit was stopped"),
        }
    }
}

impl std::error::Error for AuditError {}

/// Audit a snapshot opened from files (`Store::open`): every invariant of its name index, of
/// each segment and of the tree, each derived part against one derived again, then every
/// invariant of the snapshot over its base. `pause` is called between steps (about a tenth of
/// a second apart at 20M entries); it may wait, and returns false to stop the audit.
///
/// Never panics on a state opening returned, whatever its files held. Holds about one
/// segment's list while it runs (tens of MB at 20M entries).
pub fn audit(s: &Snapshot, pause: &mut dyn FnMut() -> bool) -> Result<(), AuditError> {
    let damaged = AuditError::Damaged;
    let mut step = || {
        if pause() {
            Ok(())
        } else {
            Err(AuditError::Stopped)
        }
    };
    let base = &s.base;
    // The name index: the dictionary in order, its helpers, signatures, count tables and
    // extensions against ones derived again.
    validate(&base.names).map_err(damaged)?;
    step()?;
    // Each segment whole, its list against its name column.
    let dict_names = base.names.dictionary().names();
    let opt = base.opt;
    for (i, seg) in base.segments.iter().enumerate() {
        check_segment(seg, &opt, &dict_rank_below(dict_names), true)
            .map_err(|e| damaged(format!("segment {i}: {e}")))?;
        // Pages on disk are checked as they are read, the ones just read whole included; a
        // page that failed was handed out clamped, which the comparisons may not notice.
        let p = &seg.postings;
        if [&seg.name_ids, &p.starts, &p.rows]
            .iter()
            .any(|v| v.damaged())
        {
            return Err(damaged(format!(
                "segment {i}: a page read from disk failed its checks"
            )));
        }
        step()?;
    }
    base.tree.dir.check_named().map_err(damaged)?;
    step()?;
    // The snapshot over the base: new names, runs, dead rows, the tree, entry counts.
    validate_loaded(s).map_err(damaged)?;
    s.tree.dir.check_named().map_err(damaged)?;
    Ok(())
}
