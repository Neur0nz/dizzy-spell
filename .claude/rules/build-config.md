---
paths:
  - "Cargo.toml"
  - ".cargo/config.toml"
  - "rust-toolchain.toml"
  - ".config/nextest.toml"
  - "scripts/check.py"
  - "scripts/ptest.py"
  - "scripts/mpool.py"
---

# Changing the build or the checks

The measurements behind each profile setting are the comments in `Cargo.toml`; those behind each
check are beside its step in `scripts/check.py`.

## The checks

Start a check cheap. Move it to an earlier tier only after it would have caught a real bug that
got further. Move it to a later tier, or drop it, when it costs a lot and has not caught
anything. Record the reason in the commit that changes `scripts/check.py`.

## Profiles

- Dev is `opt-level = 1` because the property tests are most of the wait: index-core's took 13 s
  instead of 49 s, for a cold test build of 27 s instead of 10 s.
- Dev and `gate` set `lto = "off"`, not `false`: from opt-level 1 up, `false` still runs a
  crate-local ThinLTO pass, 14 s of a 35 s rebuild.
- Tried on 2026-12-23 and not kept in dev: `opt-level = 2`, or 3 for index-names, testkit and
  proptest alone (a build 4% to 18% dearer, tests at most 4% cheaper), and no debug info (7%
  cheaper, no line numbers).
- Cargo keeps a build per set of crate features. When a crate of the core gets a new feature or
  dev-dependency, `check.py --self-test` says whether some step now builds the index twice.
- An edit that moves lines moves every panic location after it, so it rebuilds far more than one
  that does not.
- `scripts/pgo.py` builds with profile-guided optimization. Releases do not use it yet; its header
  has what it gains and costs.

## The toolchain pin

Bump `rust-toolchain.toml` on purpose, in a commit of its own, and run the gate on the bump.

Rust 1.97.0 appears to miscompile index-core when it is optimized with split codegen: the `rows::`
tests returned wrong rows or aborted with `free(): invalid pointer` in safe code
(`rows::Gather::run`). The same code passes on 1.100, on nightly 1.102 and under ASan, and Miri
found no undefined behaviour in one of the failing tests, so the pin to 1.100.1 is what makes
`opt-level = 1` usable. If those symptoms come back, test with
`CARGO_PROFILE_DEV_OPT_LEVEL=2 cargo test -p index-core --lib rows::`.
