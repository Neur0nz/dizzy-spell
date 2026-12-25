//! Fuzz target `crafted_open`: the hostile-file law in `crates/index-core/src/store/fuzzing.rs`.
//! Edits inside one saved file, rebuilt with good checksums, open as a valid state or an error,
//! never a panic (a panic aborts here even where the store would catch it). Crashes worth
//! keeping go to `fuzz/regressions/crafted_open/`, which `store::tests` replays.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| index_core::fuzzing::crafted_open(data));
