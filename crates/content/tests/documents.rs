//! Reading a document's text never panics, whatever the bytes. The law of the fuzz target
//! `content`, which includes this file.

use content::{Kind, Limits};

const KINDS: [Kind; 7] = [
    Kind::Text,
    Kind::Markup,
    Kind::Word,
    Kind::Slides,
    Kind::Sheet,
    Kind::OpenDocument,
    Kind::Pdf,
];

/// The entry point of the fuzz target `content`: the first byte picks the reader, the rest is
/// the file.
pub fn fuzz_one(data: &[u8]) {
    let Some((&k, file)) = data.split_first() else {
        return;
    };
    let limits = Limits {
        max_file: 1 << 20,
        max_inflate: 4 << 20,
        max_text: 1 << 20,
    };
    let _ = content::extract_bytes(KINDS[k as usize % KINDS.len()], file.to_vec(), &limits);
}

/// The readers catch a decoder's panic for the app, so what counts here is that none happened.
/// The hook sees every panic in the process: keep this the only test in the file.
#[test]
fn saved_fuzz_inputs_still_pass() {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    static PANICKED: AtomicBool = AtomicBool::new(false);
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        PANICKED.store(true, Relaxed);
        report(info);
    }));
    testkit::replay_bytes("content", |data| {
        fuzz_one(data);
        assert!(!PANICKED.load(Relaxed), "a decoder panicked");
    });
}
