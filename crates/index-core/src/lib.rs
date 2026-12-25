//! Index core: the name dictionary and its scan, the base of entries built around it, and the
//! live changes over that base. `docs/architecture.md` says how the parts fit together.

// The name side and the publishing cell are crates of their own (index-names, index-cell),
// so that a change above them does not rebuild them, and Miri, loom and Kani build only them.
// Their modules are re-exported here under their old names, so `crate::dict` and the like
// still resolve in this crate.
use index_cell as cell;
pub use index_names::fuzzy;
#[doc(hidden)]
pub use index_names::phases;
use index_names::{
    attr, budget, check_names, chunks, compress, counts, dict, error, ext, fold, fold_table,
    needle, pages, par, scan, search, signature, vector,
};

mod base;
mod base_query;
mod check_base;
mod classes;
mod column;
mod delta;
mod device;
mod first;
mod hash;
mod keep_free;
mod listed;
mod merge;
mod packed;
mod paged;
mod pager;
mod postings;
mod rows;
mod sizes;
mod snapshot;
mod source;
mod space;
mod spill;
mod store;
mod target;
mod thread;
mod tiny;
mod tree;
mod validate;
mod view;
mod within;
mod writer;

pub use attr::{Attr, AttrSet, Attrs};
pub use base::{Base, BaseBytes, BuildOptions, EntryInput, NO_PARENT, ROOT};
pub use base_query::BaseQuery;
pub use budget::{fits, Budget, Charge, Tag, MIN_BUILD_GRANT, MIN_CACHE};
pub use cell::{Cell, CellKind, Publisher, Reader};
pub use check_base::validate_base;
pub use check_names::validate;
pub use chunks::IdSet;
pub use classes::{CLASSES, CODE, DOCUMENTS, IMAGES};
/// The simulated device for benchmarks and tests (`docs/perf/device-model.md`).
#[doc(hidden)]
pub use device::{
    parse_trace, replay, write_trace, Device, DeviceSpec, ReadKind, Replay, Seek, TracedRead,
    PRESETS,
};
pub use dict::{Dictionary, Name, BLOCK};
pub use error::{BuildError, QueryError};
pub use ext::{extension_of, Extensions, NO_EXT};
pub use first::{FirstIndex, FirstTotals, SaveError, SPILL_OVER};
pub use fold::{
    cmp_folded, contains_folded, fold_byte, fold_char, fold_into, fold_name, folding,
    without_direction_controls, Fold, SEP,
};
pub use fold_table::UNICODE as UNICODE_VERSION;
pub use keep_free::{FreeSpace, KeepFree};
pub use listed::FullListing;
pub use needle::{needle_part, Needle, MAX_NEEDLE};
pub use pager::{Pager, PagerStats};
pub use pages::{Section, PAGE};
pub use rows::{
    Expand, ExtSet, Kind, Labels, NameMatch, Order, QueryWatch, RowHits, RowOptions, RowQuery,
    RowTest, SortKey, TabTotals,
};
pub use search::{KernelChoice, NameHits, NameIndex, Options};
pub use snapshot::{SimilarName, Snapshot, SnapshotBytes, SnapshotStats};
#[doc(hidden)]
pub use source::{trace_reads, trace_reads_timed};
pub use space::{ExtSpace, MatchedSpace, OnlineSpace, SizedChild};
pub use spill::remove_scratch;
pub use store::{
    audit, lock_folder, AuditError, FolderLock, NamePlace, OpenError, RowPlace, Saving, Store,
    StoreOptions,
};
pub use target::{Change, ListedChild, Target};
pub use thread::{spawn, spawn_saved, Feed, Item, SendError, Status, ThreadOptions};
pub use tiny::{
    ChangeLog, Frozen, LiveHits, LiveRow, Tiny, TinyChild, TinyComparer, TinyCount, TinyEntry,
    TinyExtSpace, TinyFolder, TinyHits, TinyLive, TinyMatched, TinyPlan, TinySpace, TinySum,
    TinyTotals, TinyView, TinyWritten, WRITE_GRANT,
};
pub use tree::FolderId;
pub use validate::validate_snapshot;
pub use view::{Entry, Found, Hit};
pub use within::{Chain, FolderSet, RowMatch};
pub use writer::{ChangeError, Outcome, Writer, WriterOptions};

/// Entry points for fuzz targets. Not part of the interface.
#[cfg(feature = "fuzzing")]
#[doc(hidden)]
pub mod fuzzing {
    pub use crate::store::fuzzing::{
        crafted_open, crafted_open_attrs, crafted_open_pages, crafted_tiny,
    };
}
