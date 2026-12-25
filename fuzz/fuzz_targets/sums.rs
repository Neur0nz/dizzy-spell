//! Fuzz target `sums`: the law stated in `crates/appcore/tests/sums.rs`. An odd first byte makes
//! the others parts of sums, which gets past the reading of the text sooner than any dictionary.
//! Crashes worth keeping go to `fuzz/regressions/sums/`, where the test suite replays them.
#![no_main]

#[path = "../../crates/appcore/tests/sums.rs"]
mod law;

libfuzzer_sys::fuzz_target!(|data: &[u8]| law::fuzz_one(data));
