//! Fuzz target `programs`: the law stated in `crates/appcore/tests/programs.rs`. Crashes worth
//! keeping go to `fuzz/regressions/programs/`, where the test suite replays them on every gate run.
#![no_main]

#[path = "../../crates/appcore/tests/programs.rs"]
#[allow(dead_code)]
mod law;

libfuzzer_sys::fuzz_target!(|data: &[u8]| law::fuzz_one(data));
