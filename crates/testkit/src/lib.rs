//! Each oracle test file states its law once, as a strategy for inputs and a property over one
//! input. This crate runs that pair at the levels the harness climbs:
//!
//! - **property test**: `config(n)` gives proptest `n` cases scaled by `PROPTEST_SCALE`, so the
//!   fast tier runs a few cases, the gate the stated number and the deep tier many times more;
//! - **fuzz input**: `run_bytes` seeds the strategy's random source from raw bytes, so a
//!   coverage-guided fuzzer searches the same input space through the same generators;
//! - **regression replay**: `replay` runs every saved fuzz input of a law (its corpus and the
//!   crashes kept from it) as an ordinary test, on stable Rust, with no fuzzer installed.
//!
//! See `docs/verification/harness.md`.

pub mod alloc;
pub mod bench;
pub mod corpus;
#[cfg(shuttle)]
pub mod shuttle;
mod temp;

pub use temp::TempDir;

use proptest::strategy::{Strategy, ValueTree};
use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestRng, TestRunner};
use std::fmt::Debug;
use std::path::{Path, PathBuf};

/// The proptest configuration for a law whose stated case count is `cases`.
///
/// `PROPTEST_SCALE` multiplies it (a decimal; `0.1` for the fast tier, `20` for a soak). The
/// result is at least one case. A law may set aside as many cases (`prop_assume!`) as it runs:
/// proptest's own limit is a fixed 1024, which a soak passes. Everything else, including the saved
/// regression seeds, is proptest's default.
pub fn config(cases: u32) -> Config {
    let cases = scaled(cases as usize) as u32;
    let standard = Config::with_cases(cases);
    Config {
        max_global_rejects: standard.max_global_rejects.max(cases),
        ..standard
    }
}

/// `n` multiplied by `PROPTEST_SCALE`, at least one. For tests that run a fixed number of
/// generated cases without proptest: the fast tier then runs a prefix of the same cases.
pub fn scaled(n: usize) -> usize {
    let scale = std::env::var("PROPTEST_SCALE")
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|s| s.is_finite() && *s > 0.0)
        .unwrap_or(1.0);
    ((n as f64 * scale).round() as usize).max(1)
}

/// xorshift64: small, fast, and the same sequence on every run and platform. The state must not
/// be 0.
pub struct Rng(pub u64);

#[allow(clippy::should_implement_trait)]
impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// One of `0..n`.
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    pub fn pick<'a, T>(&mut self, of: &'a [T]) -> &'a T {
        &of[self.below(of.len() as u64) as usize]
    }
}

/// Generate one input from `data` and check the law on it. Panics, with the input, when the
/// law fails: that is what a fuzzer records as a crash.
///
/// The bytes seed proptest's ChaCha generator (every byte counts), so the same bytes always
/// make the same input. The fuzzer is then a coverage-filtered search over seeds: it keeps the
/// seeds that reach new code, but a mutated seed makes an unrelated input. Feeding the bytes
/// straight through (`RngAlgorithm::PassThrough`) would keep structure, but proptest splits a
/// pass-through source in half for every nested generator, so deep inputs run dry and `rand`
/// rejects the zeros after them forever. Structure-aware fuzzing is the next level if this one
/// stops finding anything. Inputs are not shrunk here; `cargo fuzz tmin` shrinks the seed.
pub fn run_bytes<S, P>(data: &[u8], strategy: S, property: P)
where
    S: Strategy,
    S::Value: Debug + Clone,
    P: Fn(S::Value) -> Result<(), TestCaseError>,
{
    let rng = TestRng::from_seed(RngAlgorithm::ChaCha, &seed_of(data));
    let mut runner = TestRunner::new_with_rng(Config::default(), rng);
    let tree = match strategy.new_tree(&mut runner) {
        Ok(t) => t,
        // A strategy that rejects every draw from this seed: not an input, not a failure.
        Err(_) => return,
    };
    let input = tree.current();
    if let Err(e) = property(input.clone()) {
        panic!("law failed: {e}\ninput: {input:#?}");
    }
}

/// 32 bytes that depend on every byte of `data`: four FNV-1a lanes with different starts.
fn seed_of(data: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (lane, chunk) in out.chunks_mut(8).enumerate() {
        let mut h = 0xcbf2_9ce4_8422_2325u64 ^ (lane as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        for &b in data {
            h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
        }
        h ^= data.len() as u64;
        h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
        h ^= h >> 33;
        chunk.copy_from_slice(&h.to_le_bytes());
    }
    out
}

/// The saved inputs of the law named `law`, each with its path: the fuzzer's corpus where there
/// is one, and the crashes kept in `fuzz/regressions/<law>/`. A missing directory counts as
/// empty.
pub fn saved_inputs(law: &str) -> Vec<(PathBuf, Vec<u8>)> {
    let fuzz = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fuzz");
    let mut files: Vec<PathBuf> = ["corpus", "regressions"]
        .iter()
        .filter_map(|d| std::fs::read_dir(fuzz.join(d).join(law)).ok())
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.is_file()
                && p.file_name()
                    .is_some_and(|n| !n.to_string_lossy().starts_with('.'))
        })
        .collect();
    files.sort();
    files
        .into_iter()
        .filter_map(|p| match std::fs::read(&p) {
            Ok(data) => Some((p, data)),
            // A fuzzer running beside the tests drops inputs it has made smaller.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => panic!("{}: {e}", p.display()),
        })
        .collect()
}

/// Run every saved input of `law` through `run_bytes`. Returns how many ran.
pub fn replay<S, P>(law: &str, strategy: S, property: P) -> usize
where
    S: Strategy + Clone,
    S::Value: Debug + Clone,
    P: Fn(S::Value) -> Result<(), TestCaseError> + Copy,
{
    replay_bytes(law, |data| run_bytes(data, strategy.clone(), property))
}

/// Run every saved input of `law` through `run`, for a law over the fuzzer's bytes themselves,
/// and name the input that panics. Returns how many ran.
pub fn replay_bytes(law: &str, run: impl Fn(&[u8])) -> usize {
    let inputs = saved_inputs(law);
    for (path, data) in &inputs {
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(data)));
        if let Err(e) = r {
            eprintln!("saved input {} fails", path.display());
            std::panic::resume_unwind(e);
        }
    }
    inputs.len()
}

/// The oracles' own statement of folding, written with the standard library and a hand table,
/// not with `index-core`'s generated tables. It is right only for the characters of `PIECES`:
/// for those, simple case folding is lowercase-of-uppercase (or lowercase when uppercase is
/// more than one character), and the hand table lists every accent `Fold::Bare` removes.
pub mod fold {
    /// Name and query pieces: ASCII of both cases, a lone UTF-8 lead byte, accented letters
    /// precomposed and as a letter plus a combining accent, characters that fold into ASCII
    /// (Kelvin sign, long s), sigma in three forms, sharp s in two, a letter with a stroke, and
    /// an uncased letter.
    pub const PIECES: &[&[u8]] = &[
        b"a",
        b"A",
        b"b",
        b"B",
        b"e",
        b"E",
        b"k",
        b"s",
        b"S",
        b".",
        b"1",
        b"\xC3",
        "é".as_bytes(),
        "É".as_bytes(),
        "\u{301}".as_bytes(),
        "\u{212A}".as_bytes(),
        "ſ".as_bytes(),
        "ß".as_bytes(),
        "ẞ".as_bytes(),
        "Σ".as_bytes(),
        "σ".as_bytes(),
        "ς".as_bytes(),
        "ł".as_bytes(),
        "Ł".as_bytes(),
        "日".as_bytes(),
    ];

    fn single(mut it: impl Iterator<Item = char>) -> Option<char> {
        let c = it.next()?;
        it.next().is_none().then_some(c)
    }

    fn case(c: char) -> char {
        match single(c.to_uppercase()) {
            Some(u) => single(u.to_lowercase()).unwrap_or(u),
            None => single(c.to_lowercase()).unwrap_or(c),
        }
    }

    /// The text folded: by character where it is UTF-8, other bytes kept. With `bare`,
    /// accents are removed as well.
    pub fn fold(text: &[u8], bare: bool) -> Vec<u8> {
        let mut out = Vec::new();
        for chunk in text.utf8_chunks() {
            for c in chunk.valid().chars() {
                let c = case(c);
                let c = match (bare, c) {
                    (true, '\u{301}') => continue,
                    (true, 'é') => 'e',
                    (true, 'ł') => 'l',
                    _ => c,
                };
                out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
            }
            out.extend_from_slice(chunk.invalid());
        }
        out
    }

    /// Whether `name` folded contains `query` folded. A query that is not UTF-8 is compared
    /// with ASCII folding only.
    pub fn contains(name: &[u8], query: &[u8], bare: bool) -> bool {
        let (n, q) = if std::str::from_utf8(query).is_ok() {
            (fold(name, bare), fold(query, bare))
        } else {
            let ascii = |t: &[u8]| t.to_ascii_lowercase();
            (ascii(name), ascii(query))
        };
        q.is_empty() || n.windows(q.len()).any(|w| w == q)
    }

    /// A byte string from piece indexes.
    pub fn text(pieces: &[usize]) -> Vec<u8> {
        pieces
            .iter()
            .flat_map(|&i| PIECES[i % PIECES.len()].iter().copied())
            .collect()
    }
}
