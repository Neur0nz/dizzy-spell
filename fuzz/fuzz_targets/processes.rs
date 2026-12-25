//! Fuzz target `processes`: what the system writes of its processes is read right or not at all, the
//! law stated in `crates/procs/src/fuzzing.rs`. Crashes worth keeping go to
//! `fuzz/regressions/processes/`, where the test suite replays them. On Linux only, whose files are
//! half of it.
#![no_main]

libfuzzer_sys::fuzz_target!(|data: &[u8]| procs::fuzzing::fuzz_one(data));
