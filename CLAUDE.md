# Working in dizzy-spell

A file-name search for Windows, Linux and Android: a Rust index core, an Iced window and the
`dizzy` command line. [CONTRIBUTING.md](CONTRIBUTING.md) says what each crate is for, and
[docs/README.md](docs/README.md) which document covers what; start with
[docs/architecture.md](docs/architecture.md).

## Branches and pull requests

- Branch from `integration` and open pull requests against it. `main` gets `integration` in one
  squashed merge per batch, when the maintainer asks.
- Do not edit `CHANGELOG.md`: parallel branches would all conflict on `[Unreleased]`. The
  release's pull request writes it (the `release` skill).

## What to run when

Waiting on the compiler or a test run is a cost like any other. Run the cheapest check that can
catch the mistake you might have made.

| When | Run | Budget |
|---|---|---|
| Each edit | `cargo check -p <crate>`, plus only the tests for the code you touched: `cargo test -p index-core --lib rows::` or `--test rows_oracle` | seconds |
| Before each commit you push | `scripts/check.py fast` | about 1 min |
| Once per pull request, when it is ready to merge | `scripts/check.py gate` | minutes |
| Once a change to search or indexing code has settled | `scripts/mutants.py`, in the background: lists the breaks in the changed lines that no test notices. A report to read, not a gate | about 30 s a break, 24 at most |
| Before a release or milestone, or nightly | `scripts/check.py deep` | an hour or more |

Fast and gate steps run only when the branch changes a file they check; `check.py list` says what
each step checks and what wakes it. `--all` only adds steps that cannot see your change.

- Do not rerun a suite when no file or dependency changed since it passed. After a failure, rerun
  only what failed while you fix it, then the whole tier once at the end.
- Start any run you expect to take over a minute in the background and keep working.
- Always pass `-p <crate>`. A bare `cargo test` at the root builds only `default-members`, which
  leave the window crate out on purpose: core work never compiles the UI's dependency tree.
- For more than one test binary, use `scripts/ptest.py`: it builds once and runs them side by
  side. It skips doctests, which the gate runs.
- For optimized tests use `--profile gate` (release without LTO, incremental), which rebuilds in
  seconds after an edit. `--release` is for the shipped binary; benchmarks need
  `CARGO_PROFILE_GATE_INCREMENTAL=false` (`docs/perf/README.md`).

## Easy to get wrong

- Give each git worktree its own target directory. A shared `CARGO_TARGET_DIR` makes tests run
  another checkout's binaries.
- Switching profile, features or `RUSTFLAGS` in one checkout rebuilds everything, and so does
  `cargo clean`.
- Generated tests with a fixed count take it from `testkit::scaled(n)`, and proptest cases from
  `testkit::config(n)`, so that the fast tier runs a prefix of the same cases.
- Give each seed or kind a test of its own rather than one test that loops over them (see
  `tiny::tests`): a slow loop is the whole binary's tail. The gate holds each test process to
  1 GiB.
- If `rows::` tests return wrong rows or abort with `free(): invalid pointer` after a toolchain
  change, suspect the compiler first (`.claude/rules/build-config.md`).
- When a change is about build or test speed, put the output of `scripts/waits.py --since 1d` in
  the pull request. `check.py` and `ptest.py` log their own times; wrap anything else in
  `scripts/timed.sh <label> <command...>`.

## Docs

- When code changes, change the document that describes it in the same pull request.
- Write a plan for multi-step work where it helps, and delete it in the pull request that finishes
  the work. What should outlive it (a decision, a measurement, an idea that failed) goes in the
  code's comments or the document in `docs/` that covers the subject.
