//! Fuzz target `crafted_open_pages`: the hostile-file law over a store saved with compressed
//! names (`crates/index-core/src/store/fuzzing.rs`), so that edits reach the compressed pages,
//! which are decoded as searches read them. A panic aborts here even where the store would
//! catch it. Crashes worth keeping go to `fuzz/regressions/crafted_open_pages/`, which
//! `store::tests` replays.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| index_core::fuzzing::crafted_open_pages(data));
