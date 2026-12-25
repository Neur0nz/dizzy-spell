//! Fuzz target `parse`: the law stated in `crates/engine/tests/parser.rs`. Crashes worth keeping
//! go to `fuzz/regressions/parse/`, where the test suite replays them on every gate run.
#![no_main]

#[path = "../../crates/engine/tests/parser.rs"]
#[allow(dead_code)]
mod law;

libfuzzer_sys::fuzz_target!(|data: &[u8]| law::fuzz_one(data));
