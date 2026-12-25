#!/bin/bash
# Warm the debug test build when a cloud session starts, so the session's first
# `scripts/check.py fast` (or `scripts/ptest.py`) finds its dependencies and test binaries
# already compiled instead of starting from an empty target/ (about 75 s on 4 cores).
#
# It builds what the fast tier's test-debug step builds (`cargo test --no-run --tests` over the
# default members, dev profile, no extra RUSTFLAGS), so nothing is built twice. The hook returns
# at once; the build runs detached at low CPU and I/O priority, in its own directory
# (target-warm/), so a `cargo check` meanwhile never waits on cargo's lock for it. When it ends,
# target-warm/ becomes target/, or, if something has built into target/ since, is hard-linked
# into it without replacing any file (units with the same hash are the same build).
# scripts/ptest.py waits for it rather than build the same crates beside it.
# Wall time goes to .timings/waits.tsv (label warm-session), output to .timings/warm-session.log.
#
# Cost in a session that never builds: about 4.5 CPU-minutes, 1.1 GB peak memory and 1.3 GB of
# disk. Set DIZZY_NO_WARM=1 in the environment to turn it off.
set -u

cd "${CLAUDE_PROJECT_DIR:-$(dirname "$0")/../..}" || exit 0

if [ "${1:-}" = "--warm" ]; then
  # The detached part, run under the lock.
  rm -rf target-warm
  CARGO_TARGET_DIR=target-warm nice -n 19 ionice -c 3 \
    scripts/timed.sh warm-session cargo test --no-run --tests -q || { rm -rf target-warm; exit 1; }
  if [ ! -e target ]; then
    mv target-warm target
  else
    cp -al --update=none target-warm/. target/ && rm -rf target-warm
  fi
  exit 0
fi

[ "${CLAUDE_CODE_REMOTE:-}" = "true" ] || exit 0
[ "${DIZZY_NO_WARM:-}" = "1" ] && exit 0
command -v cargo >/dev/null || exit 0
# Already built (a resume, /clear or compaction in the same container): nothing to warm.
[ -d target/debug ] && exit 0
mkdir -p .timings

# One warm build at a time.
setsid nohup flock -n .timings/warm-session.lock "$0" --warm \
  >.timings/warm-session.log 2>&1 </dev/null &
exit 0
