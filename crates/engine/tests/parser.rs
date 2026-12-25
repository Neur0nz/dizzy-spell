//! The query parser never panics, whatever the text and the clock: errors are values. The law
//! of the fuzz target `parse`, which includes this file.

/// The entry point of the fuzz target `parse`: a clock, then the query.
pub fn fuzz_one(data: &[u8]) {
    let Some((now, text)) = data.split_first_chunk::<8>() else {
        return;
    };
    if let Ok(text) = std::str::from_utf8(text) {
        let _ = engine::parse(text, i64::from_le_bytes(*now));
    }
}

#[test]
fn saved_fuzz_inputs_still_pass() {
    testkit::replay_bytes("parse", fuzz_one);
}
