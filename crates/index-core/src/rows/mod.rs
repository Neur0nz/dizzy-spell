//! Row queries: the entries that satisfy a name condition, a scope and attribute filters, in a
//! chosen order, cut to a window.
//!
//! The plain path is the definition: find the matching names, visit every row, test it, sort
//! everything that passed, cut the window. Each optimization replaces one step of that with a
//! faster one and can be switched off in `RowOptions`.
//!
//! There are two ways to get from names to rows. Walking visits the rows of the scope in row
//! order and tests each row's name; it produces rows in tree order. Expanding looks each
//! matching name up in the name-to-entries lists; it produces rows in name order and touches
//! only rows that match by name. Which is cheaper depends on how many entries the names stand
//! for against how many rows the scope holds.

mod ahead;
mod exec;
mod expand;
mod filter;
mod folders;
mod labels;
mod names;
mod plan;
mod prepare;
mod query;
mod row_test;
mod runs;
mod sink;
mod tabs;
#[cfg(test)]
pub(crate) mod tests;
mod walk;

pub(crate) use folders::{close_folder_sets, folder_set, typo_candidates};
pub(crate) use labels::cmp_labels;
pub use labels::Labels;
pub(crate) use names::names_holding;
pub(crate) use plan::{run, run_ranked, run_visit};
pub(crate) use query::{check_ext, folded_words};
pub use query::{
    Expand, ExtSet, Kind, NameMatch, Order, QueryWatch, RowHits, RowOptions, RowQuery, SortKey,
};
pub use row_test::RowTest;
pub(crate) use tabs::tab_totals;
pub use tabs::TabTotals;
