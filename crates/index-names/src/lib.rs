//! The name side of the index: case folding, the name dictionary, needles and the scan kernels
//! that match them, the name index with its count tables and signatures, and the parallel and
//! memory helpers every layer above shares.
//!
//! index-core re-exports what callers use; the modules are public only for index-core and are
//! hidden from its documentation. See scripts/layers.py for the layers above this one.

// Items here are public only for index-core, the crate above, and were crate-private while they
// lived there, where clippy does not ask an internal type with `len` for `is_empty` or one
// with `new` for `Default`. Adding them would be API nobody calls.
#![allow(clippy::len_without_is_empty, clippy::new_without_default)]

#[doc(hidden)]
pub mod attr;
#[doc(hidden)]
pub mod budget;
#[doc(hidden)]
pub mod check_names;
#[doc(hidden)]
pub mod chunks;
#[doc(hidden)]
pub mod compress;
#[doc(hidden)]
pub mod counts;
#[doc(hidden)]
pub mod dict;
#[doc(hidden)]
pub mod error;
#[doc(hidden)]
pub mod ext;
#[doc(hidden)]
pub mod fold;
#[doc(hidden)]
pub mod fold_table;
pub mod fuzzy;
#[doc(hidden)]
pub mod needle;
#[doc(hidden)]
pub mod pages;
#[doc(hidden)]
pub mod par;
pub mod phases;
#[doc(hidden)]
pub mod scan;
#[doc(hidden)]
pub mod search;
#[doc(hidden)]
pub mod side;
#[doc(hidden)]
pub mod signature;
#[doc(hidden)]
pub mod vector;
