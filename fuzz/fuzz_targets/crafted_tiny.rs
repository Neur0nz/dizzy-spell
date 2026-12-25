//! Fuzz target `crafted_tiny`: the hostile-file law over the tiny profile's file
//! (`crates/index-core/src/store/fuzzing.rs`): edits inside its sections, rebuilt with good
//! sums, are refused at opening or searched without a panic. Crashes worth keeping go to
//! `fuzz/regressions/crafted_tiny/`, which `store::tests` replays.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| index_core::fuzzing::crafted_tiny(data));
