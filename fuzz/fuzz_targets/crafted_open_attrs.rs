//! Fuzz target `crafted_open_attrs`: the hostile-file law in
//! `crates/index-core/src/store/fuzzing.rs`, over a saved index that keeps every optional
//! attribute. Edits inside one saved file, and drops or duplicates of its sections, rebuilt with
//! good checksums, open as a valid state or an error, never a panic. Crashes worth keeping go to
//! `fuzz/regressions/crafted_open_attrs/`, which `store::tests` replays.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| index_core::fuzzing::crafted_open_attrs(data));
