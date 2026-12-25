//! Fuzz target `folder_changes`: the law stated in `crates/index-core/tests/changes_oracle.rs`, driven by the fuzzer's
//! bytes through the same input strategy the property test uses. Crashes worth keeping go to
//! `fuzz/regressions/folder_changes/`, where the test suite replays them on every gate run.
#![no_main]

#[path = "../../crates/index-core/tests/changes_oracle.rs"]
#[allow(dead_code, unused_imports, unused_macros)]
mod law;

libfuzzer_sys::fuzz_target!(|data: &[u8]| law::fuzz_folders(data));
