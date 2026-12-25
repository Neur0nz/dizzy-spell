#!/usr/bin/env python3
"""Build the release binaries with profile-guided optimization (PGO).

Usage, from the repository root:
    python scripts/pgo.py                     # train, then build dizzy and dizzy-spell
    python scripts/pgo.py --profile-only      # train, and print where the profile is
    python scripts/pgo.py --target x86_64-pc-windows-msvc      # from Linux, with cargo-xwin
    python scripts/pgo.py --source <folder>   # train on the names of this folder's tree

Three steps. The engine's `perf` example is built with counters in it. It runs what the app
does (index a tree, save and open it, watch it, and search it, by words, filters, patterns and typos
in every order), and counts which way each branch goes. The binaries are then built with
those counts, so the compiler lays out and inlines the paths that searches take. Code the training
never links (the window, its renderer, the previews) is built as without a profile.

Not used by the release workflow. Measured on 2026-12-22 (Linux, 4 cores; trained on the crates
cargo downloads, tried on a Windows tree): the queries of 11 searches run 14% fewer instructions
(cachegrind, 150k entries), with no fewer mispredicted branches, and take about 4% less time at
1.5M entries, on a machine where the same binary differed from itself by 1 to 9% from one run to
the next. Indexing runs no fewer instructions. The programs are 7-10% smaller. The search tests
pass on code built this way. It adds an engine build and the training, 3 to 4 minutes, to a build; a
release should use it once a Windows PC shows a gain worth that.

A Windows profile must come from a Windows program, so from Linux the training runs under wine.
The binaries land in target/<target>/release, and the profile in target/pgo.
"""

import argparse
import glob
import hashlib
import os
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
EXE = '.exe' if os.name == 'nt' else ''

# What people type: words as they grow, several words, filters, patterns, paths; and each order
# the window offers (a suffix of `perf queries`).
QUERIES = [
    'r', 're', 'rea', 'readme', 'lib', 'mod.rs', 'conf json', 'test util', 'qzxjv', '.toml',
    'ext:rs', 'ext:md read', 'type:image', 'type:doc report', 'folder: src', 'file: main',
    'size:>1mb', 'size:>10kb lib', 'dm:>2024', '*.json', 'te*t.rs', 'path:src/lib',
    'in:src mod', 'src\\main', 'regex:^test_.*\\.rs$', '!test main', 'a|b.txt', 'שלום',
    'lib@size-', 'lib@modified-', 'e@path', 'test@modified', 'ext:rs@size-', '@modified-',
    '@size-', '@path',
]
TYPOS = ['raedme', 'libary', 'confgi', 'mdoule', 'test utli', 'cargo lokc']
# What a release ships.
PROGRAMS = ['-p', 'cli', '-p', 'dizzy-ui']


def say(text):
    print(f'pgo: {text}', flush=True)


def run(argv, env=None, **kw):
    t = time.monotonic()
    done = subprocess.run(argv, env=env, cwd=ROOT, **kw)
    if done.returncode:
        sys.exit(f'pgo: failed ({done.returncode}): {" ".join(argv)}')
    say(f'{time.monotonic() - t:.0f} s: {" ".join(argv[:6])}')
    return done


def output(*argv):
    return subprocess.run(argv, cwd=ROOT, text=True, stdout=subprocess.PIPE,
                          check=True).stdout.strip()


def profdata(host):
    """LLVM's merge tool of the pinned toolchain, whose profile format it must match."""
    at = os.path.join(output('rustc', '--print', 'sysroot'), 'lib', 'rustlib', host, 'bin',
                      'llvm-profdata' + EXE)
    if not os.path.exists(at):
        run(['rustup', 'component', 'add', 'llvm-tools'])
    return at


def main():
    p = argparse.ArgumentParser(description=__doc__.split('\n')[0])
    p.add_argument('--target')
    p.add_argument('--source', help='default: the crates cargo has downloaded, thousands of folders')
    p.add_argument('--entries', type=int, default=400_000)
    p.add_argument('--profile-only', action='store_true')
    a = p.parse_args()

    host = next(l.split()[1] for l in output('rustc', '-vV').splitlines()
                if l.startswith('host:'))
    target = a.target or host
    cross = target != host
    if cross and not target.endswith('windows-msvc'):
        sys.exit(f'pgo: no way to run a program of {target} here')
    cargo = ['cargo', 'xwin'] if cross else ['cargo']
    wine = next((w for w in map(shutil.which, ('wine', 'wine64')) if w), None)
    if cross and not wine:
        sys.exit('pgo: training a Windows profile here needs wine')
    # Always named, so that the flags reach the target's code and not the build scripts.
    release = ['--release', '--locked', '--target', target]
    built = os.path.join(ROOT, 'target')
    out = os.path.join(built, 'pgo', target)
    raw = os.path.join(out, 'raw')
    shutil.rmtree(raw, ignore_errors=True)
    os.makedirs(raw)
    merge = profdata(host)

    env = dict(os.environ, CARGO_TARGET_DIR=os.path.join(built, 'pgo', 'build'),
               RUSTFLAGS='-Cprofile-generate')
    # The programs' packages are named here too: cargo then picks the same features for every
    # crate as in the last build. Without them engine and ingest got other names in the two
    # builds, and the compiler found no counts for either (2026-12-22).
    run(cargo + ['build', *release, *PROGRAMS, '-p', 'engine', '--example', 'perf'], env)
    perf = glob.glob(os.path.join(env['CARGO_TARGET_DIR'], target, 'release', 'examples',
                                  'perf' + ('.exe' if 'windows' in target else '')))
    if not perf:
        sys.exit('pgo: the training program was not built')

    # Under wine a Linux path is on drive Z.
    native = (lambda path: 'Z:' + path.replace('/', '\\')) if cross else (lambda path: path)
    # %p is the process, so that no two write one file.
    env = dict(os.environ, LLVM_PROFILE_FILE=native(os.path.join(raw, '%p.profraw')))
    if cross:
        # Wine's own folder, and little of this environment: with all of a cloud session's,
        # wine 9 aborted (`free(): invalid pointer`).
        env = {'PATH': '/usr/bin:/bin', 'HOME': os.path.expanduser('~'), 'WINEDEBUG': '-all',
               'WINEPREFIX': os.path.join(out, 'wine'),
               'LLVM_PROFILE_FILE': env['LLVM_PROFILE_FILE']}
    program = ([wine] if cross else []) + perf
    source = native(os.path.abspath(a.source) if a.source
                    else os.path.join(os.environ.get('CARGO_HOME')
                                      or os.path.expanduser('~/.cargo'), 'registry', 'src'))
    n = str(a.entries)
    with tempfile.TemporaryDirectory(prefix='dizzy-pgo-') as work:
        frozen = native(os.path.join(work, 'names'))
        quiet = {'stdout': subprocess.DEVNULL}
        run(program + ['freeze', source, frozen], env, **quiet)
        run(program + ['queries', frozen, n, *QUERIES], env, **quiet)
        run(program + ['similar', frozen, n, *TYPOS], env, **quiet)
        run(program + ['core', frozen, n], env, **quiet)
        run(program + ['live', frozen, '20000', native(os.path.join(work, 'live'))], env, **quiet)

    merged = os.path.join(out, 'merged.profdata')
    run([merge, 'merge', '-o', merged, *sorted(glob.glob(os.path.join(raw, '*.profraw')))])
    # Named by its content: cargo sees the flags change, not the file, and would keep crates
    # built with the last profile.
    with open(merged, 'rb') as f:
        name = hashlib.sha256(f.read()).hexdigest()[:12]
    profile = os.path.join(out, f'{name}.profdata')
    os.replace(merged, profile)
    if a.profile_only:
        print(profile)
        return

    env = dict(os.environ, CARGO_TARGET_DIR=built, RUSTFLAGS=f'-Cprofile-use={profile}')
    run(cargo + ['build', *release, *PROGRAMS], env)
    say(f'the binaries are in {os.path.join(built, target, "release")}')


if __name__ == '__main__':
    main()
