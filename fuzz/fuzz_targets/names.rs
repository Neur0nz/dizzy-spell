//! Fuzz target `names`: the law stated in `crates/index-names/tests/oracle.rs`, driven by the fuzzer's
//! bytes through the same input strategy the property test uses. Crashes worth keeping go to
//! `fuzz/regressions/names/`, where the test suite replays them on every gate run.
#![no_main]

#[path = "../../crates/index-names/tests/oracle.rs"]
#[allow(dead_code, unused_imports, unused_macros)]
mod law;

libfuzzer_sys::fuzz_target!(|data: &[u8]| law::fuzz_one(data));
