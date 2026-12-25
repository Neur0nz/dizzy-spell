#!/usr/bin/env python3
"""Break the lines a branch changed, one at a time, and list the breaks its tests miss.

Usage, from the repository root (needs `cargo install cargo-mutants --locked`):
    python scripts/mutants.py                     # the lines changed since origin/integration
    python scripts/mutants.py --base origin/main  # ... since another base
    python scripts/mutants.py --max 60            # try more of them (default 24)
    python scripts/mutants.py --list              # what would be tried, and stop
    python scripts/mutants.py --file crates/index-names/src/fuzzy.rs   # a file, changed or not

cargo-mutants makes the breaks (a `+` for a `-`, a function that returns its default) in a copy
of the tree, and runs the tests of the crate each one is in. A break no test notices is
either a missing test, code that does not matter, or an equal program (a `<` for a `<=` where
the two never meet): read each one and decide. So this reports and never fails a build; it
exits 1 only when it could not do its work. Above `--max` it takes an even sample.

scripts/mutations.py (deep tier) is the other kind: a fixed list of hand-written breaks of the
index's hardest rules, every one of which must be caught.

A break costs a build and a test run of its crate, 10 to 60 s, so run it in the background,
once, when the code has settled. The property tests run a tenth of their cases.
"""

import argparse
import json
import math
import os
import shutil
import subprocess
import sys
import tempfile

# The crates whose tests take seconds. The window's crate is not among them: each break would
# relink it for minutes.
CRATES = ['oskit', 'index-names', 'index-cell', 'index-core', 'ingest', 'engine', 'appcore', 'content', 'mft',
          'procs']


def run(*argv, **kw):
    return subprocess.run(argv, text=True, stdout=subprocess.PIPE, **kw)


def main():
    p = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    p.add_argument('--base', default='origin/integration')
    p.add_argument('--max', type=int, default=24)
    p.add_argument('--file', action='append', default=[])
    p.add_argument('--list', action='store_true')
    p.add_argument('--jobs', type=int, default=max(1, (os.cpu_count() or 2) // 2))
    a = p.parse_args()
    if not shutil.which('cargo-mutants'):
        sys.exit('needs cargo-mutants: cargo install cargo-mutants --locked')

    with tempfile.TemporaryDirectory() as tmp:
        which = []
        if a.file:
            for f in a.file:
                which += ['--file', f]
        else:
            base = run('git', 'merge-base', 'HEAD', a.base)
            if base.returncode:
                sys.exit(f'no base {a.base}: fetch it, or name another with --base')
            # Uncommitted edits too; a new file must be added (`git add -N`) to count.
            diff = run('git', 'diff', base.stdout.strip(), '--',
                       *(f'crates/{c}/src' for c in CRATES)).stdout
            if not diff.strip():
                print('mutants: no changed line in the core crates')
                return
            path = os.path.join(tmp, 'branch.diff')
            with open(path, 'w', encoding='utf-8') as f:
                f.write(diff)
            which = ['--in-diff', path]

        # Tests behind `cfg(all(test, ...))`, which cargo-mutants does not know for tests.
        which += ['--exclude-re', 'shuttle_tests|loom_tests|kani']

        listed = run('cargo', 'mutants', '--workspace', *which, '--list', '--json')
        if listed.returncode:
            sys.exit('cargo-mutants could not list the breaks')
        found = json.loads(listed.stdout or '[]')
        shards = max(1, math.ceil(len(found) / max(1, a.max)))
        print(f'mutants: {len(found)} breaks to try'
              + (f', taking one in {shards}' if shards > 1 else ''), flush=True)
        if a.list:
            print('\n'.join(m['name'] for m in found))
            return
        if not found:
            return
        env = dict(os.environ, PROPTEST_SCALE='0.1')
        # The copies build in their own directories.
        env.pop('CARGO_TARGET_DIR', None)
        nextest = ['--test-tool', 'nextest'] if shutil.which('cargo-nextest') else []
        # --lib and --tests: doctests and the examples (benchmarks) would only add builds.
        code = subprocess.run(
            ['cargo', 'mutants', '--workspace', *which, '--shard', f'0/{shards}',
             '--sharding', 'round-robin', '--timeout-multiplier', '2',
             '--jobs', str(a.jobs), '--output', tmp, *nextest,
             '--cargo-test-arg=--lib', '--cargo-test-arg=--tests'], env=env).returncode
        # 0 all caught, 2 some missed, 3 some ran out of time (caught, as a hang).
        if code not in (0, 2, 3):
            sys.exit(f'cargo-mutants failed ({code})')
        missed = os.path.join(tmp, 'mutants.out', 'missed.txt')
        with open(missed, encoding='utf-8') as f:
            names = f.read().splitlines()
        print(f'\nmutants: {len(names)} missed')
        print('\n'.join('  ' + n for n in names))


if __name__ == '__main__':
    main()
