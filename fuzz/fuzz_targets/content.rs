//! Fuzz target `content`: the law stated in `crates/content/tests/documents.rs`. The readers
//! catch panics for the app (content::extract_bytes), but the fuzzer's panic hook aborts first,
//! so a decoder panic is still found. Seed the corpus with `python3 scripts/content_seeds.py`
//! (pdf.js's test PDFs and generated Office files); crashes worth keeping go to
//! `fuzz/regressions/content/`, where the test suite replays them.
#![no_main]

#[path = "../../crates/content/tests/documents.rs"]
#[allow(dead_code)]
mod law;

libfuzzer_sys::fuzz_target!(|data: &[u8]| law::fuzz_one(data));
