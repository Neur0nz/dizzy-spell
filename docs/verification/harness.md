# Verification harness

How the checks are tiered, what each one guarantees, the level each part sits at today, and the
rule for moving a part up or down.

Run everything through `python scripts/check.py <fast|gate|deep>`; `list` prints the steps.

## Tiers

The ordinary tests (`test-debug`, `test-release`, the window's and faultfs's) run through
`scripts/ptest.py`. With cargo-nextest installed it hands them to nextest
(`.config/nextest.toml`): every test is its own process, from one queue across all binaries,
eight at a time on four cores, the longest first, the tests that hold 150-360 MiB at most
three at once, each under the memory limit on its own, and the ten slowest tests and largest
peaks are printed at the end. On four cores that takes about as long as running the binaries side by
side, and a third less memory.

Without cargo-nextest, or with `PTEST_NEXTEST=0`, ptest.py runs the binaries side by side.
Doctests are not nextest's: the gate's `doctest` step runs them. Nextest does not retry a failed
test (`retries = 0`): a test that fails once is a bug to look at, not noise.

| Tier | When | Time on 4 cores |
|---|---|---|
| fast | before each commit you push | 110 s cold, about 70 s after an index-core edit |
| gate | once per pull request | after an index-core edit: about 22 minutes with every build cold, 5 with the builds of the last run (December 2026). Nearly all of a cold gate is compiling: the window 1,370 CPU-s, the debug and optimized tests about 900 each, Miri 760 when it wakes |
| deep | nightly, before a release | an hour or more |

`check.py list` has the steps of each tier, a line on what each checks and the paths that wake
it.

Fast and gate steps are scoped to the branch: each runs only when a file it checks has changed
since the branch left `origin/integration`, or `origin/main` where that is nearer. A release
checks everything since the last one: `check.py gate --base origin/main`. A step that builds
crates wakes for them and for the crates under them, read from the manifests; Miri wakes for
the unsafe modules and for what their safety arguments rely on (`dict`'s arena padding,
`needle`, `fold`). A change to `Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml` or the check
scripts wakes everything, and an index-core file with `unsafe` outside those modules makes the
run unscoped and asks for the Miri filters to grow.
`--all` runs every step.

Steps run side by side as a graph: a step's commands run in order, and
another step's command starts when the machine has a core idle over the last three seconds,
its memory fits, and no running command builds into the same directory (`target/debug`,
`target/gate`, `target/ui-test`, `target/loom`, Miri's two). Builds leave cores idle (one large
crate, linking, a test binary's slowest tests), and Miri, callgrind and loom's model use one
thread per process, so other steps fill those gaps. The `window` step gets the cores before the
steps beside it, since a window that cannot keep up draws other frames. Each step gets its own
`TMPDIR`, because the ingest tests watch the times of the folders above theirs. `--serial` runs
one step at a time; `--jobs N` keeps the gate to N cores; deep's mutation run (it
edits the sources), its wall-clock baseline and its full loom models run alone.

Each step appends its wall time, CPU seconds and largest process to `.timings/waits.tsv`, and
each run its wall time, the machine's busy CPU seconds and peak memory, so time spent waiting
on checks is measured, not guessed. A step whose tool is missing reports `skipped`, never `ok`.

Tools: `cargo install --locked cargo-nextest` (the ordinary tests; optional), nightly with `miri` and `rust-src` (Miri, fuzzing), `cargo install cargo-fuzz`,
`cargo install --locked kani-verifier && cargo kani setup`, `valgrind` (bench gate).

## One law, every level

Each oracle test file states its law once: a strategy for inputs (`input()`) and a property over
one input (`property()`). The `testkit` crate runs that same pair at each level:

1. **Property test**: proptest, `testkit::config(n)`; `PROPTEST_SCALE` multiplies `n`.
2. **Fuzz target**: `fuzz/fuzz_targets/*.rs` include the oracle file by path and seed the same
   strategy's random generator from the fuzzer's bytes (`testkit::run_bytes`). This makes the
   fuzzer a coverage-filtered search over seeds rather than a structure-aware mutator: a seed
   that reaches new code is kept, but a mutated seed gives an unrelated input. (Passing the
   bytes through as the random stream would keep structure, but proptest halves such a stream
   for every nested generator, so deep inputs run dry and hang.) Structure-aware generators
   are the next level for a law if seed search stops finding anything.
3. **Regression replay**: every file in `fuzz/regressions/<law>/` (committed) and, where it
   exists locally, `fuzz/corpus/<law>/` (not committed) is run through the property by the
   ordinary test suite (`saved_fuzz_inputs_still_pass`), on
   stable, with no fuzzer installed.
4. **Runtime monitor**: `debug_assert!`s that state a proof's precondition where the code
   relies on it (e.g. no match start on a terminator in `scan_blocks`).
5. **Proof**: Kani harnesses (`#[cfg(kani)] mod proofs`) on the Rust itself.

| Law | Oracle file | Fuzz target(s) |
|---|---|---|
| Name search agrees with a plain model, every switch combination | `index-names/tests/oracle.rs` | `names` |
| Row queries agree with a plain model of the tree | `tests/rows_oracle.rs` | `rows` |
| Changes and publishes agree with a plain model; batch boundaries do not matter | `tests/changes_oracle.rs` | `file_changes`, `folder_changes` |
| Unicode folding (case, and accents under `Fold::Bare`) agrees with a separate definition | the three oracles above, over `testkit::fold::PIECES` (accented, Greek, Kelvin sign, long s, sharp s, invalid UTF-8), checked against `testkit::fold`, which uses the standard library and a hand table instead of the generated tables | as above |
| Opening the store with any one saved file crafted gives an error, or a state the audit reports, or a valid state | `store/fuzzing.rs` (`crafted_open`), property in `store/tests.rs` | `crafted_open` |
| The same, over a saved index keeping every optional attribute, with sections dropped or duplicated too | `store/fuzzing.rs` (`crafted_open_attrs`), property in `store/tests.rs` | `crafted_open_attrs` |
| A query as typed finds what each of its words means, in every order and page, over a tree made up and one walked, full and tiny | engine's `src/tests/oracle.rs` | none |
| Taking filter tokens out of the query line does not change what it asks for | appcore's `src/filters.rs` | none |
| The index follows changes drawn at random on the disk, watched or polled | ingest's `tests/ingest.rs` (`follows_random_changes`) | none |
| Each character is to the word index what it is to a search that reads the file | content's `src/index.rs` | none |
| The query parser never panics; errors are values | engine's `tests/parser.rs` | `parse` |
| Reading a document's text never panics | content's `tests/documents.rs` | `content` |
| What the system writes of its processes (Linux's files, Windows' list) is read as it was written, and anything else without a panic or a read beyond its end | procs' `src/fuzzing.rs` | `processes` |
| Each line of the list of running programs says what a plain model of the last reading does, whatever starts, ends, is searched, chosen, opened or closed | appcore's `tests/programs.rs` | `programs` |

**Keeping a counterexample.** A proptest failure is saved by proptest in
`tests/*.proptest-regressions`; commit it. A fuzz crash lands in `fuzz/artifacts/<target>/`:
minimise it with `cargo +nightly fuzz tmin <target> <file>`, copy it into
`fuzz/regressions/<target>/`, commit, and fix. The tests replay it from then on.

## Proofs

The rules a wrong answer would follow from are proved with Kani **on the Rust that ships** (for all
inputs, apart from a dictionary under 2^40 bytes in the window proof), so there is no model in
between:

| Lemma | Proof | Where |
|---|---|---|
| 1. The carry rule marks exactly the names that contain a match start | Kani, all `m`, `s` with `m & s == 0`, both carries in; equals a bit-by-bit walk | `scan::proofs` |
| (1, supporting) The scalar mask is the per-byte comparison | Kani, every 64-byte block, every `or`/`val` | `scan::proofs` |
| (2, supporting) The scan's byte test is folded equality | Kani, all 256 × 256 byte pairs | `needle::proofs` |
| (supporting) Unicode folding folds ASCII as `fold_byte` does, so ASCII names never need the side dictionary | Kani, all 128 characters, both modes | `fold::proofs` |
| 2. A window's signature never excludes a window where a match starts | Kani: every trigram and quadgram of a match starting in a window lies in the bytes that window records; together with the byte-test proof and `build`/`candidates` sharing `bucket` and `quad_row` on folded bytes | `signature::proofs` |
| 3. A count-table entry equals the number of names containing its sequence | Property + fuzz: every search runs with the count table on and off against the model | `index-names/tests/oracle.rs` |
| 4. An early-exit scan returns the first k of the full result | Property + fuzz: early exit on and off, and paged reading, against the model | `index-names/tests/oracle.rs` |

The two main Kani proofs were checked to fail on a planted error (carry input dropped; window end
shortened by two bytes). Lemmas 3 and 4 are about whole structures, where a proof would be about a
model the oracle already is, so they stay at property + fuzz level until a loss there is observed.

## Breaks the tests must notice

`scripts/mutants.py` breaks the lines a branch changed (cargo-mutants) and lists the breaks
the tests of that crate miss. It is run by hand and
blocks nothing: some misses are equal programs, so each needs reading.

`scripts/mutations.py` keeps the hand-written breaks of the index's hardest rules, all of which
must be caught. Deep makes them; fast only looks that each still finds the text it breaks, so
that the change that moves the text repairs the break.

## Concurrency and unsafe

- **loom** explores the publish, pin and release steps of the cell (`crates/index-cell`)
  exhaustively. The small model (one reader, two publishes) runs at the gate. The two full models
  (two readers pinning twice, three publishes, three preemptions) need more memory than a small
  machine has, so they run in deep, one at a time.
- **Miri** runs the tests of `scan` and `vector` (in `crates/index-names`) and of `crates/index-cell`
  (the code with unsafe in it) in scalar form and, for `scan` and `vector`,
  with `-C target-feature=+avx2,+bmi1,+popcnt`, through the AVX2 kernel (gate). The heavy
  `rows` tests are left out of the gate: they hold no unsafe code and take tens of minutes.
- **shuttle** runs the bounded queue, the pager, the share gate and the
  content scan on random thread schedules (`testkit::shuttle::check`, 5,000 random and 5,000
  PCT schedules a test; gate). Under `--cfg shuttle` such a module takes its locks, atomics and
  threads from shuttle in its own crate's test build, and only its `shuttle_tests` run. What
  it cannot see: weak memory orders (it takes every atomic as sequentially consistent; loom
  and Miri cover the publishing cell) and anything a timed wait would rescue, since its waits
  never time out. Each test was seen to fail with a wake-up taken out of its module. To cover another module, alias its imports the same way and add its file to
  `SHUTTLE` in `check.py`.

## Performance

`scripts/bench_gate.py` runs each scenario of `examples/gate_bench.rs` (build, name search, row
queries, changes and publishes, over a fixed seeded corpus of 60,000 entries), built in profile
`gate` (no LTO), under callgrind,
counting instructions only inside the `measure_*` functions. It fails above +2% against
`bench/baseline.json` and asks for a refresh below -2%. Counts differ by compiler and CPU
features; the baseline records both and the gate only warns when either differs. Run-to-run
noise is under 0.1% (hash seeds). Wall-clock timing stays with the other examples, on a quiet
machine, not in any gate.

`scripts/disk_gate.py` runs `examples/disk_gate.rs` (index-core): fixed queries on a generated
500,000-entry index and its Tiny file, read at the least page cache through the simulated
device in virtual time under the SATA SSD and hard drive models. It compares the pages read,
the pages read ahead and evicted unread, the reads issued and the modeled time with
`bench/disk_baseline.json` (counts within 2%, modeled time within 30%, each with a small
absolute slack). It runs in about 3 s once built and is woken by any index-core library
file, as the bench gate is. See [device-model.md](../perf/device-model.md).

## Read faults

The `faultfs` gate step runs `crates/faultfs`'s tests (Linux with `/dev/fuse`, woken by the
index-core library, the engine and faultfs itself): a saved index and a
tiny file read through a FUSE file system that fails, shortens, corrupts, stalls or replaces
reads, checking that every query finishes and the pager is marked damaged exactly when it
should be, and that the engine rebuilds. See [../perf/faultfs.md](../perf/faultfs.md).

## Memory

The index counts its own memory (`Engine::index_memory`, `Snapshot::bytes`): the measure a
memory limit is charged against. Two checks keep it honest:

- `perf memory <source> <entries>` (crates/engine/examples/perf.rs) compares the count with
  the process's private bytes beyond the process before the index, after build, open, queries,
  changes and a merge, and the count plus spare capacity with what glibc has handed out (the
  nearest Linux has to Windows' private bytes, which are commit). The gate runs it at 1M
  entries and fails when any ratio is more than 15% from 1. On real trees it
  is 0.92 to 1.00 at 1M, 10M and 20M.
- `scripts/memlimit.py` runs a command under an OS limit: a memory cgroup on Linux (v2
  `memory.max` or v1 `memory.limit_in_bytes`, no swap; `systemd-run --scope` where no cgroup
  can be made) or a job-object commit limit on Windows. Going over kills or aborts the
  process, so the limit is an oracle, never a product mechanism. The gate runs each
  test process under 1 GiB (`ptest.py --memlimit`: each test under cargo-nextest, each test
  binary without it) and `perf memory` under 320 MiB; peaks go to
  `.timings/memlimit.tsv`. Where no limit can be set, the run says so rather than passing
  silently.

## Levels per part, and when to move

The rule: a part starts at a cheap level and moves up when
the losses observed on it (escaped bugs, rework, check cost) add up to the cost of moving.
Parts where one escape is catastrophic start high and are not moved down for being quiet.

| Part | Level now | Started high? | Next level, and what would trigger it |
|---|---|---|---|
| Scan kernel (unsafe, SIMD) | proof (Kani) + Miri + fuzz | yes: memory safety | Kani on `scan_blocks::<Scalar>` over a whole small block, if a kernel bug escapes |
| Publishing cell (unsafe, concurrent) | loom + Miri | yes: use-after-free | shuttle with writer, readers and merges together, if a bug between them escapes |
| Signatures, count tables, early exit | proof (lemma 2) / property + fuzz | no | Kani on counts if a count bug escapes |
| Rows, tree order, writer | property + fuzz + mutations | no | work counters asserted in tests if an optimisation silently stops working |
| Saved index | crash points, full disk, damage (unit, seed-scaled); crafted files (property + fuzz) | yes: data loss | crash points chosen by a fuzzer over the operation sequence, if a crash bug escapes |
| Running programs | property + fuzz + Miri (the list Windows writes, read with unsafe code) + real processes (`procs`' `tests/live.rs`) | no: it ends programs, so what a line stands for is checked against a model | a second model for closing them, if one that was not asked for is ever closed |
| Engine / query parser | generated queries against their meaning; parser fuzzed (1.5M runs clean) | no | the same law as a fuzz target, with attributes and names that are not Unicode, if a query bug escapes |
| Sums in the query (`appcore::sums`) | generated sums against exact fractions, functions against a machine's own numbers; any text gives an answer or a reason (property + fuzz, `crates/appcore/tests/sums.rs`) | no | functions of functions against arithmetic of many digits, if a wrong digit escapes |

**Saved index.** The unit tests in `store/tests.rs` crash a model disk at every
write, fill it up, flip bits and cut files short. Their seed counts scale with
`PROPTEST_SCALE`, so the deep tier runs them twenty times harder. On top of them:

- **Hostile files with good checksums** (`store/fuzzing.rs`, `crafted_open`): the fuzzer's
  edits are applied *inside* the sections of a real saved file of each kind (names, segments,
  tree, delta, manifest, log records), which is then rebuilt with correct checksums, so every
  reader past the checksum sees crafted input. Law: open gives an error, or a state whose audit
  (`store::audit`) reports the damage, or a valid state; never a panic in opening or in the
  audit, counting panics the store's `catch_unwind` would hide. (Opening checks
  each 4 KiB page's checksum and the shape of what it reads; the rest is for the audit, which the engine runs in the background after opening and which rebuilds a save that
  fails. `the_audit_flags_a_derived_part_that_does_not_match` crafts one mismatch per saved
  derived part.) It runs as a property test
  (400 cases, scaled), a fuzz target (index-core's `fuzzing` feature), and a replay of
  `fuzz/regressions/crafted_open/`. A planted out-of-bounds read in the names reader is caught
  by the property test.
- **The same over optional attributes** (`crafted_open_attrs`): a second template keeps
  created, accessed, owner and flags, with values in its segments, its delta's run rows and its
  log, and its edits can also drop a section (or log record) or add a copy of one under any ID,
  since the readers must require each optional section exactly when the manifest's set keeps
  it. A target of its own, with its own property test and replay of
  `fuzz/regressions/crafted_open_attrs/`, so that `crafted_open`'s saved inputs keep their
  meaning. The crash, full-disk, bit-flip and truncation tests run on both kinds of index.
